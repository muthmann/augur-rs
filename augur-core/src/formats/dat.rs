use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

use crate::{pipeline::CdEvent, CameraError, Result};

use super::{check_cancel, infer_geometry};

const DAT_RECORD_BYTES: usize = 8;
const DAT_CHUNK_BYTES: usize = 64 * 1024;
const DAT_COORDINATE_LIMIT: u16 = 0x4000;
const DAT_TIMESTAMP_MODULUS: u64 = 1_u64 << 32;
const DAT_WRAP_DETECTION_THRESHOLD: u64 = 1_u64 << 31;

pub struct DatEventWriter<W: Write> {
    writer: W,
    width: u16,
    height: u16,
    previous_absolute_timestamp: Option<u64>,
    bytes_written: u64,
}

impl<W: Write> DatEventWriter<W> {
    pub fn new(mut writer: W, width: u16, height: u16) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(CameraError::Config(format!(
                "dat recording dimensions must be non-zero (got {width}x{height})"
            )));
        }
        if width > DAT_COORDINATE_LIMIT || height > DAT_COORDINATE_LIMIT {
            return Err(CameraError::Config(format!(
                "dat recording dimensions {width}x{height} exceed the 14-bit coordinate limit of 16384x16384"
            )));
        }

        let header = format!(
            "% Data file containing CD events\n% Version 2\n% Width {width}\n% Height {height}\n"
        );
        writer.write_all(header.as_bytes())?;
        writer.write_all(&[12, 8])?;
        Ok(Self {
            writer,
            width,
            height,
            previous_absolute_timestamp: None,
            bytes_written: header.len() as u64 + 2,
        })
    }

    pub fn write_events(&mut self, events: &[CdEvent]) -> Result<usize> {
        if let Some(event) = events
            .iter()
            .find(|event| event.x >= DAT_COORDINATE_LIMIT || event.y >= DAT_COORDINATE_LIMIT)
        {
            return Err(CameraError::Config(format!(
                "dat event coordinate ({},{}) exceeds the 14-bit range 0..=16383",
                event.x, event.y
            )));
        }
        if let Some(event) = events
            .iter()
            .find(|event| event.x >= self.width || event.y >= self.height)
        {
            return Err(CameraError::Config(format!(
                "dat event coordinate ({},{}) is outside the declared sensor geometry {}x{}",
                event.x, event.y, self.width, self.height
            )));
        }
        let mut previous_timestamp = self.previous_absolute_timestamp;
        for event in events {
            if let Some(previous) = previous_timestamp {
                if event.timestamp < previous {
                    return Err(CameraError::Config(format!(
                        "dat event timestamp {} regresses from previous absolute timestamp {previous}; DAT requires nondecreasing timestamps",
                        event.timestamp
                    )));
                }
                let gap = event.timestamp - previous;
                if gap >= DAT_TIMESTAMP_MODULUS {
                    return Err(CameraError::Config(format!(
                        "dat event timestamp gap {gap} from {previous} to {} is not decodable unambiguously; consecutive events must be less than 2^32 us apart",
                        event.timestamp
                    )));
                }

                // With a nondecreasing gap below 2^32, a decreasing raw value
                // represents exactly one wrap. This is precisely the reader's
                // detection rule, so rejecting anything else makes the encoded
                // absolute sequence exact rather than merely plausible.
                let previous_raw = previous as u32;
                let next_raw = event.timestamp as u32;
                if next_raw < previous_raw
                    && u64::from(previous_raw - next_raw) <= DAT_WRAP_DETECTION_THRESHOLD
                {
                    return Err(CameraError::Config(format!(
                        "dat timestamp wrap from {previous} (raw {previous_raw}) to {} (raw {next_raw}) is ambiguous: raw decrease {} is <= 2^31, so the reader would not advance the epoch",
                        event.timestamp,
                        previous_raw - next_raw
                    )));
                }
            } else if event.timestamp > u64::from(u32::MAX) {
                return Err(CameraError::Config(format!(
                    "first dat event timestamp {} exceeds u32::MAX; DAT cannot preserve an initial 32-bit epoch, so rebase the input timestamps before recording",
                    event.timestamp
                )));
            }
            previous_timestamp = Some(event.timestamp);
        }

        let start_bytes = self.bytes_written;
        let mut record = [0_u8; DAT_RECORD_BYTES];
        for event in events {
            let packed = u32::from(event.x & 0x3FFF)
                | (u32::from(event.y & 0x3FFF) << 14)
                | (u32::from(event.polarity) << 28);
            record[..4].copy_from_slice(&(event.timestamp as u32).to_le_bytes());
            record[4..].copy_from_slice(&packed.to_le_bytes());
            self.writer.write_all(&record)?;
            self.bytes_written += record.len() as u64;
        }
        self.previous_absolute_timestamp = previous_timestamp;
        Ok((self.bytes_written - start_bytes) as usize)
    }

    pub fn flush(&mut self) -> Result<()> {
        self.writer.flush()?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<usize> {
        self.writer.flush()?;
        Ok(self.bytes_written() as usize)
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }
}

pub(crate) fn probe_dat(header_bytes: &[u8]) -> bool {
    let header = String::from_utf8_lossy(header_bytes);
    if !header.starts_with('%') {
        return false;
    }
    header.contains("Data file containing")
        || (header.contains("% Version 2")
            && (header.contains("% Width")
                || header.contains("% Height")
                || header.contains("% geometry")))
}

pub(crate) fn parse_dat(path: &Path, cancelled: &AtomicBool) -> Result<(Vec<CdEvent>, u16, u16)> {
    check_cancel(cancelled)?;
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);

    let mut explicit_width: Option<u32> = None;
    let mut explicit_height: Option<u32> = None;
    let mut header_seen = false;
    let mut line = String::new();

    loop {
        check_cancel(cancelled)?;
        let buf = reader.fill_buf()?;
        if buf.is_empty() || buf[0] != b'%' {
            break;
        }
        header_seen = true;
        line.clear();
        reader.read_line(&mut line)?;
        let trimmed = line.trim_start_matches('%').trim();
        let mut parts = trimmed.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        if key.eq_ignore_ascii_case("Width") {
            if let Some(value) = parts.next() {
                explicit_width = Some(value.parse::<u32>().map_err(|err| {
                    CameraError::Config(format!(
                        "dat replay file {} has invalid Width {value:?}: {err}",
                        path.display()
                    ))
                })?);
            }
        } else if key.eq_ignore_ascii_case("Height") {
            if let Some(value) = parts.next() {
                explicit_height = Some(value.parse::<u32>().map_err(|err| {
                    CameraError::Config(format!(
                        "dat replay file {} has invalid Height {value:?}: {err}",
                        path.display()
                    ))
                })?);
            }
        } else if key.eq_ignore_ascii_case("geometry") {
            if let Some(value) = parts.next() {
                if let Some((w, h)) = value.split_once(['x', 'X', ',']) {
                    if let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>()) {
                        explicit_width = explicit_width.or(Some(w));
                        explicit_height = explicit_height.or(Some(h));
                    }
                }
            }
        }
    }

    let mut preamble = [0_u8; 2];
    match reader.read_exact(&mut preamble) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
            if header_seen {
                return Err(CameraError::Config(format!(
                    "dat replay file {} is missing the 2-byte event type/size header",
                    path.display()
                )));
            }
            return Err(CameraError::Config(format!(
                "dat replay file {} is empty or missing a header",
                path.display()
            )));
        }
        Err(err) => return Err(err.into()),
    }

    let event_type = preamble[0];
    let event_size = preamble[1];
    if !matches!(event_type, 0 | 12) {
        return Err(CameraError::Config(format!(
            "dat replay file {} has unsupported event type {event_type} (expected CD events: 0 or 12)",
            path.display()
        )));
    }
    if usize::from(event_size) != DAT_RECORD_BYTES {
        return Err(CameraError::Config(format!(
            "dat replay file {} has unsupported event record size {event_size} bytes (expected 8)",
            path.display()
        )));
    }

    let mut events = Vec::new();
    let mut prev_raw_t: Option<u32> = None;
    let mut epoch_offset: u64 = 0;
    let mut chunk = vec![0_u8; DAT_CHUNK_BYTES];
    let mut carry = Vec::with_capacity(DAT_RECORD_BYTES);

    loop {
        check_cancel(cancelled)?;
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        carry.extend_from_slice(&chunk[..n]);
        let usable = carry.len() - (carry.len() % DAT_RECORD_BYTES);
        for rec in carry[..usable].chunks_exact(DAT_RECORD_BYTES) {
            let raw_t = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
            if let Some(prev) = prev_raw_t {
                if raw_t < prev && (prev - raw_t) > (1_u32 << 31) {
                    epoch_offset = epoch_offset.saturating_add(1_u64 << 32);
                }
            }
            prev_raw_t = Some(raw_t);

            let packed = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
            let x = (packed & 0x3FFF) as u16;
            let y = ((packed >> 14) & 0x3FFF) as u16;
            let polarity = ((packed >> 28) & 0xF) > 0;
            events.push(CdEvent {
                x,
                y,
                polarity,
                timestamp: epoch_offset.saturating_add(u64::from(raw_t)),
            });
        }
        carry.drain(..usable);
    }

    // Bytes left in `carry` are the start of a record in a file that was cut
    // off, for example by a full drive. Every record before them is good.

    let (width, height) =
        infer_geometry(&events, explicit_width, explicit_height, path, "dat replay")?;
    if let Some(event) = events
        .iter()
        .find(|event| event.x >= width || event.y >= height)
    {
        return Err(CameraError::Config(format!(
            "dat replay file {} contains event coordinate ({},{}) outside the declared sensor geometry {}x{}",
            path.display(),
            event.x,
            event.y,
            width,
            height
        )));
    }
    Ok((events, width, height))
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::*;

    fn temp_dat(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        env::temp_dir().join(format!(
            "augur-dat-{tag}-{}-{nanos}.dat",
            std::process::id()
        ))
    }

    fn encode_dat_record(t: u32, x: u16, y: u16, polarity: u8) -> [u8; 8] {
        let packed = u32::from(x & 0x3FFF)
            | (u32::from(y & 0x3FFF) << 14)
            | (u32::from(polarity & 0xF) << 28);
        let mut out = [0_u8; 8];
        out[0..4].copy_from_slice(&t.to_le_bytes());
        out[4..8].copy_from_slice(&packed.to_le_bytes());
        out
    }

    #[test]
    fn writer_rejects_geometry_and_events_outside_the_14bit_coordinate_range() {
        let err = DatEventWriter::new(Vec::new(), 16_385, 1)
            .err()
            .expect("oversized geometry must be rejected");
        assert!(err.to_string().contains("14-bit coordinate limit"));

        let mut writer = DatEventWriter::new(Vec::new(), 16_384, 16_384).unwrap();
        writer
            .write_events(&[CdEvent {
                x: 16_383,
                y: 16_383,
                ..CdEvent::default()
            }])
            .expect("maximum representable coordinate");
        let bytes_before_invalid = writer.bytes_written();
        for event in [
            CdEvent {
                x: 16_384,
                ..CdEvent::default()
            },
            CdEvent {
                y: 16_384,
                ..CdEvent::default()
            },
        ] {
            let err = writer
                .write_events(&[event])
                .expect_err("out-of-range event must be rejected");
            assert!(err.to_string().contains("14-bit range"));
            assert_eq!(writer.bytes_written(), bytes_before_invalid);
        }
    }

    #[test]
    fn writer_rejects_an_initial_timestamp_epoch_above_32_bits() {
        for timestamp in [(1_u64 << 32) + 100, 7 * (1_u64 << 32) + 123] {
            let mut writer = DatEventWriter::new(Vec::new(), 640, 480).unwrap();
            writer.write_events(&[]).unwrap();
            let bytes_before = writer.bytes_written();
            let error = writer
                .write_events(&[CdEvent {
                    timestamp,
                    ..CdEvent::default()
                }])
                .expect_err("an initial epoch cannot be represented by DAT");
            assert!(error.to_string().contains("first dat event timestamp"));
            assert!(error.to_string().contains("initial 32-bit epoch"));
            assert_eq!(writer.bytes_written(), bytes_before);
        }
    }

    #[test]
    fn writer_rejects_sparse_or_ambiguous_timestamp_sequences_atomically() {
        let timestamped = |timestamp| CdEvent {
            timestamp,
            ..CdEvent::default()
        };

        let mut within_batch = DatEventWriter::new(Vec::new(), 640, 480).unwrap();
        let header_bytes = within_batch.bytes_written();
        let error = within_batch
            .write_events(&[timestamped(100), timestamped((1_u64 << 32) + 50)])
            .expect_err("a sparse wrap with a small raw decrease is ambiguous");
        assert!(error.to_string().contains("ambiguous"));
        assert_eq!(within_batch.bytes_written(), header_bytes);

        let mut across_batches = DatEventWriter::new(Vec::new(), 640, 480).unwrap();
        across_batches.write_events(&[timestamped(100)]).unwrap();
        let accepted_bytes = across_batches.bytes_written();
        let error = across_batches
            .write_events(&[timestamped((1_u64 << 32) + 50)])
            .expect_err("batch boundaries must not hide an ambiguous wrap");
        assert!(error.to_string().contains("ambiguous"));
        assert_eq!(across_batches.bytes_written(), accepted_bytes);
        across_batches
            .write_events(&[timestamped(101)])
            .expect("a rejected batch must not advance the previous timestamp");

        let error = across_batches
            .write_events(&[timestamped(101 + (1_u64 << 32))])
            .expect_err("a full 2^32 gap loses an epoch");
        assert!(error.to_string().contains("gap"));
        assert!(error.to_string().contains("less than 2^32"));
        assert_eq!(across_batches.bytes_written(), accepted_bytes + 8);

        let error = across_batches
            .write_events(&[timestamped(100)])
            .expect_err("absolute timestamp regressions are not representable");
        assert!(error.to_string().contains("regresses"));
        assert_eq!(across_batches.bytes_written(), accepted_bytes + 8);
    }

    #[test]
    fn writer_validates_the_whole_batch_against_declared_geometry_before_writing() {
        let mut writer = DatEventWriter::new(Vec::new(), 4, 3).unwrap();
        writer
            .write_events(&[CdEvent {
                x: 3,
                y: 2,
                ..CdEvent::default()
            }])
            .expect("last valid coordinate");
        let bytes_before = writer.bytes_written();
        let error = writer
            .write_events(&[
                CdEvent {
                    x: 1,
                    y: 1,
                    timestamp: 1,
                    polarity: false,
                },
                CdEvent {
                    x: 4,
                    y: 0,
                    timestamp: 2,
                    polarity: false,
                },
            ])
            .expect_err("first out-of-geometry x must fail the entire batch");
        assert!(error.to_string().contains("declared sensor geometry 4x3"));
        assert_eq!(writer.bytes_written(), bytes_before);

        let error = writer
            .write_events(&[CdEvent {
                x: 0,
                y: 3,
                ..CdEvent::default()
            }])
            .expect_err("first out-of-geometry y must be rejected");
        assert!(error.to_string().contains("declared sensor geometry 4x3"));
        assert_eq!(writer.bytes_written(), bytes_before);
    }

    #[test]
    fn writer_round_trips_geometry_polarity_multiple_batches_and_unambiguous_wraps() {
        let path = temp_dat("writer-round-trip");
        let input = [
            CdEvent {
                x: 10,
                y: 20,
                timestamp: u64::from(u32::MAX - 5),
                polarity: true,
            },
            CdEvent {
                x: 30,
                y: 40,
                timestamp: (1_u64 << 32) + 4,
                polarity: false,
            },
            CdEvent {
                x: 50,
                y: 60,
                timestamp: (1_u64 << 32) + u64::from(u32::MAX - 5),
                polarity: true,
            },
            CdEvent {
                x: 70,
                y: 80,
                timestamp: (2_u64 << 32) + 4,
                polarity: false,
            },
        ];
        let mut bytes = Vec::new();
        {
            let mut writer = DatEventWriter::new(&mut bytes, 640, 480).unwrap();
            assert_eq!(writer.write_events(&input[..1]).unwrap(), 8);
            assert_eq!(writer.write_events(&input[1..]).unwrap(), 24);
            let expected_bytes = writer.bytes_written();
            assert_eq!(writer.finish().unwrap() as u64, expected_bytes);
        }
        let header = "% Data file containing CD events\n% Version 2\n% Width 640\n% Height 480\n";
        assert_eq!(&bytes[..header.len()], header.as_bytes());
        assert_eq!(&bytes[header.len()..header.len() + 2], &[12, 8]);

        fs::write(&path, bytes).unwrap();
        let (events, width, height) = parse_dat(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!((width, height), (640, 480));
        assert_eq!(events, input);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn parses_dat_v2_header_events_and_32bit_timestamp_wraparound() {
        let path = temp_dat("wrap");
        let mut bytes =
            b"% Data file containing CD events\n% Version 2\n% Width 640\n% Height 480\n".to_vec();
        bytes.push(12); // EventCD
        bytes.push(8); // 8 bytes per record
        bytes.extend_from_slice(&encode_dat_record(u32::MAX - 5, 10, 20, 1));
        bytes.extend_from_slice(&encode_dat_record(4, 30, 40, 0));
        fs::write(&path, bytes).unwrap();

        let (events, w, h) = parse_dat(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!((w, h), (640, 480));
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            CdEvent {
                x: 10,
                y: 20,
                polarity: true,
                timestamp: u64::from(u32::MAX - 5),
            }
        );
        assert_eq!(
            events[1],
            CdEvent {
                x: 30,
                y: 40,
                polarity: false,
                timestamp: (1_u64 << 32) + 4,
            }
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reader_rejects_coordinates_outside_declared_geometry() {
        let path = temp_dat("outside-geometry");
        let mut bytes =
            b"% Data file containing CD events\n% Version 2\n% Width 2\n% Height 2\n".to_vec();
        bytes.extend_from_slice(&[12, 8]);
        bytes.extend_from_slice(&encode_dat_record(1, 1, 1, 1));
        bytes.extend_from_slice(&encode_dat_record(2, 2, 0, 0));
        fs::write(&path, bytes).unwrap();

        let error = parse_dat(&path, &AtomicBool::new(false))
            .expect_err("x == width and y == height are both invalid");
        assert!(error
            .to_string()
            .contains("outside the declared sensor geometry 2x2"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn infers_geometry_when_width_and_height_headers_are_absent() {
        let path = temp_dat("infer");
        let mut bytes = b"% Data file containing CD events\n% Version 2\n".to_vec();
        bytes.extend_from_slice(&[0, 8]); // type 0, size 8
        bytes.extend_from_slice(&encode_dat_record(100, 119, 89, 1));
        fs::write(&path, bytes).unwrap();

        let (events, w, h) = parse_dat(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!((w, h), (120, 90));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_an_invalid_record_size() {
        let path = temp_dat("badsize");
        let mut bytes = b"% Version 2\n".to_vec();
        bytes.extend_from_slice(&[12, 16]);
        fs::write(&path, bytes).unwrap();
        let err = parse_dat(&path, &AtomicBool::new(false)).unwrap_err();
        assert!(err.to_string().contains("record size"), "{err}");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_file_that_was_cut_off_opens_up_to_the_last_whole_event() {
        let path = temp_dat("tail");
        let mut bytes = b"% Version 2\n% Width 64\n% Height 32\n".to_vec();
        bytes.extend_from_slice(&[12, 8]);
        bytes.extend_from_slice(&7_u32.to_le_bytes());
        bytes.extend_from_slice(&(3_u32 | (4 << 14) | (1 << 28)).to_le_bytes());
        bytes.extend_from_slice(&[1, 2, 3]);
        fs::write(&path, bytes).unwrap();
        let (events, _, _) = parse_dat(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].x, events[0].y, events[0].timestamp), (3, 4, 7));
        fs::remove_file(&path).unwrap();
    }
}
