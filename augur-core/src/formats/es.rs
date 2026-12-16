use std::{
    fs::File,
    io::{BufReader, Read},
    path::Path,
    sync::atomic::AtomicBool,
};

use crate::{pipeline::CdEvent, CameraError, Result};

use super::check_cancel;

pub(crate) const ES_MAGIC: &[u8; 12] = b"Event Stream";
const ES_HEADER_BYTES: usize = 16;
const ES_STREAM_DVS: u8 = 0x01;
const ES_STREAM_ATIS: u8 = 0x02;
const ES_DVS_OVERFLOW_US: u64 = 0b0111_1111; // 127 us
const ES_ATIS_OVERFLOW_US: u64 = 0b0011_1111; // 63 us per tick

pub(crate) fn probe_es(header_bytes: &[u8]) -> bool {
    header_bytes.starts_with(ES_MAGIC)
}

pub(crate) fn parse_es(path: &Path, cancelled: &AtomicBool) -> Result<(Vec<CdEvent>, u16, u16)> {
    check_cancel(cancelled)?;
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let mut header = [0_u8; ES_HEADER_BYTES];
    reader.read_exact(&mut header).map_err(|err| {
        CameraError::Config(format!(
            "es replay file {} has an incomplete Event Stream header: {err}",
            path.display()
        ))
    })?;
    if &header[0..12] != ES_MAGIC {
        return Err(CameraError::Config(format!(
            "es replay file {} does not begin with \"Event Stream\"",
            path.display()
        )));
    }
    let major = header[12];
    if major != 2 {
        return Err(CameraError::Config(format!(
            "es replay file {} uses unsupported Event Stream major version {major} (expected 2)",
            path.display()
        )));
    }
    let stream_type = header[15];
    if !matches!(stream_type, ES_STREAM_DVS | ES_STREAM_ATIS) {
        return Err(CameraError::Config(format!(
            "es replay file {} uses unsupported stream type 0x{stream_type:02x} (supported: DVS 0x01, ATIS 0x02)",
            path.display()
        )));
    }

    let mut dims = [0_u8; 4];
    reader.read_exact(&mut dims).map_err(|err| {
        CameraError::Config(format!(
            "es replay file {} is missing sensor dimensions: {err}",
            path.display()
        ))
    })?;
    let width = u16::from_le_bytes([dims[0], dims[1]]);
    let height = u16::from_le_bytes([dims[2], dims[3]]);
    if width == 0 || height == 0 {
        return Err(CameraError::Config(format!(
            "es replay file {} has invalid zero dimensions ({width}x{height})",
            path.display()
        )));
    }

    let mut events = Vec::new();
    let mut timestamp: u64 = 0;
    let mut iteration: usize = 0;

    loop {
        if iteration.is_multiple_of(8192) {
            check_cancel(cancelled)?;
        }
        iteration = iteration.wrapping_add(1);

        let mut b0 = [0_u8; 1];
        let n = reader.read(&mut b0)?;
        if n == 0 {
            break;
        }
        let b0 = b0[0];

        if stream_type == ES_STREAM_DVS {
            if b0 == 0xFE {
                continue; // _reset_
            }
            if b0 == 0xFF {
                timestamp = timestamp.saturating_add(ES_DVS_OVERFLOW_US);
                continue;
            }
            let delta_t = u64::from(b0 >> 1);
            let polarity = (b0 & 1) != 0;
            let mut coords = [0_u8; 4];
            reader.read_exact(&mut coords).map_err(|err| {
                CameraError::Config(format!(
                    "es replay file {} ended inside a DVS event: {err}",
                    path.display()
                ))
            })?;
            timestamp = timestamp.saturating_add(delta_t);
            events.push(CdEvent {
                x: u16::from_le_bytes([coords[0], coords[1]]),
                y: u16::from_le_bytes([coords[2], coords[3]]),
                polarity,
                timestamp,
            });
        } else {
            // ES_STREAM_ATIS (0x02)
            if b0 == 0xFC {
                continue; // _reset_
            }
            if (b0 & 0xFC) == 0xFC {
                let multiplier = u64::from(b0 & 0b11);
                timestamp =
                    timestamp.saturating_add(ES_ATIS_OVERFLOW_US.saturating_mul(multiplier));
                continue;
            }
            let delta_t = u64::from(b0 >> 2);
            let polarity = ((b0 >> 1) & 1) != 0;
            let is_threshold_crossing = (b0 & 1) != 0;
            let mut coords = [0_u8; 4];
            reader.read_exact(&mut coords).map_err(|err| {
                CameraError::Config(format!(
                    "es replay file {} ended inside an ATIS event: {err}",
                    path.display()
                ))
            })?;
            timestamp = timestamp.saturating_add(delta_t);
            if !is_threshold_crossing {
                events.push(CdEvent {
                    x: u16::from_le_bytes([coords[0], coords[1]]),
                    y: u16::from_le_bytes([coords[2], coords[3]]),
                    polarity,
                    timestamp,
                });
            }
        }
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

    fn temp_es(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        env::temp_dir().join(format!("augur-es-{tag}-{}-{nanos}.es", std::process::id()))
    }

    #[test]
    fn decodes_dvs_stream_with_overflow_and_reset_bytes() {
        let path = temp_es("dvs");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(ES_MAGIC);
        bytes.extend_from_slice(&[2, 0, 0, ES_STREAM_DVS]);
        bytes.extend_from_slice(&320_u16.to_le_bytes());
        bytes.extend_from_slice(&240_u16.to_le_bytes());

        // Event 1: delta_t = 10, on = true -> (10 << 1) | 1 = 21
        bytes.push((10 << 1) | 1);
        bytes.extend_from_slice(&12_u16.to_le_bytes());
        bytes.extend_from_slice(&34_u16.to_le_bytes());

        // Reset bytes (ignored) + 2 overflows (2 * 127 = 254 us)
        bytes.extend_from_slice(&[0xFE, 0xFE, 0xFF, 0xFF]);

        // Event 2: delta_t = 6, on = false -> (6 << 1) = 12 => timestamp = 10 + 254 + 6 = 270
        bytes.push(6 << 1);
        bytes.extend_from_slice(&56_u16.to_le_bytes());
        bytes.extend_from_slice(&78_u16.to_le_bytes());

        fs::write(&path, bytes).unwrap();
        let (events, w, h) = parse_es(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!((w, h), (320, 240));
        assert_eq!(
            events,
            vec![
                CdEvent {
                    x: 12,
                    y: 34,
                    polarity: true,
                    timestamp: 10,
                },
                CdEvent {
                    x: 56,
                    y: 78,
                    polarity: false,
                    timestamp: 270,
                },
            ]
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn decodes_atis_stream_filtering_threshold_crossings_while_keeping_timing() {
        let path = temp_es("atis");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(ES_MAGIC);
        bytes.extend_from_slice(&[2, 0, 0, ES_STREAM_ATIS]);
        bytes.extend_from_slice(&128_u16.to_le_bytes());
        bytes.extend_from_slice(&128_u16.to_le_bytes());

        // Overflow x2 (0xFE = 0b1111_1110 -> mult = 2 => 126 us)
        bytes.push(0xFE);
        // Threshold crossing event (is_tc = 1), delta_t = 4 => ts = 130 (skipped)
        bytes.push((4 << 2) | 1);
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        // DVS ON event (polarity = 1, is_tc = 0), delta_t = 5 => ts = 135
        bytes.push((5 << 2) | (1 << 1));
        bytes.extend_from_slice(&9_u16.to_le_bytes());
        bytes.extend_from_slice(&8_u16.to_le_bytes());

        fs::write(&path, bytes).unwrap();
        let (events, w, h) = parse_es(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!((w, h), (128, 128));
        assert_eq!(
            events,
            vec![CdEvent {
                x: 9,
                y: 8,
                polarity: true,
                timestamp: 135,
            }]
        );
        fs::remove_file(path).unwrap();
    }
}
