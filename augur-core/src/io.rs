use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, OnceLock},
};

use augur_event_types::{CompactEvent, EventBatch, EventChunk, EventSource, FetchError};

use crate::{
    camera::{DeviceInfo, EventCamera},
    config::CameraConfig,
    decoded_replay::{
        DecodedEventData, DecodedEventFileCamera, DecodedReplayEventSource,
        PACKED_EVENT_RECORD_BYTES,
    },
    formats::{aedat4::probe_aedat4, dat::probe_dat, es::probe_es},
    pipeline::{
        spawn_batch_pipeline, spawn_pipeline, Evt3CorePreviewDecoder, PipelineController,
        PipelineOptions,
    },
    replay::{
        align_relative_evt3_word_offset, RawFileCamera, RawReplayReadStats, RawReplayReader,
        ReplayControls, ReplayFileInfo,
    },
    CameraError, Result,
};

const PROBE_HEADER_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProbeConfidence {
    None,
    ExtensionOnly,
    MagicMatched,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekCapability {
    ExactTimestamp,
    ApproximateByte,
    ForwardOnly,
}

pub trait EventReader: Send {
    fn info(&self) -> &ReplayFileInfo;
    fn first_event_ts_us(&self) -> u64;
    fn last_event_ts_us(&self) -> u64;
    fn event_count(&self) -> Option<u64> {
        None
    }
    fn read_next_batch(&mut self, max_events: usize, out: &mut EventBatch) -> Result<bool>;
    fn fetch_half_open(
        &mut self,
        start_us: u64,
        end_us: u64,
        cancel: Option<&AtomicBool>,
    ) -> std::result::Result<EventChunk, FetchError>;
    fn raw_read_stats(&self) -> Option<RawReplayReadStats> {
        None
    }
}

pub trait EventWriter: Send {
    fn format_id(&self) -> &'static str;
    fn write_batch(&mut self, batch: &EventBatch) -> Result<usize>;
    fn write_native_packet(&mut self, _encoding_id: &str, _bytes: &[u8]) -> Result<Option<usize>> {
        Ok(None)
    }
    fn flush(&mut self) -> Result<()>;
    fn finish(self: Box<Self>) -> Result<()>;
}

pub fn replay_pipeline_config(info: &ReplayFileInfo, acq_time_ms: u64) -> CameraConfig {
    let mut config = CameraConfig::default();
    config.roi.width = info.width;
    config.roi.height = info.height;
    config.global.sensor_width = info.width;
    config.global.sensor_height = info.height;
    config.global.acq_time_ms = acq_time_ms.max(1);
    if let Some(pixel_pitch_nm) = info.metadata.pixel_pitch_nm {
        config.global.nm_per_pixel = pixel_pitch_nm;
    }
    config
}

#[derive(Debug, Clone)]
pub enum ReplaySourceHandle {
    RawEvt3 {
        path: PathBuf,
        info: ReplayFileInfo,
    },
    Decoded {
        events: DecodedEventData,
        info: ReplayFileInfo,
    },
}

impl ReplaySourceHandle {
    pub fn from_decoded_events(events: DecodedEventData, info: ReplayFileInfo) -> Self {
        Self::Decoded { events, info }
    }

    pub fn info(&self) -> &ReplayFileInfo {
        match self {
            Self::RawEvt3 { info, .. } | Self::Decoded { info, .. } => info,
        }
    }

    pub fn open_reader(&self, _cancel: Option<&AtomicBool>) -> Result<Box<dyn EventReader>> {
        match self {
            Self::RawEvt3 { path, info } => {
                let reader = RawReplayReader::open(path, info)?;
                Ok(Box::new(RawEventReader {
                    reader,
                    info: info.clone(),
                }))
            }
            Self::Decoded { events, info } => Ok(Box::new(DecodedEventDataReader::new(
                events.clone(),
                info.clone(),
            ))),
        }
    }

    pub fn open_batch_pipeline(
        &self,
        acq_time_ms: u64,
        options: PipelineOptions,
    ) -> Result<(PipelineController, ReplayControls)> {
        self.reopen_at_fraction(0.0, acq_time_ms, options)
    }

    pub fn reopen_at_fraction(
        &self,
        decode_fraction: f32,
        acq_time_ms: u64,
        options: PipelineOptions,
    ) -> Result<(PipelineController, ReplayControls)> {
        let fraction = decode_fraction.clamp(0.0, 1.0);
        let info = self.info();
        let target_us = info
            .first_timestamp_us
            .saturating_add((info.total_duration_us as f64 * f64::from(fraction)) as u64);
        let config = replay_pipeline_config(info, acq_time_ms);

        match self {
            Self::Decoded { events, info } => {
                let start_byte =
                    events.first_index_at(target_us)? as u64 * PACKED_EVENT_RECORD_BYTES as u64;
                let (camera, controls) =
                    DecodedEventFileCamera::open_at(events.clone(), info, start_byte)?;
                let controller = spawn_batch_pipeline(camera, config, options)?;
                Ok((controller, controls))
            }
            Self::RawEvt3 { path, info } => {
                let target_data_bytes =
                    align_relative_evt3_word_offset(info.data_bytes_before(target_us));
                let target_byte = info.data_offset + target_data_bytes;
                let timestamp_hint_us =
                    info.estimated_timestamp_us_for_data_bytes(target_data_bytes);
                let (camera, controls) = RawFileCamera::open_at(path, info, target_byte)?;
                let controller = spawn_pipeline(
                    camera,
                    Evt3CorePreviewDecoder::with_expected_timestamp(timestamp_hint_us),
                    config,
                    options,
                )?;
                Ok((controller, controls))
            }
        }
    }
}

pub struct OpenedReplaySession {
    pub controller: PipelineController,
    pub controls: ReplayControls,
    pub info: ReplayFileInfo,
    pub device_info: DeviceInfo,
    pub source: ReplaySourceHandle,
}

pub trait EventFileFormat: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn extensions(&self) -> &'static [&'static str];
    fn seek_capability(&self) -> SeekCapability;
    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence;
    fn open_reader(&self, path: &Path, cancel: Option<&AtomicBool>)
        -> Result<Box<dyn EventReader>>;
    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession>;
}

pub struct EventFormatRegistry {
    formats: Vec<Box<dyn EventFileFormat>>,
}

impl EventFormatRegistry {
    pub fn new() -> Self {
        Self {
            formats: Vec::new(),
        }
    }

    pub fn register(&mut self, format: impl EventFileFormat + 'static) {
        self.formats.push(Box::new(format));
    }

    pub fn default_registry() -> &'static Self {
        static REGISTRY: OnceLock<EventFormatRegistry> = OnceLock::new();
        REGISTRY.get_or_init(|| {
            let mut registry = Self::new();
            registry.register(Evt3RawFormat);
            registry.register(DecodedCsvFormat);
            registry.register(DecodedBinFormat);
            registry.register(DecodedNpyFormat);
            registry.register(DatFormat);
            registry.register(EventStreamFormat);
            registry.register(Aedat4Format);
            registry.register(Hdf5Format);
            registry
        })
    }

    pub fn supported_read_extensions(&self) -> Vec<&'static str> {
        let mut extensions = Vec::new();
        for format in &self.formats {
            for ext in format.extensions() {
                if !extensions.contains(ext) {
                    extensions.push(*ext);
                }
            }
        }
        extensions
    }

    pub fn resolve(&self, path: &Path) -> Result<&dyn EventFileFormat> {
        let header = read_header_prefix(path).unwrap_or_default();
        let mut best: Option<(ProbeConfidence, &dyn EventFileFormat)> = None;
        for format in &self.formats {
            let confidence = format.probe(path, &header);
            if confidence == ProbeConfidence::None {
                continue;
            }
            if best.is_none_or(|(best_conf, _)| confidence > best_conf) {
                best = Some((confidence, format.as_ref()));
            }
        }
        if let Some((_, format)) = best {
            return Ok(format);
        }

        match path.extension().and_then(|ext| ext.to_str()) {
            Some(ext) => Err(CameraError::Config(format!(
                "unsupported replay file extension: .{ext}"
            ))),
            None => Err(CameraError::Config(
                "replay file is missing a supported extension".into(),
            )),
        }
    }

    pub fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        if cancel.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(CameraError::Config("replay open cancelled".into()));
        }
        self.resolve(path)?.open_reader(path, cancel)
    }

    pub fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        if cancel.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(CameraError::Config("replay open cancelled".into()));
        }
        self.resolve(path)?
            .open_replay_session(path, acq_time_ms, options, cancel)
    }
}

impl Default for EventFormatRegistry {
    fn default() -> Self {
        Self::new()
    }
}

struct RawEventReader {
    reader: RawReplayReader,
    info: ReplayFileInfo,
}

impl EventReader for RawEventReader {
    fn info(&self) -> &ReplayFileInfo {
        &self.info
    }

    fn first_event_ts_us(&self) -> u64 {
        self.info.first_timestamp_us
    }

    fn last_event_ts_us(&self) -> u64 {
        self.info
            .first_timestamp_us
            .saturating_add(self.info.total_duration_us)
    }

    fn read_next_batch(&mut self, max_events: usize, out: &mut EventBatch) -> Result<bool> {
        self.reader.read_next_batch(max_events, out)
    }

    fn fetch_half_open(
        &mut self,
        start_us: u64,
        end_us: u64,
        cancel: Option<&AtomicBool>,
    ) -> std::result::Result<EventChunk, FetchError> {
        self.reader.fetch_half_open(start_us, end_us, cancel)
    }

    fn raw_read_stats(&self) -> Option<RawReplayReadStats> {
        Some(self.reader.read_stats())
    }
}

struct DecodedEventDataReader {
    events: DecodedEventData,
    source: DecodedReplayEventSource,
    info: ReplayFileInfo,
    first_event_ts_us: u64,
    last_event_ts_us: u64,
    cursor: usize,
}

impl DecodedEventDataReader {
    fn new(events: DecodedEventData, info: ReplayFileInfo) -> Self {
        let first_event_ts_us = events
            .first()
            .map(|event| event.timestamp)
            .unwrap_or(info.first_timestamp_us);
        let last_event_ts_us = events
            .last()
            .map(|event| event.timestamp)
            .unwrap_or(first_event_ts_us);
        let source = DecodedReplayEventSource::new(events.clone());
        Self {
            events,
            source,
            info,
            first_event_ts_us,
            last_event_ts_us,
            cursor: 0,
        }
    }
}

impl EventReader for DecodedEventDataReader {
    fn info(&self) -> &ReplayFileInfo {
        &self.info
    }

    fn first_event_ts_us(&self) -> u64 {
        self.first_event_ts_us
    }

    fn last_event_ts_us(&self) -> u64 {
        self.last_event_ts_us
    }

    fn event_count(&self) -> Option<u64> {
        Some(self.events.len() as u64)
    }

    fn read_next_batch(&mut self, max_events: usize, out: &mut EventBatch) -> Result<bool> {
        out.clear();
        if self.cursor >= self.events.len() {
            return Ok(false);
        }
        let end = (self.cursor + max_events.max(1)).min(self.events.len());
        self.events.visit_events(self.cursor, end, |events| {
            out.events.reserve(events.len());
            out.events
                .extend(events.iter().copied().map(CompactEvent::from));
        })?;
        self.cursor = end;
        Ok(true)
    }

    fn fetch_half_open(
        &mut self,
        start_us: u64,
        end_us: u64,
        cancel: Option<&AtomicBool>,
    ) -> std::result::Result<EventChunk, FetchError> {
        if start_us >= end_us {
            return Ok(EventChunk {
                events: Vec::new(),
                triggers: Vec::new(),
                start_us,
                end_us,
            });
        }
        let inclusive_end = end_us.saturating_sub(1);
        match cancel {
            Some(stop) => self
                .source
                .fetch_range_with_cancel(start_us, inclusive_end, stop),
            None => self.source.fetch_range(start_us, inclusive_end),
        }
    }
}

fn extension_matches(path: &Path, expected: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| expected.iter().any(|cand| ext.eq_ignore_ascii_case(cand)))
}

fn read_header_prefix(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut buf = vec![0_u8; PROBE_HEADER_BYTES];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

struct Evt3RawFormat;

impl EventFileFormat for Evt3RawFormat {
    fn id(&self) -> &'static str {
        "evt3_raw"
    }

    fn display_name(&self) -> &'static str {
        "Prophesee EVT3 RAW"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["raw"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ApproximateByte
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        let header_str = String::from_utf8_lossy(header_bytes);
        if header_str.starts_with('%')
            && (header_str.contains("EVT3") || header_str.contains("% evt 3"))
        {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        let (_camera, _controls, info) = RawFileCamera::open(path)?;
        let reader = RawReplayReader::open(path, &info)?;
        Ok(Box::new(RawEventReader { reader, info }))
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        mut options: PipelineOptions,
        _cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        let (camera, controls, info) = RawFileCamera::open(path)?;
        let device_info = camera.device_info();
        options.sensor_width = info.width;
        options.sensor_height = info.height;
        let controller = spawn_pipeline(
            camera,
            Evt3CorePreviewDecoder::default(),
            replay_pipeline_config(&info, acq_time_ms),
            options,
        )?;
        Ok(OpenedReplaySession {
            controller,
            controls,
            source: ReplaySourceHandle::RawEvt3 {
                path: path.to_path_buf(),
                info: info.clone(),
            },
            info,
            device_info,
        })
    }
}

fn open_decoded_reader(path: &Path, cancel: Option<&AtomicBool>) -> Result<Box<dyn EventReader>> {
    let (_camera, _controls, info, events) = match cancel {
        Some(stop) => DecodedEventFileCamera::open_with_cancel(path, stop)?,
        None => DecodedEventFileCamera::open(path)?,
    };
    Ok(Box::new(DecodedEventDataReader::new(events, info)))
}

fn open_decoded_session(
    path: &Path,
    acq_time_ms: u64,
    mut options: PipelineOptions,
    cancel: Option<&AtomicBool>,
) -> Result<OpenedReplaySession> {
    let (camera, controls, info, events) = match cancel {
        Some(stop) => DecodedEventFileCamera::open_with_cancel(path, stop)?,
        None => DecodedEventFileCamera::open(path)?,
    };
    let device_info = camera.device_info();
    options.sensor_width = info.width;
    options.sensor_height = info.height;
    let controller =
        spawn_batch_pipeline(camera, replay_pipeline_config(&info, acq_time_ms), options)?;
    Ok(OpenedReplaySession {
        controller,
        controls,
        source: ReplaySourceHandle::Decoded {
            events,
            info: info.clone(),
        },
        info,
        device_info,
    })
}

struct DecodedCsvFormat;

impl EventFileFormat for DecodedCsvFormat {
    fn id(&self) -> &'static str {
        "csv"
    }

    fn display_name(&self) -> &'static str {
        "Decoded Event CSV"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["csv"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ExactTimestamp
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        if String::from_utf8_lossy(header_bytes).contains("%geometry:") {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        open_decoded_reader(path, cancel)
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        open_decoded_session(path, acq_time_ms, options, cancel)
    }
}

struct DecodedBinFormat;

impl EventFileFormat for DecodedBinFormat {
    fn id(&self) -> &'static str {
        "evt3_bin"
    }

    fn display_name(&self) -> &'static str {
        "Packed Event Binary"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["bin"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ExactTimestamp
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        if header_bytes.starts_with(b"EVT3BIN\0") {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        open_decoded_reader(path, cancel)
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        open_decoded_session(path, acq_time_ms, options, cancel)
    }
}

struct DecodedNpyFormat;

impl EventFileFormat for DecodedNpyFormat {
    fn id(&self) -> &'static str {
        "npy"
    }

    fn display_name(&self) -> &'static str {
        "NumPy Event Array"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["npy"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ExactTimestamp
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        if header_bytes.starts_with(b"\x93NUMPY") {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        open_decoded_reader(path, cancel)
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        open_decoded_session(path, acq_time_ms, options, cancel)
    }
}

struct DatFormat;

impl EventFileFormat for DatFormat {
    fn id(&self) -> &'static str {
        "dat"
    }

    fn display_name(&self) -> &'static str {
        "Prophesee DAT v2"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["dat"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ExactTimestamp
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        if probe_dat(header_bytes) {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        open_decoded_reader(path, cancel)
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        open_decoded_session(path, acq_time_ms, options, cancel)
    }
}

struct EventStreamFormat;

impl EventFileFormat for EventStreamFormat {
    fn id(&self) -> &'static str {
        "es"
    }

    fn display_name(&self) -> &'static str {
        "Event Stream (.es)"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["es"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ExactTimestamp
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        if probe_es(header_bytes) {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        open_decoded_reader(path, cancel)
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        open_decoded_session(path, acq_time_ms, options, cancel)
    }
}

struct Aedat4Format;

impl EventFileFormat for Aedat4Format {
    fn id(&self) -> &'static str {
        "aedat4"
    }

    fn display_name(&self) -> &'static str {
        "AEDAT 4.0"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["aedat4"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ExactTimestamp
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        if probe_aedat4(header_bytes) {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        open_decoded_reader(path, cancel)
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        open_decoded_session(path, acq_time_ms, options, cancel)
    }
}

struct Hdf5Format;

impl EventFileFormat for Hdf5Format {
    fn id(&self) -> &'static str {
        "hdf5"
    }

    fn display_name(&self) -> &'static str {
        "HDF5 Event Recording"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["h5", "hdf5"]
    }

    fn seek_capability(&self) -> SeekCapability {
        SeekCapability::ExactTimestamp
    }

    fn probe(&self, path: &Path, header_bytes: &[u8]) -> ProbeConfidence {
        if header_bytes.starts_with(b"\x89HDF\r\n\x1a\n") {
            return ProbeConfidence::MagicMatched;
        }
        if extension_matches(path, self.extensions()) {
            ProbeConfidence::ExtensionOnly
        } else {
            ProbeConfidence::None
        }
    }

    fn open_reader(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn EventReader>> {
        open_decoded_reader(path, cancel)
    }

    fn open_replay_session(
        &self,
        path: &Path,
        acq_time_ms: u64,
        options: PipelineOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<OpenedReplaySession> {
        open_decoded_session(path, acq_time_ms, options, cancel)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        path::PathBuf,
        sync::atomic::Ordering,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use super::*;
    use crate::pipeline::{CdEvent, PreviewJump};

    fn temp_path(ext: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        env::temp_dir().join(format!(
            "augur-io-test-{}-{nanos}.{ext}",
            std::process::id()
        ))
    }

    fn write_sample_raw(path: &Path) {
        let mut bytes =
            b"% format EVT3;width=64;height=48\n% geometry 64x48\n% evt 3.0\n% end\n".to_vec();
        let words: [u16; 4] = [
            0x8000,                 // TIME_HIGH = 0
            0x6000 | 100,           // TIME_LOW = 100
            5,                      // ADDR_Y = 5
            0x2000 | (1 << 11) | 7, // ADDR_X = 7, ON
        ];
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        fs::write(path, bytes).expect("write raw");
    }

    /// Few events in the first half of the time, many in the second.
    fn uneven_replay() -> ReplaySourceHandle {
        let events: Vec<CdEvent> = (0..500_u64)
            .map(|index| index * 1_000)
            .chain((0..50_000).map(|index| 500_000 + index * 10))
            .map(|timestamp| CdEvent {
                x: 1,
                y: 1,
                timestamp,
                polarity: true,
            })
            .collect();
        let info = ReplayFileInfo {
            file_size: (events.len() * PACKED_EVENT_RECORD_BYTES) as u64,
            data_offset: 0,
            width: 4,
            height: 4,
            metadata: Default::default(),
            total_duration_us: 999_990,
            first_timestamp_us: 0,
            nominal_bytes_per_sec: None,
            time_index: Default::default(),
        };
        ReplaySourceHandle::Decoded {
            events: events.into(),
            info,
        }
    }

    fn jump(fraction: f32, target_us: u64) -> Vec<(u64, u64)> {
        let mut options = PipelineOptions::preview_only(4, 4);
        options.preview_jump = Some(PreviewJump {
            target_us,
            then_wait: false,
        });
        let (controller, controls) = uneven_replay()
            .reopen_at_fraction(fraction, 10, options)
            .expect("reopen");
        controls
            .speed_bits
            .store(f32::INFINITY.to_bits(), Ordering::Relaxed);
        controls.speed_epoch.fetch_add(1, Ordering::Relaxed);
        // The slowest possible consumer: it looks only after the whole file
        // could have been read.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut windows = Vec::new();
        let started = std::time::Instant::now();
        while !controller.is_finished() && started.elapsed().as_secs() < 10 {
            while let Ok(frame) = controller.frame_rx.try_recv() {
                windows.push((frame.window_start_us, frame.window_end_us));
            }
        }
        assert!(controller.is_finished());
        controller.shutdown().expect("shutdown");
        windows
    }

    #[test]
    fn a_jump_delivers_the_wanted_image_to_a_slow_consumer() {
        let windows = jump(0.0, 700_000);
        assert!(
            windows
                .iter()
                .any(|(start, end)| *start <= 700_000 && *end >= 700_000),
            "{windows:?}"
        );
    }

    #[test]
    fn after_a_jump_the_next_image_follows_without_a_gap() {
        let mut options = PipelineOptions::preview_only(4, 4);
        options.preview_jump = Some(PreviewJump {
            target_us: 700_000,
            then_wait: true,
        });
        let (controller, controls) = uneven_replay()
            .reopen_at_fraction(0.69, 10, options)
            .expect("reopen");
        controls
            .speed_bits
            .store(f32::INFINITY.to_bits(), Ordering::Relaxed);
        controls.speed_epoch.fetch_add(1, Ordering::Relaxed);
        let next_after = |time_us: u64| loop {
            let frame = controller
                .frame_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("an image");
            if frame.window_end_us >= time_us {
                break (frame.window_start_us, frame.window_end_us);
            }
        };
        let (_, shown_us) = next_after(700_000);
        std::thread::sleep(Duration::from_millis(100));
        assert!(controller.frame_rx.is_empty(), "it must wait here");
        assert!(!controller.is_finished());
        for step in 0..3 {
            let before_us = shown_us + step * 10_010;
            controller.jump_preview(PreviewJump {
                target_us: before_us + 1,
                then_wait: true,
            });
            let (start_us, _) = next_after(before_us + 1);
            assert_eq!(start_us, before_us + 10, "a gap at step {step}");
        }
        controller.shutdown().expect("shutdown");
    }

    /// Eight events in every microsecond, more than 60 packets in all.
    fn write_dense_raw(path: &Path, duration_us: u16) {
        let mut bytes =
            b"% format EVT3;width=64;height=48\n% geometry 64x48\n% evt 3.0\n% end\n".to_vec();
        let mut push = |word: u16| bytes.extend_from_slice(&word.to_le_bytes());
        push(0x7);
        for time_us in 0..u32::from(duration_us) {
            if time_us % 4_096 == 0 {
                push((0x8 << 12) | (time_us / 4_096) as u16);
            }
            push((0x6 << 12) | (time_us % 4_096) as u16);
            for x in 0..8 {
                push((0x2 << 12) | x);
            }
        }
        fs::write(path, bytes).expect("write");
    }

    #[test]
    fn a_raw_replay_shows_every_event_after_a_jump() {
        let path = temp_path("raw");
        // Shorter than one turn of the time counter in this fixture.
        write_dense_raw(&path, 60_000);
        let (_, _, info) = RawFileCamera::open(&path).expect("open");
        let source = ReplaySourceHandle::RawEvt3 {
            path: path.clone(),
            info,
        };
        let mut options = PipelineOptions::preview_only(64, 48);
        options.raw_events = true;
        options.preview_jump = Some(PreviewJump {
            target_us: 0,
            then_wait: true,
        });
        let (controller, controls) = source.reopen_at_fraction(0.0, 5, options).expect("open");
        controls
            .speed_bits
            .store(f32::INFINITY.to_bits(), Ordering::Relaxed);
        controls.speed_epoch.fetch_add(1, Ordering::Relaxed);

        let mut next_start_us = 0;
        for step in 0..8 {
            let frame = controller
                .frame_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("an image");
            assert_eq!(frame.window_start_us, next_start_us, "image {step}");
            // The image ends with the first event that is late enough.
            let expected = (frame.window_end_us - frame.window_start_us) * 8 + u64::from(step == 0);
            assert_eq!(frame.on_count + frame.off_count, expected, "image {step}");
            assert_eq!(frame.event_count(), Some(expected as usize));
            next_start_us = frame.window_end_us;
            // Long enough to read the whole file in the meantime.
            std::thread::sleep(Duration::from_millis(30));
            controller.jump_preview(PreviewJump {
                target_us: next_start_us + 1,
                then_wait: true,
            });
        }
        assert_eq!(controller.stats_snapshot().preview_packet_drops, 0);
        controller.shutdown().expect("shutdown");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_jump_to_the_end_shows_the_last_events() {
        let windows = jump(0.9995, 999_990);
        assert_eq!(windows.last().expect("an image").1, 999_990);
    }

    #[test]
    fn a_jump_starts_at_the_time_and_not_at_the_share_of_events() {
        // Half of the time is only one percent of the events.
        let windows = jump(0.5, 500_000);
        let start = windows[0].0;
        assert!((499_900..=500_100).contains(&start), "{windows:?}");
    }

    #[test]
    fn registry_lists_supported_extensions_and_probes_magic() {
        let registry = EventFormatRegistry::default_registry();
        assert_eq!(
            registry.supported_read_extensions(),
            vec!["raw", "csv", "bin", "npy", "dat", "es", "aedat4", "h5", "hdf5"]
        );

        let raw = temp_path("raw");
        write_sample_raw(&raw);
        let fmt = registry.resolve(&raw).expect("resolve raw");
        assert_eq!(fmt.id(), "evt3_raw");
        assert_eq!(fmt.seek_capability(), SeekCapability::ApproximateByte);
        assert_eq!(
            fmt.probe(&raw, &read_header_prefix(&raw).unwrap()),
            ProbeConfidence::MagicMatched
        );
        fs::remove_file(raw).unwrap();

        let csv = temp_path("csv");
        fs::write(&csv, "%geometry:32,24\n1,2,1,100\n").unwrap();
        let fmt = registry.resolve(&csv).expect("resolve csv");
        assert_eq!(fmt.id(), "csv");
        assert_eq!(
            fmt.probe(&csv, &read_header_prefix(&csv).unwrap()),
            ProbeConfidence::MagicMatched
        );
        fs::remove_file(csv).unwrap();

        let mut batch = EventBatch::default();
        let dat = temp_path("dat");
        let mut dat_bytes =
            b"% Data file containing CD events\n% Version 2\n% Width 32\n% Height 24\n".to_vec();
        dat_bytes.extend_from_slice(&[12, 8]);
        dat_bytes.extend_from_slice(&100_u32.to_le_bytes());
        dat_bytes.extend_from_slice(&(1_u32 | (2_u32 << 14) | (1_u32 << 28)).to_le_bytes());
        fs::write(&dat, dat_bytes).unwrap();
        let fmt = registry.resolve(&dat).expect("resolve dat");
        assert_eq!(fmt.id(), "dat");
        assert_eq!(
            fmt.probe(&dat, &read_header_prefix(&dat).unwrap()),
            ProbeConfidence::MagicMatched
        );
        let mut reader = registry.open_reader(&dat, None).expect("open dat reader");
        assert!(reader.read_next_batch(8, &mut batch).expect("dat batch"));
        assert_eq!(batch.events, vec![CompactEvent::new(1, 2, 100, 1)]);
        fs::remove_file(dat).unwrap();

        let es = temp_path("es");
        let mut es_bytes = Vec::new();
        es_bytes.extend_from_slice(b"Event Stream");
        es_bytes.extend_from_slice(&[2, 0, 0, 1]);
        es_bytes.extend_from_slice(&32_u16.to_le_bytes());
        es_bytes.extend_from_slice(&24_u16.to_le_bytes());
        es_bytes.push((50 << 1) | 1);
        es_bytes.extend_from_slice(&4_u16.to_le_bytes());
        es_bytes.extend_from_slice(&5_u16.to_le_bytes());
        fs::write(&es, es_bytes).unwrap();
        let fmt = registry.resolve(&es).expect("resolve es");
        assert_eq!(fmt.id(), "es");
        assert_eq!(
            fmt.probe(&es, &read_header_prefix(&es).unwrap()),
            ProbeConfidence::MagicMatched
        );
        let mut reader = registry.open_reader(&es, None).expect("open es reader");
        assert!(reader.read_next_batch(8, &mut batch).expect("es batch"));
        assert_eq!(batch.events, vec![CompactEvent::new(4, 5, 50, 1)]);
        fs::remove_file(es).unwrap();
    }

    #[test]
    fn event_reader_streams_batches_for_raw_and_csv() {
        let registry = EventFormatRegistry::default_registry();

        let raw = temp_path("raw");
        write_sample_raw(&raw);
        let mut reader = registry.open_reader(&raw, None).expect("open raw reader");
        let mut batch = EventBatch::default();
        assert!(reader.read_next_batch(8, &mut batch).expect("raw batch"));
        assert_eq!(batch.events.len(), 1);
        assert_eq!(batch.events[0], CompactEvent::new(7, 5, 100, 1));
        assert!(!reader.read_next_batch(8, &mut batch).expect("raw eof"));
        fs::remove_file(raw).unwrap();

        let csv = temp_path("csv");
        fs::write(&csv, "%geometry:32,24\n1,2,-1,100\n3,4,1,200\n").unwrap();
        let mut reader = registry.open_reader(&csv, None).expect("open csv reader");
        assert_eq!(reader.event_count(), Some(2));
        assert!(reader.read_next_batch(1, &mut batch).expect("csv batch 1"));
        assert_eq!(batch.events, vec![CompactEvent::new(1, 2, 100, 0)]);
        assert!(reader.read_next_batch(8, &mut batch).expect("csv batch 2"));
        assert_eq!(batch.events, vec![CompactEvent::new(3, 4, 200, 1)]);
        assert!(!reader.read_next_batch(8, &mut batch).expect("csv eof"));
        fs::remove_file(csv).unwrap();

        let dat = temp_path("dat");
        let mut dat_bytes =
            b"% Data file containing CD events\n% Version 2\n% Width 32\n% Height 24\n".to_vec();
        dat_bytes.extend_from_slice(&[12, 8]);
        dat_bytes.extend_from_slice(&100_u32.to_le_bytes());
        dat_bytes.extend_from_slice(&(1_u32 | (2_u32 << 14) | (1_u32 << 28)).to_le_bytes());
        fs::write(&dat, dat_bytes).unwrap();
        let fmt = registry.resolve(&dat).expect("resolve dat");
        assert_eq!(fmt.id(), "dat");
        assert_eq!(
            fmt.probe(&dat, &read_header_prefix(&dat).unwrap()),
            ProbeConfidence::MagicMatched
        );
        let mut reader = registry.open_reader(&dat, None).expect("open dat reader");
        assert!(reader.read_next_batch(8, &mut batch).expect("dat batch"));
        assert_eq!(batch.events, vec![CompactEvent::new(1, 2, 100, 1)]);
        fs::remove_file(dat).unwrap();

        let es = temp_path("es");
        let mut es_bytes = Vec::new();
        es_bytes.extend_from_slice(b"Event Stream");
        es_bytes.extend_from_slice(&[2, 0, 0, 1]);
        es_bytes.extend_from_slice(&32_u16.to_le_bytes());
        es_bytes.extend_from_slice(&24_u16.to_le_bytes());
        es_bytes.push((50 << 1) | 1);
        es_bytes.extend_from_slice(&4_u16.to_le_bytes());
        es_bytes.extend_from_slice(&5_u16.to_le_bytes());
        fs::write(&es, es_bytes).unwrap();
        let fmt = registry.resolve(&es).expect("resolve es");
        assert_eq!(fmt.id(), "es");
        assert_eq!(
            fmt.probe(&es, &read_header_prefix(&es).unwrap()),
            ProbeConfidence::MagicMatched
        );
        let mut reader = registry.open_reader(&es, None).expect("open es reader");
        assert!(reader.read_next_batch(8, &mut batch).expect("es batch"));
        assert_eq!(batch.events, vec![CompactEvent::new(4, 5, 50, 1)]);
        fs::remove_file(es).unwrap();
    }

    #[test]
    fn batch_pipeline_and_reopen_at_fraction_emit_frames_without_packed_roundtrip() {
        let csv = temp_path("csv");
        fs::write(
            &csv,
            "%geometry:32,24\n1,2,1,100\n3,4,0,20_000\n5,6,1,50_000\n".replace('_', ""),
        )
        .unwrap();

        let registry = EventFormatRegistry::default_registry();
        let session = registry
            .open_replay_session(&csv, 10, PipelineOptions::preview_only(32, 24), None)
            .expect("open csv replay session");
        session
            .controls
            .speed_bits
            .store(0_f32.to_bits(), Ordering::Relaxed);

        let frame = session
            .controller
            .frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("batch pipeline emits preview frame");
        assert_eq!((frame.width, frame.height), (32, 24));
        assert!(frame.on_count + frame.off_count > 0);
        session.controller.shutdown().expect("shutdown");

        let (reopened, reopened_controls) = session
            .source
            .reopen_at_fraction(0.3, 10, PipelineOptions::preview_only(32, 24))
            .expect("reopen at fraction");
        reopened_controls
            .speed_bits
            .store(0_f32.to_bits(), Ordering::Relaxed);
        let reopened_frame = reopened
            .frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("reopened batch pipeline emits preview frame");
        assert_eq!(reopened_frame.window_start_us, 20_000);
        reopened.shutdown().expect("shutdown reopened");

        // Verify from_decoded_events constructor works for synthetic sources too.
        let events = DecodedEventData::from(vec![
            CdEvent {
                x: 2,
                y: 3,
                polarity: true,
                timestamp: 100,
            },
            CdEvent {
                x: 4,
                y: 5,
                polarity: false,
                timestamp: 25_000,
            },
        ]);
        let handle = ReplaySourceHandle::from_decoded_events(events, session.info);
        let (batch_ctrl, batch_ctrls) = handle
            .open_batch_pipeline(10, PipelineOptions::preview_only(32, 24))
            .expect("open synthetic batch pipeline");
        batch_ctrls
            .speed_bits
            .store(0_f32.to_bits(), Ordering::Relaxed);
        let synthetic_frame = batch_ctrl
            .frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("synthetic frame");
        assert_eq!(synthetic_frame.on_count, 1);
        batch_ctrl.shutdown().expect("shutdown synthetic");

        fs::remove_file(csv).unwrap();
    }
}
