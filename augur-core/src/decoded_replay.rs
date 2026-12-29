use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use augur_event_types::{CompactEvent, EventBatch, EventChunk, EventSource, FetchError};

use crate::{
    camera::{DeviceInfo, EventCamera, PacketStreamCamera},
    config::CameraConfig,
    metadata::{RecordingMetadata, RecordingSidecar},
    pacing::ReplayPacer,
    pipeline::{CdEvent, EventBatchReader, PreviewDecoder},
    replay::{ReplayControls, ReplayFileInfo},
    CameraError, Result,
};

#[cfg(feature = "hdf5")]
use hdf5::types::{VarLenAscii, VarLenUnicode};

const BIN_MAGIC: &[u8; 8] = b"EVT3BIN\0";
const BIN_HEADER_BYTES: usize = 28;
const NPY_MAGIC: &[u8; 6] = b"\x93NUMPY";
const NPY_RECORD_BYTES: usize = 16;
pub const PACKED_EVENT_RECORD_BYTES: usize = 14;
const FILE_READ_BUFFER_BYTES: usize = 64 * 1024;

mod storage;
pub use storage::{DecodedEventData, DecodedReplayCacheStats};

#[cfg(feature = "hdf5")]
#[derive(hdf5::H5Type, Clone)]
#[repr(C)]
struct RawHdf5CdEvent {
    x: u16,
    y: u16,
    p: i16,
    t: i64,
}

#[derive(Debug)]
pub struct DecodedEventFileCamera {
    events: DecodedEventData,
    event_idx: usize,
    info: DeviceInfo,
    controls: ReplayControls,
    pacer: ReplayPacer,
}

#[derive(Debug, Clone)]
pub struct DecodedReplayEventSource {
    events: DecodedEventData,
}

fn decoded_recording_metadata(path: &Path) -> RecordingMetadata {
    let mut metadata = RecordingMetadata::default();
    let Some(stem) = path.file_stem() else {
        return metadata;
    };
    let sidecar_path = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{}.toml", stem.to_string_lossy()));
    let Ok(encoded) = fs::read_to_string(sidecar_path) else {
        return metadata;
    };
    let Ok(sidecar) = toml::from_str::<RecordingSidecar>(&encoded) else {
        return metadata;
    };
    // Provenance is descriptive only; do not alter replay timing or geometry
    // by importing the recording's other sidecar fields.
    metadata.driver_id = sidecar.metadata.driver_id;
    metadata.source_is_virtual = sidecar.metadata.source_is_virtual;
    metadata
}

impl DecodedReplayEventSource {
    pub fn new(events: impl Into<DecodedEventData>) -> Self {
        Self {
            events: events.into(),
        }
    }

    pub fn events(&self) -> &DecodedEventData {
        &self.events
    }
}

impl DecodedReplayEventSource {
    pub fn fetch_range_with_cancel(
        &self,
        start_us: u64,
        end_us: u64,
        cancelled: &AtomicBool,
    ) -> std::result::Result<EventChunk, FetchError> {
        self.events.fetch_range(start_us, end_us, cancelled)
    }
}

impl EventSource for DecodedReplayEventSource {
    fn fetch_range(
        &self,
        start_us: u64,
        end_us: u64,
    ) -> std::result::Result<EventChunk, FetchError> {
        self.fetch_range_with_cancel(start_us, end_us, &AtomicBool::new(false))
    }
}

impl DecodedEventFileCamera {
    pub fn open(
        path: impl AsRef<Path>,
    ) -> Result<(Self, ReplayControls, ReplayFileInfo, DecodedEventData)> {
        Self::open_with_cancel(path, &AtomicBool::new(false))
    }

    /// Open with bounded reads that check cancellation between input chunks.
    pub fn open_with_cancel(
        path: impl AsRef<Path>,
        cancelled: &AtomicBool,
    ) -> Result<(Self, ReplayControls, ReplayFileInfo, DecodedEventData)> {
        let (events, width, height) = storage::open(path.as_ref(), cancelled)?;
        let total_bytes = events.len() as u64 * PACKED_EVENT_RECORD_BYTES as u64;
        let first_timestamp_us = events.first().map(|event| event.timestamp).unwrap_or(0);
        let total_duration_us = events
            .last()
            .map(|event| event.timestamp)
            .unwrap_or(first_timestamp_us)
            .saturating_sub(first_timestamp_us);
        let nominal_bytes_per_sec = (total_duration_us > 0)
            .then_some(total_bytes as f64 / (total_duration_us as f64 / 1_000_000.0));

        let info = ReplayFileInfo {
            file_size: total_bytes,
            data_offset: 0,
            width,
            height,
            metadata: decoded_recording_metadata(path.as_ref()),
            total_duration_us,
            first_timestamp_us,
            nominal_bytes_per_sec,
            time_index: Default::default(),
        };
        let (camera, controls) = Self::open_at(events.clone(), &info, 0)?;
        Ok((camera, controls, info, events))
    }

    pub fn open_at(
        events: impl Into<DecodedEventData>,
        info: &ReplayFileInfo,
        start_byte: u64,
    ) -> Result<(Self, ReplayControls)> {
        let events = events.into();
        let start_event_idx = ((start_byte.saturating_sub(info.data_offset))
            / PACKED_EVENT_RECORD_BYTES as u64)
            .min(events.len() as u64) as usize;
        let start_bytes = start_event_idx as u64 * PACKED_EVENT_RECORD_BYTES as u64;
        let controls = ReplayControls::new(info, start_bytes);
        let session_start_ts_us = events
            .event_at(start_event_idx)?
            .or_else(|| events.last())
            .map(|event| event.timestamp)
            .unwrap_or(info.first_timestamp_us);
        controls
            .current_timestamp_us
            .store(session_start_ts_us, Ordering::Relaxed);

        Ok((
            Self {
                events,
                event_idx: start_event_idx,
                info: decoded_device_info(),
                pacer: ReplayPacer::new(
                    controls.speed_epoch.load(Ordering::Relaxed),
                    session_start_ts_us,
                ),
                controls: controls.clone(),
            },
            controls,
        ))
    }

    fn current_event_timestamp_us(&self) -> Result<u64> {
        Ok(self
            .events
            .event_at(self.event_idx)?
            .or_else(|| self.events.last())
            .map(|event| event.timestamp)
            .unwrap_or(self.controls.first_timestamp_us))
    }

    fn throttle_to_current_progress(&mut self) -> Result<()> {
        let speed = ReplayPacer::speed_multiplier(&self.controls);
        if !speed.is_finite() || speed <= 0.0 {
            return Ok(());
        }

        let now = std::time::Instant::now();
        if let Some(reset_now) = self.pacer.check_speed_epoch(&self.controls) {
            let current_ts = self.current_event_timestamp_us()?;
            self.pacer.reset_timing_baseline(reset_now, current_ts);
        }

        let current_ts = self.current_event_timestamp_us()?;
        let event_elapsed_us = current_ts.saturating_sub(self.pacer.session_start_ts_us);
        self.pacer
            .throttle_elapsed(&self.controls, now, event_elapsed_us)
    }
}

impl EventCamera for DecodedEventFileCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        self.pacer.mark_started();
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        self.info.clone()
    }
}

impl PacketStreamCamera for DecodedEventFileCamera {
    fn can_wait(&self) -> bool {
        true
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.pacer.check_paused(&self.controls)?;

        let events_per_packet = buf.len() / PACKED_EVENT_RECORD_BYTES;
        if events_per_packet == 0 {
            return Err(CameraError::Config(
                "decoded replay packet buffer is smaller than one event record".into(),
            ));
        }

        if self.event_idx >= self.events.len() {
            return Err(CameraError::Eof);
        }

        self.throttle_to_current_progress()?;

        let events_to_write = (self.events.len() - self.event_idx).min(events_per_packet);
        let bytes_to_write = events_to_write * PACKED_EVENT_RECORD_BYTES;
        let mut output = buf[..bytes_to_write].chunks_exact_mut(PACKED_EVENT_RECORD_BYTES);
        let mut last_timestamp = self.controls.first_timestamp_us;
        self.events
            .visit_events(self.event_idx, self.event_idx + events_to_write, |events| {
                for event in events {
                    encode_packed_event(
                        *event,
                        output.next().expect("packet has room for requested events"),
                    );
                    last_timestamp = event.timestamp;
                }
            })?;

        self.event_idx += events_to_write;
        self.controls
            .current_timestamp_us
            .store(last_timestamp, Ordering::Relaxed);
        self.controls.bytes_read.store(
            self.event_idx as u64 * PACKED_EVENT_RECORD_BYTES as u64,
            Ordering::Relaxed,
        );
        Ok(bytes_to_write)
    }
}

impl EventBatchReader for DecodedEventFileCamera {
    fn start(&mut self) -> Result<()> {
        self.pacer.mark_started();
        Ok(())
    }

    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        const BATCH_EVENTS: usize = 4_096;
        out.clear();
        self.pacer.check_paused(&self.controls)?;

        if self.event_idx >= self.events.len() {
            return Ok(false);
        }

        self.throttle_to_current_progress()?;

        let count = (self.events.len() - self.event_idx).min(BATCH_EVENTS);
        let mut last_timestamp = self.controls.first_timestamp_us;
        self.events
            .visit_events(self.event_idx, self.event_idx + count, |events| {
                out.events.reserve(events.len());
                for event in events {
                    out.events.push(CompactEvent::from(*event));
                    last_timestamp = event.timestamp;
                }
            })?;

        self.event_idx += count;
        self.controls
            .current_timestamp_us
            .store(last_timestamp, Ordering::Relaxed);
        self.controls.bytes_read.store(
            self.event_idx as u64 * PACKED_EVENT_RECORD_BYTES as u64,
            Ordering::Relaxed,
        );
        Ok(true)
    }
}

#[derive(Debug, Default)]
pub struct PackedEventPreviewDecoder {
    partial: [u8; PACKED_EVENT_RECORD_BYTES],
    partial_len: usize,
}

impl PreviewDecoder for PackedEventPreviewDecoder {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()> {
        out.clear();
        let mut remaining = bytes;

        if self.partial_len > 0 {
            let needed = PACKED_EVENT_RECORD_BYTES - self.partial_len;
            let copied = needed.min(remaining.len());
            self.partial[self.partial_len..self.partial_len + copied]
                .copy_from_slice(&remaining[..copied]);
            self.partial_len += copied;
            remaining = &remaining[copied..];

            if self.partial_len == PACKED_EVENT_RECORD_BYTES {
                out.push(decode_packed_event(&self.partial));
                self.partial_len = 0;
            }
        }

        let mut chunks = remaining.chunks_exact(PACKED_EVENT_RECORD_BYTES);
        out.reserve(chunks.len());
        for chunk in chunks.by_ref() {
            out.push(decode_packed_event(chunk));
        }

        let remainder = chunks.remainder();
        if !remainder.is_empty() {
            self.partial[..remainder.len()].copy_from_slice(remainder);
            self.partial_len = remainder.len();
        }

        Ok(())
    }

    fn finish_stream(&mut self) -> Result<()> {
        self.partial_len = 0;
        Ok(())
    }

    fn estimate_event_count(bytes: &[u8]) -> u64 {
        (bytes.len() / PACKED_EVENT_RECORD_BYTES) as u64
    }
}

fn replay_extension(path: &Path) -> Result<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .ok_or_else(|| {
            CameraError::Config(format!(
                "replay file {} is missing a supported extension",
                path.display()
            ))
        })
}

fn decoded_device_info() -> DeviceInfo {
    DeviceInfo {
        vendor: "AugurRS".into(),
        model: "Decoded Event Replay".into(),
        serial: None,
        firmware: None,
        compatible: Some("decoded-event file".into()),
    }
}

fn encode_packed_event(event: CdEvent, out: &mut [u8]) {
    out[..2].copy_from_slice(&event.x.to_le_bytes());
    out[2..4].copy_from_slice(&event.y.to_le_bytes());
    out[4] = u8::from(event.polarity);
    out[5] = 0;
    out[6..14].copy_from_slice(&event.timestamp.to_le_bytes());
}

fn decode_packed_event(bytes: &[u8]) -> CdEvent {
    CdEvent {
        x: u16::from_le_bytes([bytes[0], bytes[1]]),
        y: u16::from_le_bytes([bytes[2], bytes[3]]),
        polarity: bytes[4] != 0,
        timestamp: u64::from_le_bytes([
            bytes[6], bytes[7], bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13],
        ]),
    }
}

fn parse_csv(path: &Path) -> Result<(Vec<CdEvent>, u16, u16)> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut geometry = None;
    let mut events = Vec::new();

    for (line_idx, line) in reader.lines().enumerate() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(raw_geometry) = line.strip_prefix("%geometry:") {
            geometry = Some(parse_csv_geometry(raw_geometry, path)?);
            continue;
        }
        if line.starts_with('%') {
            continue;
        }

        let mut fields = line.split(',');
        let x = parse_csv_u16(fields.next(), "x", line_idx + 1, path)?;
        let y = parse_csv_u16(fields.next(), "y", line_idx + 1, path)?;
        let polarity = parse_csv_i16(fields.next(), "polarity", line_idx + 1, path)?;
        let timestamp = parse_csv_u64(fields.next(), "timestamp", line_idx + 1, path)?;
        if fields.next().is_some() {
            return Err(CameraError::Config(format!(
                "csv replay file {} line {} has more than 4 columns",
                path.display(),
                line_idx + 1
            )));
        }

        events.push(CdEvent {
            x,
            y,
            polarity: polarity > 0,
            timestamp,
        });
    }

    let (width, height) = geometry.ok_or_else(|| {
        CameraError::Config(format!(
            "csv replay file {} is missing the required %geometry:W,H header",
            path.display()
        ))
    })?;

    Ok((events, width, height))
}

fn parse_bin(path: &Path) -> Result<(Vec<CdEvent>, u16, u16)> {
    let file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let mut file = BufReader::with_capacity(FILE_READ_BUFFER_BYTES, file);
    parse_bin_reader(path, &mut file, file_size)
}

fn parse_bin_reader(
    path: &Path,
    file: &mut (impl Read + ?Sized),
    file_size: u64,
) -> Result<(Vec<CdEvent>, u16, u16)> {
    let (event_count, width, height) = read_bin_layout(path, file, file_size)?;
    let mut events = Vec::with_capacity(event_count);
    let mut record = [0_u8; PACKED_EVENT_RECORD_BYTES];
    for _ in 0..event_count {
        file.read_exact(&mut record)?;
        events.push(decode_packed_event(&record));
    }

    Ok((events, width, height))
}

fn read_bin_layout(
    path: &Path,
    file: &mut (impl Read + ?Sized),
    file_size: u64,
) -> Result<(usize, u16, u16)> {
    let mut header = [0_u8; BIN_HEADER_BYTES];
    file.read_exact(&mut header)?;

    if &header[..8] != BIN_MAGIC {
        return Err(CameraError::Config(format!(
            "binary replay file {} has an invalid magic header",
            path.display()
        )));
    }

    let version = u32::from_le_bytes(header[8..12].try_into().expect("version bytes"));
    if version != 1 {
        return Err(CameraError::Config(format!(
            "binary replay file {} uses unsupported version {version}",
            path.display()
        )));
    }

    let width = parse_geometry_u16(
        "width",
        u32::from_le_bytes(header[12..16].try_into().expect("width bytes")),
        path,
    )?;
    let height = parse_geometry_u16(
        "height",
        u32::from_le_bytes(header[16..20].try_into().expect("height bytes")),
        path,
    )?;
    let event_count = u64::from_le_bytes(header[20..28].try_into().expect("count bytes"));
    let expected_size = event_count
        .checked_mul(PACKED_EVENT_RECORD_BYTES as u64)
        .and_then(|bytes| bytes.checked_add(BIN_HEADER_BYTES as u64))
        .ok_or_else(|| {
            CameraError::Config(format!(
                "binary replay file {} declares too many events",
                path.display()
            ))
        })?;
    if file_size != expected_size {
        return Err(CameraError::Config(format!(
            "binary replay file {} size mismatch: header expects {expected_size} bytes, file has {file_size}",
            path.display()
        )));
    }

    let event_count = usize::try_from(event_count).map_err(|_| {
        CameraError::Config(format!(
            "binary replay file {} has too many events for this platform",
            path.display()
        ))
    })?;
    Ok((event_count, width, height))
}

fn parse_npy(path: &Path) -> Result<(Vec<CdEvent>, u16, u16)> {
    let file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let mut file = BufReader::with_capacity(FILE_READ_BUFFER_BYTES, file);
    parse_npy_reader(path, &mut file, file_size)
}

fn parse_npy_reader(
    path: &Path,
    file: &mut (impl Read + ?Sized),
    file_size: u64,
) -> Result<(Vec<CdEvent>, u16, u16)> {
    let (event_count, _) = read_npy_layout(path, file, file_size)?;
    let mut events = Vec::with_capacity(event_count);
    let mut record = [0_u8; NPY_RECORD_BYTES];
    let mut max_x = 0_u32;
    let mut max_y = 0_u32;
    for _ in 0..event_count {
        file.read_exact(&mut record)?;
        let x = u16::from_le_bytes([record[0], record[1]]);
        let y = u16::from_le_bytes([record[2], record[3]]);
        let polarity = i16::from_le_bytes([record[4], record[5]]) > 0;
        let timestamp = i64::from_le_bytes([
            record[8], record[9], record[10], record[11], record[12], record[13], record[14],
            record[15],
        ]);
        let timestamp = u64::try_from(timestamp).map_err(|_| {
            CameraError::Config(format!(
                "npy replay file {} contains a negative timestamp",
                path.display()
            ))
        })?;

        max_x = max_x.max(x as u32);
        max_y = max_y.max(y as u32);
        events.push(CdEvent {
            x,
            y,
            polarity,
            timestamp,
        });
    }

    let width = parse_geometry_u16("width", max_x.saturating_add(1).max(1), path)?;
    let height = parse_geometry_u16("height", max_y.saturating_add(1).max(1), path)?;

    Ok((events, width, height))
}

fn read_npy_layout(
    path: &Path,
    file: &mut (impl Read + ?Sized),
    file_size: u64,
) -> Result<(usize, u64)> {
    let mut magic = [0_u8; 6];
    file.read_exact(&mut magic)?;
    if &magic != NPY_MAGIC {
        return Err(CameraError::Config(format!(
            "npy replay file {} has an invalid magic header",
            path.display()
        )));
    }

    let mut version = [0_u8; 2];
    file.read_exact(&mut version)?;
    let header_len_size = if version[0] == 1 { 2_u64 } else { 4_u64 };
    let header_len = match version[0] {
        1 => {
            let mut raw = [0_u8; 2];
            file.read_exact(&mut raw)?;
            u16::from_le_bytes(raw) as u64
        }
        2 | 3 => {
            let mut raw = [0_u8; 4];
            file.read_exact(&mut raw)?;
            u32::from_le_bytes(raw) as u64
        }
        major => {
            return Err(CameraError::Config(format!(
                "npy replay file {} uses unsupported major version {major}",
                path.display()
            )))
        }
    };

    if header_len > 1024 * 1024 || header_len > file_size {
        return Err(CameraError::Config(format!(
            "npy replay file {} header exceeds the file size or 1 MiB limit",
            path.display()
        )));
    }
    let mut header_bytes = vec![0_u8; header_len as usize];
    file.read_exact(&mut header_bytes)?;
    let header = std::str::from_utf8(&header_bytes).map_err(|err| {
        CameraError::Config(format!(
            "npy replay file {} has a non-UTF-8 header: {err}",
            path.display()
        ))
    })?;
    validate_npy_header(path, header)?;
    let event_count = parse_npy_event_count(path, header)?;

    let expected_size = event_count
        .checked_mul(NPY_RECORD_BYTES as u64)
        .and_then(|bytes| {
            bytes.checked_add(NPY_MAGIC.len() as u64 + 2 + header_len_size + header_len)
        })
        .ok_or_else(|| {
            CameraError::Config(format!(
                "npy replay file {} declares too many events",
                path.display()
            ))
        })?;
    if file_size != expected_size {
        return Err(CameraError::Config(format!(
            "npy replay file {} size mismatch: header expects {expected_size} bytes, file has {file_size}",
            path.display()
        )));
    }

    let event_count = usize::try_from(event_count).map_err(|_| {
        CameraError::Config(format!(
            "npy replay file {} has too many events for this platform",
            path.display()
        ))
    })?;
    Ok((
        event_count,
        NPY_MAGIC.len() as u64 + 2 + header_len_size + header_len,
    ))
}

fn parse_csv_geometry(raw: &str, path: &Path) -> Result<(u16, u16)> {
    let (raw_width, raw_height) = raw.split_once(',').ok_or_else(|| {
        CameraError::Config(format!(
            "csv replay file {} has invalid geometry header {raw:?}",
            path.display()
        ))
    })?;
    Ok((
        parse_geometry_u16(
            "width",
            raw_width.trim().parse().map_err(|err| {
                CameraError::Config(format!(
                    "csv replay file {} has invalid geometry width {:?}: {err}",
                    path.display(),
                    raw_width.trim()
                ))
            })?,
            path,
        )?,
        parse_geometry_u16(
            "height",
            raw_height.trim().parse().map_err(|err| {
                CameraError::Config(format!(
                    "csv replay file {} has invalid geometry height {:?}: {err}",
                    path.display(),
                    raw_height.trim()
                ))
            })?,
            path,
        )?,
    ))
}

fn parse_csv_u16(raw: Option<&str>, label: &str, line: usize, path: &Path) -> Result<u16> {
    raw.ok_or_else(|| {
        CameraError::Config(format!(
            "csv replay file {} line {line} is missing {label}",
            path.display()
        ))
    })?
    .trim()
    .parse::<u16>()
    .map_err(|err| {
        CameraError::Config(format!(
            "csv replay file {} line {line} has invalid {label}: {err}",
            path.display()
        ))
    })
}

fn parse_csv_i16(raw: Option<&str>, label: &str, line: usize, path: &Path) -> Result<i16> {
    raw.ok_or_else(|| {
        CameraError::Config(format!(
            "csv replay file {} line {line} is missing {label}",
            path.display()
        ))
    })?
    .trim()
    .parse::<i16>()
    .map_err(|err| {
        CameraError::Config(format!(
            "csv replay file {} line {line} has invalid {label}: {err}",
            path.display()
        ))
    })
}

fn parse_csv_u64(raw: Option<&str>, label: &str, line: usize, path: &Path) -> Result<u64> {
    raw.ok_or_else(|| {
        CameraError::Config(format!(
            "csv replay file {} line {line} is missing {label}",
            path.display()
        ))
    })?
    .trim()
    .parse::<u64>()
    .map_err(|err| {
        CameraError::Config(format!(
            "csv replay file {} line {line} has invalid {label}: {err}",
            path.display()
        ))
    })
}

fn parse_geometry_u16(label: &str, raw: u32, path: &Path) -> Result<u16> {
    u16::try_from(raw).map_err(|_| {
        CameraError::Config(format!(
            "{} replay file {} has {label} {raw} that exceeds u16 geometry limits",
            replay_extension(path).unwrap_or_else(|_| "decoded".into()),
            path.display()
        ))
    })
}

#[cfg(feature = "hdf5")]
fn parse_hdf5_geometry(file: &hdf5::File, path: &Path) -> Result<Option<(u32, u32)>> {
    let attr = match file.attr("geometry") {
        Ok(attr) => attr,
        Err(_) => return Ok(None),
    };

    let geometry = attr
        .read_scalar::<VarLenAscii>()
        .map(|geometry| geometry.as_str().to_string())
        .or_else(|_| {
            attr.read_scalar::<VarLenUnicode>()
                .map(|geometry| geometry.to_string())
        })
        .map_err(|err| {
            CameraError::Config(format!(
                "hdf5 replay file {} has an unreadable geometry attribute: {err}",
                path.display()
            ))
        })?;
    let geometry = geometry.as_str();
    let Some((raw_width, raw_height)) = geometry.split_once('x') else {
        return Err(CameraError::Config(format!(
            "hdf5 replay file {} geometry attribute {:?} is not in WxH format",
            path.display(),
            geometry
        )));
    };

    Ok(Some((
        raw_width.trim().parse::<u32>().map_err(|err| {
            CameraError::Config(format!(
                "hdf5 replay file {} has invalid geometry width {:?}: {err}",
                path.display(),
                raw_width.trim()
            ))
        })?,
        raw_height.trim().parse::<u32>().map_err(|err| {
            CameraError::Config(format!(
                "hdf5 replay file {} has invalid geometry height {:?}: {err}",
                path.display(),
                raw_height.trim()
            ))
        })?,
    )))
}

fn validate_npy_header(path: &Path, header: &str) -> Result<()> {
    let normalized: String = header.chars().filter(|ch| !ch.is_whitespace()).collect();
    if !normalized.contains("'fortran_order':False") {
        return Err(CameraError::Config(format!(
            "npy replay file {} must use fortran_order=False",
            path.display()
        )));
    }
    if !normalized.contains("'descr':[('x','<u2'),('y','<u2'),('p','<i2'),('','|V2'),('t','<i8')]")
    {
        return Err(CameraError::Config(format!(
            "npy replay file {} has an unsupported dtype; expected evt3-core structured XYPT records",
            path.display()
        )));
    }
    Ok(())
}

fn parse_npy_event_count(path: &Path, header: &str) -> Result<u64> {
    let normalized: String = header.chars().filter(|ch| !ch.is_whitespace()).collect();
    let marker = "'shape':(";
    let shape_start = normalized.find(marker).ok_or_else(|| {
        CameraError::Config(format!(
            "npy replay file {} is missing a shape entry",
            path.display()
        ))
    })? + marker.len();
    let shape_end = normalized[shape_start..].find(')').ok_or_else(|| {
        CameraError::Config(format!(
            "npy replay file {} has an unterminated shape entry",
            path.display()
        ))
    })? + shape_start;
    let raw_shape = &normalized[shape_start..shape_end];
    let event_count = raw_shape.trim_end_matches(',');
    event_count.parse::<u64>().map_err(|err| {
        CameraError::Config(format!(
            "npy replay file {} has unsupported shape ({raw_shape}): {err}",
            path.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use augur_event_types::CompactEvent;
    use std::sync::Arc;

    use std::{
        env, fs,
        path::PathBuf,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    #[cfg(feature = "hdf5")]
    use hdf5::types::{VarLenAscii, VarLenUnicode};
    #[cfg(feature = "hdf5")]
    use std::str::FromStr;

    pub(super) fn temp_path(suffix: &str) -> PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock must be after epoch")
            .as_nanos();
        let pid = std::process::id();
        let seq = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        env::temp_dir().join(format!("augur-decoded-replay-{pid}-{nanos}-{seq}.{suffix}"))
    }

    pub(super) fn sample_events() -> Vec<CdEvent> {
        vec![
            CdEvent {
                x: 10,
                y: 20,
                polarity: true,
                timestamp: 100,
            },
            CdEvent {
                x: 11,
                y: 21,
                polarity: false,
                timestamp: 120,
            },
            CdEvent {
                x: 12,
                y: 22,
                polarity: true,
                timestamp: 150,
            },
        ]
    }

    pub(super) fn write_csv(path: &Path, width: u16, height: u16, events: &[CdEvent]) {
        let mut body = format!("%geometry:{width},{height}\n");
        for event in events {
            body.push_str(&format!(
                "{},{},{},{}\n",
                event.x,
                event.y,
                u8::from(event.polarity),
                event.timestamp
            ));
        }
        fs::write(path, body).expect("csv sample must be written");
    }

    pub(super) fn write_bin(path: &Path, width: u16, height: u16, events: &[CdEvent]) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(BIN_MAGIC);
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&(width as u32).to_le_bytes());
        bytes.extend_from_slice(&(height as u32).to_le_bytes());
        bytes.extend_from_slice(&(events.len() as u64).to_le_bytes());
        for event in events {
            let mut record = [0_u8; PACKED_EVENT_RECORD_BYTES];
            encode_packed_event(*event, &mut record);
            bytes.extend_from_slice(&record);
        }
        fs::write(path, bytes).expect("bin sample must be written");
    }

    pub(super) fn write_npy(path: &Path, events: &[CdEvent]) {
        let raw_header = format!(
            "{{'descr': [('x', '<u2'), ('y', '<u2'), ('p', '<i2'), ('', '|V2'), ('t', '<i8')], 'fortran_order': False, 'shape': ({},), }}",
            events.len()
        );
        let mut header = raw_header.into_bytes();
        let preamble_len = NPY_MAGIC.len() + 2 + 2;
        while !(preamble_len + header.len() + 1).is_multiple_of(16) {
            header.push(b' ');
        }
        header.push(b'\n');

        let mut bytes = Vec::new();
        bytes.extend_from_slice(NPY_MAGIC);
        bytes.push(1);
        bytes.push(0);
        bytes.extend_from_slice(&(header.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&header);
        for event in events {
            bytes.extend_from_slice(&event.x.to_le_bytes());
            bytes.extend_from_slice(&event.y.to_le_bytes());
            bytes.extend_from_slice(&(if event.polarity { 1_i16 } else { 0_i16 }).to_le_bytes());
            bytes.extend_from_slice(&[0, 0]);
            bytes.extend_from_slice(&(event.timestamp as i64).to_le_bytes());
        }
        fs::write(path, bytes).expect("npy sample must be written");
    }

    #[cfg(feature = "hdf5")]
    pub(super) fn write_hdf5(path: &Path, geometry: Option<&str>, events: &[RawHdf5CdEvent]) {
        let file = hdf5::File::create(path).expect("hdf5 sample must be created");

        if let Some(geometry) = geometry {
            let geometry =
                VarLenUnicode::from_str(geometry).expect("geometry string must be valid");
            file.new_attr::<VarLenUnicode>()
                .shape(())
                .create("geometry")
                .expect("geometry attribute must be created")
                .write_scalar(&geometry)
                .expect("geometry attribute must be written");
        }

        let group = file.create_group("CD").expect("CD group must be created");
        group
            .new_dataset_builder()
            .with_data(events)
            .create("events")
            .expect("CD events dataset must be created");
    }

    #[cfg(feature = "hdf5")]
    pub(super) fn write_hdf5_ascii(path: &Path, geometry: Option<&str>, events: &[RawHdf5CdEvent]) {
        let file = hdf5::File::create(path).expect("hdf5 sample must be created");

        if let Some(geometry) = geometry {
            let geometry = VarLenAscii::from_ascii(geometry.as_bytes())
                .expect("geometry string must be ASCII");
            file.new_attr::<VarLenAscii>()
                .shape(())
                .create("geometry")
                .expect("geometry attribute must be created")
                .write_scalar(&geometry)
                .expect("geometry attribute must be written");
        }

        let group = file.create_group("CD").expect("CD group must be created");
        group
            .new_dataset_builder()
            .with_data(events)
            .create("events")
            .expect("CD events dataset must be created");
    }

    #[test]
    fn packed_event_decoder_handles_split_records() {
        let event = sample_events()[0];
        let mut encoded = [0_u8; PACKED_EVENT_RECORD_BYTES];
        encode_packed_event(event, &mut encoded);

        let mut decoder = PackedEventPreviewDecoder::default();
        let mut out = Vec::new();
        decoder
            .decode_bytes(&encoded[..5], &mut out)
            .expect("first chunk must decode");
        assert!(out.is_empty());
        decoder
            .decode_bytes(&encoded[5..], &mut out)
            .expect("second chunk must decode");
        assert_eq!(out, vec![event]);
    }

    #[test]
    fn open_csv_replay_and_seek_from_shared_events() {
        let path = temp_path("csv");
        let events = sample_events();
        write_csv(&path, 640, 480, &events);

        let (mut camera, controls, info, shared_events) =
            DecodedEventFileCamera::open(&path).expect("csv replay must open");
        assert_eq!(info.width, 640);
        assert_eq!(info.height, 480);
        assert_eq!(
            info.file_size,
            (events.len() * PACKED_EVENT_RECORD_BYTES) as u64
        );
        camera.start_streaming().expect("stream must start");

        let mut buf = [0_u8; PACKED_EVENT_RECORD_BYTES * 2];
        let n = camera
            .read_packet(&mut buf)
            .expect("first read must succeed");
        assert_eq!(n, PACKED_EVENT_RECORD_BYTES * 2);
        assert_eq!(
            controls.bytes_read.load(Ordering::Relaxed),
            (PACKED_EVENT_RECORD_BYTES * 2) as u64
        );

        let (mut seeked, seek_controls) =
            DecodedEventFileCamera::open_at(shared_events, &info, PACKED_EVENT_RECORD_BYTES as u64)
                .expect("seek reopen must succeed");
        seeked.start_streaming().expect("seeked stream must start");
        let mut seek_buf = [0_u8; PACKED_EVENT_RECORD_BYTES * 4];
        let seek_n = seeked
            .read_packet(&mut seek_buf)
            .expect("seeked read must succeed");
        assert_eq!(seek_n, PACKED_EVENT_RECORD_BYTES * 2);
        assert_eq!(
            seek_controls.bytes_read.load(Ordering::Relaxed),
            (PACKED_EVENT_RECORD_BYTES * 3) as u64
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn decoded_replay_restores_only_sidecar_driver_provenance() {
        let path = temp_path("csv");
        let sidecar_path = path.with_extension("toml");
        write_csv(&path, 640, 480, &sample_events());
        RecordingSidecar::new(
            CameraConfig::default(),
            RecordingMetadata::default().with_driver_provenance("dynamic-sim", true),
        )
        .save_to_path(&sidecar_path)
        .unwrap();

        let (_camera, _controls, info, _events) = DecodedEventFileCamera::open(&path).unwrap();
        assert_eq!(info.metadata.driver_id.as_deref(), Some("dynamic-sim"));
        assert_eq!(info.metadata.source_is_virtual, Some(true));
        assert_eq!(info.metadata.pixel_pitch_nm, None);

        RecordingSidecar::new(CameraConfig::default(), RecordingMetadata::default())
            .save_to_path(&sidecar_path)
            .unwrap();
        let (_camera, _controls, legacy_info, _events) =
            DecodedEventFileCamera::open(&path).unwrap();
        assert_eq!(legacy_info.metadata.driver_id, None);
        assert_eq!(legacy_info.metadata.source_is_virtual, None);

        fs::remove_file(&sidecar_path).unwrap();
        let (_camera, _controls, missing_info, _events) =
            DecodedEventFileCamera::open(&path).unwrap();
        assert_eq!(missing_info.metadata.driver_id, None);
        assert_eq!(missing_info.metadata.source_is_virtual, None);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn decoded_replay_event_source_fetches_timestamp_ranges() {
        let source = DecodedReplayEventSource::new(Arc::new(sample_events()));

        let chunk = source.fetch_range(110, 150).expect("range fetch succeeds");

        assert_eq!(
            chunk.events,
            vec![
                CompactEvent::from(CdEvent {
                    x: 11,
                    y: 21,
                    polarity: false,
                    timestamp: 120,
                }),
                CompactEvent::from(CdEvent {
                    x: 12,
                    y: 22,
                    polarity: true,
                    timestamp: 150,
                }),
            ]
        );
        assert!(matches!(
            source.fetch_range(151, 200),
            Err(FetchError::OutOfTimeline)
        ));
    }

    #[test]
    fn open_bin_replay_reads_header_and_events() {
        let path = temp_path("bin");
        let events = sample_events();
        write_bin(&path, 320, 240, &events);

        let (_camera, _controls, info, shared_events) =
            DecodedEventFileCamera::open(&path).expect("bin replay must open");
        assert_eq!(info.width, 320);
        assert_eq!(info.height, 240);
        assert_eq!(
            shared_events.read_events(0, shared_events.len()).unwrap(),
            events
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn open_npy_replay_infers_minimum_geometry() {
        let path = temp_path("npy");
        let events = sample_events();
        write_npy(&path, &events);

        let (_camera, _controls, info, shared_events) =
            DecodedEventFileCamera::open(&path).expect("npy replay must open");
        assert_eq!(info.width, 13);
        assert_eq!(info.height, 23);
        assert_eq!(
            shared_events.read_events(0, shared_events.len()).unwrap(),
            events
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn signed_polarity_maps_minus_one_to_off_in_npy_and_csv() {
        let csv_path = temp_path("csv");
        std::fs::write(
            &csv_path,
            "%geometry:16,16\n1,2,-1,100\n3,4,0,200\n5,6,1,300\n",
        )
        .unwrap();
        let (_, _, csv_info, csv_events) = DecodedEventFileCamera::open(&csv_path).unwrap();
        assert_eq!((csv_info.width, csv_info.height), (16, 16));
        let loaded_csv = csv_events.read_events(0, csv_events.len()).unwrap();
        assert!(!loaded_csv[0].polarity);
        assert!(!loaded_csv[1].polarity);
        assert!(loaded_csv[2].polarity);
        fs::remove_file(csv_path).unwrap();

        let npy_path = temp_path("npy");
        let raw_header = "{'descr': [('x', '<u2'), ('y', '<u2'), ('p', '<i2'), ('', '|V2'), ('t', '<i8')], 'fortran_order': False, 'shape': (3,), }";
        let mut header = raw_header.as_bytes().to_vec();
        let preamble_len = NPY_MAGIC.len() + 2 + 2;
        while !(preamble_len + header.len() + 1).is_multiple_of(16) {
            header.push(b' ');
        }
        header.push(b'\n');
        let mut bytes = Vec::new();
        bytes.extend_from_slice(NPY_MAGIC);
        bytes.push(1);
        bytes.push(0);
        bytes.extend_from_slice(&(header.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&header);
        for (x, y, p, t) in [
            (1_u16, 2_u16, -1_i16, 100_i64),
            (3, 4, 0, 200),
            (5, 6, 1, 300),
        ] {
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&y.to_le_bytes());
            bytes.extend_from_slice(&p.to_le_bytes());
            bytes.extend_from_slice(&[0, 0]);
            bytes.extend_from_slice(&t.to_le_bytes());
        }
        std::fs::write(&npy_path, bytes).unwrap();
        let (_, _, npy_info, npy_events) = DecodedEventFileCamera::open(&npy_path).unwrap();
        assert_eq!((npy_info.width, npy_info.height), (6, 7));
        let loaded_npy = npy_events.read_events(0, npy_events.len()).unwrap();
        assert!(!loaded_npy[0].polarity);
        assert!(!loaded_npy[1].polarity);
        assert!(loaded_npy[2].polarity);
        fs::remove_file(npy_path).unwrap();
    }

    #[test]
    fn speed_epoch_reset_restarts_decoded_replay_baseline() {
        let path = temp_path("csv");
        let events = sample_events();
        write_csv(&path, 640, 480, &events);

        let (mut camera, controls, _info, _shared_events) =
            DecodedEventFileCamera::open(&path).expect("csv replay must open");
        camera.event_idx = 2;
        camera.pacer.session_start_ts_us = events[0].timestamp;
        camera.pacer.playback_started_at = Some(Instant::now() - Duration::from_secs(2));
        camera.pacer.paused_at = Some(Instant::now());
        camera.pacer.total_paused = Duration::from_millis(250);

        controls.speed_epoch.fetch_add(1, Ordering::Relaxed);
        camera
            .throttle_to_current_progress()
            .expect("speed-change throttle reset must succeed");

        assert_eq!(camera.pacer.session_start_ts_us, events[2].timestamp);
        assert_eq!(camera.pacer.last_speed_epoch, 1);
        assert_eq!(camera.pacer.total_paused, Duration::ZERO);
        assert!(camera.pacer.paused_at.is_none());
        assert!(
            camera
                .pacer
                .playback_started_at
                .expect("baseline must be reset")
                .elapsed()
                < Duration::from_secs(1)
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[cfg(feature = "hdf5")]
    #[test]
    fn open_hdf5_replay_reads_geometry_and_events() {
        let path = temp_path("h5");
        write_hdf5(
            &path,
            Some("320x240"),
            &[
                RawHdf5CdEvent {
                    x: 10,
                    y: 20,
                    p: 1,
                    t: 100,
                },
                RawHdf5CdEvent {
                    x: 11,
                    y: 21,
                    p: 0,
                    t: 120,
                },
            ],
        );

        let (_camera, _controls, info, shared_events) =
            DecodedEventFileCamera::open(&path).expect("hdf5 replay must open");
        assert_eq!(info.width, 320);
        assert_eq!(info.height, 240);
        assert_eq!(
            shared_events
                .read_events(0, shared_events.len())
                .unwrap()
                .as_slice(),
            &[
                CdEvent {
                    x: 10,
                    y: 20,
                    polarity: true,
                    timestamp: 100,
                },
                CdEvent {
                    x: 11,
                    y: 21,
                    polarity: false,
                    timestamp: 120,
                },
            ]
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[cfg(feature = "hdf5")]
    #[test]
    fn open_hdf5_replay_reads_ascii_geometry_and_events() {
        let path = temp_path("h5");
        write_hdf5_ascii(
            &path,
            Some("320x240"),
            &[
                RawHdf5CdEvent {
                    x: 10,
                    y: 20,
                    p: 1,
                    t: 100,
                },
                RawHdf5CdEvent {
                    x: 11,
                    y: 21,
                    p: 0,
                    t: 120,
                },
            ],
        );

        let (_camera, _controls, info, shared_events) =
            DecodedEventFileCamera::open(&path).expect("hdf5 replay must open");
        assert_eq!(info.width, 320);
        assert_eq!(info.height, 240);
        assert_eq!(
            shared_events
                .read_events(0, shared_events.len())
                .unwrap()
                .as_slice(),
            &[
                CdEvent {
                    x: 10,
                    y: 20,
                    polarity: true,
                    timestamp: 100,
                },
                CdEvent {
                    x: 11,
                    y: 21,
                    polarity: false,
                    timestamp: 120,
                },
            ]
        );

        fs::remove_file(path).expect("temp file must be removed");
    }
}
