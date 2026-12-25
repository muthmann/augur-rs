use std::{
    fs::File,
    io::{BufReader, Read, Write},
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

pub struct EsEventWriter<W: Write> {
    writer: W,
    width: u16,
    height: u16,
    last_timestamp: u64,
    bytes_written: u64,
}

impl<W: Write> EsEventWriter<W> {
    pub fn new(mut writer: W, width: u16, height: u16) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(CameraError::Config(format!(
                "es recording dimensions must be non-zero (got {width}x{height})"
            )));
        }

        let mut header = [0_u8; ES_HEADER_BYTES + 4];
        header[..12].copy_from_slice(ES_MAGIC);
        header[12..16].copy_from_slice(&[2, 0, 0, ES_STREAM_DVS]);
        header[16..18].copy_from_slice(&width.to_le_bytes());
        header[18..20].copy_from_slice(&height.to_le_bytes());
        writer.write_all(&header)?;

        Ok(Self {
            writer,
            width,
            height,
            last_timestamp: 0,
            bytes_written: header.len() as u64,
        })
    }

    pub fn write_events(&mut self, events: &[CdEvent]) -> Result<usize> {
        if let Some(event) = events
            .iter()
            .find(|event| event.x >= self.width || event.y >= self.height)
        {
            return Err(CameraError::Config(format!(
                "es event coordinate ({},{}) is outside the declared sensor geometry {}x{}",
                event.x, event.y, self.width, self.height
            )));
        }

        let start_bytes = self.bytes_written;
        let mut record = [0_u8; 5];
        for event in events {
            let monotonic = event.timestamp >= self.last_timestamp;
            let mut delta = if monotonic {
                event.timestamp - self.last_timestamp
            } else {
                0
            };
            while delta >= ES_DVS_OVERFLOW_US {
                self.writer.write_all(&[0xFF])?;
                self.bytes_written += 1;
                delta -= ES_DVS_OVERFLOW_US;
            }

            record[0] = ((delta as u8) << 1) | u8::from(event.polarity);
            record[1..3].copy_from_slice(&event.x.to_le_bytes());
            record[3..5].copy_from_slice(&event.y.to_le_bytes());
            self.writer.write_all(&record)?;
            self.bytes_written += record.len() as u64;

            if monotonic {
                self.last_timestamp = event.timestamp;
            }
        }
        Ok((self.bytes_written - start_bytes) as usize)
    }

    pub fn flush(&mut self) -> Result<()> {
        self.writer.flush()?;
        Ok(())
    }

    pub fn finish(self) -> Result<usize> {
        let bytes_written = self.bytes_written();
        let mut writer = self.into_inner();
        writer.flush()?;
        Ok(bytes_written as usize)
    }

    pub fn into_inner(self) -> W {
        self.writer
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }
}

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
            if !read_whole_event(&mut reader, &mut coords)? {
                break;
            }
            timestamp = timestamp.saturating_add(delta_t);
            let x = u16::from_le_bytes([coords[0], coords[1]]);
            let y = u16::from_le_bytes([coords[2], coords[3]]);
            validate_es_geometry(path, x, y, width, height)?;
            events.push(CdEvent {
                x,
                y,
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
            if !read_whole_event(&mut reader, &mut coords)? {
                break;
            }
            timestamp = timestamp.saturating_add(delta_t);
            let x = u16::from_le_bytes([coords[0], coords[1]]);
            let y = u16::from_le_bytes([coords[2], coords[3]]);
            validate_es_geometry(path, x, y, width, height)?;
            if !is_threshold_crossing {
                events.push(CdEvent {
                    x,
                    y,
                    polarity,
                    timestamp,
                });
            }
        }
    }

    Ok((events, width, height))
}

/// False at the end of a file that was cut off, for example by a full drive or
/// a power failure. Every event before that point is still good.
fn read_whole_event(reader: &mut impl Read, coords: &mut [u8; 4]) -> Result<bool> {
    match reader.read_exact(coords) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn validate_es_geometry(path: &Path, x: u16, y: u16, width: u16, height: u16) -> Result<()> {
    if x >= width || y >= height {
        return Err(CameraError::Config(format!(
            "es replay file {} contains event coordinate ({x},{y}) outside the declared sensor geometry {width}x{height}",
            path.display()
        )));
    }
    Ok(())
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
    fn writer_round_trips_dvs_boundaries_overflow_polarity_and_multiple_batches() {
        let path = temp_es("writer-round-trip");
        let input = [
            CdEvent {
                x: 1,
                y: 2,
                timestamp: 0,
                polarity: false,
            },
            CdEvent {
                x: 3,
                y: 4,
                timestamp: 126,
                polarity: true,
            },
            CdEvent {
                x: 5,
                y: 6,
                timestamp: 253,
                polarity: false,
            },
            CdEvent {
                x: 7,
                y: 8,
                timestamp: 1_000,
                polarity: true,
            },
            CdEvent {
                x: 9,
                y: 10,
                timestamp: 500,
                polarity: false,
            },
            CdEvent {
                x: 11,
                y: 12,
                timestamp: 1_100,
                polarity: true,
            },
        ];
        let mut bytes = Vec::new();
        {
            let mut writer = EsEventWriter::new(&mut bytes, 320, 240).unwrap();
            assert_eq!(writer.bytes_written(), 20);
            assert_eq!(writer.write_events(&input[..3]).unwrap(), 16);
            assert_eq!(writer.write_events(&input[3..]).unwrap(), 20);
            assert_eq!(writer.bytes_written(), 56);
            let _ = writer.into_inner();
        }
        assert_eq!(bytes.len(), 56);
        assert_eq!(bytes[25], 0xFD, "delta 126 is the largest event byte");
        assert_eq!(bytes[30], 0xFF, "delta 127 starts with an overflow");
        assert_eq!(bytes[31], 0x00, "the overflow remainder is zero");

        fs::write(&path, bytes).unwrap();
        let (events, width, height) = parse_es(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!((width, height), (320, 240));
        let mut expected = input;
        expected[4].timestamp = 1_000;
        assert_eq!(events, expected);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn writer_validates_the_whole_batch_against_declared_geometry_before_writing() {
        let mut writer = EsEventWriter::new(Vec::new(), 4, 3).unwrap();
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
                    x: 0,
                    y: 3,
                    timestamp: 2,
                    polarity: false,
                },
            ])
            .expect_err("first out-of-geometry y must fail the entire batch");
        assert!(error.to_string().contains("declared sensor geometry 4x3"));
        assert_eq!(writer.bytes_written(), bytes_before);

        let error = writer
            .write_events(&[CdEvent {
                x: 4,
                y: 0,
                ..CdEvent::default()
            }])
            .expect_err("first out-of-geometry x must be rejected");
        assert!(error.to_string().contains("declared sensor geometry 4x3"));
        assert_eq!(writer.bytes_written(), bytes_before);
    }

    #[test]
    fn reader_rejects_coordinates_outside_declared_geometry() {
        let path = temp_es("outside-geometry");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(ES_MAGIC);
        bytes.extend_from_slice(&[2, 0, 0, ES_STREAM_DVS]);
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.push(0);
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.push(0);
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&0_u16.to_le_bytes());
        fs::write(&path, bytes).unwrap();

        let error =
            parse_es(&path, &AtomicBool::new(false)).expect_err("x == width must be rejected");
        assert!(error
            .to_string()
            .contains("outside the declared sensor geometry 2x2"));
        fs::remove_file(path).unwrap();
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

    #[test]
    fn a_file_that_was_cut_off_opens_up_to_the_last_whole_event() {
        let path = temp_es("cut-off");
        let events = [10_u64, 400].map(|timestamp| CdEvent {
            x: 1,
            y: 2,
            polarity: true,
            timestamp,
        });
        let mut bytes = Vec::new();
        let mut writer = EsEventWriter::new(&mut bytes, 16, 8).unwrap();
        writer.write_events(&events).unwrap();
        for cut in 1..5 {
            fs::write(&path, &bytes[..bytes.len() - cut]).unwrap();
            let (read, _, _) = parse_es(&path, &AtomicBool::new(false)).unwrap();
            assert_eq!(read, events[..1], "cut by {cut} bytes");
        }
        fs::remove_file(&path).unwrap();
    }
}
