/// What one chunk of a stream added to the totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TallyDelta {
    pub events: u64,
    pub triggers: u64,
    /// Time of the first event or trigger in the chunk.
    pub first_timestamp_us: Option<u64>,
    /// Latest time of an event or trigger in the chunk.
    pub last_timestamp_us: Option<u64>,
}

/// Counts what a stream contains, chunk by chunk and without decoding it.
///
/// The preview may skip packets when the computer is busy, so its own count is
/// only a sample. Totals that are stored with a recording come from here.
pub trait StreamTally: Send {
    fn feed(&mut self, bytes: &[u8]) -> TallyDelta;
}

const TIME_HIGH: u16 = 0x8;
const TIME_LOW: u16 = 0x6;
/// The clock of an EVT 3.0 stream has 24 bits and starts over after that.
const TIME_LOOP: u64 = 1 << 24;
/// Same rule as the decoder: only a jump back by nearly the full range is a
/// new turn of the clock.
const LOOP_JUMP: u64 = ((1 << 12) - 1 - 10) << 12;

/// Word types that stand for at least one event if they carry any bits: a
/// single event, two kinds of event vectors and a trigger.
const ADDR_X: u16 = 0x2;
const VECT_12: u16 = 0x4;
const VECT_8: u16 = 0x5;
const EXT_TRIGGER: u16 = 0xA;

/// Counter for EVT 3.0 with the state rules of the decoder.
///
/// It runs on the thread that writes the file and must keep up with the camera
/// next to the drive. The decoder itself is too slow for that, so this one
/// counts words in plain loops that the compiler turns into vector code. The
/// tests compare it with the decoder.
#[derive(Default)]
pub(super) struct Evt3Tally {
    /// First half of a word that was split between two chunks.
    pending: Option<u8>,
    synchronized: bool,
    turns: u64,
    time_base: u64,
    time: u64,
}

impl Evt3Tally {
    fn feed_words(&mut self, mut bytes: &[u8], delta: &mut TallyDelta) {
        if !self.synchronized {
            // Without a time the decoder skips everything.
            let start = words(bytes).position(|word| word >> 12 == TIME_HIGH);
            let Some(start) = start else { return };
            bytes = &bytes[start * 2..];
            self.synchronized = true;
        }
        delta.events += count(bytes, |word| event_bits(word).count_ones() as u16);
        delta.triggers += count(bytes, |word| u16::from(word >> 12 == EXT_TRIGGER));
        self.follow_time(bytes, delta);
    }

    fn follow_time(&mut self, bytes: &[u8], delta: &mut TallyDelta) {
        let mut time = self.time;
        let mut first = delta.first_timestamp_us;
        // One more than the time, so that zero means "none yet".
        let mut last = delta.last_timestamp_us.map_or(0, |last| last + 1);
        for word in words(bytes) {
            let kind = word >> 12;
            let value = u64::from(word & 0xFFF);
            if kind == TIME_HIGH {
                let mut base = (value << 12) + self.turns * TIME_LOOP;
                if self.time_base > base && self.time_base - base >= LOOP_JUMP {
                    base += TIME_LOOP;
                    self.turns += 1;
                }
                self.time_base = base;
                time = base;
            }
            // Masks instead of branches: the word types follow no pattern that a
            // processor could predict.
            let is_low = u64::from(kind == TIME_LOW).wrapping_neg();
            time = (time & !is_low) | ((self.time_base + value) & is_low);
            let seen = (time + 1) & u64::from(has_event(word)).wrapping_neg();
            last = last.max(seen);
            if first.is_none() && seen != 0 {
                first = Some(time);
            }
        }
        self.time = time;
        delta.first_timestamp_us = first;
        delta.last_timestamp_us = last.checked_sub(1);
    }
}

impl StreamTally for Evt3Tally {
    fn feed(&mut self, mut bytes: &[u8]) -> TallyDelta {
        let mut delta = TallyDelta::default();
        if let Some(first_half) = self.pending {
            let Some((&second_half, rest)) = bytes.split_first() else {
                return delta;
            };
            self.pending = None;
            self.feed_words(&[first_half, second_half], &mut delta);
            bytes = rest;
        }
        let (whole, rest) = bytes.split_at(bytes.len() & !1);
        self.pending = rest.first().copied();
        self.feed_words(whole, &mut delta);
        delta
    }
}

fn words(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes
        .chunks_exact(2)
        .map(|word| u16::from_le_bytes([word[0], word[1]]))
}

/// The bits of a word that each stand for one event.
#[inline(always)]
fn event_bits(word: u16) -> u16 {
    let kind = word >> 12;
    let vect_12 = if kind == VECT_12 { word & 0xFFF } else { 0 };
    let vect_8 = if kind == VECT_8 { word & 0xFF } else { 0 };
    vect_12 | vect_8 | u16::from(kind == ADDR_X)
}

#[inline(always)]
fn has_event(word: u16) -> bool {
    /// Bits that make a word of this type an event, and types that always are.
    const VALID: [u16; 16] = {
        let mut valid = [0; 16];
        valid[VECT_12 as usize] = 0xFFF;
        valid[VECT_8 as usize] = 0xFF;
        valid
    };
    const ALWAYS: u16 = 1 << ADDR_X | 1 << EXT_TRIGGER;
    let kind = word >> 12;
    ((word & VALID[usize::from(kind)]) | ((ALWAYS >> kind) & 1)) != 0
}

/// Adds up `per_word`, which is at most 12.
#[inline(always)]
fn count(bytes: &[u8], per_word: impl Fn(u16) -> u16) -> u64 {
    // 2,048 words fit into the 16-bit sum, which leaves room for more of them
    // in one vector register.
    bytes
        .chunks(2 * 2_048)
        .map(|block| u64::from(words(block).fold(0_u16, |sum, word| sum + per_word(word))))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use evt3_core::{EventSink, Evt3Decoder};

    #[derive(Default)]
    struct Reference(TallyDelta);

    impl Reference {
        fn seen(&mut self, time: u64) {
            self.0.first_timestamp_us.get_or_insert(time);
            self.0.last_timestamp_us = self.0.last_timestamp_us.max(Some(time));
        }
    }

    impl EventSink for Reference {
        fn cd_len(&self) -> usize {
            self.0.events as usize
        }

        fn trigger_len(&self) -> usize {
            self.0.triggers as usize
        }

        fn push_cd(&mut self, _x: u16, _y: u16, _polarity: u8, time: u64) {
            self.0.events += 1;
            self.seen(time);
        }

        fn push_trigger(&mut self, _value: u8, _id: u8, time: u64) {
            self.0.triggers += 1;
            self.seen(time);
        }
    }

    fn assert_matches_decoder(stream: &[u8], next: &mut impl FnMut() -> u64) {
        let (mut decoder, mut tally) = (Evt3Decoder::default(), Evt3Tally::default());
        let mut rest = stream;
        while !rest.is_empty() {
            let (chunk, tail) = rest.split_at((next() as usize % 9_000).min(rest.len()));
            let mut reference = Reference::default();
            decoder.decode_bytes_into(chunk, &mut reference);
            assert_eq!(tally.feed(chunk), reference.0);
            rest = tail;
        }
    }

    fn random(mut state: u64) -> impl FnMut() -> u64 {
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        }
    }

    #[test]
    fn counts_the_same_as_the_decoder_for_any_words() {
        for seed in 1..=60 {
            let mut next = random(0x9E37_79B9_7F4A_7C15 ^ seed);
            let stream: Vec<u8> = (0..20_000)
                .flat_map(|_| {
                    let mut word = next() as u16;
                    // Long vectors without a new start leave the sensor and
                    // overflow the decoder's column.
                    if word >> 12 == VECT_12 && next().is_multiple_of(4) {
                        word = 0x3000;
                    }
                    word.to_le_bytes()
                })
                .collect();
            assert_matches_decoder(&stream, &mut next);
        }
    }

    #[test]
    fn counts_the_same_as_the_decoder_when_the_clock_starts_over() {
        let mut next = random(7);
        let mut stream = Vec::new();
        for step in 0..12_000_u64 {
            let high = 0x8000 | (step & 0xFFF) as u16;
            for word in [high, 0x6000 | (next() & 0xFFF) as u16, 0x2001, 0xA001] {
                stream.extend(word.to_le_bytes());
            }
        }
        assert_matches_decoder(&stream, &mut next);
        let last = Evt3Tally::default().feed(&stream).last_timestamp_us;
        assert!(last > Some(2 * TIME_LOOP), "{last:?}");
    }
}
