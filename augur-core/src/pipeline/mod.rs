use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use augur_event_types::{
    BackpressureBehavior, CompactEvent, CursorId, CursorPolicy, EventBatch, ExternalTriggerEvent,
};
use crossbeam_channel::{bounded, select, Receiver, Sender};

use crate::{
    camera::PacketStreamCamera,
    config::{CameraConfig, GlobalSettingsConfig},
    formats::DecodedEventWriter,
    metadata::{RecordingMetadata, RecordingSidecar},
    priority::{raise_this_busy_thread, raise_this_thread},
    CameraError, Result,
};

mod decoder;
mod event_source;
mod keep_awake;
mod recorder;
#[cfg(test)]
mod recording_safety_tests;
mod stats;
mod stream_loop;
mod tally;
mod telemetry;
#[cfg(test)]
mod tests;

pub use decoder::{
    accumulate_compact_analysis_frame, accumulate_compact_frame, EventBatchReader,
    Evt3CorePreviewDecoder, PreviewDecoder, PreviewFrame, PreviewJump, PREVIEW_HISTOGRAM_BINS,
};
pub use event_source::{CursorDrainError, LiveEventFrameBatch, LiveEventSource};
pub(crate) use recorder::WrittenBatch;
pub use recorder::{free_space, seconds_until_full, sync_to_drive};
pub use stats::{PipelineStatsSnapshot, SensorTelemetrySnapshot};
pub use tally::{StreamTally, TallyDelta};
pub use telemetry::{sensor_telemetry_path, SensorMonitoringSnapshot, SensorTelemetryOptions};

use decoder::{PreviewAccumulator, PreviewGate};
use keep_awake::KeepAwake;
use recorder::{already_exists_hint, run_raw_writer, DecodedRecorder, DriveSync, SettingsLog};
use stats::{pipeline_stats_snapshot, record_source_loss, PipelineStatsInner, SourceLossPoll};
use stream_loop::{
    prepare_output_writer, receive_preview_chunk, recording_config_path, report_pipeline_error,
    run_stream_loop, spawn_vital_worker, spawn_worker, DiskChunk, InlineCameraWorker, PreviewChunk,
    RawBufferPool, SplitStreamWorker, StreamWorker, UsbBuffer,
};
use telemetry::{
    poll_sensor_monitoring, poll_sensor_monitoring_with, poll_sensor_telemetry,
    poll_sensor_telemetry_with, prepare_sensor_telemetry_writer, record_applied_configuration,
    run_sensor_telemetry_writer, SensorMonitoringState, SensorTelemetrySample,
    SensorTelemetrySchedule, SENSOR_TELEMETRY_QUEUE_CAPACITY,
};

pub const BUF_SIZE: usize = 65_536;
// The pool + disk queue bound the bytes that can sit between the USB reader
// and the disk writer. This budget is what rides out disk-write hiccups: once
// the pool is empty the USB thread stops reading and the camera FIFO
// overflows, which shows up as a hard gap in the recording. 2048 x 64 KiB
// = 128 MiB, roughly 600 ms of headroom at EVK4 peak ingress (~200 MB/s).
// Consumer drives do pause that long. Only the first buffers are allocated up
// front, the others when a drive falls behind.
pub const RAW_BUFFER_POOL_CAPACITY: usize = 2_048;
const INITIAL_RAW_BUFFERS: usize = 256;
pub const DISK_QUEUE_CAPACITY: usize = RAW_BUFFER_POOL_CAPACITY;
pub const PREVIEW_PACKET_POOL_CAPACITY: usize = 4;
pub const PREVIEW_PACKET_QUEUE_CAPACITY: usize = 4;
pub const PREVIEW_FRAME_QUEUE_CAPACITY: usize = 4;
const DEFAULT_DISK_WRITER_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_EVENT_RING_CAPACITY_EVENTS: usize = 1_000_000;
pub const N_BUFFERS: usize = RAW_BUFFER_POOL_CAPACITY;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CdEvent {
    pub x: u16,
    pub y: u16,
    pub timestamp: u64,
    pub polarity: bool,
}

impl From<CdEvent> for CompactEvent {
    fn from(event: CdEvent) -> Self {
        Self::new(event.x, event.y, event.timestamp, u8::from(event.polarity))
    }
}

impl From<CompactEvent> for CdEvent {
    fn from(event: CompactEvent) -> Self {
        Self {
            x: event.x,
            y: event.y,
            timestamp: event.timestamp_us(),
            polarity: event.is_on(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PipelineOptions {
    pub output_path: Option<PathBuf>,
    pub sensor_width: u16,
    pub sensor_height: u16,
    pub write_evt3_header: bool,
    pub disk_writer_buffer_bytes: usize,
    pub event_ring_capacity_events: usize,
    pub plugin_event_history: bool,
    /// Set when a replay does not start at the beginning.
    pub preview_jump: Option<PreviewJump>,
    /// Whether images carry their events from the first one on. Can be changed
    /// later with [`PipelineController::raw_events_needed`].
    pub raw_events: bool,
    pub sensor_telemetry: Option<SensorTelemetryOptions>,
    pub metadata: Option<RecordingMetadata>,
}

impl PipelineOptions {
    pub fn new(output_path: impl Into<PathBuf>) -> Self {
        Self {
            output_path: Some(output_path.into()),
            sensor_width: GlobalSettingsConfig::DEFAULT_SENSOR_WIDTH,
            sensor_height: GlobalSettingsConfig::DEFAULT_SENSOR_HEIGHT,
            write_evt3_header: true,
            disk_writer_buffer_bytes: DEFAULT_DISK_WRITER_BUFFER_BYTES,
            event_ring_capacity_events: DEFAULT_EVENT_RING_CAPACITY_EVENTS,
            plugin_event_history: false,
            preview_jump: None,
            raw_events: false,
            sensor_telemetry: None,
            metadata: None,
        }
    }

    pub fn for_recording(
        output_path: impl Into<PathBuf>,
        geometry: augur_event_types::SensorGeometry,
    ) -> Self {
        let mut opts = Self::new(output_path);
        opts.sensor_width = geometry.width.max(1);
        opts.sensor_height = geometry.height.max(1);
        opts
    }

    pub fn preview_only(width: u16, height: u16) -> Self {
        Self {
            output_path: None,
            sensor_width: width,
            sensor_height: height,
            write_evt3_header: false,
            disk_writer_buffer_bytes: DEFAULT_DISK_WRITER_BUFFER_BYTES,
            event_ring_capacity_events: DEFAULT_EVENT_RING_CAPACITY_EVENTS,
            plugin_event_history: false,
            preview_jump: None,
            raw_events: false,
            sensor_telemetry: None,
            metadata: None,
        }
    }
}

#[derive(Debug)]
struct CameraSettingsUpdate {
    config: CameraConfig,
    generation: u64,
}

pub struct PipelineController {
    pub frame_rx: Receiver<PreviewFrame>,
    /// Backward-compatible untracked runtime settings channel. Hosts that need
    /// readback confirmation should use [`Self::try_apply_settings`].
    pub settings_tx: Sender<CameraConfig>,
    tracked_settings_tx: Sender<CameraSettingsUpdate>,
    next_configuration_generation: Arc<AtomicU64>,
    pub acq_time_us: Arc<AtomicU64>,
    pub raw_events_needed: Arc<AtomicBool>,
    /// Demand flag for the sensor monitoring readback. The control thread only
    /// spends USB control transfers on it while this is set, so a consumer
    /// (e.g. an open settings panel) has to ask.
    pub sensor_monitoring_needed: Arc<AtomicBool>,
    pub event_source: LiveEventSource,
    pub plugin_event_cursor: Option<CursorId>,
    error_rx: Receiver<String>,
    warning_rx: Receiver<PipelineWarning>,
    stop: Arc<AtomicBool>,
    preview_shutdown_tx: Sender<()>,
    preview_gate: PreviewGate,
    stats: Arc<Mutex<PipelineStatsInner>>,
    sensor_monitoring: Arc<Mutex<Option<SensorMonitoringState>>>,
    sensor_telemetry: Arc<Mutex<SensorTelemetrySnapshot>>,
    recording_sidecar: Option<RecordingSidecarState>,
    settings_log: SettingsLog,
    _keep_awake: Option<KeepAwake>,
    _drive_sync: Option<DriveSync>,
    threads: Vec<thread::JoinHandle<()>>,
    sensor_telemetry_thread: Option<thread::JoinHandle<()>>,
}

/// A problem that does not end the stream. A recording continues after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineWarning {
    /// The camera did not take new settings and keeps the previous ones.
    SettingsRefused(String),
    /// The picture ended early. The file does not depend on it.
    PreviewStopped(String),
    /// The drive took the data, and reported later that it could not store it.
    DriveFailed(String),
}

impl std::fmt::Display for PipelineWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SettingsRefused(reason) => write!(
                f,
                "The camera refused the new settings and keeps the previous ones: {reason}"
            ),
            Self::PreviewStopped(reason) => write!(
                f,
                "The preview stopped. The recording continues without it: {reason}"
            ),
            Self::DriveFailed(reason) => write!(
                f,
                "The drive could not store a part of the recording. Record to another drive: \
                 {reason}"
            ),
        }
    }
}

struct RecordingSidecarState {
    path: PathBuf,
    config: CameraConfig,
    metadata: RecordingMetadata,
}

impl PipelineController {
    /// Queue one runtime camera configuration and return the generation that
    /// subsequent monitoring samples will carry after the control thread has
    /// applied it successfully.
    pub fn try_apply_settings(&self, config: CameraConfig) -> Result<u64> {
        let generation = self
            .next_configuration_generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let update = CameraSettingsUpdate { config, generation };
        self.tracked_settings_tx
            .try_send(update)
            .map_err(|error| CameraError::Channel(format!("runtime settings queue: {error}")))?;
        Ok(generation)
    }

    pub fn stats_snapshot(&self) -> PipelineStatsSnapshot {
        pipeline_stats_snapshot(&self.stats)
    }

    /// Latest sensor monitoring readback, or `None` until the first successful
    /// poll after [`Self::sensor_monitoring_needed`] was set. Native inline
    /// packet cameras do not poll on their stream thread; decoded batch readers
    /// poll between batches where their contract permits it.
    pub fn sensor_monitoring(&self) -> Option<SensorMonitoringSnapshot> {
        let now = Instant::now();
        self.sensor_monitoring
            .lock()
            .ok()?
            .as_ref()
            .map(|state| state.snapshot_at(now))
    }

    pub fn sensor_telemetry(&self) -> SensorTelemetrySnapshot {
        self.sensor_telemetry
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.preview_shutdown_tx.try_send(());
        // Nobody waits for an image any more.
        self.preview_gate.run();
    }

    pub fn try_recv_error(&self) -> Option<String> {
        self.error_rx.try_recv().ok()
    }

    /// Problems that do not end the stream, such as a setting that the camera
    /// refused. A recording continues after them.
    pub fn try_recv_warning(&self) -> Option<PipelineWarning> {
        self.warning_rx.try_recv().ok()
    }

    /// The source has ended or a stop was requested. Images may still be on
    /// their way; see [`Self::is_finished`].
    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Nothing more will come: every worker has ended and the last image was
    /// taken.
    pub fn is_finished(&self) -> bool {
        self.is_stopped()
            && self.threads.iter().all(thread::JoinHandle::is_finished)
            && self.frame_rx.is_empty()
    }

    /// Continue to the image that a jump asks for.
    pub fn jump_preview(&self, jump: PreviewJump) {
        self.preview_gate.jump(jump);
    }

    /// Send no further image until [`Self::resume_preview`]. Nothing is lost:
    /// a replay waits in between. Not for live cameras.
    pub fn hold_preview(&self) {
        self.preview_gate.wait();
    }

    /// Continue after [`Self::hold_preview`] or after a jump that waits.
    pub fn resume_preview(&self) {
        self.preview_gate.run();
    }

    pub fn shutdown(self) -> Result<()> {
        self.shutdown_with_stats().map(|_| ())
    }

    /// Stop and join all workers, then return counters including the final
    /// transfer drain and writer flush. Errors retain the shutdown contract.
    pub fn shutdown_with_stats(self) -> Result<PipelineStatsSnapshot> {
        let (stats, result) = self.shutdown_with_report();
        result.map(|()| stats)
    }

    /// Like [`Self::shutdown_with_stats`], but the counters are there after a
    /// failure too: they say how much of the recording was saved.
    pub fn shutdown_with_report(mut self) -> (PipelineStatsSnapshot, Result<()>) {
        self.finish()
    }

    fn finish(&mut self) -> (PipelineStatsSnapshot, Result<()>) {
        self.request_stop();
        let mut had_panic = false;
        while let Some(handle) = self.threads.pop() {
            if handle.join().is_err() {
                had_panic = true;
            }
        }
        if let Some(handle) = self.sensor_telemetry_thread.take() {
            if handle.join().is_err() {
                had_panic = true;
            }
        }
        // Workers can report failures while they stop, after the host's last
        // error poll. Preserve those failures before dropping the receiver.
        let mut worker_errors = self.error_rx.try_iter().collect::<Vec<_>>();
        let stats_snapshot = self.stats_snapshot();
        let sensor_telemetry_snapshot = self.sensor_telemetry();
        if let Some(recording_sidecar) = &mut self.recording_sidecar {
            recording_sidecar.metadata.update_timing(
                stats_snapshot.recording_duration_us,
                stats_snapshot.events_total,
            );
            recording_sidecar.metadata.update_integrity(
                stats_snapshot.raw_pool_starvation_events,
                stats_snapshot.raw_pool_starvation_max_us,
                stats_snapshot.raw_pool_starvation_us,
            );
            recording_sidecar.metadata.finished = Some(stats_snapshot.recording_closed);
            recording_sidecar.metadata.settings_changes = self.settings_log.take();
            let counted = |count: u64| (count > 0).then_some(count);
            recording_sidecar.metadata.events_outside_sensor =
                counted(stats_snapshot.events_outside_sensor);
            recording_sidecar.metadata.events_moved_in_time =
                counted(stats_snapshot.events_moved_in_time);
            recording_sidecar.metadata.driver_packets_dropped =
                stats_snapshot.source_packets_dropped;
            recording_sidecar.metadata.triggers_not_recorded =
                (stats_snapshot.triggers_not_recorded > 0)
                    .then_some(stats_snapshot.triggers_not_recorded);
            if sensor_telemetry_snapshot.output_path.is_some() {
                recording_sidecar.metadata.extra.insert(
                    "sensor_monitoring_samples_written".into(),
                    sensor_telemetry_snapshot.samples_written.to_string(),
                );
                recording_sidecar.metadata.extra.insert(
                    "sensor_monitoring_samples_dropped".into(),
                    sensor_telemetry_snapshot.samples_dropped.to_string(),
                );
                recording_sidecar.metadata.extra.insert(
                    "sensor_monitoring_read_errors".into(),
                    sensor_telemetry_snapshot.read_errors.to_string(),
                );
                if let Some(error) = sensor_telemetry_snapshot.write_error {
                    recording_sidecar
                        .metadata
                        .extra
                        .insert("sensor_monitoring_write_error".into(), error);
                }
            }
            let saved = RecordingSidecar::new(
                recording_sidecar.config.clone(),
                recording_sidecar.metadata.clone(),
            )
            .save_to_path(&recording_sidecar.path);
            if let Err(err) = saved {
                worker_errors.push(format!(
                    "the final counts could not be added to {}: {err}",
                    recording_sidecar.path.display()
                ));
            }
        }
        // A worker that the stream needs has reported its crash itself.
        if had_panic && worker_errors.is_empty() {
            worker_errors.push(if stats_snapshot.recording_closed {
                "a part of the program that shows the events failed. The recording is complete"
                    .into()
            } else {
                "a part of the program that shows the events failed".into()
            });
        }
        let result = if worker_errors.is_empty() {
            Ok(())
        } else {
            Err(CameraError::Other(worker_errors.join("; ")))
        };
        (stats_snapshot, result)
    }
}

impl Drop for PipelineController {
    /// A controller that goes away without a shutdown, for example while a
    /// panic unwinds, still writes everything that is queued.
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            let _ = self.finish();
        }
    }
}

pub fn spawn_batch_pipeline<R>(
    mut reader: R,
    initial_config: CameraConfig,
    options: PipelineOptions,
) -> Result<PipelineController>
where
    R: EventBatchReader + 'static,
{
    initial_config.validate(options.sensor_width, options.sensor_height)?;
    if options.sensor_telemetry.is_some() && options.output_path.is_none() {
        return Err(CameraError::Config(
            "sensor telemetry requires a recording output path".into(),
        ));
    }
    if options.sensor_telemetry.is_some_and(|options| {
        options.illumination_interval.is_zero() || options.slow_interval.is_zero()
    }) {
        return Err(CameraError::Config(
            "sensor telemetry intervals must be greater than zero".into(),
        ));
    }

    let PipelineOptions {
        output_path,
        sensor_width,
        sensor_height,
        disk_writer_buffer_bytes,
        event_ring_capacity_events,
        plugin_event_history,
        preview_jump,
        raw_events,
        sensor_telemetry,
        metadata,
        ..
    } = options;
    let sensor_telemetry_path = sensor_telemetry
        .and(output_path.as_deref())
        .and_then(sensor_telemetry_path);
    let mut recording_metadata = metadata.unwrap_or_default();
    recording_metadata.finished = Some(false);
    if let (Some(options), Some(path)) = (sensor_telemetry, sensor_telemetry_path.as_ref()) {
        recording_metadata.extra.insert(
            "sensor_monitoring_file".into(),
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        );
        recording_metadata.extra.insert(
            "sensor_monitoring_clock".into(),
            "host_monotonic_with_raw_data_offset_bracket".into(),
        );
        recording_metadata.extra.insert(
            "sensor_monitoring_illumination_hz".into(),
            format!("{:.6}", 1.0 / options.illumination_interval.as_secs_f64()),
        );
        recording_metadata.extra.insert(
            "sensor_monitoring_slow_hz".into(),
            format!("{:.6}", 1.0 / options.slow_interval.as_secs_f64()),
        );
    }

    let decoded_writer = match output_path.as_deref() {
        Some(path) => match DecodedEventWriter::create(
            path,
            sensor_width,
            sensor_height,
            disk_writer_buffer_bytes,
        ) {
            Ok(writer) => Some(writer),
            Err(err) => return Err(already_exists_hint(path, err)),
        },
        None => None,
    };
    let sensor_telemetry_writer = match sensor_telemetry_path.as_deref() {
        Some(path) => match prepare_sensor_telemetry_writer(path) {
            Ok(writer) => Some(writer),
            Err(err) => {
                drop(decoded_writer);
                if let Some(path) = output_path.as_deref() {
                    let _ = std::fs::remove_file(path);
                }
                return Err(err);
            }
        },
        None => None,
    };
    let mut recording_sidecar = None;
    if let Some(ref output_path) = output_path {
        if let Some(config_path) = recording_config_path(output_path) {
            if let Err(err) =
                RecordingSidecar::new(initial_config.clone(), recording_metadata.clone())
                    .save_new_to_path(&config_path)
            {
                drop(decoded_writer);
                drop(sensor_telemetry_writer);
                let _ = std::fs::remove_file(output_path);
                if let Some(path) = sensor_telemetry_path.as_deref() {
                    let _ = std::fs::remove_file(path);
                }
                return Err(already_exists_hint(&config_path, err));
            }
            recording_sidecar = Some(RecordingSidecarState {
                path: config_path,
                config: initial_config.clone(),
                metadata: recording_metadata,
            });
        }
    }

    let (preview_shutdown_tx, _preview_shutdown_rx) = bounded::<()>(1);
    let (frame_tx, frame_rx) = bounded::<PreviewFrame>(PREVIEW_FRAME_QUEUE_CAPACITY);
    let (settings_tx, settings_rx) = bounded::<CameraConfig>(8);
    let (tracked_settings_tx, tracked_settings_rx) = bounded::<CameraSettingsUpdate>(8);
    let (error_tx, error_rx) = bounded::<String>(32);
    let (warning_tx, warning_rx) = bounded::<PipelineWarning>(32);
    let settings_log = SettingsLog::new(output_path.is_some());
    let keep_awake = output_path.is_some().then(KeepAwake::start);
    let drive_sync = output_path
        .as_deref()
        .and_then(|path| DriveSync::start(path, warning_tx.clone()));
    let (sensor_telemetry_tx, sensor_telemetry_rx) = sensor_telemetry_writer
        .as_ref()
        .map(|_| bounded::<SensorTelemetrySample>(SENSOR_TELEMETRY_QUEUE_CAPACITY))
        .unzip();

    let acq_time_us = Arc::new(AtomicU64::new(
        initial_config
            .global
            .acq_time_ms
            .max(1)
            .saturating_mul(1_000),
    ));
    let raw_events_needed = Arc::new(AtomicBool::new(raw_events));
    let sensor_monitoring_needed = Arc::new(AtomicBool::new(false));
    let next_configuration_generation = Arc::new(AtomicU64::new(0));
    let sensor_monitoring = Arc::new(Mutex::new(None::<SensorMonitoringState>));
    let sensor_telemetry_state = Arc::new(Mutex::new(SensorTelemetrySnapshot {
        output_path: sensor_telemetry_path,
        ..SensorTelemetrySnapshot::default()
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(Mutex::new(PipelineStatsInner::new()));
    let event_source = LiveEventSource::with_capacity(event_ring_capacity_events);
    let plugin_event_cursor = plugin_event_history.then(|| {
        event_source.register_cursor(
            "plugin-runtime",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::FailLoud,
            },
        )
    });

    let sensor_telemetry_thread =
        sensor_telemetry_writer
            .zip(sensor_telemetry_rx)
            .map(|(writer, sample_rx)| {
                let telemetry_state = Arc::clone(&sensor_telemetry_state);
                thread::spawn(move || {
                    run_sensor_telemetry_writer(writer, sample_rx, telemetry_state);
                })
            });

    let stop_worker = Arc::clone(&stop);
    let stats_worker = Arc::clone(&stats);
    let acq_worker = Arc::clone(&acq_time_us);
    let raw_events_worker = Arc::clone(&raw_events_needed);
    let error_worker = error_tx.clone();
    let event_source_worker = event_source.clone();
    let preview_gate = PreviewGate::new(preview_jump);
    let gate_worker = preview_gate.clone();
    let monitoring_needed = Arc::clone(&sensor_monitoring_needed);
    let monitoring_state = Arc::clone(&sensor_monitoring);
    let telemetry_state = Arc::clone(&sensor_telemetry_state);
    let configuration_generation_counter = Arc::clone(&next_configuration_generation);
    let worker_settings_log = settings_log.clone();
    let mut recorder = decoded_writer.map(|writer| {
        DecodedRecorder::spawn(
            writer,
            Arc::clone(&stats),
            error_tx.clone(),
            Arc::clone(&stop),
        )
    });

    let worker_thread = spawn_vital_worker("stream", &error_tx, &stop, move || {
        if recorder.is_some() {
            // Reads the camera, but also prepares the preview.
            raise_this_busy_thread();
        }
        let mut telemetry_schedule =
            sensor_telemetry.map(|options| SensorTelemetrySchedule::new(options, Instant::now()));
        if let Err(err) = reader.configure(&initial_config) {
            report_pipeline_error(
                &error_worker,
                &stop_worker,
                "stream",
                format!("initial batch stream configure failed: {err}"),
            );
            drop(reader);
            if let Some(recorder) = recorder.take() {
                recorder.finish();
            }
            stop_worker.store(true, Ordering::Relaxed);
            return;
        }
        record_applied_configuration(monitoring_state.as_ref(), 0);
        if let Err(err) = reader.start() {
            report_pipeline_error(
                &error_worker,
                &stop_worker,
                "stream",
                format!("batch stream start failed: {err}"),
            );
            drop(reader);
            if let Some(recorder) = recorder.take() {
                recorder.finish();
            }
            stop_worker.store(true, Ordering::Relaxed);
            return;
        }

        let mut accumulator = PreviewAccumulator::new(
            sensor_width,
            sensor_height,
            frame_tx,
            Arc::clone(&stats_worker),
            event_source_worker,
            None,
            acq_worker,
            raw_events_worker,
            gate_worker,
        );
        let mut batch = EventBatch::default();
        let mut cd_events = Vec::<CdEvent>::with_capacity(4_096);
        let mut last_monitoring_poll = None;
        let mut configuration_generation = 0;
        let mut loss_poll = SourceLossPoll::new();

        while !stop_worker.load(Ordering::Relaxed) {
            if loss_poll.is_due() {
                record_source_loss(stats_worker.as_ref(), reader.dropped_packets());
            }
            {
                let mut apply_config =
                    |config: &CameraConfig, generation: u64| match reader.configure(config) {
                        Ok(()) => {
                            configuration_generation = generation;
                            record_applied_configuration(monitoring_state.as_ref(), generation);
                            worker_settings_log.record(&stats_worker, config);
                            if let Some(schedule) = telemetry_schedule.as_mut() {
                                schedule.force_bias_readback();
                            }
                            last_monitoring_poll = None;
                        }
                        Err(err) => {
                            let _ = warning_tx.try_send(refused_settings(&err));
                        }
                    };
                for update in tracked_settings_rx.try_iter() {
                    apply_config(&update.config, update.generation);
                }
                for config in settings_rx.try_iter() {
                    let generation = configuration_generation_counter
                        .fetch_add(1, Ordering::Relaxed)
                        .wrapping_add(1);
                    apply_config(&config, generation);
                }
            }

            match reader.read_batch(&mut batch) {
                Ok(true) => {
                    cd_events.clear();
                    cd_events.extend(batch.events.iter().copied().map(CdEvent::from));
                    if let Some(recorder) = recorder.as_mut() {
                        if !recorder.write(&cd_events, &stats_worker) {
                            break;
                        }
                        if let Ok(mut stats) = stats_worker.lock() {
                            stats.record_triggers_not_recorded(batch.triggers.len());
                        }
                    }
                    accumulator.push_cd_and_triggers(&cd_events, &batch.triggers);
                }
                Ok(false) => break,
                Err(CameraError::Timeout(_)) => {}
                Err(err) => {
                    report_pipeline_error(
                        &error_worker,
                        &stop_worker,
                        "stream",
                        format!("batch read failed: {err}"),
                    );
                    break;
                }
            }

            if let (Some(schedule), Some(sample_tx)) =
                (telemetry_schedule.as_mut(), sensor_telemetry_tx.as_ref())
            {
                poll_sensor_telemetry_with(
                    |selection| reader.read_monitoring_selected(selection),
                    schedule,
                    stats_worker.as_ref(),
                    monitoring_state.as_ref(),
                    sample_tx,
                    telemetry_state.as_ref(),
                    configuration_generation,
                );
            } else {
                poll_sensor_monitoring_with(
                    |selection| reader.read_monitoring_selected(selection),
                    &monitoring_needed,
                    monitoring_state.as_ref(),
                    &mut last_monitoring_poll,
                    configuration_generation,
                );
            }
        }

        accumulator.flush_eof(&[]);
        drop(accumulator);
        if let Err(err) = reader.stop() {
            report_pipeline_error(
                &error_worker,
                &stop_worker,
                "stream",
                format!("batch stream stop failed: {err}"),
            );
        }
        record_source_loss(stats_worker.as_ref(), reader.dropped_packets());
        drop(reader);
        if let Some(recorder) = recorder.take() {
            recorder.finish();
        }
        // Natural EOF is a completed recording, not merely an idle worker.
        // Publish completion only after the final frame, reader, and writer
        // have all been cleaned up so CLI hosts can finalize immediately.
        stop_worker.store(true, Ordering::Relaxed);
    });

    Ok(PipelineController {
        frame_rx,
        settings_tx,
        tracked_settings_tx,
        next_configuration_generation,
        acq_time_us,
        raw_events_needed,
        sensor_monitoring_needed,
        event_source,
        plugin_event_cursor,
        error_rx,
        warning_rx,
        stop,
        preview_shutdown_tx,
        preview_gate,
        stats,
        sensor_monitoring,
        sensor_telemetry: sensor_telemetry_state,
        recording_sidecar,
        settings_log,
        _keep_awake: keep_awake,
        _drive_sync: drive_sync,
        threads: vec![worker_thread],
        sensor_telemetry_thread,
    })
}

fn refused_settings(err: &CameraError) -> PipelineWarning {
    PipelineWarning::SettingsRefused(err.to_string())
}

pub fn spawn_pipeline<C, D>(
    camera: C,
    mut decoder: D,
    initial_config: CameraConfig,
    options: PipelineOptions,
) -> Result<PipelineController>
where
    C: PacketStreamCamera + 'static,
    D: PreviewDecoder,
{
    initial_config.validate(options.sensor_width, options.sensor_height)?;

    let PipelineOptions {
        output_path,
        sensor_width,
        sensor_height,
        write_evt3_header,
        disk_writer_buffer_bytes,
        event_ring_capacity_events,
        plugin_event_history,
        preview_jump,
        raw_events,
        sensor_telemetry,
        metadata,
    } = options;
    let recording = output_path.is_some();
    let mut recording_sidecar = None;
    if sensor_telemetry.is_some() && output_path.is_none() {
        return Err(CameraError::Config(
            "sensor telemetry requires a raw recording output path".into(),
        ));
    }
    if sensor_telemetry.is_some_and(|options| {
        options.illumination_interval.is_zero() || options.slow_interval.is_zero()
    }) {
        return Err(CameraError::Config(
            "sensor telemetry intervals must be greater than zero".into(),
        ));
    }
    let sensor_telemetry_path = sensor_telemetry
        .and(output_path.as_deref())
        .and_then(sensor_telemetry_path);
    let mut recording_metadata = metadata.unwrap_or_default();
    recording_metadata.finished = Some(false);
    if let (Some(options), Some(path)) = (sensor_telemetry, sensor_telemetry_path.as_ref()) {
        recording_metadata.extra.insert(
            "sensor_monitoring_file".into(),
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        );
        recording_metadata.extra.insert(
            "sensor_monitoring_clock".into(),
            "host_monotonic_with_raw_data_offset_bracket".into(),
        );
        recording_metadata.extra.insert(
            "sensor_monitoring_illumination_hz".into(),
            format!("{:.6}", 1.0 / options.illumination_interval.as_secs_f64()),
        );
        recording_metadata.extra.insert(
            "sensor_monitoring_slow_hz".into(),
            format!("{:.6}", 1.0 / options.slow_interval.as_secs_f64()),
        );
    }

    let disk_writer = if let Some(ref output_path) = output_path {
        Some(prepare_output_writer(
            output_path,
            write_evt3_header,
            sensor_width,
            sensor_height,
            disk_writer_buffer_bytes,
            Some(&recording_metadata),
        )?)
    } else {
        None
    };
    let sensor_telemetry_writer = match sensor_telemetry_path.as_deref() {
        Some(path) => match prepare_sensor_telemetry_writer(path) {
            Ok(writer) => Some(writer),
            Err(err) => {
                drop(disk_writer);
                if let Some(raw_path) = output_path.as_deref() {
                    let _ = std::fs::remove_file(raw_path);
                }
                return Err(err);
            }
        },
        None => None,
    };

    if let Some(ref output_path) = output_path {
        if let Some(config_path) = recording_config_path(output_path) {
            if let Err(err) =
                RecordingSidecar::new(initial_config.clone(), recording_metadata.clone())
                    .save_new_to_path(&config_path)
            {
                drop(disk_writer);
                drop(sensor_telemetry_writer);
                let _ = std::fs::remove_file(output_path);
                if let Some(path) = sensor_telemetry_path.as_deref() {
                    let _ = std::fs::remove_file(path);
                }
                return Err(already_exists_hint(&config_path, err));
            }
            recording_sidecar = Some(RecordingSidecarState {
                path: config_path,
                config: initial_config.clone(),
                metadata: recording_metadata.clone(),
            });
        }
    }

    let (pool_tx, pool_rx) = bounded::<UsbBuffer>(RAW_BUFFER_POOL_CAPACITY);
    for _ in 0..INITIAL_RAW_BUFFERS {
        pool_tx
            .send(Box::new([0_u8; BUF_SIZE]))
            .map_err(|e| CameraError::Channel(format!("buffer pool init failed: {e}")))?;
    }
    let (preview_pool_tx, preview_pool_rx) = bounded::<UsbBuffer>(PREVIEW_PACKET_POOL_CAPACITY);
    for _ in 0..PREVIEW_PACKET_POOL_CAPACITY {
        preview_pool_tx
            .send(Box::new([0_u8; BUF_SIZE]))
            .map_err(|e| CameraError::Channel(format!("preview pool init failed: {e}")))?;
    }

    let (disk_tx, disk_rx) = if recording {
        let (tx, rx) = bounded::<DiskChunk>(DISK_QUEUE_CAPACITY);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let (preview_tx, preview_rx) = bounded::<PreviewChunk>(PREVIEW_PACKET_QUEUE_CAPACITY);
    let (preview_shutdown_tx, preview_shutdown_rx) = bounded::<()>(1);
    let (frame_tx, frame_rx) = bounded::<PreviewFrame>(PREVIEW_FRAME_QUEUE_CAPACITY);
    let (settings_tx, settings_rx) = bounded::<CameraConfig>(8);
    let (tracked_settings_tx, tracked_settings_rx) = bounded::<CameraSettingsUpdate>(8);
    let (error_tx, error_rx) = bounded::<String>(32);
    let (warning_tx, warning_rx) = bounded::<PipelineWarning>(32);
    let settings_log = SettingsLog::new(output_path.is_some());
    let keep_awake = output_path.is_some().then(KeepAwake::start);
    let drive_sync = output_path
        .as_deref()
        .and_then(|path| DriveSync::start(path, warning_tx.clone()));
    let (sensor_telemetry_tx, sensor_telemetry_rx) = sensor_telemetry_writer
        .as_ref()
        .map(|_| bounded::<SensorTelemetrySample>(SENSOR_TELEMETRY_QUEUE_CAPACITY))
        .unzip();

    let acq_time_us = Arc::new(AtomicU64::new(
        initial_config
            .global
            .acq_time_ms
            .max(1)
            .saturating_mul(1_000),
    ));
    let raw_events_needed = Arc::new(AtomicBool::new(raw_events));
    let sensor_monitoring_needed = Arc::new(AtomicBool::new(false));
    let next_configuration_generation = Arc::new(AtomicU64::new(0));
    let sensor_monitoring = Arc::new(Mutex::new(None::<SensorMonitoringState>));
    let sensor_telemetry_state = Arc::new(Mutex::new(SensorTelemetrySnapshot {
        output_path: sensor_telemetry_path.clone(),
        ..SensorTelemetrySnapshot::default()
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(Mutex::new(PipelineStatsInner::new()));
    let event_source = LiveEventSource::with_capacity(event_ring_capacity_events);
    let recording_event_cursor = recording.then(|| {
        event_source.register_cursor(
            "recorder",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::BlockWriter { max_block_us: 0 },
            },
        )
    });
    let plugin_event_cursor = plugin_event_history.then(|| {
        event_source.register_cursor(
            "plugin-runtime",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::FailLoud,
            },
        )
    });

    let stop_usb = Arc::clone(&stop);
    let stop_preview = Arc::clone(&stop);
    let stats_usb = Arc::clone(&stats);
    let acq_preview = Arc::clone(&acq_time_us);
    let raw_events_preview = Arc::clone(&raw_events_needed);
    let error_usb = error_tx.clone();
    let error_preview = error_tx.clone();
    let warning_usb = warning_tx.clone();
    let warning_preview = warning_tx.clone();
    let warning_crash = warning_tx.clone();
    // A recording is counted where it is written. Without one the reader has
    // time for it.
    let tally = decoder.stream_tally();
    if let Ok(mut stats) = stats.lock() {
        stats.tallied = tally.is_some();
        stats.disk_queue_capacity = if recording { DISK_QUEUE_CAPACITY } else { 0 };
    }
    let (disk_tally, stream_tally) = if recording {
        (tally, None)
    } else {
        (None, tally)
    };

    let usb_pool_tx = pool_tx.clone();
    let preview_pool_tx_usb = preview_pool_tx.clone();
    let stats_preview = Arc::clone(&stats);

    let mut threads = Vec::new();
    let mut camera = camera;
    let stream_reader = camera.split_stream_reader();
    if sensor_telemetry.is_some() && stream_reader.is_none() {
        drop(disk_writer);
        drop(sensor_telemetry_writer);
        if let Some(path) = output_path.as_deref() {
            let _ = std::fs::remove_file(path);
        }
        if let Some(path) = sensor_telemetry_path.as_deref() {
            let _ = std::fs::remove_file(path);
        }
        if let Some(sidecar) = recording_sidecar.as_ref() {
            let _ = std::fs::remove_file(&sidecar.path);
        }
        return Err(CameraError::Config(
            "sensor telemetry requires a camera with an independent control thread".into(),
        ));
    }
    let sensor_telemetry_thread =
        sensor_telemetry_writer
            .zip(sensor_telemetry_rx)
            .map(|(writer, sample_rx)| {
                let telemetry_state = Arc::clone(&sensor_telemetry_state);
                thread::spawn(move || {
                    run_sensor_telemetry_writer(writer, sample_rx, telemetry_state);
                })
            });

    let mut worker: Box<dyn StreamWorker> = match stream_reader {
        Some(reader) => {
            // Camera control (initial configure, start/stop streaming, and
            // runtime reconfiguration) runs on a dedicated thread: control
            // transfers can take tens of milliseconds, and a paused stream
            // reader overflows the camera FIFO and leaves gaps in the
            // recording.
            let stop_control = Arc::clone(&stop);
            let error_control = error_tx.clone();
            let warning_control = warning_tx;
            let control_settings_log = settings_log.clone();
            let monitoring_needed = Arc::clone(&sensor_monitoring_needed);
            let monitoring_state = Arc::clone(&sensor_monitoring);
            let configuration_generation_counter = Arc::clone(&next_configuration_generation);
            let telemetry_stats = Arc::clone(&stats);
            let telemetry_state = Arc::clone(&sensor_telemetry_state);
            let telemetry_sample_tx = sensor_telemetry_tx;
            let mut telemetry_schedule = sensor_telemetry
                .map(|options| SensorTelemetrySchedule::new(options, Instant::now()));
            let control_thread = spawn_vital_worker("control", &error_tx, &stop, move || {
                if let Err(e) = camera.configure(&initial_config) {
                    report_pipeline_error(
                        &error_control,
                        &stop_control,
                        "control",
                        format!("initial camera configure failed: {e}"),
                    );
                    return;
                }
                record_applied_configuration(monitoring_state.as_ref(), 0);
                if let Err(e) = camera.start_streaming() {
                    report_pipeline_error(
                        &error_control,
                        &stop_control,
                        "control",
                        format!("camera start_streaming failed: {e}"),
                    );
                    return;
                }
                let mut last_monitoring_poll = None;
                let mut configuration_generation = 0;
                let mut loss_poll = SourceLossPoll::new();
                loop {
                    select! {
                        recv(tracked_settings_rx) -> update => match update {
                        Ok(update) => {
                            last_monitoring_poll = None;
                            match camera.configure(&update.config) {
                                Ok(()) => {
                                    configuration_generation = update.generation;
                                    record_applied_configuration(
                                        monitoring_state.as_ref(),
                                        update.generation,
                                    );
                                    control_settings_log.record(&telemetry_stats, &update.config);
                                    // New bias codes are live now; include them
                                    // in the next telemetry poll.
                                    if let Some(schedule) = telemetry_schedule.as_mut() {
                                        schedule.force_bias_readback();
                                    }
                                }
                                Err(e) => {
                                    let _ = warning_control.try_send(refused_settings(&e));
                                }
                            }
                        }
                        Err(_) => break,
                        },
                        recv(settings_rx) -> config => match config {
                        Ok(config) => {
                            last_monitoring_poll = None;
                            match camera.configure(&config) {
                                Ok(()) => {
                                    configuration_generation = configuration_generation_counter
                                        .fetch_add(1, Ordering::Relaxed)
                                        .wrapping_add(1);
                                    record_applied_configuration(
                                        monitoring_state.as_ref(),
                                        configuration_generation,
                                    );
                                    control_settings_log.record(&telemetry_stats, &config);
                                    if let Some(schedule) = telemetry_schedule.as_mut() {
                                        schedule.force_bias_readback();
                                    }
                                }
                                Err(e) => {
                                    let _ = warning_control.try_send(refused_settings(&e));
                                }
                            }
                        }
                        Err(_) => break,
                        },
                        default(Duration::from_millis(50)) => {
                            if stop_control.load(Ordering::Relaxed) {
                                break;
                            }
                            if loss_poll.is_due() {
                                record_source_loss(&telemetry_stats, camera.dropped_packets());
                            }
                            if let (Some(schedule), Some(sample_tx)) =
                                (telemetry_schedule.as_mut(), telemetry_sample_tx.as_ref())
                            {
                                poll_sensor_telemetry(
                                    &mut camera,
                                    schedule,
                                    &telemetry_stats,
                                    &monitoring_state,
                                    sample_tx,
                                    &telemetry_state,
                                    configuration_generation,
                                );
                            } else {
                                poll_sensor_monitoring(
                                    &mut camera,
                                    &monitoring_needed,
                                    &monitoring_state,
                                    &mut last_monitoring_poll,
                                    configuration_generation,
                                );
                            }
                        }
                    }
                }
                if let Err(e) = camera.stop_streaming() {
                    report_pipeline_error(
                        &error_control,
                        &stop_control,
                        "control",
                        format!("camera stop_streaming failed: {e}"),
                    );
                }
                record_source_loss(&telemetry_stats, camera.dropped_packets());
            });
            threads.push(control_thread);
            Box::new(SplitStreamWorker { reader })
        }
        None => Box::new(InlineCameraWorker {
            camera,
            initial_config,
            settings_rx,
            tracked_settings_rx,
            monitoring_state: Arc::clone(&sensor_monitoring),
            configuration_generation_counter: Arc::clone(&next_configuration_generation),
            settings_log: settings_log.clone(),
            stats: Arc::clone(&stats),
        }),
    };

    let usb_thread = spawn_vital_worker("usb", &error_tx, &stop, move || {
        if recording {
            raise_this_thread();
        }
        if let Err(message) = worker.start() {
            report_pipeline_error(&error_usb, &stop_usb, "usb", message);
            return;
        }

        run_stream_loop(
            worker.as_mut(),
            &stop_usb,
            &stats_usb,
            &warning_usb,
            &error_usb,
            &mut RawBufferPool::new(pool_rx, INITIAL_RAW_BUFFERS, RAW_BUFFER_POOL_CAPACITY),
            &usb_pool_tx,
            &preview_pool_rx,
            &preview_pool_tx_usb,
            &preview_tx,
            disk_tx.as_ref(),
            stream_tally,
        );

        if let Err(message) = worker.finish() {
            report_pipeline_error(&error_usb, &stop_usb, "usb", message);
        }
        record_source_loss(&stats_usb, worker.dropped_packets());
    });
    threads.push(usb_thread);

    if let (Some(disk_rx), Some(writer)) = (disk_rx, disk_writer) {
        let stop_disk = Arc::clone(&stop);
        let error_disk = error_tx.clone();
        let disk_pool_tx = pool_tx.clone();
        let stats_disk = Arc::clone(&stats);

        let disk_thread = spawn_vital_worker("disk", &error_tx, &stop, move || {
            raise_this_busy_thread();
            // Recording is lossless: drain until the USB thread drops its
            // sender. Exiting on the stop flag instead would race the USB
            // thread's final send (it may still be blocked in read_packet
            // when stop is set) and silently drop the tail of the recording.
            run_raw_writer(
                writer,
                &disk_rx,
                &disk_pool_tx,
                disk_tally,
                &stats_disk,
                &error_disk,
                &stop_disk,
            );
        });

        threads.push(disk_thread);
    }

    let preview_pool_tx_preview = preview_pool_tx.clone();
    let event_source_preview = event_source.clone();
    let preview_gate = PreviewGate::new(preview_jump);
    let gate_preview = preview_gate.clone();
    let show_events = move || {
        let mut events = Vec::<CdEvent>::with_capacity(4_096);
        let mut packet_triggers = Vec::<ExternalTriggerEvent>::with_capacity(64);
        let mut accumulator = PreviewAccumulator::new(
            sensor_width,
            sensor_height,
            frame_tx,
            stats_preview.clone(),
            event_source_preview,
            recording_event_cursor,
            acq_preview,
            raw_events_preview,
            gate_preview,
        );
        let mut shutdown_requested = false;

        while let Some(chunk) =
            receive_preview_chunk(&preview_rx, &preview_shutdown_rx, &mut shutdown_requested)
        {
            let decode_started = Instant::now();
            let decode_result = decoder.decode_bytes(&chunk.buf[..chunk.len], &mut events);
            let decode_elapsed = decode_started.elapsed();
            let _ = preview_pool_tx_preview.try_send(chunk.buf);

            if let Ok(mut s) = stats_preview.lock() {
                s.record_preview_decode_time(decode_elapsed);
            }
            if let Err(e) = decode_result {
                let message = format!("stream decode failed: {e}");
                if recording {
                    // The file does not depend on the preview.
                    let _ = warning_preview.try_send(PipelineWarning::PreviewStopped(message));
                } else {
                    report_pipeline_error(&error_preview, &stop_preview, "preview", message);
                }
                break;
            }
            packet_triggers.clear();
            decoder.take_triggers(&mut packet_triggers);
            accumulator.push_cd_and_triggers(&events, &packet_triggers);
        }

        if let Err(err) = decoder.finish_stream() {
            let message = format!("preview stream finalize failed: {err}");
            if recording {
                let _ = warning_preview.try_send(PipelineWarning::PreviewStopped(message));
            } else {
                report_pipeline_error(&error_preview, &stop_preview, "preview", message);
            }
        }

        packet_triggers.clear();
        decoder.take_triggers(&mut packet_triggers);
        accumulator.flush_eof(&packet_triggers);
    };
    let preview_thread = if recording {
        spawn_worker(show_events, move |reason| {
            let _ = warning_crash.try_send(PipelineWarning::PreviewStopped(reason));
        })
    } else {
        spawn_vital_worker("preview", &error_tx, &stop, show_events)
    };

    threads.push(preview_thread);

    Ok(PipelineController {
        frame_rx,
        settings_tx,
        tracked_settings_tx,
        next_configuration_generation,
        acq_time_us,
        raw_events_needed,
        sensor_monitoring_needed,
        event_source,
        plugin_event_cursor,
        error_rx,
        warning_rx,
        stop,
        preview_shutdown_tx,
        preview_gate,
        stats,
        sensor_monitoring,
        sensor_telemetry: sensor_telemetry_state,
        recording_sidecar,
        settings_log,
        _keep_awake: keep_awake,
        _drive_sync: drive_sync,
        threads,
        sensor_telemetry_thread,
    })
}
