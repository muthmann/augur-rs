use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
    sync::atomic::AtomicBool,
};

use crate::{pipeline::CdEvent, CameraError, Result};

use super::{check_cancel, infer_geometry};

const DAT_RECORD_BYTES: usize = 8;
const DAT_CHUNK_BYTES: usize = 64 * 1024;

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
