use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc,
    },
};

use augur_event_types::{
    CompactEvent, EventBatch, EventChunk, EventSource, ExternalTriggerEvent, FetchError,
};
use evt3_core::{EventSink, Evt3Decoder};

use crate::{
    camera::{DeviceInfo, EventCamera, PacketStreamCamera},
    config::CameraConfig,
    evt3_timestamps::{Evt3TimestampMapper, EVT3_TIMESTAMP_PERIOD_US},
    metadata::RecordingMetadata,
    pacing::ReplayPacer,
    CameraError, Result,
};

const HEADER_END: &str = "% end";
const FAST_SCAN_WINDOW_BYTES: u64 = 128 * 1024;
const FORWARD_READ_BYTES: usize = 128 * 1024;

#[derive(Debug, Default)]
struct TimestampSpan {
    count: usize,
    first: Option<u64>,
    max: Option<u64>,
}

impl TimestampSpan {
    fn observe(&mut self, timestamp: u64) {
        self.count += 1;
        self.first.get_or_insert(timestamp);
        self.max = Some(self.max.map_or(timestamp, |last| last.max(timestamp)));
    }
}

/// Retains only the observations needed by replay pacing and metadata probes.
#[derive(Debug, Default)]
struct ReplayTimestampSummary {
    cd: TimestampSpan,
    triggers: TimestampSpan,
}

impl EventSink for ReplayTimestampSummary {
    fn cd_len(&self) -> usize {
        self.cd.count
    }

    fn trigger_len(&self) -> usize {
        self.triggers.count
    }

    fn push_cd(&mut self, _x: u16, _y: u16, _polarity: u8, timestamp: u64) {
        self.cd.observe(timestamp);
    }

    fn push_trigger(&mut self, _value: u8, _id: u8, timestamp: u64) {
        self.triggers.observe(timestamp);
    }
}

#[derive(Default)]
struct ReplayGeometrySummary {
    cd_count: usize,
    max: Option<(u16, u16)>,
}

impl EventSink for ReplayGeometrySummary {
    fn cd_len(&self) -> usize {
        self.cd_count
    }

    fn trigger_len(&self) -> usize {
        0
    }

    fn push_cd(&mut self, x: u16, y: u16, _polarity: u8, _timestamp: u64) {
        self.cd_count += 1;
        self.max = Some(
            self.max
                .map_or((x, y), |(max_x, max_y)| (max_x.max(x), max_y.max(y))),
        );
    }

    fn push_trigger(&mut self, _value: u8, _id: u8, _timestamp: u64) {}
}

struct CompactReplaySink<'a, C, T> {
    timestamps: &'a mut Evt3TimestampMapper,
    push_cd: C,
    push_trigger: T,
    cd_count: usize,
    trigger_count: usize,
    max_timestamp: Option<u64>,
}

impl<'a, C, T> CompactReplaySink<'a, C, T> {
    fn new(timestamps: &'a mut Evt3TimestampMapper, push_cd: C, push_trigger: T) -> Self {
        Self {
            timestamps,
            push_cd,
            push_trigger,
            cd_count: 0,
            trigger_count: 0,
            max_timestamp: None,
        }
    }

    fn observe_timestamp(&mut self, timestamp: u64) {
        self.max_timestamp = Some(
            self.max_timestamp
                .map_or(timestamp, |last| last.max(timestamp)),
        );
    }
}

impl<C, T> EventSink for CompactReplaySink<'_, C, T>
where
    C: FnMut(CompactEvent),
    T: FnMut(ExternalTriggerEvent),
{
    fn cd_len(&self) -> usize {
        self.cd_count
    }

    fn trigger_len(&self) -> usize {
        self.trigger_count
    }

    fn push_cd(&mut self, x: u16, y: u16, polarity: u8, timestamp: u64) {
        // These full-file readers have no seek hint: the first observation
        // anchors the shared epoch without a preliminary decode pass.
        self.timestamps.anchor_batch(Some(timestamp), None);
        let timestamp = self.timestamps.map_cd(timestamp);
        self.cd_count += 1;
        self.observe_timestamp(timestamp);
        (self.push_cd)(CompactEvent::new(x, y, timestamp, polarity));
    }

    fn push_trigger(&mut self, value: u8, id: u8, timestamp: u64) {
        self.timestamps.anchor_batch(None, Some(timestamp));
        let timestamp = self.timestamps.map_trigger(timestamp);
        self.trigger_count += 1;
        self.observe_timestamp(timestamp);
        (self.push_trigger)(ExternalTriggerEvent::new(timestamp, id, value != 0));
    }
}

/// Payload traversal counters, excluding the bounded metadata probe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawReplayReadStats {
    pub decoded_bytes: u64,
    pub decoded_blocks: u64,
}

/// Stateful RAW reader for ascending, non-overlapping analysis windows.
///
/// Decoder state and at most one decoded block of lookahead survive each call.
/// Arbitrary seeks must use `RawReplayEventSource` instead.
#[derive(Debug)]
pub struct RawReplayReader {
    file: File,
    decoder: Evt3Decoder,
    timestamps: Evt3TimestampMapper,
    events: VecDeque<CompactEvent>,
    triggers: VecDeque<ExternalTriggerEvent>,
    buffer: Vec<u8>,
    decoded_through_us: Option<u64>,
    next_start_us: u64,
    eof: bool,
    aborted: bool,
    stats: RawReplayReadStats,
}

impl RawReplayReader {
    pub fn open(path: impl AsRef<Path>, info: &ReplayFileInfo) -> std::io::Result<Self> {
        Self::open_with_block_size(path, info, FORWARD_READ_BYTES)
    }

    fn open_with_block_size(
        path: impl AsRef<Path>,
        info: &ReplayFileInfo,
        block_size: usize,
    ) -> std::io::Result<Self> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(info.data_offset))?;
        Ok(Self {
            file,
            decoder: Evt3Decoder::default(),
            timestamps: Evt3TimestampMapper::default(),
            events: VecDeque::new(),
            triggers: VecDeque::new(),
            buffer: vec![0; block_size.max(1)],
            decoded_through_us: None,
            next_start_us: 0,
            eof: false,
            aborted: false,
            stats: RawReplayReadStats::default(),
        })
    }

    pub fn read_stats(&self) -> RawReplayReadStats {
        self.stats
    }

    /// Stream the next bounded batch of decoded events and triggers sequentially.
    pub fn read_next_batch(&mut self, max_events: usize, out: &mut EventBatch) -> Result<bool> {
        out.clear();
        let max_events = max_events.max(1);
        while self.events.is_empty() && self.triggers.is_empty() && !self.eof {
            self.read_block(None).map_err(|err| match err {
                FetchError::Io(io) => CameraError::Io(io),
                other => CameraError::Other(other.to_string()),
            })?;
        }
        if self.events.is_empty() && self.triggers.is_empty() {
            return Ok(false);
        }
        let take_events = self.events.len().min(max_events);
        out.events.extend(self.events.drain(..take_events));
        if self.events.is_empty() {
            out.triggers.extend(self.triggers.drain(..));
        } else if let Some(last_ts) = out.events.last().map(|event| event.timestamp_us()) {
            while self
                .triggers
                .front()
                .is_some_and(|trigger| trigger.timestamp_us <= last_ts)
            {
                out.triggers
                    .push(self.triggers.pop_front().expect("front exists"));
            }
        }
        Ok(true)
    }

    /// Fetch `[start_us, end_us)`, consuming earlier observations.
    /// Empty windows return an empty chunk. Overlapping/backward windows fail.
    /// Cancellation is checked before each bounded input read.
    /// If a range fails after traversal starts, reopen the reader before retrying.
    pub fn fetch_half_open(
        &mut self,
        start_us: u64,
        end_us: u64,
        stop: Option<&AtomicBool>,
    ) -> std::result::Result<EventChunk, FetchError> {
        if self.aborted {
            return Err(FetchError::Decode(
                "RAW range reader was aborted; reopen it before retrying".into(),
            ));
        }
        if start_us > end_us || start_us < self.next_start_us {
            return Err(FetchError::OutOfTimeline);
        }
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(FetchError::Cancelled);
        }

        let mut events = Vec::new();
        let mut triggers = Vec::new();
        if start_us < end_us {
            loop {
                while self
                    .events
                    .front()
                    .is_some_and(|event| event.timestamp_us() < end_us)
                {
                    let event = self.events.pop_front().expect("front exists");
                    if event.timestamp_us() >= start_us {
                        events.push(event);
                    }
                }
                while self
                    .triggers
                    .front()
                    .is_some_and(|trigger| trigger.timestamp_us < end_us)
                {
                    let trigger = self.triggers.pop_front().expect("front exists");
                    if trigger.timestamp_us >= start_us {
                        triggers.push(trigger);
                    }
                }
                if self.eof
                    || self
                        .decoded_through_us
                        .is_some_and(|timestamp| timestamp >= end_us)
                {
                    break;
                }
                if let Err(error) = self.read_block(stop) {
                    self.aborted = true;
                    return Err(error);
                }
            }
        }
        self.next_start_us = end_us;
        Ok(EventChunk {
            events,
            triggers,
            start_us,
            end_us: end_us.saturating_sub(1),
        })
    }

    fn read_block(&mut self, stop: Option<&AtomicBool>) -> std::result::Result<(), FetchError> {
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(FetchError::Cancelled);
        }
        let read = self.file.read(&mut self.buffer).map_err(FetchError::Io)?;
        if read == 0 {
            self.decoder.finish_stream_lenient();
            self.eof = true;
            return Ok(());
        }
        self.stats.decoded_bytes += read as u64;
        self.stats.decoded_blocks += 1;
        let mut sink = CompactReplaySink::new(
            &mut self.timestamps,
            |event| self.events.push_back(event),
            |trigger| self.triggers.push_back(trigger),
        );
        self.decoder
            .decode_bytes_into(&self.buffer[..read], &mut sink);
        if let Some(timestamp) = sink.max_timestamp {
            self.decoded_through_us = Some(self.decoded_through_us.unwrap_or(0).max(timestamp));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ReplayFileInfo {
    pub file_size: u64,
    pub data_offset: u64,
    pub width: u16,
    pub height: u16,
    pub metadata: RecordingMetadata,
    pub total_duration_us: u64,
    pub first_timestamp_us: u64,
    pub nominal_bytes_per_sec: Option<f64>,
    /// Where in the file which time is. Empty for sources that can look up a
    /// time directly.
    pub time_index: TimeIndex,
}

/// Times read at regular distances in a recording, in file order.
///
/// A recording has more bytes per second when more happens, so a share of the
/// bytes is not the same share of the time.
#[derive(Debug, Clone, Default)]
pub struct TimeIndex(Arc<[TimeIndexEntry]>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TimeIndexEntry {
    data_bytes: u64,
    timestamp_us: u64,
}

impl ReplayFileInfo {
    pub fn data_len(&self) -> u64 {
        self.file_size.saturating_sub(self.data_offset)
    }

    /// The time at a position in the data: interpolated between the entries of
    /// the time index, or over the whole file without one.
    pub fn estimated_timestamp_us_for_data_bytes(&self, data_bytes: u64) -> u64 {
        let data_len = self.data_len();
        if data_len == 0 || self.total_duration_us == 0 {
            return self.first_timestamp_us;
        }

        let end_us = self
            .first_timestamp_us
            .saturating_add(self.total_duration_us);
        let data_bytes = data_bytes.min(data_len);
        let entries = &self.time_index.0;
        let next = entries.partition_point(|entry| entry.data_bytes <= data_bytes);
        let before = next.checked_sub(1).map_or(
            TimeIndexEntry {
                data_bytes: 0,
                timestamp_us: self.first_timestamp_us,
            },
            |index| entries[index],
        );
        let after = entries.get(next).copied().unwrap_or(TimeIndexEntry {
            data_bytes: data_len,
            timestamp_us: end_us,
        });
        let bytes = after.data_bytes.saturating_sub(before.data_bytes).max(1);
        let share = (data_bytes - before.data_bytes) as f64 / bytes as f64;
        let time_us = after.timestamp_us.saturating_sub(before.timestamp_us);
        before
            .timestamp_us
            .saturating_add((time_us as f64 * share).round() as u64)
            .clamp(self.first_timestamp_us, end_us)
    }

    /// A position in the data from which reading reaches `timestamp_us` without
    /// having passed it. Without a time index this is only an estimate.
    pub fn data_bytes_before(&self, timestamp_us: u64) -> u64 {
        let entries = &self.time_index.0;
        if entries.is_empty() {
            let relative_us = timestamp_us.saturating_sub(self.first_timestamp_us);
            let share = relative_us as f64 / self.total_duration_us.max(1) as f64;
            return (self.data_len() as f64 * share.min(1.0)) as u64;
        }
        entries
            .partition_point(|entry| entry.timestamp_us <= timestamp_us)
            // One entry earlier: the time of an entry is a little further into
            // the data than its position.
            .checked_sub(2)
            .map_or(0, |index| entries[index].data_bytes)
    }
}

#[derive(Debug, Clone)]
pub struct ReplayControls {
    pub paused: Arc<AtomicBool>,
    /// From this time on, reading goes slowly. A jump reads as fast as it can
    /// and must not run far past its target. `u64::MAX` for no limit.
    pub slow_from_us: Arc<AtomicU64>,
    pub speed_bits: Arc<AtomicU32>,
    pub speed_epoch: Arc<AtomicU32>,
    pub bytes_read: Arc<AtomicU64>,
    pub current_timestamp_us: Arc<AtomicU64>,
    pub file_size: u64,
    pub data_offset: u64,
    pub width: u16,
    pub height: u16,
    pub total_duration_us: u64,
    pub first_timestamp_us: u64,
}

impl ReplayControls {
    pub(crate) fn new(info: &ReplayFileInfo, bytes_read: u64) -> Self {
        Self {
            paused: Arc::new(AtomicBool::new(false)),
            slow_from_us: Arc::new(AtomicU64::new(u64::MAX)),
            speed_bits: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            speed_epoch: Arc::new(AtomicU32::new(0)),
            bytes_read: Arc::new(AtomicU64::new(bytes_read)),
            current_timestamp_us: Arc::new(AtomicU64::new(0)),
            file_size: info.file_size,
            data_offset: info.data_offset,
            width: info.width,
            height: info.height,
            total_duration_us: info.total_duration_us,
            first_timestamp_us: info.first_timestamp_us,
        }
    }
}

#[derive(Debug)]
pub struct RawFileCamera {
    file: File,
    info: DeviceInfo,
    controls: ReplayControls,
    bytes_read: u64,
    pacer: ReplayPacer,
    timing_decoder: Evt3Decoder,
    timestamps: Evt3TimestampMapper,
    timestamp_hint_active: bool,
}

#[derive(Debug, Clone)]
pub struct RawReplayEventSource {
    path: PathBuf,
    info: ReplayFileInfo,
    decoded_bytes: Arc<AtomicU64>,
    decoded_blocks: Arc<AtomicU64>,
}

impl RawReplayEventSource {
    pub fn new(path: impl Into<PathBuf>, info: ReplayFileInfo) -> Self {
        Self {
            path: path.into(),
            info,
            decoded_bytes: Arc::new(AtomicU64::new(0)),
            decoded_blocks: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn info(&self) -> &ReplayFileInfo {
        &self.info
    }

    pub fn read_stats(&self) -> RawReplayReadStats {
        RawReplayReadStats {
            decoded_bytes: self.decoded_bytes.load(Ordering::Relaxed),
            decoded_blocks: self.decoded_blocks.load(Ordering::Relaxed),
        }
    }
}

impl EventSource for RawReplayEventSource {
    fn fetch_range(
        &self,
        start_us: u64,
        end_us: u64,
    ) -> std::result::Result<EventChunk, FetchError> {
        if start_us > end_us {
            return Err(FetchError::OutOfTimeline);
        }

        let mut file = File::open(&self.path).map_err(FetchError::Io)?;
        file.seek(SeekFrom::Start(self.info.data_offset))
            .map_err(FetchError::Io)?;

        let mut decoder = Evt3Decoder::default();
        let mut timestamps = Evt3TimestampMapper::default();
        let mut compact_events = Vec::new();
        let mut triggers = Vec::new();
        let mut buf = vec![0_u8; 128 * 1024];

        loop {
            let read = file.read(&mut buf).map_err(FetchError::Io)?;
            if read == 0 {
                break;
            }
            self.decoded_bytes.fetch_add(read as u64, Ordering::Relaxed);
            self.decoded_blocks.fetch_add(1, Ordering::Relaxed);
            let mut sink = CompactReplaySink::new(
                &mut timestamps,
                |event: CompactEvent| {
                    if (start_us..=end_us).contains(&event.timestamp_us()) {
                        compact_events.push(event);
                    }
                },
                |trigger: ExternalTriggerEvent| {
                    if (start_us..=end_us).contains(&trigger.timestamp_us) {
                        triggers.push(trigger);
                    }
                },
            );
            decoder.decode_bytes_into(&buf[..read], &mut sink);
            if sink
                .max_timestamp
                .is_some_and(|timestamp| timestamp > end_us)
            {
                break;
            }
        }
        decoder.finish_stream_lenient();

        finish_raw_replay_fetch(compact_events, triggers, start_us, end_us)
    }
}

fn finish_raw_replay_fetch(
    events: Vec<CompactEvent>,
    triggers: Vec<ExternalTriggerEvent>,
    start_us: u64,
    end_us: u64,
) -> std::result::Result<EventChunk, FetchError> {
    // Trigger-only windows are valid even without a coincident CD event.
    if events.is_empty() && triggers.is_empty() {
        Err(FetchError::OutOfTimeline)
    } else {
        Ok(EventChunk {
            events,
            triggers,
            start_us,
            end_us,
        })
    }
}

impl RawFileCamera {
    pub fn open(path: impl AsRef<Path>) -> Result<(Self, ReplayControls, ReplayFileInfo)> {
        let path = path.as_ref();
        let file = File::open(path)?;
        let file_size = file.metadata()?.len();
        let (data_offset, width, height, metadata) = parse_evt3_header(&file)?;
        if data_offset > file_size {
            return Err(CameraError::Config(format!(
                "raw file header offset {data_offset} exceeds file size {file_size}"
            )));
        }

        let data_len = file_size.saturating_sub(data_offset);
        let ScannedTimes {
            first_us: first_timestamp_us,
            last_us: last_timestamp_us,
            bytes_per_sec: nominal_bytes_per_sec,
            index: time_index,
        } = scan_duration_fast(&file, data_offset, data_len)?;
        let total_duration_us = last_timestamp_us
            .zip(first_timestamp_us)
            .and_then(|(last, first)| last.checked_sub(first))
            .unwrap_or(0);

        let info = ReplayFileInfo {
            file_size,
            data_offset,
            width,
            height,
            metadata,
            total_duration_us,
            first_timestamp_us: first_timestamp_us.unwrap_or(0),
            nominal_bytes_per_sec,
            time_index,
        };
        let (camera, controls) = Self::open_at(path, &info, info.data_offset)?;
        Ok((camera, controls, info))
    }

    pub fn open_at(
        path: impl AsRef<Path>,
        info: &ReplayFileInfo,
        start_byte: u64,
    ) -> Result<(Self, ReplayControls)> {
        let path = path.as_ref();
        let mut file = File::open(path)?;
        let aligned_start = align_evt3_word_offset(info.data_offset, start_byte)
            .clamp(info.data_offset, info.file_size);
        let start_data_bytes = aligned_start.saturating_sub(info.data_offset);
        file.seek(SeekFrom::Start(aligned_start))?;

        let controls = ReplayControls::new(info, start_data_bytes);
        let initial_timestamp_us = info.estimated_timestamp_us_for_data_bytes(start_data_bytes);
        controls
            .current_timestamp_us
            .store(initial_timestamp_us, Ordering::Relaxed);
        let device_info = build_device_info(path, &info.metadata);

        Ok((
            Self {
                file,
                info: device_info,
                controls: controls.clone(),
                bytes_read: start_data_bytes,
                pacer: ReplayPacer::new(controls.speed_epoch.load(Ordering::Relaxed), 0),
                timing_decoder: Evt3Decoder::default(),
                timestamps: Evt3TimestampMapper::with_expected_timestamp(initial_timestamp_us),
                timestamp_hint_active: true,
            },
            controls,
        ))
    }

    fn throttle_to_current_progress(&mut self) -> Result<()> {
        let speed = ReplayPacer::speed_multiplier(&self.controls);
        if !speed.is_finite() || speed <= 0.0 {
            return Ok(());
        }

        let now = std::time::Instant::now();
        let current_ts = self.controls.current_timestamp_us.load(Ordering::Relaxed);
        if let Some(reset_now) = self.pacer.check_speed_epoch(&self.controls) {
            self.pacer.reset_timing_baseline(reset_now, current_ts);
        }

        if current_ts == 0 {
            return Ok(());
        }
        if self.pacer.session_start_ts_us == 0 {
            self.pacer.reset_timing_baseline(now, current_ts);
        }

        let event_elapsed_us = current_ts.saturating_sub(self.pacer.session_start_ts_us);
        self.pacer
            .throttle_elapsed(&self.controls, now, event_elapsed_us)
    }

    fn update_current_timestamp_from_packet(&mut self, bytes: &[u8]) {
        let mut summary = ReplayTimestampSummary::default();
        self.timing_decoder.decode_bytes_into(bytes, &mut summary);
        self.timestamps
            .anchor_batch(summary.cd.first, summary.triggers.first);
        let last_cd_us = summary
            .cd
            .max
            .map(|timestamp| self.timestamps.map_cd(timestamp));
        // Trigger edges advance replay time too — a trigger-only recording
        // must still progress through playback and report a duration.
        let last_trigger_us = summary
            .triggers
            .max
            .map(|timestamp| self.timestamps.map_trigger(timestamp));
        let last_timestamp_us = last_cd_us.into_iter().chain(last_trigger_us).max();

        if let Some(last_timestamp_us) = last_timestamp_us {
            self.controls
                .current_timestamp_us
                .store(last_timestamp_us, Ordering::Relaxed);
            if self.timestamp_hint_active {
                self.pacer.clear_baseline();
                self.timestamp_hint_active = false;
            }
        }
    }
}

impl EventCamera for RawFileCamera {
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

impl PacketStreamCamera for RawFileCamera {
    fn can_wait(&self) -> bool {
        true
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.pacer.check_paused(&self.controls)?;
        self.throttle_to_current_progress()?;

        let n = self.file.read(buf)?;
        if n == 0 {
            return Err(CameraError::Eof);
        }

        self.update_current_timestamp_from_packet(&buf[..n]);
        self.bytes_read += n as u64;
        self.controls
            .bytes_read
            .store(self.bytes_read, Ordering::Relaxed);
        Ok(n)
    }
}

fn build_device_info(path: &Path, metadata: &RecordingMetadata) -> DeviceInfo {
    let fallback_model = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    DeviceInfo {
        vendor: metadata
            .system_id
            .clone()
            .or_else(|| metadata_extra_value(metadata, &["camera_integrator_name"]))
            .or_else(|| metadata_extra_value(metadata, &["plugin_integrator_name"]))
            .or_else(|| metadata_extra_value(metadata, &["integrator_name"]))
            .unwrap_or_else(|| "AugurRS".into()),
        model: metadata
            .system_id
            .clone()
            .or_else(|| metadata_extra_value(metadata, &["plugin_name"]))
            .or_else(|| {
                metadata_extra_value(metadata, &["system_ID", "system_id"])
                    .map(|system_id| format!("System ID {system_id}"))
            })
            .unwrap_or(fallback_model),
        serial: metadata.serial_number.clone(),
        firmware: metadata.firmware_version.clone(),
        compatible: metadata.sensor_compatible.clone(),
    }
}

fn parse_evt3_header(file: &File) -> Result<(u64, u16, u16, RecordingMetadata)> {
    let mut reader = BufReader::new(file.try_clone()?);
    let mut buf = Vec::new();
    let mut geometry = None;
    let mut format_geometry = None;
    let mut metadata_pairs = Vec::new();
    // If a % format line is present it must declare EVT3; if absent we assume EVT3.
    let mut format_rejected = false;
    let mut saw_header_line = false;

    loop {
        let peek = reader.fill_buf()?;
        if peek.is_empty() {
            if saw_header_line {
                return finalize_evt3_header(
                    file,
                    &mut reader,
                    geometry,
                    format_geometry,
                    metadata_pairs,
                    format_rejected,
                );
            }
            return Err(CameraError::Config(
                "raw file is missing EVT3 header lines".into(),
            ));
        }
        if !peek.starts_with(b"% ") {
            if saw_header_line {
                return finalize_evt3_header(
                    file,
                    &mut reader,
                    geometry,
                    format_geometry,
                    metadata_pairs,
                    format_rejected,
                );
            }
            return Err(CameraError::Config(
                "raw file does not start with an EVT3 header".into(),
            ));
        }

        buf.clear();
        reader.read_until(b'\n', &mut buf)?;
        saw_header_line = true;
        // Older files may have non-UTF-8 bytes in the header; use lossy conversion.
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix("% format ") {
            match parse_format_line(rest) {
                Ok(geom) => format_geometry = geom,
                Err(_) => format_rejected = true,
            }
        } else if let Some(rest) = trimmed.strip_prefix("% geometry ") {
            geometry = Some(parse_geometry_line(rest)?);
        } else if trimmed.starts_with("% evt ") {
            continue;
        } else if trimmed.eq_ignore_ascii_case(HEADER_END) {
            return finalize_evt3_header(
                file,
                &mut reader,
                geometry,
                format_geometry,
                metadata_pairs,
                format_rejected,
            );
        } else if let Some((key, value)) = parse_metadata_header_line(trimmed) {
            metadata_pairs.push((key, value));
        }
    }
}

fn parse_metadata_header_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("% ")?;
    let split_at = rest.find(char::is_whitespace)?;
    let key = rest[..split_at].trim();
    let value = rest[split_at..].trim();
    if key.is_empty() || value.is_empty() {
        return None;
    }
    Some((key.to_owned(), value.to_owned()))
}

/// The size on the format line is optional: other writers, EventCV for example,
/// give it only on the `% geometry` line.
fn parse_format_line(rest: &str) -> Result<Option<(u16, u16)>> {
    let mut parts = rest.split(';');
    let format = parts.next().unwrap_or_default().trim();
    if format != "EVT3" {
        return Err(CameraError::Config(format!(
            "unsupported raw file format {format:?}; expected EVT3"
        )));
    }

    let mut width = None;
    let mut height = None;
    for part in parts {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.trim() {
            "width" => width = Some(parse_u16(value, "width")?),
            "height" => height = Some(parse_u16(value, "height")?),
            _ => {}
        }
    }

    Ok(width.zip(height))
}

fn parse_geometry_line(rest: &str) -> Result<(u16, u16)> {
    let (width, height) = rest
        .trim()
        .split_once('x')
        .ok_or_else(|| CameraError::Config("invalid geometry line".into()))?;
    Ok((parse_u16(width, "width")?, parse_u16(height, "height")?))
}

fn parse_u16(raw: &str, label: &str) -> Result<u16> {
    raw.trim().parse::<u16>().map_err(|e| {
        CameraError::Config(format!(
            "failed to parse {label} value {:?}: {e}",
            raw.trim()
        ))
    })
}

fn finalize_evt3_header(
    file: &File,
    reader: &mut BufReader<File>,
    geometry: Option<(u16, u16)>,
    format_geometry: Option<(u16, u16)>,
    metadata_pairs: Vec<(String, String)>,
    format_rejected: bool,
) -> Result<(u64, u16, u16, RecordingMetadata)> {
    let data_offset = reader.stream_position()?;
    if format_rejected {
        return Err(CameraError::Config(
            "raw file declares a non-EVT3 format".into(),
        ));
    }
    let metadata = RecordingMetadata::from_header_lines(metadata_pairs.iter().cloned());
    let (width, height) = geometry
        .or(format_geometry)
        .or_else(|| infer_prophesee_geometry(&metadata_pairs))
        .or(infer_evt3_geometry_from_payload(file, data_offset)?)
        .ok_or_else(|| {
            CameraError::Config(
                "raw file header is missing geometry and Augur could not infer it".into(),
            )
        })?;
    Ok((data_offset, width, height, metadata))
}

fn infer_prophesee_geometry(metadata_pairs: &[(String, String)]) -> Option<(u16, u16)> {
    let plugin_name = header_value(metadata_pairs, &["plugin_name"])?;
    let has_prophesee_integrator = header_value(
        metadata_pairs,
        &[
            "camera_integrator_name",
            "plugin_integrator_name",
            "integrator_name",
        ],
    )
    .is_some_and(|value| value.eq_ignore_ascii_case("prophesee"));
    if !has_prophesee_integrator && !plugin_name.starts_with("hal_plugin_") {
        return None;
    }

    let plugin_name = plugin_name.to_ascii_lowercase();
    if plugin_name.contains("genx320") {
        Some((320, 320))
    } else if plugin_name.contains("gen31") || plugin_name.contains("vga") {
        Some((640, 480))
    } else if plugin_name.contains("gen41")
        || plugin_name.contains("imx636")
        || plugin_name.contains("hd")
    {
        Some((1280, 720))
    } else {
        None
    }
}

fn infer_evt3_geometry_from_payload(file: &File, data_offset: u64) -> Result<Option<(u16, u16)>> {
    let file_size = file.metadata()?.len();
    let data_len = file_size.saturating_sub(data_offset);
    let window_len = align_relative_evt3_word_offset(data_len.min(FAST_SCAN_WINDOW_BYTES));
    if window_len < 2 {
        return Ok(None);
    }

    let mut clone = file.try_clone()?;
    clone.seek(SeekFrom::Start(data_offset))?;
    let mut bytes = vec![0_u8; window_len as usize];
    clone.read_exact(&mut bytes)?;

    let mut decoder = Evt3Decoder::default();
    let mut summary = ReplayGeometrySummary::default();
    decoder.decode_bytes_into(&bytes, &mut summary);
    decoder.finish_stream_lenient();
    Ok(summary
        .max
        .map(|(max_x, max_y)| (max_x.saturating_add(1), max_y.saturating_add(1))))
}

fn header_value(metadata_pairs: &[(String, String)], keys: &[&str]) -> Option<String> {
    metadata_pairs.iter().find_map(|(key, value)| {
        keys.iter()
            .any(|candidate| key.eq_ignore_ascii_case(candidate))
            .then_some(value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

fn metadata_extra_value(metadata: &RecordingMetadata, keys: &[&str]) -> Option<String> {
    metadata.extra.iter().find_map(|(key, value)| {
        keys.iter()
            .any(|candidate| key.eq_ignore_ascii_case(candidate))
            .then_some(value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

/// What a quick look into a recording tells about its times.
#[derive(Default)]
struct ScannedTimes {
    first_us: Option<u64>,
    last_us: Option<u64>,
    bytes_per_sec: Option<f64>,
    index: TimeIndex,
}

fn scan_duration_fast(file: &File, data_offset: u64, data_len: u64) -> Result<ScannedTimes> {
    if data_len < 2 {
        return Ok(ScannedTimes::default());
    }

    let window_len = data_len.min(FAST_SCAN_WINDOW_BYTES);
    let first_start = data_offset;
    let last_start =
        data_offset + align_relative_evt3_word_offset(data_len.saturating_sub(window_len));
    let (first_ts, _) = scan_timestamp_window(file, first_start, window_len)?;
    let (_, last_ts_raw) = scan_timestamp_window(file, last_start, window_len)?;
    // A fresh decoder knows only the timestamp wraps inside its scan window, so
    // the tail lacks those before it.
    let time_index = build_time_index(file, data_offset, last_start)?;
    let earlier_wraps = time_index
        .0
        .last()
        .map_or(0, |entry| entry.timestamp_us / EVT3_TIMESTAMP_PERIOD_US);
    let last_ts = last_ts_raw
        .map(|last| last.saturating_add(earlier_wraps.saturating_mul(EVT3_TIMESTAMP_PERIOD_US)));

    let nominal_bytes_per_sec = first_ts
        .zip(last_ts)
        .and_then(|(first, last)| last.checked_sub(first))
        .filter(|&d| d > 0)
        .map(|d| data_len as f64 / (d as f64 / 1_000_000.0));

    Ok(ScannedTimes {
        first_us: first_ts,
        last_us: last_ts,
        bytes_per_sec: nominal_bytes_per_sec,
        index: time_index,
    })
}

/// Reads the time at regular distances between two file offsets and counts how
/// often the 24-bit EVT3 timestamp wraps on the way.
///
/// Extrapolating from the data rate is not enough: a recording that starts calm and gets busy
/// would appear several wraps (16.8 s each) too long. A Prophesee camera writes
/// its time every 16 µs even without events, at least 125 kB/s, so steps of up
/// to 1 MiB cannot miss a wrap. Files above 2 GiB use longer steps to keep
/// opening fast, and a wrap would be missed only in a stretch far below their
/// average data rate.
fn build_time_index(file: &File, start: u64, end: u64) -> Result<TimeIndex> {
    const MIN_STEP_BYTES: u64 = 64 * 1024;
    const MAX_STEPS: u64 = 2048;

    let step = align_relative_evt3_word_offset(
        (end.saturating_sub(start) / MAX_STEPS).max(MIN_STEP_BYTES),
    );
    let mut file = file.try_clone()?;
    let mut entries = Vec::new();
    let mut wraps = 0;
    let mut previous = None;
    let mut offset = start;
    loop {
        if let Some(time_high) = first_time_high(&mut file, offset, step)? {
            if previous.is_some_and(|previous| time_high < previous) {
                wraps += 1;
            }
            previous = Some(time_high);
            entries.push(TimeIndexEntry {
                data_bytes: offset - start,
                timestamp_us: wraps * EVT3_TIMESTAMP_PERIOD_US + (u64::from(time_high) << 12),
            });
        }
        if offset >= end {
            return Ok(TimeIndex(entries.into()));
        }
        offset = (offset + step).min(end);
    }
}

/// The upper 12 bits of the first timestamp within `len` bytes of `start`.
fn first_time_high(file: &mut File, start: u64, len: u64) -> Result<Option<u16>> {
    const TIME_HIGH: u16 = 0x8;

    file.seek(SeekFrom::Start(start))?;
    let mut reader = file.take(len);
    let mut block = Vec::with_capacity(8 * 1024);
    loop {
        block.clear();
        if reader.by_ref().take(8 * 1024).read_to_end(&mut block)? == 0 {
            return Ok(None);
        }
        let time_high = block
            .chunks_exact(2)
            .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
            .find(|word| word >> 12 == TIME_HIGH);
        if let Some(word) = time_high {
            return Ok(Some(word & 0xfff));
        }
    }
}

fn scan_timestamp_window(file: &File, start: u64, len: u64) -> Result<(Option<u64>, Option<u64>)> {
    let aligned_len = align_relative_evt3_word_offset(len);
    if aligned_len < 2 {
        return Ok((None, None));
    }

    let mut clone = file.try_clone()?;
    clone.seek(SeekFrom::Start(start))?;

    let mut bytes = vec![0_u8; aligned_len as usize];
    clone.read_exact(&mut bytes)?;

    let mut decoder = Evt3Decoder::default();
    let mut summary = ReplayTimestampSummary::default();
    decoder.decode_bytes_into(&bytes, &mut summary);
    decoder.finish_stream_lenient();

    // Trigger edges count toward the recording's time span: a trigger-only
    // (or trigger-bracketed) recording must still report first/last
    // timestamps so replay duration and seeking work.
    let first = summary
        .cd
        .first
        .into_iter()
        .chain(summary.triggers.first)
        .min();
    let last = summary.cd.max.into_iter().chain(summary.triggers.max).max();
    Ok((first, last))
}

fn align_evt3_word_offset(data_offset: u64, absolute_offset: u64) -> u64 {
    data_offset + align_relative_evt3_word_offset(absolute_offset.saturating_sub(data_offset))
}

pub fn align_relative_evt3_word_offset(relative_offset: u64) -> u64 {
    relative_offset & !1
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{
        env, fs, thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn a_position_in_time_is_found_although_the_event_rate_changes() {
        // 10 s with an event every 50 us, then 10 s with one every 10 us.
        let calm = (0..200_000_u64).map(|index| index * 50);
        let busy = (0..1_000_000_u64).map(|index| 10_000_000 + index * 10);
        let timestamps: Vec<u64> = calm.chain(busy).collect();
        let path = temp_path("uneven-rate");
        let info = write_forward_fixture(&path, &timestamps, false);
        assert_eq!(info.total_duration_us, 19_999_990);

        for target_us in [5_000_000_u64, 11_000_000, 19_000_000] {
            let position = info.data_bytes_before(target_us);
            let there_us = info.estimated_timestamp_us_for_data_bytes(position);
            assert!(there_us <= target_us, "{there_us} is after {target_us}");
            assert!(target_us - there_us < 1_000_000, "{there_us} {target_us}");
        }
        // Half of the time is a sixth of the data.
        assert!(info.data_bytes_before(10_000_000) < info.data_len() / 5);
        fs::remove_file(path).unwrap();
    }

    fn write_forward_fixture(path: &Path, timestamps: &[u64], triggers: bool) -> ReplayFileInfo {
        let mut words = Vec::new();
        for (i, &timestamp) in timestamps.iter().enumerate() {
            words.extend_from_slice(&[
                0x8000 | ((timestamp >> 12) & 0xfff) as u16,
                0x6000 | (timestamp & 0xfff) as u16,
                (i % 16) as u16,
                0x2800 | (i % 16) as u16,
            ]);
            if triggers && i % 2 == 0 {
                words.push(0xa001 | (((i % 8) as u16) << 8));
            }
        }
        let mut body = words_to_bytes(&words);
        body.push(b'\n');
        write_raw_with_body(path, &body);
        RawFileCamera::open(path).expect("open fixture").2
    }

    #[test]
    fn forward_reader_matches_cold_ranges_with_duplicate_boundaries_and_split_words() {
        let path = temp_path("forward-boundaries");
        let info = write_forward_fixture(&path, &[100, 100, 103, 105, 105, 110, 123], true);
        let source = RawReplayEventSource::new(&path, info.clone());
        for block_size in [1, 3, 7, 128 * 1024] {
            let mut reader =
                RawReplayReader::open_with_block_size(&path, &info, block_size).unwrap();
            for (start, end) in [
                (101, 103),
                (103, 105),
                (105, 106),
                (106, 110),
                (110, 123),
                (123, 124),
                (124, 140),
            ] {
                let chunk = reader.fetch_half_open(start, end, None).unwrap();
                match source.fetch_range(start, end - 1) {
                    Ok(expected) => {
                        assert_eq!(
                            chunk.events, expected.events,
                            "block={block_size} [{start},{end})"
                        );
                        assert_eq!(chunk.triggers, expected.triggers);
                    }
                    Err(FetchError::OutOfTimeline) => {
                        assert!(chunk.events.is_empty());
                        assert!(chunk.triggers.is_empty());
                    }
                    Err(err) => panic!("{err}"),
                }
            }
            assert_eq!(reader.read_stats().decoded_bytes, info.data_len());
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn forward_reader_preserves_rollover_coordinate_state_and_final_tail() {
        let path = temp_path("forward-rollover");
        let period = EVT3_TIMESTAMP_PERIOD_US;
        let info = write_forward_fixture(
            &path,
            &[period - 2, period - 1, period, period + 1, period + 4],
            true,
        );
        let expected = RawReplayEventSource::new(&path, info.clone())
            .fetch_range(0, u64::MAX)
            .unwrap();
        for block_size in [1, 5, 17, 128 * 1024] {
            let mut reader =
                RawReplayReader::open_with_block_size(&path, &info, block_size).unwrap();
            let mut events = Vec::new();
            let mut triggers = Vec::new();
            for (start, end) in [
                (period - 2, period),
                (period, period + 2),
                (period + 2, period + 5),
            ] {
                let chunk = reader.fetch_half_open(start, end, None).unwrap();
                events.extend(chunk.events);
                triggers.extend(chunk.triggers);
            }
            assert_eq!(events, expected.events);
            assert_eq!(triggers, expected.triggers);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn compact_replay_sinks_preserve_native_epochs_and_duplicate_boundaries() {
        let path = temp_path("native-epochs");
        let period = EVT3_TIMESTAMP_PERIOD_US;
        let timestamps = [
            period - 16,
            period + 16,
            2 * period - 16,
            2 * period + 16,
            2 * period + 16,
            3 * period - 16,
            3 * period + 16,
            3 * period + 16,
        ];
        let info = write_forward_fixture(&path, &timestamps, true);
        assert_eq!(info.total_duration_us, 2 * period + 32);
        let expected_events: Vec<_> = timestamps
            .iter()
            .enumerate()
            .map(|(i, &timestamp)| CompactEvent::new(i as u16, i as u16, timestamp, 1))
            .collect();
        let expected_triggers: Vec<_> = timestamps
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 2 == 0)
            .map(|(i, &timestamp)| ExternalTriggerEvent::new(timestamp, (i % 8) as u8, true))
            .collect();
        let cold = RawReplayEventSource::new(&path, info.clone())
            .fetch_range(0, u64::MAX)
            .unwrap();
        assert_eq!(cold.events, expected_events);
        assert_eq!(cold.triggers, expected_triggers);

        for block_size in [1, 5, 17, 128 * 1024] {
            let mut reader =
                RawReplayReader::open_with_block_size(&path, &info, block_size).unwrap();
            let mut events = Vec::new();
            let mut triggers = Vec::new();
            for (start, end) in [
                (0, period),
                (period, 2 * period + 16),
                (2 * period + 16, 3 * period),
                (3 * period, 3 * period + 17),
            ] {
                let chunk = reader.fetch_half_open(start, end, None).unwrap();
                events.extend(chunk.events);
                triggers.extend(chunk.triggers);
            }
            assert_eq!(events, expected_events, "block_size={block_size}");
            assert_eq!(triggers, expected_triggers, "block_size={block_size}");
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn replay_timing_matches_preview_after_long_trigger_only_gaps() {
        use crate::pipeline::{Evt3CorePreviewDecoder, PreviewDecoder};

        let path = temp_path("timing-dark-gaps");
        let period = EVT3_TIMESTAMP_PERIOD_US;
        let packets: &[(&[u16], u64)] = &[
            (&[0x8000, 0x6001, 0x0008, 0x2004, 0xa001], 1),
            (&[0x8fff, 0x6ff0], 1),
            (&[0x8000, 0x6001, 0xa001], period + 1),
            (&[0x8fff, 0x6ff0, 0x8000, 0x6001, 0xa000], 2 * period + 1),
            (&[0x8fff, 0x6ff0, 0x8000, 0x6001, 0xa001], 3 * period + 1),
        ];
        let body: Vec<_> = packets
            .iter()
            .flat_map(|(words, _)| words_to_bytes(words))
            .collect();
        write_raw_with_body(&path, &body);
        let (mut camera, controls, _) = RawFileCamera::open(&path).unwrap();
        let mut preview = Evt3CorePreviewDecoder::default();
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        let mut preview_timestamp = 1;
        for (words, expected) in packets {
            let bytes = words_to_bytes(words);
            // Split inside words too: both decoders must retain byte state.
            for chunk in bytes.chunks(3) {
                camera.update_current_timestamp_from_packet(chunk);
                preview.decode_bytes(chunk, &mut events).unwrap();
                triggers.clear();
                preview.take_triggers(&mut triggers);
                for timestamp in events
                    .iter()
                    .map(|event| event.timestamp)
                    .chain(triggers.iter().map(|trigger| trigger.timestamp_us))
                {
                    preview_timestamp = preview_timestamp.max(timestamp);
                }
            }
            assert_eq!(preview_timestamp, *expected);
            assert_eq!(
                controls.current_timestamp_us.load(Ordering::Relaxed),
                *expected
            );
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn replay_timing_and_preview_share_the_seek_epoch_for_both_streams() {
        use crate::pipeline::{Evt3CorePreviewDecoder, PreviewDecoder};

        let path = temp_path("timing-seek-epoch");
        let period = EVT3_TIMESTAMP_PERIOD_US;
        let bytes = words_to_bytes(&[0x8000, 0x6001, 0xa001, 0x6002, 0x0008, 0x2004]);
        write_raw_with_body(&path, &bytes);
        let (mut camera, controls, _) = RawFileCamera::open(&path).unwrap();
        let expected_start = 3 * period + 1;
        camera.timestamps = Evt3TimestampMapper::with_expected_timestamp(expected_start);
        let mut preview = Evt3CorePreviewDecoder::with_expected_timestamp(expected_start);
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        camera.update_current_timestamp_from_packet(&bytes);
        preview.decode_bytes(&bytes, &mut events).unwrap();
        preview.take_triggers(&mut triggers);
        assert_eq!(triggers[0].timestamp_us, expected_start);
        assert_eq!(events[0].timestamp, expected_start + 1);
        assert_eq!(
            controls.current_timestamp_us.load(Ordering::Relaxed),
            expected_start + 1
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn forward_reader_delivers_trigger_only_and_empty_windows() {
        let path = temp_path("forward-trigger-only");
        write_raw_with_body(
            &path,
            &words_to_bytes(&[0x8001, 0x6010, 0xa201, 0x6020, 0xa200]),
        );
        let info = RawFileCamera::open(&path).unwrap().2;
        let mut reader = RawReplayReader::open_with_block_size(&path, &info, 3).unwrap();
        assert!(reader
            .fetch_half_open(0, 0x1010, None)
            .unwrap()
            .triggers
            .is_empty());
        let rising = reader.fetch_half_open(0x1010, 0x1011, None).unwrap();
        assert!(rising.events.is_empty());
        assert_eq!(
            rising.triggers,
            vec![ExternalTriggerEvent::new(0x1010, 2, true)]
        );
        assert!(reader
            .fetch_half_open(0x1011, 0x1020, None)
            .unwrap()
            .triggers
            .is_empty());
        assert_eq!(
            reader
                .fetch_half_open(0x1020, 0x1021, None)
                .unwrap()
                .triggers,
            vec![ExternalTriggerEvent::new(0x1020, 2, false)]
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn forward_reader_rejects_backward_windows_and_checks_cancellation_before_io() {
        let path = temp_path("forward-stop");
        let info = write_forward_fixture(&path, &[100, 105], false);
        let mut reader = RawReplayReader::open(&path, &info).unwrap();
        let stop = AtomicBool::new(true);
        assert!(matches!(
            reader.fetch_half_open(100, 101, Some(&stop)),
            Err(FetchError::Cancelled)
        ));
        assert_eq!(reader.read_stats().decoded_bytes, 0);
        stop.store(false, Ordering::Relaxed);
        assert_eq!(
            reader
                .fetch_half_open(100, 101, Some(&stop))
                .unwrap()
                .events
                .len(),
            1
        );
        assert!(matches!(
            reader.fetch_half_open(100, 105, None),
            Err(FetchError::OutOfTimeline)
        ));
        assert!(matches!(
            reader.fetch_half_open(110, 109, None),
            Err(FetchError::OutOfTimeline)
        ));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn forward_reader_decodes_payload_once_for_many_windows() {
        let path = temp_path("forward-linear");
        let timestamps: Vec<_> = (0..100_000).collect();
        let info = write_forward_fixture(&path, &timestamps, false);
        let mut reader = RawReplayReader::open(&path, &info).unwrap();
        let mut count = 0;
        for start in (0..100_000).step_by(100) {
            count += reader
                .fetch_half_open(start, start + 100, None)
                .unwrap()
                .events
                .len();
        }
        assert_eq!(count, 100_000);
        assert_eq!(reader.read_stats().decoded_bytes, info.data_len());
        assert_eq!(
            reader.read_stats().decoded_blocks,
            info.data_len().div_ceil(FORWARD_READ_BYTES as u64)
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn cancellation_after_input_progress_requires_a_new_forward_reader() {
        let path = temp_path("forward-cancel-progress");
        let info = write_forward_fixture(&path, &(0..100_000).collect::<Vec<_>>(), false);
        let mut reader = RawReplayReader::open_with_block_size(&path, &info, 1).unwrap();
        let mut observer = reader.file.try_clone().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(std::sync::Barrier::new(2));
        let observer_stop = Arc::clone(&stop);
        let observer_ready = Arc::clone(&ready);
        let offset = info.data_offset;
        let observer_thread = thread::spawn(move || {
            observer_ready.wait();
            while observer.stream_position().unwrap() == offset {
                thread::yield_now();
            }
            observer_stop.store(true, Ordering::Relaxed);
        });
        ready.wait();
        assert!(matches!(
            reader.fetch_half_open(0, 100_000, Some(&stop)),
            Err(FetchError::Cancelled)
        ));
        observer_thread.join().unwrap();
        assert!(reader.read_stats().decoded_bytes > 0);
        stop.store(false, Ordering::Relaxed);
        assert!(matches!(
            reader.fetch_half_open(0, 100_000, Some(&stop)),
            Err(FetchError::Decode(message)) if message.contains("reopen")
        ));
        let mut reopened = RawReplayReader::open(&path, &info).unwrap();
        assert_eq!(
            reopened
                .fetch_half_open(0, 100_000, None)
                .unwrap()
                .events
                .len(),
            100_000
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "release performance comparison; run with --release --ignored --nocapture"]
    fn benchmark_forward_raw_traversal() {
        let path = temp_path("forward-benchmark");
        let timestamps: Vec<_> = (0..100_000).collect();
        let info = write_forward_fixture(&path, &timestamps, false);
        println!("windows,cold_ms,forward_ms,cold_decoded_bytes,forward_decoded_bytes");
        for width in [10_000, 1_000, 100] {
            let source = RawReplayEventSource::new(&path, info.clone());
            let before = Instant::now();
            for start in (0..100_000).step_by(width as usize) {
                std::hint::black_box(source.fetch_range(start, start + width - 1).unwrap());
            }
            let cold_ms = before.elapsed().as_secs_f64() * 1_000.0;
            let mut reader = RawReplayReader::open(&path, &info).unwrap();
            let before = Instant::now();
            for start in (0..100_000).step_by(width as usize) {
                std::hint::black_box(reader.fetch_half_open(start, start + width, None).unwrap());
            }
            println!(
                "{},{cold_ms:.4},{:.4},{},{}",
                100_000 / width,
                before.elapsed().as_secs_f64() * 1_000.0,
                source.read_stats().decoded_bytes,
                reader.read_stats().decoded_bytes
            );
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn duration_is_exact_when_the_data_rate_changes() {
        let path = temp_path("uneven-rate");
        let mut words = Vec::new();
        let mut push_seconds = |start_s: u64, end_s: u64, events_per_ms: usize| {
            for ms in start_s * 1_000..end_s * 1_000 {
                let timestamp = ms * 1_000;
                words.push(0x8000 | ((timestamp >> 12) & 0xfff) as u16);
                words.push(0x6000 | (timestamp & 0xfff) as u16);
                words.push(7);
                words.extend(std::iter::repeat_n(0x2864, events_per_ms));
            }
        };
        push_seconds(0, 10, 60);
        push_seconds(10, 20, 600);
        push_seconds(20, 40, 60);
        write_raw_with_body(&path, &words_to_bytes(&words));

        let info = RawFileCamera::open(&path).expect("open fixture").2;
        assert_eq!(info.total_duration_us, 39_999_000);
        fs::remove_file(path).unwrap();
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock must be after epoch")
            .as_nanos();
        env::temp_dir().join(format!("augur-replay-{name}-{nanos}.raw"))
    }

    fn words_to_bytes(words: &[u16]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(words.len() * 2);
        for &word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    fn sample_raw_bytes() -> Vec<u8> {
        let words: [u16; 8] = [
            (0x8 << 12) | 0x001,
            (0x6 << 12) | 0x010,
            7,
            (0x2 << 12) | 100,
            (0x8 << 12) | 0x001,
            (0x6 << 12) | 0x020,
            7,
            (0x2 << 12) | 101,
        ];
        let mut bytes = Vec::with_capacity(words.len() * 2);
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    fn write_raw_with_body(path: &Path, body: &[u8]) -> u64 {
        let header = concat!(
            "% format EVT3;width=1280;height=720\n",
            "% geometry 1280x720\n",
            "% evt 3.0\n",
            "% serial_number 00a1b2c3d4e5f678\n",
            "% system_id Prophesee EVK4\n",
            "% firmware_version 0x040200\n",
            "% sensor_compatible imx636,ccam5_gen42\n",
            "% augur_version 0.2.0\n",
            "% recording_date 2026-04-01T14:30:00Z\n",
            "% recording_hostname lab-workstation-03\n",
            "% pixel_pitch_nm 4860\n",
            "% custom_field retained\n",
            "% end\n"
        );
        let mut bytes = header.as_bytes().to_vec();
        bytes.extend_from_slice(body);
        fs::write(path, bytes).expect("sample raw file must be written");
        header.len() as u64
    }

    #[test]
    fn a_format_line_without_a_size_takes_it_from_the_geometry_line() {
        let path = temp_path("other-writer");
        let mut bytes = b"% format EVT3\n% geometry 640x480\n% generator other\n% end\n".to_vec();
        bytes.extend_from_slice(&sample_raw_bytes());
        fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();
        let (_, width, height, _) = parse_evt3_header(&file).unwrap();
        assert_eq!((width, height), (640, 480));

        let evt2 = b"% format EVT2\n% geometry 640x480\n% end\n";
        fs::write(&path, evt2).unwrap();
        let file = File::open(&path).unwrap();
        assert!(parse_evt3_header(&file).is_err());
        let _ = fs::remove_file(path);
    }

    fn write_sample_raw(path: &Path) -> (u64, Vec<u8>) {
        let body = sample_raw_bytes();
        let data_offset = write_raw_with_body(path, &body);
        (data_offset, body)
    }

    fn write_raw_with_header(path: &Path, header: &str, body: &[u8]) -> u64 {
        let mut bytes = header.as_bytes().to_vec();
        bytes.extend_from_slice(body);
        fs::write(path, bytes).expect("raw file must be written");
        header.len() as u64
    }

    #[test]
    fn open_parses_evt3_header_and_fast_scan_metadata() {
        let path = temp_path("header");
        let (data_offset, _body) = write_sample_raw(&path);

        let (_camera, controls, info) = RawFileCamera::open(&path).expect("raw file must open");

        assert_eq!(controls.width, 1280);
        assert_eq!(controls.height, 720);
        assert_eq!(controls.data_offset, data_offset);
        assert_eq!(controls.first_timestamp_us, 0x1010);
        assert_eq!(controls.total_duration_us, 0x10);
        assert!(controls.file_size > data_offset);
        assert_eq!(info.data_offset, data_offset);
        assert_eq!(info.first_timestamp_us, 0x1010);
        assert_eq!(info.total_duration_us, 0x10);
        assert!(info.nominal_bytes_per_sec.is_some());
        assert_eq!(
            info.metadata.serial_number.as_deref(),
            Some("00a1b2c3d4e5f678")
        );
        assert_eq!(info.metadata.system_id.as_deref(), Some("Prophesee EVK4"));
        assert_eq!(info.metadata.pixel_pitch_nm, Some(4_860.0));
        assert_eq!(
            info.metadata.extra.get("custom_field").map(String::as_str),
            Some("retained")
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn raw_replay_event_source_fetches_timestamp_ranges_by_cold_scan() {
        let path = temp_path("event-source");
        write_sample_raw(&path);
        let (_camera, _controls, info) = RawFileCamera::open(&path).expect("raw file must open");
        let source = RawReplayEventSource::new(&path, info);

        let chunk = source
            .fetch_range(4_120, 4_140)
            .expect("range fetch succeeds");

        assert_eq!(chunk.events, vec![CompactEvent::new(101, 7, 4_128, 0)]);
        assert!(matches!(
            source.fetch_range(5_000, 6_000),
            Err(FetchError::OutOfTimeline)
        ));

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn raw_replay_event_source_returns_triggers_in_range() {
        let path = temp_path("trigger-source");
        // CD event at t=0x1010, trigger at t=0x1015, CD event at t=0x1020.
        let body = words_to_bytes(&[
            (0x8 << 12) | 0x001,
            (0x6 << 12) | 0x010,
            7,
            (0x2 << 12) | 100,
            (0x6 << 12) | 0x015,
            (0xA << 12) | (2 << 8) | 1, // rising, id=2
            (0x6 << 12) | 0x020,
            7,
            (0x2 << 12) | 101,
        ]);
        write_raw_with_body(&path, &body);
        let (_camera, _controls, info) = RawFileCamera::open(&path).expect("raw file must open");
        let source = RawReplayEventSource::new(&path, info);

        let chunk = source
            .fetch_range(0x1000, 0x1030)
            .expect("range fetch succeeds");
        assert_eq!(chunk.events.len(), 2);
        assert_eq!(chunk.triggers.len(), 1);
        assert_eq!(chunk.triggers[0].timestamp_us, 0x1015);
        assert_eq!(chunk.triggers[0].id, 2);
        assert!(chunk.triggers[0].is_rising());

        // A trigger-only window is a valid, non-empty result.
        let trigger_only = source
            .fetch_range(0x1012, 0x1018)
            .expect("trigger-only window must not be OutOfTimeline");
        assert!(trigger_only.events.is_empty());
        assert_eq!(trigger_only.triggers.len(), 1);

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn trigger_only_recording_reports_duration_and_advances_replay() {
        let path = temp_path("trigger-only");
        // Two triggers, no CD events at all.
        let body = words_to_bytes(&[
            (0x8 << 12) | 0x001,
            (0x6 << 12) | 0x010,
            (0xA << 12) | 1,
            (0x6 << 12) | 0x020,
            (0xA << 12),
        ]);
        write_raw_with_body(&path, &body);

        let (mut camera, controls, info) = RawFileCamera::open(&path).expect("raw file must open");
        assert_eq!(info.first_timestamp_us, 0x1010);
        assert_eq!(info.total_duration_us, 0x10);

        camera.start_streaming().expect("start must succeed");
        let mut buf = [0_u8; 64];
        camera
            .read_packet(&mut buf)
            .expect("trigger-only packet read must succeed");
        assert_eq!(
            controls.current_timestamp_us.load(Ordering::Relaxed),
            0x1020,
            "trigger edges must advance replay time"
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn open_at_starts_from_requested_offset_and_updates_absolute_progress() {
        let path = temp_path("seek");
        let (data_offset, body) = write_sample_raw(&path);
        let (_camera, _controls, info) = RawFileCamera::open(&path).expect("raw file must open");
        let start_byte = data_offset + 4;

        let (mut camera, controls) =
            RawFileCamera::open_at(&path, &info, start_byte).expect("seeked open must work");
        camera.start_streaming().expect("start must succeed");

        assert_eq!(controls.bytes_read.load(Ordering::Relaxed), 4);
        let mut buf = [0_u8; 256];
        let n = camera
            .read_packet(&mut buf)
            .expect("read after seek must succeed");
        assert_eq!(controls.bytes_read.load(Ordering::Relaxed), 4 + n as u64);
        assert_eq!(&buf[..n], &body[4..]);

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn raw_replay_device_info_uses_header_metadata() {
        let path = temp_path("device-info");
        write_sample_raw(&path);

        let (camera, _controls, _info) = RawFileCamera::open(&path).expect("raw file must open");
        let device_info = camera.device_info();

        assert_eq!(device_info.model, "Prophesee EVK4");
        assert_eq!(device_info.serial.as_deref(), Some("00a1b2c3d4e5f678"));
        assert_eq!(device_info.firmware.as_deref(), Some("0x040200"));
        assert_eq!(
            device_info.compatible.as_deref(),
            Some("imx636,ccam5_gen42")
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn open_accepts_prophesee_header_without_end_or_geometry() {
        let path = temp_path("prophesee-incomplete");
        let body = sample_raw_bytes();
        let header = concat!(
            "% Date 2020-09-25 07:48:29\n",
            "% evt 3.0\n",
            "% firmware_version 3.2.3\n",
            "% integrator_name Prophesee\n",
            "% plugin_name hal_plugin_gen41_evk3\n",
            "% serial_number 00000307a\n",
            "% system_ID 48\n"
        );
        write_raw_with_header(&path, header, &body);

        let (camera, controls, info) = RawFileCamera::open(&path).expect("raw file must open");
        let device_info = camera.device_info();

        assert_eq!(controls.width, 1280);
        assert_eq!(controls.height, 720);
        assert_eq!(
            info.metadata.recording_date.as_deref(),
            Some("2020-09-25 07:48:29")
        );
        assert_eq!(info.metadata.serial_number.as_deref(), Some("00000307a"));
        assert_eq!(
            info.metadata.extra.get("plugin_name").map(String::as_str),
            Some("hal_plugin_gen41_evk3")
        );
        assert_eq!(
            info.metadata.extra.get("system_ID").map(String::as_str),
            Some("48")
        );
        assert_eq!(device_info.vendor, "Prophesee");
        assert_eq!(device_info.model, "hal_plugin_gen41_evk3");

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn open_can_infer_geometry_from_payload_without_header_geometry() {
        let path = temp_path("payload-geometry");
        let body = words_to_bytes(&[
            (0x8 << 12) | 0x001,
            (0x6 << 12) | 0x010,
            19,
            (0x2 << 12) | 41,
        ]);
        let header = concat!("% evt 3.0\n", "% firmware_version 3.2.3\n");
        write_raw_with_header(&path, header, &body);

        let (_camera, controls, _info) = RawFileCamera::open(&path).expect("raw file must open");

        assert_eq!(controls.width, 42);
        assert_eq!(controls.height, 20);

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn read_packet_updates_current_timestamp_feedback() {
        let path = temp_path("timestamp-feedback");
        write_sample_raw(&path);

        let (mut camera, controls, _info) = RawFileCamera::open(&path).expect("raw file must open");
        camera.start_streaming().expect("start must succeed");

        let mut buf = [0_u8; 8];
        camera
            .read_packet(&mut buf)
            .expect("first packet read must succeed");
        assert_eq!(
            controls.current_timestamp_us.load(Ordering::Relaxed),
            0x1010
        );

        camera
            .read_packet(&mut buf)
            .expect("second packet read must succeed");
        assert_eq!(
            controls.current_timestamp_us.load(Ordering::Relaxed),
            0x1020
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn open_at_preserves_wrapped_timestamp_epoch_for_mid_file_seek() {
        let path = temp_path("wrapped-seek");
        let wrapped_body = words_to_bytes(&[
            (0x8 << 12) | 0xFFF,
            (0x6 << 12) | 0xFF0,
            7,
            (0x2 << 12) | 100,
            (0x8 << 12),
            (0x6 << 12) | 0x010,
            7,
            (0x2 << 12) | 101,
        ]);
        let data_offset = write_raw_with_body(&path, &wrapped_body);
        let info = ReplayFileInfo {
            file_size: data_offset + wrapped_body.len() as u64,
            data_offset,
            width: 1280,
            height: 720,
            metadata: RecordingMetadata::default(),
            total_duration_us: 32,
            first_timestamp_us: EVT3_TIMESTAMP_PERIOD_US - 16,
            nominal_bytes_per_sec: None,
            time_index: Default::default(),
        };
        let start_byte = data_offset + 8;

        let (mut camera, controls) =
            RawFileCamera::open_at(&path, &info, start_byte).expect("seeked open must work");
        camera.start_streaming().expect("start must succeed");

        assert_eq!(controls.bytes_read.load(Ordering::Relaxed), 8);
        assert_eq!(
            controls.current_timestamp_us.load(Ordering::Relaxed),
            EVT3_TIMESTAMP_PERIOD_US
        );

        let mut buf = [0_u8; 16];
        let n = camera
            .read_packet(&mut buf)
            .expect("read after wrapped seek must succeed");

        assert_eq!(n, 8);
        assert_eq!(
            controls.current_timestamp_us.load(Ordering::Relaxed),
            EVT3_TIMESTAMP_PERIOD_US + 16
        );

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn read_packet_reports_eof() {
        let path = temp_path("eof");
        write_sample_raw(&path);

        let (mut camera, _controls, _info) =
            RawFileCamera::open(&path).expect("raw file must open");
        camera.start_streaming().expect("start must succeed");

        let mut buf = [0_u8; 256];
        camera
            .read_packet(&mut buf)
            .expect("first read must succeed");
        let err = camera
            .read_packet(&mut buf)
            .expect_err("second read must reach EOF");
        assert!(matches!(err, CameraError::Eof));

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn paused_read_returns_timeout() {
        let path = temp_path("pause");
        write_sample_raw(&path);

        let (mut camera, controls, _info) = RawFileCamera::open(&path).expect("raw file must open");
        controls.paused.store(true, Ordering::Relaxed);

        let err = camera
            .read_packet(&mut [0_u8; 16])
            .expect_err("paused replay must time out");
        assert!(matches!(err, CameraError::Timeout(_)));

        fs::remove_file(path).expect("temp file must be removed");
    }

    #[test]
    fn speed_epoch_reset_restarts_throttle_baseline() {
        let path = temp_path("speed");
        write_sample_raw(&path);

        let (mut camera, controls, _info) = RawFileCamera::open(&path).expect("raw file must open");
        controls
            .current_timestamp_us
            .store(24_000, Ordering::Relaxed);
        camera.pacer.session_start_ts_us = 2_000;
        camera.pacer.playback_started_at = Some(Instant::now() - Duration::from_secs(2));
        camera.pacer.paused_at = Some(Instant::now());
        camera.pacer.total_paused = Duration::from_millis(250);

        controls.speed_epoch.fetch_add(1, Ordering::Relaxed);
        camera
            .throttle_to_current_progress()
            .expect("speed-change throttle reset must succeed");

        assert_eq!(camera.pacer.session_start_ts_us, 24_000);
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
}
