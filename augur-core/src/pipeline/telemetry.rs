use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender};

use super::stats::{PipelineStatsInner, SensorTelemetrySnapshot};
use crate::{
    camera::{EventCamera, SensorMonitoring, SensorMonitoringSelection},
    Result,
};

/// How often the control thread re-reads the sensor monitoring block while a
/// consumer asks for it. Each poll is a handful of USB control transfers, and
/// the values it reports (dead time, illumination, die temperature) drift far
/// slower than this, so 500 ms keeps the panel live without adding traffic
/// that matters next to streaming.
pub(super) const SENSOR_MONITORING_INTERVAL: Duration = Duration::from_millis(500);
pub(super) const SENSOR_TELEMETRY_QUEUE_CAPACITY: usize = 64;

/// Optional companion recording for physical sensor monitoring values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorTelemetryOptions {
    pub illumination_interval: Duration,
    pub slow_interval: Duration,
}

impl Default for SensorTelemetryOptions {
    fn default() -> Self {
        Self {
            // 1.5 Hz.
            illumination_interval: Duration::from_nanos(666_666_667),
            // 0.2 Hz.
            slow_interval: Duration::from_secs(5),
        }
    }
}

/// Most recent sensor monitoring readback, with enough context for a UI to say
/// how fresh it is and why a field is missing.
#[derive(Debug, Clone, Default)]
pub struct SensorMonitoringSnapshot {
    pub values: SensorMonitoring,
    /// Generation acknowledged immediately after a successful reader/camera
    /// configuration. Generation 0 is the initial configuration. This is
    /// independent of monitoring support and of `values.biases`.
    pub applied_configuration_generation: u64,
    /// Generation of the last camera configuration that was fully applied
    /// before `values.biases` was read. Generation 0 is the pipeline's initial
    /// configuration. Polls that do not include biases never advance it.
    pub bias_configuration_generation: u64,
    /// Wall-clock age of the reading.
    pub age_s: f64,
    /// Error from the most recent poll, if it failed. `values` then still holds
    /// the last successful reading.
    pub error: Option<String>,
}

#[derive(Debug)]
pub(super) struct SensorMonitoringState {
    pub(super) values: SensorMonitoring,
    pub(super) applied_configuration_generation: u64,
    pub(super) bias_configuration_generation: u64,
    pub(super) at: Instant,
    pub(super) error: Option<String>,
}

pub(super) fn merge_monitoring_values(target: &mut SensorMonitoring, update: SensorMonitoring) {
    if update.pixel_dead_time_us.is_some() {
        target.pixel_dead_time_us = update.pixel_dead_time_us;
    }
    if update.illumination_lux.is_some() {
        target.illumination_lux = update.illumination_lux;
    }
    if update.temperature_c.is_some() {
        target.temperature_c = update.temperature_c;
    }
    if update.biases.is_some() {
        target.biases = update.biases;
    }
}

#[derive(Debug)]
pub(super) struct SensorTelemetrySchedule {
    pub(super) options: SensorTelemetryOptions,
    pub(super) next_illumination: Instant,
    pub(super) next_slow: Instant,
    pub(super) include_biases: bool,
    pub(super) next_sample_id: u64,
}

impl SensorTelemetrySchedule {
    pub(super) fn new(options: SensorTelemetryOptions, now: Instant) -> Self {
        Self {
            options,
            next_illumination: now,
            next_slow: now,
            include_biases: true,
            next_sample_id: 0,
        }
    }

    pub(super) fn force_bias_readback(&mut self) {
        self.include_biases = true;
    }

    pub(super) fn due(
        &mut self,
        now: Instant,
    ) -> Option<(u64, &'static str, SensorMonitoringSelection)> {
        let illumination_due = now >= self.next_illumination;
        let slow_due = now >= self.next_slow;
        if !illumination_due && !slow_due && !self.include_biases {
            return None;
        }

        let mut selection = SensorMonitoringSelection::NONE;
        let poll_kind = match (illumination_due, slow_due, self.include_biases) {
            (true, true, true) => "illumination+slow+biases",
            (true, true, false) => "illumination+slow",
            (true, false, true) => "illumination+biases",
            (false, true, true) => "slow+biases",
            (true, false, false) => "illumination",
            (false, true, false) => "slow",
            (false, false, true) => "biases",
            (false, false, false) => unreachable!(),
        };
        if illumination_due {
            selection = selection.union(SensorMonitoringSelection::ILLUMINATION);
            self.next_illumination = now + self.options.illumination_interval;
        }
        if slow_due {
            selection = selection.union(SensorMonitoringSelection::SLOW_TELEMETRY);
            self.next_slow = now + self.options.slow_interval;
        }
        if self.include_biases {
            selection.biases = true;
            self.include_biases = false;
        }

        let sample_id = self.next_sample_id;
        self.next_sample_id = self.next_sample_id.saturating_add(1);
        Some((sample_id, poll_kind, selection))
    }
}

#[derive(Debug)]
pub(super) struct SensorTelemetrySample {
    pub(super) sample_id: u64,
    pub(super) poll_kind: &'static str,
    pub(super) host_elapsed_start_us: u64,
    pub(super) host_elapsed_end_us: u64,
    pub(super) raw_data_offset_before_bytes: u64,
    pub(super) raw_data_offset_after_bytes: u64,
    pub(super) values: SensorMonitoring,
    pub(super) status: &'static str,
    pub(super) error: Option<String>,
}

pub(super) fn csv_optional_f32(value: Option<f32>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

pub(super) fn csv_escape(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

pub(super) fn write_sensor_telemetry_sample(
    writer: &mut impl Write,
    sample: &SensorTelemetrySample,
) -> std::io::Result<()> {
    let values = &sample.values;
    let biases = values.biases.as_ref();
    writeln!(
        writer,
        "1,{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        sample.sample_id,
        sample.poll_kind,
        sample.host_elapsed_start_us,
        sample.host_elapsed_end_us,
        sample.raw_data_offset_before_bytes,
        sample.raw_data_offset_after_bytes,
        csv_optional_f32(values.illumination_lux),
        csv_optional_f32(values.temperature_c),
        csv_optional_f32(values.pixel_dead_time_us),
        biases
            .map(|value| value.current.diff_on)
            .map_or_else(String::new, |v| v.to_string()),
        biases
            .map(|value| value.current.diff_off)
            .map_or_else(String::new, |v| v.to_string()),
        biases
            .map(|value| value.current.fo)
            .map_or_else(String::new, |v| v.to_string()),
        biases
            .map(|value| value.current.hpf)
            .map_or_else(String::new, |v| v.to_string()),
        biases
            .map(|value| value.current.refr)
            .map_or_else(String::new, |v| v.to_string()),
        sample.status,
        csv_escape(sample.error.as_deref().unwrap_or_default()),
    )
}

pub(super) fn prepare_sensor_telemetry_writer(path: &Path) -> Result<BufWriter<File>> {
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut writer = BufWriter::new(file);
    if let Err(err) = writeln!(
        writer,
        "schema_version,sample_id,poll_kind,host_elapsed_start_us,host_elapsed_end_us,\
raw_data_offset_before_bytes,raw_data_offset_after_bytes,illumination_lux,temperature_c,\
pixel_dead_time_us,bias_diff_on_code,bias_diff_off_code,bias_fo_code,bias_hpf_code,\
bias_refr_code,status,error"
    ) {
        drop(writer);
        let _ = std::fs::remove_file(path);
        return Err(err.into());
    }
    Ok(writer)
}

pub(super) fn run_sensor_telemetry_writer(
    mut writer: BufWriter<File>,
    sample_rx: Receiver<SensorTelemetrySample>,
    telemetry_state: Arc<Mutex<SensorTelemetrySnapshot>>,
) {
    while let Ok(sample) = sample_rx.recv() {
        if let Err(err) = write_sensor_telemetry_sample(&mut writer, &sample) {
            if let Ok(mut state) = telemetry_state.lock() {
                state.write_error = Some(format!("failed writing sensor telemetry: {err}"));
            }
            return;
        }
        if let Ok(mut state) = telemetry_state.lock() {
            state.samples_written = state.samples_written.saturating_add(1);
        }
    }
    if let Err(err) = writer.flush() {
        if let Ok(mut state) = telemetry_state.lock() {
            state.write_error = Some(format!("failed flushing sensor telemetry: {err}"));
        }
    }
}

pub fn sensor_telemetry_path(raw_path: &Path) -> Option<PathBuf> {
    let stem = raw_path.file_stem()?.to_string_lossy();
    let parent = raw_path.parent().unwrap_or_else(|| Path::new("."));
    Some(parent.join(format!("{stem}.sensor-monitoring.csv")))
}

pub(super) fn record_applied_configuration(
    state: &Mutex<Option<SensorMonitoringState>>,
    generation: u64,
) {
    let at = Instant::now();
    if let Ok(mut slot) = state.lock() {
        match slot.as_mut() {
            Some(existing) => {
                existing.applied_configuration_generation = generation;
                existing.at = at;
            }
            None => {
                *slot = Some(SensorMonitoringState {
                    values: SensorMonitoring::default(),
                    applied_configuration_generation: generation,
                    bias_configuration_generation: 0,
                    at,
                    error: None,
                });
            }
        }
    }
}

impl SensorMonitoringState {
    pub(super) fn from_values(
        values: SensorMonitoring,
        at: Instant,
        configuration_generation: u64,
    ) -> Self {
        let bias_configuration_generation = if values.biases.is_some() {
            configuration_generation
        } else {
            0
        };
        Self {
            values,
            applied_configuration_generation: configuration_generation,
            bias_configuration_generation,
            at,
            error: None,
        }
    }

    pub(super) fn merge_values(
        &mut self,
        values: SensorMonitoring,
        at: Instant,
        configuration_generation: u64,
    ) {
        if values.biases.is_some() {
            self.bias_configuration_generation = configuration_generation;
        }
        merge_monitoring_values(&mut self.values, values);
        self.at = at;
        self.error = None;
    }

    pub(super) fn clear_values(&mut self, at: Option<Instant>) {
        self.values = SensorMonitoring::default();
        self.error = None;
        if let Some(at) = at {
            self.at = at;
        }
    }

    pub(super) fn snapshot_at(&self, now: Instant) -> SensorMonitoringSnapshot {
        SensorMonitoringSnapshot {
            values: self.values.clone(),
            applied_configuration_generation: self.applied_configuration_generation,
            bias_configuration_generation: self.bias_configuration_generation,
            age_s: now.saturating_duration_since(self.at).as_secs_f64(),
            error: self.error.clone(),
        }
    }
}

/// Re-reads the sensor monitoring block when a consumer is asking for it and
/// the previous reading has aged out. The caller chooses the camera-control
/// thread or decoded batch boundary at which reader access is valid.
pub(super) fn poll_sensor_monitoring(
    camera: &mut dyn EventCamera,
    needed: &AtomicBool,
    state: &Mutex<Option<SensorMonitoringState>>,
    last_poll: &mut Option<Instant>,
    configuration_generation: u64,
) {
    poll_sensor_monitoring_with(
        |selection| camera.read_monitoring_selected(selection),
        needed,
        state,
        last_poll,
        configuration_generation,
    );
}

pub(super) fn poll_sensor_monitoring_with(
    mut read_monitoring: impl FnMut(SensorMonitoringSelection) -> Result<SensorMonitoring>,
    needed: &AtomicBool,
    state: &Mutex<Option<SensorMonitoringState>>,
    last_poll: &mut Option<Instant>,
    configuration_generation: u64,
) {
    if !needed.load(Ordering::Relaxed) {
        // Drop the stale reading so a reopened panel never shows values from
        // before it was closed as if they were current.
        if last_poll.take().is_some() {
            if let Ok(mut slot) = state.lock() {
                if let Some(existing) = slot.as_mut() {
                    existing.clear_values(None);
                }
            }
        }
        return;
    }

    let now = Instant::now();
    if matches!(*last_poll, Some(at) if now.saturating_duration_since(at) < SENSOR_MONITORING_INTERVAL)
    {
        return;
    }
    *last_poll = Some(now);

    let result = read_monitoring(SensorMonitoringSelection::ALL);
    if let Ok(mut slot) = state.lock() {
        match result {
            // Empty readbacks carry no sensor values, but the independently
            // acknowledged configuration generation must remain available.
            Ok(values) if values.is_empty() => match slot.as_mut() {
                Some(existing) => existing.clear_values(Some(Instant::now())),
                None => {
                    *slot = Some(SensorMonitoringState::from_values(
                        values,
                        Instant::now(),
                        configuration_generation,
                    ));
                }
            },
            Ok(values) => {
                *slot = Some(SensorMonitoringState::from_values(
                    values,
                    Instant::now(),
                    configuration_generation,
                ));
            }
            Err(err) => {
                let message = err.to_string();
                match slot.as_mut() {
                    // Keep the last good values visible, but mark them stale by
                    // leaving `at` alone so the age keeps growing.
                    Some(existing) => existing.error = Some(message),
                    None => {
                        *slot = Some(SensorMonitoringState {
                            values: SensorMonitoring::default(),
                            applied_configuration_generation: configuration_generation,
                            bias_configuration_generation: 0,
                            at: Instant::now(),
                            error: Some(message),
                        })
                    }
                }
            }
        }
    }
}

pub(super) fn poll_sensor_telemetry(
    camera: &mut dyn EventCamera,
    schedule: &mut SensorTelemetrySchedule,
    stats: &Mutex<PipelineStatsInner>,
    monitoring_state: &Mutex<Option<SensorMonitoringState>>,
    sample_tx: &Sender<SensorTelemetrySample>,
    telemetry_state: &Mutex<SensorTelemetrySnapshot>,
    configuration_generation: u64,
) {
    poll_sensor_telemetry_with(
        |selection| camera.read_monitoring_selected(selection),
        schedule,
        stats,
        monitoring_state,
        sample_tx,
        telemetry_state,
        configuration_generation,
    );
}

pub(super) fn poll_sensor_telemetry_with(
    mut read_monitoring: impl FnMut(SensorMonitoringSelection) -> Result<SensorMonitoring>,
    schedule: &mut SensorTelemetrySchedule,
    stats: &Mutex<PipelineStatsInner>,
    monitoring_state: &Mutex<Option<SensorMonitoringState>>,
    sample_tx: &Sender<SensorTelemetrySample>,
    telemetry_state: &Mutex<SensorTelemetrySnapshot>,
    configuration_generation: u64,
) {
    let now = Instant::now();
    let Some((sample_id, poll_kind, selection)) = schedule.due(now) else {
        return;
    };
    let (host_elapsed_start_us, raw_data_offset_before_bytes) = stats
        .lock()
        .map(|stats| stats.recording_anchor(now))
        .unwrap_or_default();

    let result = read_monitoring(selection);
    let completed = Instant::now();
    let (host_elapsed_end_us, raw_data_offset_after_bytes) = stats
        .lock()
        .map(|stats| stats.recording_anchor(completed))
        .unwrap_or_default();

    let (values, status, error) = match result {
        Ok(values) if values.is_empty() => {
            if let Ok(mut slot) = monitoring_state.lock() {
                match slot.as_mut() {
                    Some(existing) => existing.clear_values(Some(completed)),
                    None => {
                        *slot = Some(SensorMonitoringState::from_values(
                            values.clone(),
                            completed,
                            configuration_generation,
                        ));
                    }
                }
            }
            (
                values,
                "unsupported",
                Some("no requested monitoring value available".to_owned()),
            )
        }
        Ok(values) => {
            if let Ok(mut slot) = monitoring_state.lock() {
                match slot.as_mut() {
                    Some(existing) => {
                        existing.merge_values(values.clone(), completed, configuration_generation)
                    }
                    None => {
                        *slot = Some(SensorMonitoringState::from_values(
                            values.clone(),
                            completed,
                            configuration_generation,
                        ));
                    }
                }
            }
            (values, "valid", None)
        }
        Err(err) => {
            let message = err.to_string();
            if let Ok(mut state) = telemetry_state.lock() {
                state.read_errors = state.read_errors.saturating_add(1);
            }
            if let Ok(mut slot) = monitoring_state.lock() {
                match slot.as_mut() {
                    Some(existing) => existing.error = Some(message.clone()),
                    None => {
                        *slot = Some(SensorMonitoringState {
                            values: SensorMonitoring::default(),
                            applied_configuration_generation: configuration_generation,
                            bias_configuration_generation: 0,
                            at: completed,
                            error: Some(message.clone()),
                        });
                    }
                }
            }
            (SensorMonitoring::default(), "error", Some(message))
        }
    };

    let sample = SensorTelemetrySample {
        sample_id,
        poll_kind,
        host_elapsed_start_us,
        host_elapsed_end_us,
        raw_data_offset_before_bytes,
        raw_data_offset_after_bytes,
        values,
        status,
        error,
    };
    if sample_tx.try_send(sample).is_err() {
        if let Ok(mut state) = telemetry_state.lock() {
            state.samples_dropped = state.samples_dropped.saturating_add(1);
        }
    }
}
