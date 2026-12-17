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

pub struct DatEventWriter<W: Write> {
    writer: W,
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
        Ok((self.bytes_written - start_bytes) as usize)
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

    if !carry.is_empty() {
        return Err(CameraError::Config(format!(
            "dat replay file {} has {} trailing byte(s) after the last 8-byte record",
            path.display(),
            carry.len()
        )));
    }

    let (width, height) =
        infer_geometry(&events, explicit_width, explicit_height, path, "dat replay")?;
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
    fn writer_round_trips_geometry_polarity_multiple_batches_and_timestamp_wraparound() {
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
                timestamp: (1_u64 << 32) + 9,
                polarity: true,
            },
        ];
        let mut bytes = Vec::new();
        {
            let mut writer = DatEventWriter::new(&mut bytes, 640, 480).unwrap();
            assert_eq!(writer.write_events(&input[..1]).unwrap(), 8);
            assert_eq!(writer.write_events(&input[1..]).unwrap(), 16);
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
    fn rejects_invalid_record_size_or_truncated_tail() {
        let path = temp_dat("badsize");
        let mut bytes = b"% Version 2\n".to_vec();
        bytes.extend_from_slice(&[12, 16]);
        fs::write(&path, bytes).unwrap();
        let err = parse_dat(&path, &AtomicBool::new(false)).unwrap_err();
        assert!(err.to_string().contains("record size"), "{err}");
        fs::remove_file(&path).unwrap();

        let tail_path = temp_dat("tail");
        let mut tail = b"% Version 2\n".to_vec();
        tail.extend_from_slice(&[12, 8]);
        tail.extend_from_slice(&[1, 2, 3]);
        fs::write(&tail_path, tail).unwrap();
        let err = parse_dat(&tail_path, &AtomicBool::new(false)).unwrap_err();
        assert!(err.to_string().contains("trailing byte"), "{err}");
        fs::remove_file(&tail_path).unwrap();
    }
}
