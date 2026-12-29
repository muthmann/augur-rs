use std::{collections::VecDeque, path::Path};

use super::{decoder::*, event_source::*, stats::*, stream_loop::*, telemetry::*, *};
use crate::camera::{
    BiasCodes, BiasReadback, CameraCapabilities, CameraDescriptor, CameraStream, DeviceInfo,
    EventCamera, OpenedCamera, SensorMonitoring, SensorMonitoringSelection,
};
use crate::metadata::{RecordingMetadata, RecordingSidecar};
use augur_event_types::{CompactEvent, ExternalTriggerEvent, SensorGeometry};

#[test]
fn sensor_telemetry_companion_path_keeps_the_raw_stem() {
    assert_eq!(
        sensor_telemetry_path(Path::new("/tmp/experiment.v2.raw")),
        Some(PathBuf::from("/tmp/experiment.v2.sensor-monitoring.csv"))
    );
}

#[test]
fn sensor_telemetry_schedule_uses_field_specific_rates_without_catch_up() {
    let started = Instant::now();
    let mut schedule = SensorTelemetrySchedule::new(
        SensorTelemetryOptions {
            illumination_interval: Duration::from_millis(667),
            slow_interval: Duration::from_secs(5),
        },
        started,
    );

    let (_, _, initial) = schedule.due(started).expect("initial sample");
    assert!(initial.illumination);
    assert!(initial.temperature);
    assert!(initial.pixel_dead_time);
    assert!(initial.biases);
    assert!(schedule.due(started + Duration::from_millis(666)).is_none());

    let (_, kind, fast) = schedule
        .due(started + Duration::from_millis(667))
        .expect("illumination sample");
    assert_eq!(kind, "illumination");
    assert_eq!(fast, SensorMonitoringSelection::ILLUMINATION);

    let (_, kind, delayed) = schedule
        .due(started + Duration::from_secs(10))
        .expect("one delayed combined sample");
    assert_eq!(kind, "illumination+slow");
    assert!(delayed.illumination);
    assert!(delayed.temperature);
    assert!(delayed.pixel_dead_time);
    assert!(
        schedule.due(started + Duration::from_secs(10)).is_none(),
        "a delayed poll must not trigger a catch-up burst"
    );
}

#[test]
fn sensor_telemetry_csv_exposes_poll_and_raw_offset_brackets() {
    let mut csv = Vec::new();
    write_sensor_telemetry_sample(
        &mut csv,
        &SensorTelemetrySample {
            sample_id: 4,
            poll_kind: "illumination",
            host_elapsed_start_us: 1_000,
            host_elapsed_end_us: 1_025,
            raw_data_offset_before_bytes: 65_536,
            raw_data_offset_after_bytes: 131_072,
            values: SensorMonitoring {
                illumination_lux: Some(12.5),
                ..SensorMonitoring::default()
            },
            status: "valid",
            error: None,
        },
    )
    .expect("sample serializes");
    let csv = String::from_utf8(csv).expect("CSV is UTF-8");
    assert_eq!(
        csv,
        "1,4,illumination,1000,1025,65536,131072,12.5,,,,,,,,valid,\n"
    );
}

#[test]
fn recording_writer_refuses_to_overwrite_existing_file() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("system clock is valid")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("augur-create-new-{nanos}.raw"));
    std::fs::write(&path, b"keep").expect("collision fixture is written");

    prepare_output_writer(&path, false, 1, 1, 1024, None)
        .expect_err("existing recording target must not be overwritten");
    assert_eq!(std::fs::read(&path).expect("fixture remains"), b"keep");

    let _ = std::fs::remove_file(path);
}

#[derive(Default)]
struct TimeoutCamera;

impl EventCamera for TimeoutCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for TimeoutCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("idle test camera".into()))
    }
}

struct StopFailureCamera;

impl EventCamera for StopFailureCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Err(CameraError::Transport("stop transport timed out".into()))
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for StopFailureCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("idle test camera".into()))
    }
}

#[test]
fn shutdown_reports_camera_stop_failure_after_workers_join() {
    let controller = spawn_pipeline(
        StopFailureCamera,
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline starts");

    let error = controller.shutdown().expect_err("camera stop failed");
    assert!(error.to_string().contains("stop transport timed out"));
}

#[test]
fn telemetry_rejects_inline_camera_without_leaving_output_files() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("system clock is valid")
        .as_nanos();
    let raw_path = std::env::temp_dir().join(format!("augur-telemetry-inline-{nanos}.raw"));
    let telemetry_path = sensor_telemetry_path(&raw_path).expect("companion path");
    let config_path = recording_config_path(&raw_path).expect("config path");
    let mut options = PipelineOptions::new(&raw_path);
    options.sensor_telemetry = Some(SensorTelemetryOptions::default());

    let error = match spawn_pipeline(
        TimeoutCamera,
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        options,
    ) {
        Ok(controller) => {
            let _ = controller.shutdown();
            panic!("inline camera cannot safely record control telemetry");
        }
        Err(error) => error,
    };
    assert!(error.to_string().contains("independent control thread"));
    assert!(!raw_path.exists());
    assert!(!telemetry_path.exists());
    assert!(!config_path.exists());
}

struct FiniteBatchReader {
    batches: VecDeque<EventBatch>,
}

impl EventBatchReader for FiniteBatchReader {
    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        let Some(batch) = self.batches.pop_front() else {
            return Ok(false);
        };
        *out = batch;
        Ok(true)
    }
}

fn decoded_recording_path(extension: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("system clock is valid")
        .as_nanos();
    static NEXT_PATH_ID: AtomicU64 = AtomicU64::new(0);
    let path_id = NEXT_PATH_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "augur-decoded-recording-{}-{nanos}-{path_id}.{extension}",
        std::process::id()
    ))
}

#[test]
fn decoded_recording_setup_rejects_collisions_without_removing_existing_files() {
    let try_start = |path: &Path, telemetry: bool| {
        let mut options = PipelineOptions::new(path);
        options.sensor_telemetry = telemetry.then_some(SensorTelemetryOptions::default());
        spawn_batch_pipeline(
            FiniteBatchReader {
                batches: VecDeque::new(),
            },
            CameraConfig::default(),
            options,
        )
    };

    let raw_path = decoded_recording_path("raw");
    let raw_sidecar = recording_config_path(&raw_path).unwrap();
    let err = match try_start(&raw_path, false) {
        Ok(controller) => {
            let _ = controller.shutdown();
            panic!("decoded .raw output must be rejected");
        }
        Err(err) => err,
    };
    assert!(err.to_string().contains("cannot write .raw"));
    assert!(!raw_path.exists());
    assert!(!raw_sidecar.exists());

    let existing_output = decoded_recording_path("es");
    let existing_output_sidecar = recording_config_path(&existing_output).unwrap();
    std::fs::write(&existing_output, b"keep event output").unwrap();
    assert!(try_start(&existing_output, false).is_err());
    assert_eq!(
        std::fs::read(&existing_output).unwrap(),
        b"keep event output"
    );
    assert!(!existing_output_sidecar.exists());
    std::fs::remove_file(existing_output).unwrap();

    let sidecar_collision = decoded_recording_path("es");
    let existing_sidecar = recording_config_path(&sidecar_collision).unwrap();
    std::fs::write(&existing_sidecar, b"keep sidecar").unwrap();
    assert!(try_start(&sidecar_collision, false).is_err());
    assert!(!sidecar_collision.exists());
    assert_eq!(std::fs::read(&existing_sidecar).unwrap(), b"keep sidecar");
    std::fs::remove_file(existing_sidecar).unwrap();

    let telemetry_collision = decoded_recording_path("dat");
    let existing_telemetry = sensor_telemetry_path(&telemetry_collision).unwrap();
    let telemetry_sidecar = recording_config_path(&telemetry_collision).unwrap();
    std::fs::write(&existing_telemetry, b"keep telemetry").unwrap();
    assert!(try_start(&telemetry_collision, true).is_err());
    assert!(!telemetry_collision.exists());
    assert!(!telemetry_sidecar.exists());
    assert_eq!(
        std::fs::read(&existing_telemetry).unwrap(),
        b"keep telemetry"
    );
    std::fs::remove_file(existing_telemetry).unwrap();
}

#[test]
fn batch_pipeline_records_es_and_dat_with_sidecars_and_round_trips_events() {
    let expected = vec![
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
            timestamp: 1_100,
            polarity: false,
        },
    ];

    for extension in ["es", "dat"] {
        let path = decoded_recording_path(extension);
        let sidecar_path = recording_config_path(&path).expect("sidecar path");
        let reader = FiniteBatchReader {
            batches: VecDeque::from([
                EventBatch {
                    events: expected[..2]
                        .iter()
                        .map(|event| CompactEvent::from(*event))
                        .collect(),
                    triggers: Vec::new(),
                },
                EventBatch {
                    events: expected[2..]
                        .iter()
                        .map(|event| CompactEvent::from(*event))
                        .collect(),
                    triggers: Vec::new(),
                },
            ]),
        };
        let mut options = PipelineOptions::for_recording(&path, SensorGeometry::new(64, 48));
        options.disk_writer_buffer_bytes = 1;
        let initial_config = CameraConfig {
            roi: crate::config::RoiConfig::full_frame_for(64, 48),
            global: crate::config::GlobalSettingsConfig {
                sensor_width: 64,
                sensor_height: 48,
                ..crate::config::GlobalSettingsConfig::default()
            },
            ..CameraConfig::default()
        };
        let controller = spawn_batch_pipeline(reader, initial_config, options)
            .expect("decoded recording starts");
        let deadline = Instant::now() + Duration::from_secs(2);
        while controller.stats_snapshot().events_total < expected.len() as u64 {
            assert!(Instant::now() < deadline, "decoded batches were not read");
            std::thread::sleep(Duration::from_millis(2));
        }
        let stats = controller
            .shutdown_with_stats()
            .expect("decoded recording shuts down");

        let (recorded, width, height) = match extension {
            "es" => crate::formats::es::parse_es(&path, &AtomicBool::new(false)),
            "dat" => crate::formats::dat::parse_dat(&path, &AtomicBool::new(false)),
            _ => unreachable!(),
        }
        .expect("recorded events can be parsed");
        assert_eq!((width, height), (64, 48));
        assert_eq!(recorded, expected, "round-trip format: {extension}");
        assert_eq!(stats.events_total, expected.len() as u64);
        assert_eq!(stats.recording_duration_us, Some(1_100));
        assert_eq!(
            stats.bytes_total,
            if extension == "es" { 31 } else { 40 },
            "encoded payload bytes: {extension}"
        );

        let sidecar: RecordingSidecar =
            toml::from_str(&std::fs::read_to_string(&sidecar_path).expect("sidecar can be read"))
                .expect("sidecar can be parsed");
        assert_eq!(sidecar.metadata.total_events, Some(5));
        assert_eq!(sidecar.metadata.recording_duration_us, Some(1_100));

        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(sidecar_path).unwrap();
    }
}

struct CompletingBatchReader {
    delivered: bool,
    stopped: Arc<AtomicBool>,
}

impl EventBatchReader for CompletingBatchReader {
    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        out.clear();
        if self.delivered {
            return Ok(false);
        }
        self.delivered = true;
        out.events.push(CompactEvent::new(2, 3, 125, 1));
        Ok(true)
    }

    fn stop(&mut self) -> Result<()> {
        self.stopped.store(true, Ordering::Relaxed);
        Ok(())
    }
}

#[test]
fn finite_batch_reader_delivers_final_events_then_publishes_natural_completion() {
    let path = decoded_recording_path("es");
    let sidecar_path = recording_config_path(&path).expect("sidecar path");
    let reader_stopped = Arc::new(AtomicBool::new(false));
    let controller = spawn_batch_pipeline(
        CompletingBatchReader {
            delivered: false,
            stopped: Arc::clone(&reader_stopped),
        },
        CameraConfig::default(),
        PipelineOptions::for_recording(&path, SensorGeometry::new(640, 480)),
    )
    .expect("finite decoded recording starts");

    let deadline = Instant::now() + Duration::from_secs(2);
    while !controller.is_stopped() {
        assert!(
            Instant::now() < deadline,
            "natural decoded EOF did not complete the controller"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(reader_stopped.load(Ordering::Relaxed));
    let stats = controller
        .shutdown_with_stats()
        .expect("an already-completed recording finalizes normally");
    assert_eq!(stats.events_total, 1);
    assert_eq!(stats.recording_duration_us, Some(0));

    let (recorded, _, _) = crate::formats::es::parse_es(&path, &AtomicBool::new(false))
        .expect("final event was flushed before completion");
    assert_eq!(
        recorded,
        vec![CdEvent {
            x: 2,
            y: 3,
            timestamp: 125,
            polarity: true,
        }]
    );
    let sidecar: RecordingSidecar =
        toml::from_str(&std::fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(sidecar.metadata.total_events, Some(1));
    assert_eq!(
        sidecar.metadata.driver_packets_dropped, None,
        "a driver without a loss count must not be recorded as lossless"
    );
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(sidecar_path).unwrap();
}

struct LossyTriggerReader {
    batches: VecDeque<EventBatch>,
}

impl EventBatchReader for LossyTriggerReader {
    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        let Some(batch) = self.batches.pop_front() else {
            return Ok(false);
        };
        *out = batch;
        Ok(true)
    }

    fn dropped_packets(&mut self) -> Option<u64> {
        Some(3)
    }
}

#[test]
fn decoded_recording_reports_driver_loss_and_triggers_it_cannot_store() {
    let path = decoded_recording_path("es");
    let sidecar_path = recording_config_path(&path).expect("sidecar path");
    let batches = [100, 200]
        .into_iter()
        .map(|timestamp| EventBatch {
            events: vec![CompactEvent::new(1, 1, timestamp, 1)],
            triggers: vec![ExternalTriggerEvent::new(timestamp, 0, true)],
        })
        .collect();
    let controller = spawn_batch_pipeline(
        LossyTriggerReader { batches },
        CameraConfig::default(),
        PipelineOptions::for_recording(&path, SensorGeometry::new(640, 480)),
    )
    .expect("decoded recording starts");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !controller.is_stopped() {
        assert!(Instant::now() < deadline, "finite reader did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    let stats = controller.shutdown_with_stats().expect("clean shutdown");
    assert_eq!(stats.source_packets_dropped, Some(3));
    assert_eq!(stats.triggers_not_recorded, 2);
    assert!(stats.recording_may_have_gaps());
    let warnings = stats.recording_warnings().join("\n");
    assert!(warnings.contains("lost 3 packet"), "{warnings}");
    assert!(warnings.contains("2 trigger edge"), "{warnings}");

    let sidecar: RecordingSidecar =
        toml::from_str(&std::fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(sidecar.metadata.driver_packets_dropped, Some(3));
    assert_eq!(sidecar.metadata.triggers_not_recorded, Some(2));
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(sidecar_path).unwrap();
}

#[test]
fn timestamp_regressions_do_not_zero_the_final_sidecar_duration() {
    let path = decoded_recording_path("es");
    let sidecar_path = recording_config_path(&path).expect("sidecar path");
    let batches = [0, 1_000, 500]
        .into_iter()
        .map(|timestamp| EventBatch {
            events: vec![CompactEvent::new(1, 1, timestamp, 1)],
            triggers: Vec::new(),
        })
        .collect();
    let controller = spawn_batch_pipeline(
        FiniteBatchReader { batches },
        CameraConfig::default(),
        PipelineOptions::for_recording(&path, SensorGeometry::new(640, 480)),
    )
    .expect("decoded recording starts");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !controller.is_stopped() {
        assert!(Instant::now() < deadline, "finite reader did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    let stats = controller.shutdown_with_stats().unwrap();
    assert_eq!(stats.recording_duration_us, Some(1_000));
    let sidecar: RecordingSidecar =
        toml::from_str(&std::fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(sidecar.metadata.recording_duration_us, Some(1_000));
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(sidecar_path).unwrap();
}

struct MonitoringBatchReader {
    diff_on: i32,
}

impl EventBatchReader for MonitoringBatchReader {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        self.diff_on = config.biases.diff_on;
        Ok(())
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        Ok(SensorMonitoring {
            biases: Some(BiasReadback {
                current: BiasCodes {
                    diff_on: (100 + self.diff_on) as u8,
                    ..BiasCodes::default()
                },
                factory_default: BiasCodes {
                    diff_on: 100,
                    ..BiasCodes::default()
                },
                ..BiasReadback::default()
            }),
            ..SensorMonitoring::default()
        })
    }

    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        out.clear();
        std::thread::sleep(Duration::from_millis(2));
        Err(CameraError::Timeout("waiting for settings".into()))
    }
}

#[test]
fn batch_pipeline_applies_tracked_settings_and_publishes_monitoring_generation() {
    let controller = spawn_batch_pipeline(
        MonitoringBatchReader { diff_on: 0 },
        CameraConfig::default(),
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("batch preview starts");
    controller
        .sensor_monitoring_needed
        .store(true, Ordering::Relaxed);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if controller.sensor_monitoring().is_some_and(|snapshot| {
            snapshot
                .values
                .biases
                .is_some_and(|biases| biases.current.diff_on == 100)
                && snapshot.bias_configuration_generation == 0
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "initial monitoring was not published"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let mut updated = CameraConfig::default();
    updated.biases.diff_on = 7;
    let generation = controller
        .try_apply_settings(updated)
        .expect("tracked settings can be queued");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if controller.sensor_monitoring().is_some_and(|snapshot| {
            snapshot
                .values
                .biases
                .is_some_and(|biases| biases.current.diff_on == 107)
                && snapshot.bias_configuration_generation == generation
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "updated monitoring was not published"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(generation, 1);
    controller.shutdown().expect("batch preview shuts down");
}

struct NoBiasConfigurationReader {
    monitoring: SensorMonitoring,
    applied_rois: Arc<Mutex<Vec<crate::config::RoiConfig>>>,
}

impl EventBatchReader for NoBiasConfigurationReader {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        config.validate(64, 48)?;
        self.applied_rois.lock().unwrap().push(config.roi);
        Ok(())
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        Ok(self.monitoring.clone())
    }

    fn read_batch(&mut self, _out: &mut EventBatch) -> Result<bool> {
        std::thread::sleep(Duration::from_millis(2));
        Err(CameraError::Timeout("waiting for configuration".into()))
    }
}

fn wait_for_applied_generation(
    controller: &PipelineController,
    generation: u64,
    require_values: bool,
) -> SensorMonitoringSnapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(snapshot) = controller.sensor_monitoring() {
            if snapshot.applied_configuration_generation == generation
                && (!require_values || !snapshot.values.is_empty())
            {
                return snapshot;
            }
        }
        assert!(
            Instant::now() < deadline,
            "configuration generation {generation} was not acknowledged"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn assert_no_bias_roi_configuration_and_restore(monitoring: SensorMonitoring) {
    let applied_rois = Arc::new(Mutex::new(Vec::new()));
    let camera = OpenedCamera {
        descriptor: CameraDescriptor {
            driver_id: "no-bias-test".into(),
            display_name: "No-bias test".into(),
            device_id: "roi-only".into(),
            info: DeviceInfo::default(),
            capabilities: CameraCapabilities {
                geometry: SensorGeometry::new(64, 48),
                supports_roi: true,
                ..CameraCapabilities::generic_unknown(SensorGeometry::new(64, 48))
            },
        },
        stream: CameraStream::DecodedBatches {
            reader: Box::new(NoBiasConfigurationReader {
                monitoring: monitoring.clone(),
                applied_rois: Arc::clone(&applied_rois),
            }),
            geometry: SensorGeometry::new(64, 48),
        },
    };
    let full_frame = crate::config::RoiConfig::full_frame_for(64, 48);
    let initial_config = CameraConfig {
        roi: full_frame,
        global: crate::config::GlobalSettingsConfig {
            sensor_width: 64,
            sensor_height: 48,
            ..crate::config::GlobalSettingsConfig::default()
        },
        ..CameraConfig::default()
    };
    let controller = camera
        .spawn_pipeline(
            initial_config.clone(),
            PipelineOptions::preview_only(64, 48),
        )
        .expect("decoded no-bias pipeline starts");
    controller
        .sensor_monitoring_needed
        .store(true, Ordering::Relaxed);

    let initial = wait_for_applied_generation(&controller, 0, !monitoring.is_empty());
    assert_eq!(initial.bias_configuration_generation, 0);
    assert!(initial.values.biases.is_none());
    assert!(initial.age_s.is_finite());

    let mut narrowed = initial_config.clone();
    narrowed.roi = crate::config::RoiConfig {
        x: 4,
        y: 3,
        width: 16,
        height: 12,
    };
    let narrowed_generation = controller.try_apply_settings(narrowed.clone()).unwrap();
    let acknowledged = wait_for_applied_generation(&controller, narrowed_generation, false);
    assert_eq!(acknowledged.applied_configuration_generation, 1);
    assert_eq!(acknowledged.bias_configuration_generation, 0);
    assert!(acknowledged.values.biases.is_none());
    assert_eq!(applied_rois.lock().unwrap().last(), Some(&narrowed.roi));

    let restored_generation = controller.try_apply_settings(initial_config).unwrap();
    let restored = wait_for_applied_generation(&controller, restored_generation, false);
    assert_eq!(restored.applied_configuration_generation, 2);
    assert_eq!(restored.bias_configuration_generation, 0);
    assert!(restored.values.biases.is_none());
    assert_eq!(applied_rois.lock().unwrap().last(), Some(&full_frame));
    controller.shutdown().unwrap();
}

#[test]
fn decoded_no_bias_roi_configuration_and_restore_acknowledge_empty_monitoring() {
    assert_no_bias_roi_configuration_and_restore(SensorMonitoring::default());
}

#[test]
fn decoded_no_bias_roi_configuration_and_restore_acknowledge_other_monitoring() {
    assert_no_bias_roi_configuration_and_restore(SensorMonitoring {
        temperature_c: Some(21.5),
        illumination_lux: Some(42.0),
        ..SensorMonitoring::default()
    });
}

struct InlineNoBiasCamera {
    applied_rois: Arc<Mutex<Vec<crate::config::RoiConfig>>>,
}

impl EventCamera for InlineNoBiasCamera {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        config.validate(64, 48)?;
        self.applied_rois.lock().unwrap().push(config.roi);
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for InlineNoBiasCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        std::thread::sleep(Duration::from_millis(2));
        Err(CameraError::Timeout(
            "waiting for inline configuration".into(),
        ))
    }
}

#[test]
fn inline_native_no_bias_configuration_acknowledges_initial_tracked_and_legacy_updates() {
    let applied_rois = Arc::new(Mutex::new(Vec::new()));
    let full_frame = crate::config::RoiConfig::full_frame_for(64, 48);
    let initial_config = CameraConfig {
        roi: full_frame,
        global: crate::config::GlobalSettingsConfig {
            sensor_width: 64,
            sensor_height: 48,
            ..crate::config::GlobalSettingsConfig::default()
        },
        ..CameraConfig::default()
    };
    let controller = spawn_pipeline(
        InlineNoBiasCamera {
            applied_rois: Arc::clone(&applied_rois),
        },
        Evt3CorePreviewDecoder::default(),
        initial_config.clone(),
        PipelineOptions::preview_only(64, 48),
    )
    .expect("inline native no-bias pipeline starts");

    let initial = wait_for_applied_generation(&controller, 0, false);
    assert!(initial.values.is_empty());
    assert_eq!(initial.bias_configuration_generation, 0);
    assert!(initial.age_s.is_finite());

    let mut narrowed = initial_config.clone();
    narrowed.roi = crate::config::RoiConfig {
        x: 4,
        y: 3,
        width: 16,
        height: 12,
    };
    let tracked_generation = controller.try_apply_settings(narrowed.clone()).unwrap();
    let tracked = wait_for_applied_generation(&controller, tracked_generation, false);
    assert!(tracked.values.is_empty());
    assert_eq!(tracked.bias_configuration_generation, 0);
    assert_eq!(applied_rois.lock().unwrap().last(), Some(&narrowed.roi));

    controller.settings_tx.send(initial_config).unwrap();
    let legacy = wait_for_applied_generation(&controller, tracked_generation + 1, false);
    assert!(legacy.values.is_empty());
    assert_eq!(legacy.bias_configuration_generation, 0);
    assert_eq!(applied_rois.lock().unwrap().last(), Some(&full_frame));
    controller.shutdown().unwrap();
}

#[test]
fn batch_pipeline_records_sensor_telemetry_and_finalizes_companion_metadata() {
    let path = decoded_recording_path("dat");
    let telemetry_path = sensor_telemetry_path(&path).expect("telemetry path");
    let sidecar_path = recording_config_path(&path).expect("sidecar path");
    let mut options = PipelineOptions::new(&path);
    options.sensor_telemetry = Some(SensorTelemetryOptions::default());
    let controller = spawn_batch_pipeline(
        MonitoringBatchReader { diff_on: 0 },
        CameraConfig::default(),
        options,
    )
    .expect("batch telemetry recording starts");

    let deadline = Instant::now() + Duration::from_secs(2);
    while controller.sensor_telemetry().samples_written == 0 {
        assert!(
            Instant::now() < deadline,
            "telemetry sample was not written"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    controller.shutdown().expect("telemetry recording stops");

    let csv = std::fs::read_to_string(&telemetry_path).expect("telemetry CSV can be read");
    assert!(csv.lines().count() >= 2, "CSV contains a sample: {csv}");
    assert!(csv.contains("illumination+slow+biases"));
    let sidecar: RecordingSidecar =
        toml::from_str(&std::fs::read_to_string(&sidecar_path).expect("sidecar can be read"))
            .expect("sidecar can be parsed");
    assert_eq!(
        sidecar
            .metadata
            .extra
            .get("sensor_monitoring_file")
            .map(String::as_str),
        telemetry_path.file_name().and_then(|name| name.to_str())
    );
    assert!(sidecar
        .metadata
        .extra
        .get("sensor_monitoring_samples_written")
        .is_some_and(|count| count.parse::<u64>().is_ok_and(|count| count >= 1)));

    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(telemetry_path).unwrap();
    std::fs::remove_file(sidecar_path).unwrap();
}

struct ScriptedPacketCamera {
    packets: Vec<Vec<u8>>,
    next_packet: usize,
    release_after_first: Option<Arc<AtomicBool>>,
}

impl EventCamera for ScriptedPacketCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for ScriptedPacketCamera {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.next_packet >= self.packets.len() {
            return Err(CameraError::Eof);
        }
        if self.next_packet > 0
            && self
                .release_after_first
                .as_ref()
                .is_some_and(|gate| !gate.load(Ordering::Relaxed))
        {
            return Err(CameraError::Timeout("waiting for test gate".into()));
        }

        let packet = &self.packets[self.next_packet];
        buf[..packet.len()].copy_from_slice(packet);
        self.next_packet += 1;
        Ok(packet.len())
    }
}

struct TaggedEventDecoder {
    tagged_events: Vec<(u8, Vec<CdEvent>)>,
}

impl TaggedEventDecoder {
    fn new(tagged_events: Vec<(u8, Vec<CdEvent>)>) -> Self {
        Self { tagged_events }
    }
}

impl PreviewDecoder for TaggedEventDecoder {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()> {
        out.clear();
        let Some(tag) = bytes.first().copied() else {
            return Ok(());
        };
        if let Some((_, events)) = self
            .tagged_events
            .iter()
            .find(|(candidate, _)| *candidate == tag)
        {
            out.extend_from_slice(events);
        }
        Ok(())
    }
}

fn recv_preview_frame(controller: &PipelineController) -> PreviewFrame {
    controller
        .frame_rx
        .recv_timeout(Duration::from_secs(20))
        .expect("preview frame must arrive")
}

fn test_event(timestamp: u64, x: u16) -> CdEvent {
    CdEvent {
        x,
        y: 0,
        timestamp,
        polarity: true,
    }
}

fn words_to_bytes(words: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 2);
    for &w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

fn test_stats(start: Instant) -> PipelineStatsInner {
    PipelineStatsInner {
        started: start,
        raw_pool_starvation_events: 0,
        raw_pool_starvation_us: 0,
        raw_pool_starvation_max_us: 0,
        stop_drain_packets: 0,
        source_packets_dropped: None,
        triggers_not_recorded: 0,
        events_outside_sensor: 0,
        events_moved_in_time: 0,
        tallied: false,
        recording_closed: false,
        disk_queue_capacity: 0,
        disk_write_max_us: 0,
        bytes_total: 0,
        events_total: 0,
        first_timestamp_us: None,
        last_timestamp_us: None,
        preview_packet_drops: 0,
        preview_packet_queue_high_water: 0,
        preview_frame_drops: 0,
        preview_frame_queue_high_water: 0,
        disk_queue_high_water: 0,
        disk_send_wait_us: 0,
        disk_write_us: 0,
        disk_write_timings_us: VecDeque::with_capacity(DISK_WRITE_TIMING_CAPACITY),
        preview_packets_processed: 0,
        preview_frames_emitted: 0,
        preview_decode_us: 0,
        preview_accumulate_us: 0,
        preview_raw_event_copy_us: 0,
        preview_frame_send_us: 0,
        triggers_total: 0,
        triggers_dropped: 0,
        last_trigger_at: None,
        recent_samples: VecDeque::new(),
    }
}

#[test]
fn recording_duration_uses_the_global_timestamp_high_water() {
    let start = Instant::now();
    let mut stats = test_stats(start);
    stats.record_event_timestamps(0, 0);
    stats.record_event_timestamps(900, 1_000);
    stats.record_event_timestamps(400, 500);

    assert_eq!(stats.last_timestamp_us, Some(1_000));
    assert_eq!(stats.snapshot_at(start).recording_duration_us, Some(1_000));
}

#[test]
fn trigger_counter_accumulates_edges_and_records_last_edge_age() {
    let start = Instant::now();
    let mut stats = test_stats(start);

    // No edges yet: count is zero and there is no "last edge" age.
    let snapshot = stats.snapshot_at(start);
    assert_eq!(snapshot.triggers_total, 0);
    assert_eq!(snapshot.last_trigger_age_s, None);

    // A zero-count call must not stamp a "last edge" time.
    stats.record_triggers(start + Duration::from_millis(10), 0);
    assert_eq!(stats.snapshot_at(start).triggers_total, 0);
    assert_eq!(stats.snapshot_at(start).last_trigger_age_s, None);

    // Rising + falling edges both count toward the decode-level total.
    stats.record_triggers(start + Duration::from_millis(100), 2);
    stats.record_triggers(start + Duration::from_millis(300), 3);

    let snapshot = stats.snapshot_at(start + Duration::from_millis(800));
    assert_eq!(snapshot.triggers_total, 5);
    // Age is measured from the most recent edge (300 ms) to now (800 ms).
    let age = snapshot.last_trigger_age_s.expect("an edge was recorded");
    assert!((age - 0.5).abs() < 1e-6, "unexpected age: {age}");
}

#[test]
fn pending_triggers_stay_bounded_when_no_cd_events_close_a_window() {
    let mut pending = Vec::new();
    let mut stats = test_stats(Instant::now());

    // Under the cap nothing is touched: these edges still annotate a frame.
    for timestamp_us in 0..1_000u64 {
        pending.push(ExternalTriggerEvent::new(timestamp_us, 0, true));
    }
    assert_eq!(bound_pending_triggers(&mut pending), 0);
    assert_eq!(pending.len(), 1_000);

    // A CD-free stream keeps appending; only the recent tail is kept.
    for timestamp_us in 1_000..(MAX_PENDING_TRIGGERS as u64 + 5_000) {
        pending.push(ExternalTriggerEvent::new(timestamp_us, 0, true));
    }
    let dropped = bound_pending_triggers(&mut pending);
    assert_eq!(dropped, 5_000);
    assert_eq!(pending.len(), MAX_PENDING_TRIGGERS);
    assert_eq!(
        pending.first().map(|trigger| trigger.timestamp_us),
        Some(5_000),
        "the oldest edges must be the ones dropped"
    );

    stats.record_dropped_triggers(dropped);
    assert_eq!(
        stats.snapshot_at(Instant::now()).triggers_dropped,
        5_000,
        "drops must be observable rather than silent"
    );
}

#[test]
fn decodes_single_addr_event_with_evt3_core_adapter() {
    let words = [
        (0x8 << 12) | 0x001,         // TIME_HIGH
        (0x6 << 12) | 0x002,         // TIME_LOW
        20,                          // ADDR_Y
        (0x2 << 12) | (1 << 11) | 9, // ADDR_X, pol=1
    ];
    let bytes = words_to_bytes(&words);
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    decoder
        .decode_bytes(&bytes, &mut events)
        .expect("decoder must succeed");

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].x, 9);
    assert_eq!(events[0].y, 20);
    assert!(events[0].polarity);
    assert_eq!(events[0].timestamp, (1_u64 << 12) | 2);
}

#[test]
fn decodes_vector_events_with_evt3_core_adapter() {
    let words = [
        (0x8 << 12) | 0x001,       // TIME_HIGH
        (0x6 << 12) | 0x010,       // TIME_LOW
        7,                         // ADDR_Y
        (0x3 << 12) | 100,         // VECT_BASE_X, pol=0
        (0x5 << 12) | 0b0000_0101, // VECT_8 -> x=100 and 102
    ];
    let bytes = words_to_bytes(&words);
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    decoder
        .decode_bytes(&bytes, &mut events)
        .expect("decoder must succeed");

    assert_eq!(events.len(), 2);
    assert_eq!(events[0].x, 100);
    assert_eq!(events[1].x, 102);
    assert_eq!(events[0].y, 7);
    assert_eq!(events[1].y, 7);
}

#[test]
fn handles_odd_chunk_boundaries_across_calls() {
    let words = [
        (0x8 << 12) | 0x001,
        (0x6 << 12) | 0x003,
        11,
        (0x2 << 12) | 5,
        (0x2 << 12) | (1 << 11) | 6,
    ];
    let bytes = words_to_bytes(&words);
    let split = bytes.len() - 1;
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    let mut all_events = Vec::new();

    decoder
        .decode_bytes(&bytes[..split], &mut events)
        .expect("first chunk must decode");
    all_events.extend(events.iter().copied());
    decoder
        .decode_bytes(&bytes[split..], &mut events)
        .expect("second chunk must decode");
    all_events.extend(events.iter().copied());
    decoder.finish_stream().expect("stream must finalize");

    assert_eq!(all_events.len(), 2);
    assert_eq!(all_events[0].x, 5);
    assert_eq!(all_events[1].x, 6);
    assert_eq!(all_events[0].y, 11);
    assert_eq!(all_events[1].y, 11);
    assert!(!all_events[0].polarity);
    assert!(all_events[1].polarity);
}

#[test]
fn preserves_evt3_timestamps_across_rollover() {
    let first_chunk =
        words_to_bytes(&[(0x8 << 12) | 0xFFF, (0x6 << 12) | 0xFF0, 8, (0x2 << 12) | 4]);
    let second_chunk = words_to_bytes(&[(0x8 << 12), (0x6 << 12) | 0x010, 8, (0x2 << 12) | 5]);
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    let mut all_events = Vec::new();

    decoder
        .decode_bytes(&first_chunk, &mut events)
        .expect("first chunk must decode");
    all_events.extend(events.iter().copied());
    decoder
        .decode_bytes(&second_chunk, &mut events)
        .expect("second chunk must decode");
    all_events.extend(events.iter().copied());

    assert_eq!(all_events.len(), 2);
    assert_eq!(
        all_events[0].timestamp,
        crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US - 16
    );
    assert_eq!(
        all_events[1].timestamp,
        crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US + 16
    );
}

#[test]
fn preserves_cd_and_trigger_timestamps_across_multiple_rollovers() {
    let period = crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US;
    let mut words = vec![0x8000, 8];
    let mut expected = Vec::new();
    for epoch in 0..=3 {
        words.extend([0x6001, 0x2001, 0xa001, 0x8fff, 0x6fff, 0x2002, 0xa000]);
        expected.extend([epoch * period + 1, (epoch + 1) * period - 1]);
        if epoch < 3 {
            words.push(0x8000);
        }
    }
    let bytes = words_to_bytes(&words);

    for packet_bytes in [1, 3, 14, 4095] {
        let mut decoder = Evt3CorePreviewDecoder::default();
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        let mut cd_timestamps = Vec::new();
        for packet in bytes.chunks(packet_bytes) {
            decoder.decode_bytes(packet, &mut events).unwrap();
            cd_timestamps.extend(events.iter().map(|event| event.timestamp));
            decoder.take_triggers(&mut triggers);
        }
        decoder.finish_stream().unwrap();

        assert_eq!(cd_timestamps, expected, "packet bytes: {packet_bytes}");
        assert_eq!(
            triggers
                .iter()
                .map(|trigger| trigger.timestamp_us)
                .collect::<Vec<_>>(),
            expected,
            "packet bytes: {packet_bytes}"
        );
    }
}

#[test]
fn preserves_delayed_first_cd_and_repeated_timestamps_after_multiple_rollovers() {
    let period = crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US;
    for wraps in 1..=3 {
        let mut words = vec![0x8000];
        for _ in 0..wraps {
            words.extend([0x8fff, 0x8000]);
        }
        words.extend([0x6020, 0x2001, 0x2002, 0xa001, 0x6021, 0x2003]);
        let bytes = words_to_bytes(&words);
        let first_timestamp = wraps * period + 32;

        for expected_start in [None, Some(wraps * period + 64)] {
            for packet_bytes in [1, 3, 7, 65_536] {
                let mut decoder = expected_start
                    .map(Evt3CorePreviewDecoder::with_expected_timestamp)
                    .unwrap_or_default();
                let mut events = Vec::new();
                let mut triggers = Vec::new();
                let mut cd_timestamps = Vec::new();
                for packet in bytes.chunks(packet_bytes) {
                    decoder.decode_bytes(packet, &mut events).unwrap();
                    cd_timestamps.extend(events.iter().map(|event| event.timestamp));
                    decoder.take_triggers(&mut triggers);
                }
                decoder.finish_stream().unwrap();

                assert_eq!(
                    cd_timestamps,
                    [first_timestamp, first_timestamp, first_timestamp + 1],
                    "wraps: {wraps}, expected: {expected_start:?}, packet bytes: {packet_bytes}"
                );
                assert_eq!(triggers.len(), 1);
                assert_eq!(triggers[0].timestamp_us, first_timestamp);
            }
        }
    }
}

#[test]
fn trigger_only_batches_retain_multiple_rollovers_before_the_first_cd_event() {
    let period = crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US;
    for offset in [0, 2 * period] {
        let mut decoder = Evt3CorePreviewDecoder::with_expected_timestamp(offset);
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        decoder
            .decode_bytes(&words_to_bytes(&[0x8000, 0x6001, 0xa001]), &mut events)
            .unwrap();
        assert!(events.is_empty());
        decoder.take_triggers(&mut triggers);
        for epoch in 1..=3 {
            decoder
                .decode_bytes(
                    &words_to_bytes(&[0x8fff, 0x8000, 0x6002, 0xa000]),
                    &mut events,
                )
                .unwrap();
            assert!(events.is_empty());
            decoder.take_triggers(&mut triggers);
            assert_eq!(
                triggers[epoch].timestamp_us,
                offset + epoch as u64 * period + 2
            );
        }
        decoder
            .decode_bytes(&words_to_bytes(&[0x6003, 0x2001]), &mut events)
            .unwrap();

        assert_eq!(triggers[0].timestamp_us, offset + 1);
        assert_eq!(events[0].timestamp, offset + 3 * period + 3);
    }
}

#[test]
fn anchors_a_seeded_batch_to_the_trigger_before_its_first_cd_event() {
    let period = crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US;
    let mut decoder = Evt3CorePreviewDecoder::with_expected_timestamp(period + 16);
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    // The trigger and CD event are more than one native period apart.
    // Their shared offset must be chosen from the earlier trigger.
    decoder
        .decode_bytes(
            &words_to_bytes(&[0x8000, 0x6010, 0xa001, 0x8fff, 0x8000, 0x6020, 0x2001]),
            &mut events,
        )
        .unwrap();
    decoder.take_triggers(&mut triggers);
    assert_eq!(triggers[0].timestamp_us, period + 16);
    assert_eq!(events[0].timestamp, 2 * period + 32);

    decoder
        .decode_bytes(&words_to_bytes(&[0x6021, 0x2002]), &mut events)
        .unwrap();
    assert_eq!(events[0].timestamp, 2 * period + 33);
}

#[test]
fn clamps_clock_regressions_independently_for_cd_and_trigger_events() {
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    decoder
        .decode_bytes(
            &words_to_bytes(&[
                0x8000, 0x6032, 0xa001, 0x6100, 0x2001, 0x6080, 0x2002, 0x6040, 0xa000, 0x6030,
                0xa001,
            ]),
            &mut events,
        )
        .unwrap();
    decoder.take_triggers(&mut triggers);

    assert_eq!(
        events
            .iter()
            .map(|event| event.timestamp)
            .collect::<Vec<_>>(),
        [256, 256]
    );
    assert_eq!(
        triggers
            .iter()
            .map(|trigger| trigger.timestamp_us)
            .collect::<Vec<_>>(),
        [50, 64, 64]
    );
}

#[test]
fn decodes_external_triggers_with_unwrapped_timestamps() {
    let words = [
        (0x8 << 12) | 0x001,        // TIME_HIGH
        (0x6 << 12) | 0x002,        // TIME_LOW -> t = (1<<12)|2
        (0xA << 12) | (3 << 8) | 1, // EXT_TRIGGER rising, id=3
        (0x6 << 12) | 0x004,        // TIME_LOW -> t = (1<<12)|4
        (0xA << 12) | (3 << 8),     // EXT_TRIGGER falling, id=3
    ];
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    let mut triggers = Vec::new();

    decoder
        .decode_bytes(&words_to_bytes(&words), &mut events)
        .expect("decoder must succeed");
    decoder.take_triggers(&mut triggers);

    assert!(events.is_empty());
    assert_eq!(triggers.len(), 2);
    assert_eq!(triggers[0].timestamp_us, (1_u64 << 12) | 2);
    assert_eq!(triggers[0].id, 3);
    assert!(triggers[0].is_rising());
    assert_eq!(triggers[1].timestamp_us, (1_u64 << 12) | 4);
    assert!(!triggers[1].is_rising());

    let mut drained_again = Vec::new();
    decoder.take_triggers(&mut drained_again);
    assert!(drained_again.is_empty(), "take_triggers must drain");
}

#[test]
fn assigns_triggers_to_the_cd_epoch_across_rollover_straddle() {
    let period = crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US;
    // Chunk 1: CD event just before the 24-bit rollover.
    let first_chunk =
        words_to_bytes(&[(0x8 << 12) | 0xFFF, (0x6 << 12) | 0xFF0, 8, (0x2 << 12) | 4]);
    // Chunk 2: post-rollover trigger + CD event; evt3 reconstructs the epoch.
    let second_chunk = words_to_bytes(&[
        (0x8 << 12),
        (0x6 << 12) | 0x010,
        (0xA << 12) | 1, // EXT_TRIGGER rising, id=0, raw t = 0x10
        8,
        (0x2 << 12) | 5,
    ]);
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    let mut triggers = Vec::new();

    decoder
        .decode_bytes(&first_chunk, &mut events)
        .expect("first chunk must decode");
    decoder
        .decode_bytes(&second_chunk, &mut events)
        .expect("second chunk must decode");
    decoder.take_triggers(&mut triggers);

    assert_eq!(triggers.len(), 1);
    assert_eq!(
        triggers[0].timestamp_us,
        period + 16,
        "the trigger must land in the post-rollover epoch, not epoch 0"
    );
}

#[test]
fn assigns_trigger_only_packet_to_the_cd_epoch_after_rollover() {
    let period = crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US;
    // CD stream parks just before the rollover, then a trigger-only
    // packet arrives after the wrap with no CD event to re-anchor it.
    let cd_chunk = words_to_bytes(&[(0x8 << 12) | 0xFFF, (0x6 << 12) | 0xFF0, 8, (0x2 << 12) | 4]);
    let trigger_only_chunk = words_to_bytes(&[(0x8 << 12), (0x6 << 12) | 0x010, (0xA << 12) | 1]);
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();
    let mut triggers = Vec::new();

    decoder
        .decode_bytes(&cd_chunk, &mut events)
        .expect("cd chunk must decode");
    decoder
        .decode_bytes(&trigger_only_chunk, &mut events)
        .expect("trigger chunk must decode");
    decoder.take_triggers(&mut triggers);

    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].timestamp_us, period + 16);
}

#[test]
fn seeds_evt3_timestamp_epoch_for_mid_file_decode() {
    let bytes = words_to_bytes(&[(0x8 << 12), (0x6 << 12) | 0x010, 8, (0x2 << 12) | 5]);
    let mut decoder = Evt3CorePreviewDecoder::with_expected_timestamp(
        crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US,
    );
    let mut events = Vec::new();

    decoder
        .decode_bytes(&bytes, &mut events)
        .expect("seeded chunk must decode");

    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].timestamp,
        crate::evt3_timestamps::EVT3_TIMESTAMP_PERIOD_US + 16
    );
}

#[test]
fn finish_stream_ignores_trailing_half_word() {
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();

    decoder
        .decode_bytes(&[0x34], &mut events)
        .expect("decoder must accept partial byte stream");
    decoder
        .finish_stream()
        .expect("dangling half word must be ignored for replay EOF");
}

#[test]
fn finish_stream_succeeds_on_even_boundary() {
    let words = [(0x8 << 12) | 0x001, (0x6 << 12) | 0x002];
    let bytes = words_to_bytes(&words);
    let mut decoder = Evt3CorePreviewDecoder::default();
    let mut events = Vec::new();

    decoder
        .decode_bytes(&bytes, &mut events)
        .expect("decoder must succeed");
    decoder.finish_stream().expect("stream must finalize");
}

#[test]
fn estimates_evt3_event_count() {
    let words = [
        (0x2 << 12) | 1,                // 1x ADDR_X
        (0x5 << 12) | 0b0001_0011,      // 3x VECT_8
        (0x4 << 12) | 0b0000_0010_0001, // 2x VECT_12
    ];
    let bytes = words_to_bytes(&words);
    assert_eq!(estimate_evt3_cd_events(&bytes), 6);
}

#[test]
fn snapshot_uses_recent_window_rate() {
    let start = Instant::now();
    let mut stats = test_stats(start);

    stats.record_packet(start, 1_000_000, 1_000_000);
    stats.record_packet(start + Duration::from_millis(250), 1_000_000, 1_000_000);

    let snapshot = stats.snapshot_at(start + Duration::from_millis(500));

    assert_eq!(snapshot.bytes_total, 2_000_000);
    assert_eq!(snapshot.events_total, 2_000_000);
    assert!((snapshot.mb_per_s - 4.0).abs() < 0.05);
    assert!((snapshot.mev_per_s - 4.0).abs() < 0.05);
}

#[test]
fn snapshot_drops_stale_samples_from_current_rate() {
    let start = Instant::now();
    let mut stats = test_stats(start);

    stats.record_packet(start, 1_048_576, 1_000_000);
    stats.record_packet(start + Duration::from_millis(1_100), 524_288, 500_000);

    let snapshot = stats.snapshot_at(start + Duration::from_millis(1_200));

    assert_eq!(snapshot.bytes_total, 1_572_864);
    assert_eq!(snapshot.events_total, 1_500_000);
    assert!((snapshot.mb_per_s - 0.5).abs() < 0.05);
    assert!((snapshot.mev_per_s - 0.5).abs() < 0.05);
}

#[test]
fn snapshot_includes_preview_and_disk_telemetry() {
    let start = Instant::now();
    let mut stats = test_stats(start);

    stats.record_preview_packet_drop();
    stats.record_preview_packet_drop();
    stats.record_preview_packet_queue_depth(3);
    stats.record_preview_packet_queue_depth(2);
    stats.record_preview_frame_drop();
    stats.record_preview_frame_queue_depth(4);
    stats.record_disk_queue_depth(5);
    stats.record_disk_queue_depth(4);
    stats.record_disk_send_wait(Duration::from_micros(120));
    stats.record_disk_write_time(Duration::from_micros(340));

    let snapshot = stats.snapshot_at(start + Duration::from_millis(10));

    assert_eq!(snapshot.preview_packet_drops, 2);
    assert_eq!(snapshot.preview_packet_queue_high_water, 3);
    assert_eq!(snapshot.preview_frame_drops, 1);
    assert_eq!(snapshot.preview_frame_queue_high_water, 4);
    assert_eq!(snapshot.disk_queue_high_water, 5);
    assert_eq!(snapshot.disk_send_wait_us, 120);
    assert_eq!(snapshot.disk_write_us, 340);
}

#[test]
fn snapshot_reports_preview_thread_stage_averages() {
    let start = Instant::now();
    let mut stats = test_stats(start);

    stats.record_preview_decode_time(Duration::from_micros(300));
    stats.record_preview_decode_time(Duration::from_micros(500));
    stats.record_preview_accumulate_time(Duration::from_micros(700));
    stats.record_preview_accumulate_time(Duration::from_micros(900));
    stats.record_preview_raw_event_copy_time(Duration::from_micros(200));
    stats.record_preview_raw_event_copy_time(Duration::from_micros(400));
    stats.record_preview_frame_send_time(Duration::from_micros(1_200));
    stats.record_preview_frame_send_time(Duration::from_micros(1_800));

    let snapshot = stats.snapshot_at(start + Duration::from_millis(10));

    assert_eq!(snapshot.preview_packets_processed, 2);
    assert_eq!(snapshot.preview_frames_emitted, 2);
    assert_eq!(snapshot.preview_decode_us, 800);
    assert_eq!(snapshot.preview_accumulate_us, 1_600);
    assert_eq!(snapshot.preview_raw_event_copy_us, 600);
    assert_eq!(snapshot.preview_frame_send_us, 3_000);
    assert!((snapshot.preview_decode_avg_ms() - 0.4).abs() < 1e-6);
    assert!((snapshot.preview_accumulate_avg_ms() - 0.8).abs() < 1e-6);
    assert!((snapshot.preview_raw_event_copy_avg_ms() - 0.3).abs() < 1e-6);
    assert!((snapshot.preview_frame_send_avg_ms() - 1.5).abs() < 1e-6);
}

#[test]
fn snapshot_reports_recording_duration_from_timestamps() {
    let start = Instant::now();
    let mut stats = test_stats(start);
    stats.record_event_timestamps(1_000, 26_000);

    let snapshot = stats.snapshot_at(start + Duration::from_millis(10));
    assert_eq!(snapshot.recording_duration_us, Some(25_000));
}

#[test]
fn evt3_header_writer_includes_metadata_lines() {
    let metadata = RecordingMetadata {
        system_id: Some("Prophesee EVK4".into()),
        serial_number: Some("00a1b2c3d4e5f678".into()),
        pixel_pitch_nm: Some(4_860.0),
        driver_id: Some("simulated".into()),
        source_is_virtual: Some(true),
        ..RecordingMetadata::default()
    };
    let mut encoded = Vec::new();

    write_evt3_header_lines(&mut encoded, 1280, 720, Some(&metadata)).expect("header must encode");
    let path = decoded_recording_path("raw");
    std::fs::write(&path, &encoded).unwrap();
    let header = String::from_utf8(encoded).expect("header must stay utf8");

    assert!(header.contains("% format EVT3;width=1280;height=720"));
    assert!(header.contains("% system_id Prophesee EVK4"));
    assert!(header.contains("% serial_number 00a1b2c3d4e5f678"));
    assert!(header.contains("% pixel_pitch_nm 4860"));
    assert!(header.contains("% driver_id simulated"));
    assert!(header.contains("% source_is_virtual true"));
    assert!(header.ends_with("% end\n"));

    let (_camera, _controls, info) = crate::replay::RawFileCamera::open(&path).unwrap();
    assert_eq!(info.metadata.driver_id.as_deref(), Some("simulated"));
    assert_eq!(info.metadata.source_is_virtual, Some(true));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn dropped_preview_frames_recycle_buffers() {
    clear_preview_frame_pool();
    assert_eq!(preview_frame_pool_len(), 0);

    let frame = PreviewFrame {
        produced_at: Instant::now(),
        width: 2,
        height: 2,
        pixels: vec![1, 2, 3, 4],
        pixels_on: vec![5, 6, 7, 8],
        pixels_off: vec![9, 10, 11, 12],
        cached_total_histogram: histogram_bins_with_zero_count(4),
        cached_signed_histogram: histogram_bins_with_zero_count(4),
        on_count: 2,
        off_count: 2,
        events: None,
        event_range: None,
        event_source: None,
        external_triggers: Vec::new(),
        window_start_us: 10,
        window_end_us: 20,
    };

    drop(frame);

    assert_eq!(preview_frame_pool_len(), 1);

    let buffers = take_preview_frame_buffers(4);
    assert_eq!(buffers.pixels.len(), 4);
    assert_eq!(buffers.pixels_on.len(), 4);
    assert_eq!(buffers.pixels_off.len(), 4);
    assert_eq!(buffers.total_histogram.len(), PREVIEW_HISTOGRAM_BINS);
    assert_eq!(buffers.signed_histogram.len(), PREVIEW_HISTOGRAM_BINS);
    assert_eq!(preview_frame_pool_len(), 0);
}

#[test]
fn pipeline_controller_uses_initial_config_acquisition_time() {
    let mut config = CameraConfig::default();
    config.global.acq_time_ms = 123;

    let controller = spawn_pipeline(
        TimeoutCamera,
        Evt3CorePreviewDecoder::default(),
        config,
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    assert_eq!(controller.acq_time_us.load(Ordering::Relaxed), 123_000);
    controller.shutdown().expect("pipeline must shut down");
}

#[test]
fn preview_frame_skips_upstream_source_when_raw_events_are_not_required() {
    let mut config = CameraConfig::default();
    config.global.acq_time_ms = 1;

    let controller = spawn_pipeline(
        ScriptedPacketCamera {
            packets: vec![vec![1]],
            next_packet: 0,
            release_after_first: None,
        },
        TaggedEventDecoder::new(vec![(1, vec![test_event(0, 1), test_event(1_000, 2)])]),
        config,
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    let frame = recv_preview_frame(&controller);

    assert!(frame.events.is_none());
    assert_eq!(frame.event_range, None);
    assert_eq!(frame.events_snapshot(), None);
    assert_eq!(frame.compact_events_snapshot(), None);
    assert_eq!(controller.event_source.next_event_idx(), 0);

    controller.shutdown().expect("shutdown must succeed");
}

#[test]
fn preview_pipeline_excludes_out_of_bounds_events_from_counts_without_raw_retention() {
    let mut config = CameraConfig::default();
    config.roi.width = 4;
    config.roi.height = 4;
    config.global.acq_time_ms = 1;
    let valid_events = [test_event(1_000, 1), test_event(2_000, 2)];

    let controller = spawn_pipeline(
        ScriptedPacketCamera {
            packets: vec![vec![1]],
            next_packet: 0,
            release_after_first: None,
        },
        TaggedEventDecoder::new(vec![(
            1,
            vec![
                CdEvent {
                    x: 99,
                    y: 0,
                    timestamp: 0,
                    polarity: true,
                },
                valid_events[0],
                valid_events[1],
            ],
        )]),
        config,
        PipelineOptions::preview_only(4, 4),
    )
    .expect("pipeline must start");

    let frame = recv_preview_frame(&controller);

    assert_eq!(frame.window_start_us, 1_000);
    assert_eq!(frame.window_end_us, 2_000);
    assert_eq!(frame.on_count + frame.off_count, 2);
    assert_eq!(frame.events_snapshot(), None);
    assert_eq!(controller.event_source.next_event_idx(), 0);

    controller.shutdown().expect("shutdown must succeed");
}

#[test]
fn live_event_source_drains_lossless_cursor_by_frame() {
    let source = LiveEventSource::with_capacity(4);
    let cursor = source.register_cursor(
        "plugin:test",
        CursorPolicy::Lossless {
            backpressure: BackpressureBehavior::FailLoud,
        },
    );
    source
        .append_cd_frame(&[test_event(10, 1), test_event(20, 2)], 10, 20)
        .expect("first frame fits");
    source
        .append_cd_frame(&[test_event(30, 3)], 30, 30)
        .expect("second frame fits");

    let batches = source
        .drain_cursor_frames(cursor)
        .expect("cursor drain succeeds");

    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].event_range, 0..2);
    assert_eq!(
        batches[0].events,
        vec![
            CompactEvent::from(test_event(10, 1)),
            CompactEvent::from(test_event(20, 2))
        ]
    );
    assert_eq!(batches[1].event_range, 2..3);
    assert_eq!(
        source
            .drain_cursor_frames(cursor)
            .expect("second drain succeeds"),
        Vec::new()
    );

    source
        .append_cd_frame(&[test_event(40, 4), test_event(50, 5)], 40, 50)
        .expect("advanced cursor permits eviction");
}

#[test]
fn an_image_has_all_of_its_events_or_none() {
    let (frame_tx, frame_rx) = bounded(8);
    let wanted = Arc::new(AtomicBool::new(false));
    let mut accumulator = PreviewAccumulator::new(
        8,
        1,
        frame_tx,
        Arc::new(Mutex::new(test_stats(Instant::now()))),
        LiveEventSource::default(),
        None,
        Arc::new(AtomicU64::new(100)),
        Arc::clone(&wanted),
        PreviewGate::new(None),
    );
    let events_of = |frame: PreviewFrame| {
        frame.events.as_ref().map(|events| {
            events
                .iter()
                .map(|event| event.timestamp)
                .collect::<Vec<_>>()
        })
    };

    // A plugin is switched on in the middle of an image, and off again in the
    // middle of a later one.
    accumulator.push_cd_and_triggers(&[test_event(0, 1)], &[]);
    wanted.store(true, Ordering::Relaxed);
    accumulator.push_cd_and_triggers(&[test_event(50, 1), test_event(100, 1)], &[]);
    accumulator.push_cd_and_triggers(&[test_event(110, 1)], &[]);
    wanted.store(false, Ordering::Relaxed);
    accumulator.push_cd_and_triggers(&[test_event(210, 1), test_event(220, 1)], &[]);
    accumulator.push_cd_and_triggers(&[test_event(320, 1)], &[]);

    assert_eq!(events_of(frame_rx.try_recv().unwrap()), None);
    assert_eq!(
        events_of(frame_rx.try_recv().unwrap()),
        Some(vec![110, 210])
    );
    assert_eq!(events_of(frame_rx.try_recv().unwrap()), None);
}

#[test]
fn preview_frame_drop_skips_archival_when_raw_events_are_not_required() {
    let (frame_tx, frame_rx) = bounded(1);
    let mut buffers = take_preview_frame_buffers(4);
    let mut events = vec![test_event(10, 1)];
    let mut on_count = 1;
    let mut off_count = 0;
    let mut frame_start_ts = Some(10);
    let stats = Arc::new(Mutex::new(test_stats(Instant::now())));
    let source = LiveEventSource::default();
    frame_tx
        .send(PreviewFrame {
            produced_at: Instant::now(),
            width: 2,
            height: 2,
            pixels: Vec::new(),
            pixels_on: Vec::new(),
            pixels_off: Vec::new(),
            cached_total_histogram: Vec::new(),
            cached_signed_histogram: Vec::new(),
            on_count: 0,
            off_count: 0,
            events: None,
            event_range: None,
            event_source: None,
            external_triggers: Vec::new(),
            window_start_us: 0,
            window_end_us: 0,
        })
        .expect("queue seed succeeds");

    emit_preview_frame(
        &frame_tx,
        &stats,
        &source,
        None,
        &mut buffers,
        &mut events,
        &mut Vec::new(),
        false,
        &mut on_count,
        &mut off_count,
        &mut frame_start_ts,
        2,
        2,
        4,
        10,
        &super::decoder::PreviewGate::new(None),
        false,
    );

    assert_eq!(frame_rx.len(), 1);
    assert_eq!(source.next_event_idx(), 0);
    assert_eq!(stats.lock().expect("stats").preview_frame_drops, 1);
}

#[test]
fn preview_frame_drop_keeps_events_in_upstream_source_when_raw_events_are_required() {
    let (frame_tx, frame_rx) = bounded(1);
    let mut buffers = take_preview_frame_buffers(4);
    let mut events = vec![test_event(10, 1)];
    let mut on_count = 1;
    let mut off_count = 0;
    let mut frame_start_ts = Some(10);
    let stats = Arc::new(Mutex::new(test_stats(Instant::now())));
    let source = LiveEventSource::default();
    frame_tx
        .send(PreviewFrame {
            produced_at: Instant::now(),
            width: 2,
            height: 2,
            pixels: Vec::new(),
            pixels_on: Vec::new(),
            pixels_off: Vec::new(),
            cached_total_histogram: Vec::new(),
            cached_signed_histogram: Vec::new(),
            on_count: 0,
            off_count: 0,
            events: None,
            event_range: None,
            event_source: None,
            external_triggers: Vec::new(),
            window_start_us: 0,
            window_end_us: 0,
        })
        .expect("queue seed succeeds");

    emit_preview_frame(
        &frame_tx,
        &stats,
        &source,
        None,
        &mut buffers,
        &mut events,
        &mut Vec::new(),
        true,
        &mut on_count,
        &mut off_count,
        &mut frame_start_ts,
        2,
        2,
        4,
        10,
        &super::decoder::PreviewGate::new(None),
        false,
    );

    assert_eq!(frame_rx.len(), 1);
    assert_eq!(source.events_for_range(0..1), Some(vec![test_event(10, 1)]));
    assert_eq!(stats.lock().expect("stats").preview_frame_drops, 1);
}

#[test]
fn oversized_frame_keeps_preview_alive_without_ring_archival() {
    // A single accumulation window larger than the ring capacity must not
    // tear down the preview: the frame is still emitted (with no ring-backed
    // event range) and the archival miss is counted as a drop.
    let (frame_tx, frame_rx) = bounded(1);
    let mut buffers = take_preview_frame_buffers(4);
    // Ring holds a single event; the frame carries two -> FrameTooLarge.
    let source = LiveEventSource::with_capacity(1);
    let mut events = vec![test_event(10, 0), test_event(20, 1)];
    let mut on_count = 2;
    let mut off_count = 0;
    let mut frame_start_ts = Some(10);
    let stats = Arc::new(Mutex::new(test_stats(Instant::now())));

    emit_preview_frame(
        &frame_tx,
        &stats,
        &source,
        None,
        &mut buffers,
        &mut events,
        &mut Vec::new(),
        true,
        &mut on_count,
        &mut off_count,
        &mut frame_start_ts,
        2,
        2,
        4,
        20,
        &super::decoder::PreviewGate::new(None),
        false,
    );

    let frame = frame_rx.try_recv().expect("preview frame is still emitted");
    assert_eq!(frame.event_range, None, "oversized frame has no ring range");
    assert_eq!(
        frame.events.as_deref(),
        Some(&[test_event(10, 0), test_event(20, 1)][..]),
        "captured raw events still travel with the frame",
    );
    assert_eq!(source.next_event_idx(), 0, "nothing was stored in the ring");
    assert_eq!(stats.lock().expect("stats").preview_frame_drops, 1);
    // Accumulators are reset so the next window starts clean.
    assert_eq!(frame_start_ts, None);
    assert_eq!(on_count, 0);
    assert_eq!(off_count, 0);
}

struct CountingStreamReader {
    reads: Arc<AtomicU64>,
}

impl crate::camera::PacketStreamReader for CountingStreamReader {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(1));
        Err(CameraError::Timeout("idle counting reader".into()))
    }
}

/// Split-capable camera whose runtime reconfigure waits until the stream
/// reader has made progress, proving reads continue during configure.
struct SplitControlCamera {
    reads: Arc<AtomicU64>,
    configure_calls: u32,
    reads_progressed_during_reconfigure: Arc<AtomicU64>,
    reconfigured: Arc<AtomicBool>,
}

impl EventCamera for SplitControlCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        self.configure_calls += 1;
        if self.configure_calls == 1 {
            return Ok(());
        }
        let reads_at_start = self.reads.load(Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let progressed = self
                .reads
                .load(Ordering::Relaxed)
                .saturating_sub(reads_at_start);
            if progressed >= 3 {
                self.reads_progressed_during_reconfigure
                    .store(progressed, Ordering::Relaxed);
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.reconfigured.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for SplitControlCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("split camera reads via reader".into()))
    }

    fn split_stream_reader(&mut self) -> Option<Box<dyn crate::camera::PacketStreamReader>> {
        Some(Box::new(CountingStreamReader {
            reads: Arc::clone(&self.reads),
        }))
    }
}

#[test]
fn split_camera_keeps_reading_during_runtime_reconfigure() {
    let reads = Arc::new(AtomicU64::new(0));
    let progressed = Arc::new(AtomicU64::new(0));
    let reconfigured = Arc::new(AtomicBool::new(false));

    let controller = spawn_pipeline(
        SplitControlCamera {
            reads: Arc::clone(&reads),
            configure_calls: 0,
            reads_progressed_during_reconfigure: Arc::clone(&progressed),
            reconfigured: Arc::clone(&reconfigured),
        },
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    controller
        .settings_tx
        .send(CameraConfig::default())
        .expect("settings channel must accept the runtime config");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !reconfigured.load(Ordering::Relaxed) {
        assert!(Instant::now() < deadline, "runtime reconfigure never ran");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        progressed.load(Ordering::Relaxed) >= 3,
        "stream reads must continue while the control thread reconfigures",
    );

    controller.shutdown().expect("pipeline must shut down");
}

/// Camera whose monitoring readback is scripted per call, so a test can
/// drive the success, empty, and failure paths in order.
struct ScriptedMonitoringCamera {
    /// A reading, or the message the readback should fail with. `CameraError`
    /// is not `Clone`, so the script stores the message instead.
    readings: Vec<std::result::Result<SensorMonitoring, String>>,
    calls: usize,
}

impl ScriptedMonitoringCamera {
    fn new(readings: Vec<std::result::Result<SensorMonitoring, String>>) -> Self {
        Self { readings, calls: 0 }
    }
}

impl EventCamera for ScriptedMonitoringCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        let reading = self.readings.get(self.calls).cloned();
        self.calls += 1;
        match reading {
            Some(Ok(values)) => Ok(values),
            Some(Err(message)) => Err(CameraError::Transport(message)),
            None => Ok(SensorMonitoring::default()),
        }
    }
}

fn dead_time_reading(us: f32) -> SensorMonitoring {
    SensorMonitoring {
        pixel_dead_time_us: Some(us),
        ..SensorMonitoring::default()
    }
}

fn bias_reading(code: u8) -> SensorMonitoring {
    let codes = crate::camera::BiasCodes {
        diff_on: code,
        diff_off: code,
        fo: code,
        hpf: code,
        refr: code,
    };
    SensorMonitoring {
        biases: Some(crate::camera::BiasReadback {
            current: codes,
            factory_default: codes,
            ..crate::camera::BiasReadback::default()
        }),
        ..SensorMonitoring::default()
    }
}

#[test]
fn non_bias_telemetry_does_not_advance_the_bias_generation() {
    let now = Instant::now();
    let mut state = SensorMonitoringState::from_values(bias_reading(10), now, 3);
    state.merge_values(
        SensorMonitoring {
            illumination_lux: Some(42.0),
            ..SensorMonitoring::default()
        },
        now,
        4,
    );

    assert_eq!(state.bias_configuration_generation, 3);
    assert_eq!(state.values.biases, bias_reading(10).biases);

    state.merge_values(bias_reading(11), now, 5);
    assert_eq!(state.bias_configuration_generation, 5);
    assert_eq!(state.values.biases, bias_reading(11).biases);
}

#[test]
fn monitoring_poll_is_skipped_until_a_consumer_asks() {
    let mut camera = ScriptedMonitoringCamera::new(vec![Ok(dead_time_reading(6.0))]);
    let needed = AtomicBool::new(false);
    let state = Mutex::new(None);
    let mut last_poll = None;

    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 0);

    assert_eq!(camera.calls, 0, "an unasked-for readback must cost nothing");
    assert!(state.lock().expect("state lock").is_none());
}

#[test]
fn monitoring_poll_publishes_and_then_rate_limits() {
    let mut first = dead_time_reading(6.0);
    first.biases = bias_reading(10).biases;
    let mut camera = ScriptedMonitoringCamera::new(vec![Ok(first), Ok(dead_time_reading(9.0))]);
    let needed = AtomicBool::new(true);
    let state = Mutex::new(None);
    let mut last_poll = None;

    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 7);
    // Immediately again: inside the interval, so it must not touch the bus.
    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 7);

    assert_eq!(camera.calls, 1, "polls inside the interval must be skipped");
    let published = state
        .lock()
        .expect("state lock")
        .as_ref()
        .expect("a reading must be published")
        .snapshot_at(Instant::now());
    assert_eq!(published.values.pixel_dead_time_us, Some(6.0));
    assert_eq!(published.bias_configuration_generation, 7);
    assert!(published.error.is_none());
}

#[test]
fn monitoring_poll_drops_values_but_keeps_configuration_acknowledgement() {
    let mut camera = ScriptedMonitoringCamera::new(vec![Ok(dead_time_reading(6.0))]);
    let needed = AtomicBool::new(true);
    let state = Mutex::new(None);
    let mut last_poll = None;

    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 0);
    assert!(state.lock().expect("state lock").is_some());

    needed.store(false, Ordering::Relaxed);
    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 0);

    let guard = state.lock().expect("state lock");
    let stored = guard
        .as_ref()
        .expect("configuration acknowledgement must survive consumer close");
    assert!(stored.values.is_empty());
    assert_eq!(stored.applied_configuration_generation, 0);
    assert!(last_poll.is_none());
}

#[test]
fn monitoring_poll_publishes_configuration_ack_without_sensor_values() {
    let mut camera = ScriptedMonitoringCamera::new(vec![Ok(SensorMonitoring::default())]);
    let needed = AtomicBool::new(true);
    let state = Mutex::new(None);
    let mut last_poll = None;

    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 3);

    assert_eq!(camera.calls, 1);
    let snapshot = state
        .lock()
        .expect("state lock")
        .as_ref()
        .expect("empty monitoring must retain the configuration acknowledgement")
        .snapshot_at(Instant::now());
    assert!(snapshot.values.is_empty());
    assert_eq!(snapshot.applied_configuration_generation, 3);
    assert_eq!(snapshot.bias_configuration_generation, 0);
}

#[test]
fn monitoring_poll_keeps_the_last_good_values_when_a_read_fails() {
    let mut camera = ScriptedMonitoringCamera::new(vec![
        Ok(dead_time_reading(6.0)),
        Err("register read timed out".into()),
    ]);
    let needed = AtomicBool::new(true);
    let state = Mutex::new(None);
    let mut last_poll = None;

    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 3);
    let first_at = state
        .lock()
        .expect("state lock")
        .as_ref()
        .expect("first reading")
        .at;

    // Force the interval open so the second, failing poll runs.
    last_poll = None;
    poll_sensor_monitoring(&mut camera, &needed, &state, &mut last_poll, 4);

    let guard = state.lock().expect("state lock");
    let stored = guard.as_ref().expect("state must survive a failed read");
    assert_eq!(
        stored.values.pixel_dead_time_us,
        Some(6.0),
        "a failed read must not erase the last successful values",
    );
    assert_eq!(
        stored.at, first_at,
        "the timestamp must stay put so the reading visibly ages",
    );
    assert!(stored
        .error
        .as_deref()
        .is_some_and(|error| error.contains("register read timed out")));
}

#[test]
fn split_camera_publishes_monitoring_only_while_requested() {
    let controller = spawn_pipeline(
        MonitoringStreamCamera,
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    // Nothing asked yet: only the configuration acknowledgement exists; no
    // monitoring values are published until a consumer requests them.
    thread::sleep(Duration::from_millis(150));
    let initial = controller
        .sensor_monitoring()
        .expect("initial configuration acknowledgement");
    assert!(initial.values.is_empty());
    assert_eq!(initial.applied_configuration_generation, 0);

    controller
        .sensor_monitoring_needed
        .store(true, Ordering::Relaxed);

    let deadline = Instant::now() + Duration::from_secs(5);
    let snapshot = loop {
        if let Some(snapshot) = controller.sensor_monitoring() {
            if snapshot.values.pixel_dead_time_us.is_some() {
                break snapshot;
            }
        }
        assert!(
            Instant::now() < deadline,
            "control thread never published a monitoring reading",
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(snapshot.values.pixel_dead_time_us, Some(6.0));

    controller.shutdown().expect("pipeline must shut down");
}

#[test]
fn monitoring_generation_advances_only_after_runtime_configure() {
    let controller = spawn_pipeline(
        ConfigurationGenerationCamera { diff_on_code: 102 },
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");
    controller
        .sensor_monitoring_needed
        .store(true, Ordering::Relaxed);

    let mut updated = CameraConfig::default();
    updated.biases.diff_on = 12;
    let generation = controller
        .try_apply_settings(updated)
        .expect("runtime configuration must queue");

    let deadline = Instant::now() + Duration::from_secs(5);
    let snapshot = loop {
        if let Some(snapshot) = controller.sensor_monitoring() {
            if snapshot.bias_configuration_generation == generation {
                break snapshot;
            }
        }
        assert!(
            Instant::now() < deadline,
            "control thread never published the applied generation",
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(snapshot.applied_configuration_generation, generation);
    assert_eq!(
        snapshot
            .values
            .biases
            .expect("bias readback")
            .current
            .diff_on,
        114
    );

    controller.shutdown().expect("pipeline must shut down");
}

struct ConfigurationGenerationCamera {
    diff_on_code: u8,
}

impl EventCamera for ConfigurationGenerationCamera {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        self.diff_on_code = (102 + config.biases.diff_on).clamp(0, 255) as u8;
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        let defaults = crate::camera::BiasCodes {
            diff_on: 102,
            diff_off: 40,
            fo: 55,
            hpf: 0,
            refr: 138,
        };
        let mut current = defaults;
        current.diff_on = self.diff_on_code;
        Ok(SensorMonitoring {
            biases: Some(crate::camera::BiasReadback {
                current,
                factory_default: defaults,
                ..crate::camera::BiasReadback::default()
            }),
            ..SensorMonitoring::default()
        })
    }
}

impl PacketStreamCamera for ConfigurationGenerationCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("split camera reads via reader".into()))
    }

    fn split_stream_reader(&mut self) -> Option<Box<dyn crate::camera::PacketStreamReader>> {
        Some(Box::new(CountingStreamReader {
            reads: Arc::new(AtomicU64::new(0)),
        }))
    }
}

/// Split-capable camera that reports a fixed dead time, for the
/// control-thread wiring test.
struct MonitoringStreamCamera;

impl EventCamera for MonitoringStreamCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        Ok(dead_time_reading(6.0))
    }
}

impl PacketStreamCamera for MonitoringStreamCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("split camera reads via reader".into()))
    }

    fn split_stream_reader(&mut self) -> Option<Box<dyn crate::camera::PacketStreamReader>> {
        Some(Box::new(CountingStreamReader {
            reads: Arc::new(AtomicU64::new(0)),
        }))
    }
}

struct SelectiveTelemetryCamera {
    selections: Arc<Mutex<Vec<SensorMonitoringSelection>>>,
}

impl EventCamera for SelectiveTelemetryCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }

    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        self.selections.lock().expect("selections").push(selection);
        Ok(SensorMonitoring {
            pixel_dead_time_us: selection.pixel_dead_time.then_some(6.25),
            illumination_lux: selection.illumination.then_some(42.0),
            temperature_c: selection.temperature.then_some(31.5),
            biases: None,
        })
    }
}

impl PacketStreamCamera for SelectiveTelemetryCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("split camera reads via reader".into()))
    }

    fn split_stream_reader(&mut self) -> Option<Box<dyn crate::camera::PacketStreamReader>> {
        Some(Box::new(CountingStreamReader {
            reads: Arc::new(AtomicU64::new(0)),
        }))
    }
}

#[test]
fn telemetry_pipeline_records_selected_samples_and_finalizes_sidecar() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("system clock is valid")
        .as_nanos();
    let raw_path = std::env::temp_dir().join(format!("augur-telemetry-{nanos}.raw"));
    let telemetry_path = sensor_telemetry_path(&raw_path).expect("companion path");
    let config_path = recording_config_path(&raw_path).expect("config path");
    let selections = Arc::new(Mutex::new(Vec::new()));
    let mut options = PipelineOptions::new(&raw_path);
    options.sensor_telemetry = Some(SensorTelemetryOptions {
        illumination_interval: Duration::from_millis(20),
        slow_interval: Duration::from_millis(60),
    });

    let controller = spawn_pipeline(
        SelectiveTelemetryCamera {
            selections: Arc::clone(&selections),
        },
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        options,
    )
    .expect("telemetry pipeline starts");
    let deadline = Instant::now() + Duration::from_secs(2);
    while controller.sensor_telemetry().samples_written < 3 {
        assert!(
            Instant::now() < deadline,
            "telemetry samples were not written"
        );
        thread::sleep(Duration::from_millis(5));
    }
    controller.shutdown().expect("pipeline shuts down");

    let selections = selections.lock().expect("selections");
    // Every sample polls illumination, and the first one always includes the
    // slow fields, so this holds no matter how the poller was scheduled.
    assert!(selections
        .iter()
        .any(|selection| selection.illumination && selection.temperature));
    // Deliberately not asserted here: that some sample polls illumination
    // *without* the slow fields. Under scheduling delay both intervals come
    // due together and a combined sample is the correct outcome - see
    // `sensor_telemetry_schedule_uses_field_specific_rates_without_catch_up`,
    // which pins that split against a synthetic clock instead of a loaded
    // machine's thread scheduler.
    let csv = std::fs::read_to_string(&telemetry_path).expect("telemetry CSV");
    assert!(csv.lines().count() >= 4);
    assert!(csv.contains(",42,31.5,6.25,"));
    let sidecar = std::fs::read_to_string(&config_path).expect("recording sidecar");
    assert!(sidecar.contains("sensor_monitoring_samples_written"));
    assert!(sidecar.contains("host_monotonic_with_raw_data_offset_bracket"));

    let _ = std::fs::remove_file(raw_path);
    let _ = std::fs::remove_file(telemetry_path);
    let _ = std::fs::remove_file(config_path);
}

/// Camera whose second packet only completes after the test requests
/// stop, like a USB bulk transfer that lands just as shutdown begins.
struct StopGatedTailCamera {
    sent_first: bool,
    tail_sent: bool,
    stop_requested: Arc<AtomicBool>,
    /// Set once the camera is blocked inside the tail read, so the test can
    /// request the stop while that read is genuinely in flight instead of
    /// racing the stream thread's stop-flag check.
    in_tail_read: Arc<AtomicBool>,
}

impl EventCamera for StopGatedTailCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for StopGatedTailCamera {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        if !self.sent_first {
            self.sent_first = true;
            buf[..4].copy_from_slice(&[1, 2, 3, 4]);
            return Ok(4);
        }
        if self.tail_sent {
            return Err(CameraError::Eof);
        }
        self.in_tail_read.store(true, Ordering::Relaxed);
        let waited = Instant::now();
        while !self.stop_requested.load(Ordering::Relaxed) {
            if waited.elapsed() > Duration::from_secs(10) {
                return Err(CameraError::Timeout("stop gate never opened".into()));
            }
            thread::sleep(Duration::from_millis(1));
        }
        // Stop is now requested while this read is still in flight. Give
        // the disk thread ample time to observe the stop flag before the
        // packet is handed over, so any stop-flag-based disk exit would
        // lose this tail packet.
        thread::sleep(Duration::from_millis(80));
        self.tail_sent = true;
        buf[..4].copy_from_slice(&[5, 6, 7, 8]);
        Ok(4)
    }
}

#[test]
fn disk_writer_persists_packet_accepted_after_stop_request() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock must be sane")
        .as_nanos();
    let output_path = std::env::temp_dir().join(format!("augur-tail-loss-{nanos}.raw"));
    let stop_requested = Arc::new(AtomicBool::new(false));
    let in_tail_read = Arc::new(AtomicBool::new(false));

    let mut options = PipelineOptions::new(&output_path);
    options.write_evt3_header = false;
    let controller = spawn_pipeline(
        StopGatedTailCamera {
            sent_first: false,
            tail_sent: false,
            stop_requested: Arc::clone(&stop_requested),
            in_tail_read: Arc::clone(&in_tail_read),
        },
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        options,
    )
    .expect("pipeline must start");

    // Wait until the first packet has been accepted by the USB reader and
    // the camera is blocked inside the gated second read. Observing the
    // read itself (not just the first packet's byte count) keeps the stop
    // request from racing the stream thread's stop-flag check.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !in_tail_read.load(Ordering::Relaxed) {
        assert!(Instant::now() < deadline, "tail read never started");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(controller.stats_snapshot().bytes_total >= 4);

    controller.request_stop();
    stop_requested.store(true, Ordering::Relaxed);
    controller.shutdown().expect("pipeline must shut down");

    let written = std::fs::read(&output_path).expect("recording file must exist");
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(output_path.with_extension("toml"));
    assert_eq!(
        written,
        vec![1, 2, 3, 4, 5, 6, 7, 8],
        "every packet accepted by the USB reader must reach the recording",
    );
}

/// Stream reader that delivers one packet, then holds the rest as data it
/// already received but has not handed over — exactly the state the async
/// multi-URB reader is in when a recording is stopped with transfers
/// completed in its queue.
struct BufferedTailReader {
    delivered_first: bool,
    buffered: VecDeque<Vec<u8>>,
}

impl crate::camera::PacketStreamReader for BufferedTailReader {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        if !self.delivered_first {
            self.delivered_first = true;
            buf[..4].copy_from_slice(&[1, 2, 3, 4]);
            return Ok(4);
        }
        // No *new* data arrives; the tail only exists in the reader's own
        // completed-transfer queue.
        thread::sleep(Duration::from_millis(1));
        Err(CameraError::Timeout("no new packet".into()))
    }

    fn take_buffered_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        match self.buffered.pop_front() {
            Some(packet) => {
                buf[..packet.len()].copy_from_slice(&packet);
                Ok(packet.len())
            }
            None => Ok(0),
        }
    }
}

struct BufferedTailCamera {
    reader: Option<Box<dyn crate::camera::PacketStreamReader>>,
}

impl EventCamera for BufferedTailCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for BufferedTailCamera {
    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("split camera reads via reader".into()))
    }

    fn split_stream_reader(&mut self) -> Option<Box<dyn crate::camera::PacketStreamReader>> {
        self.reader.take()
    }
}

#[test]
fn packets_already_received_by_the_reader_reach_the_recording_after_stop() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock must be sane")
        .as_nanos();
    let output_path = std::env::temp_dir().join(format!("augur-reader-tail-{nanos}.raw"));

    let mut options = PipelineOptions::new(&output_path);
    options.write_evt3_header = false;
    let controller = spawn_pipeline(
        BufferedTailCamera {
            reader: Some(Box::new(BufferedTailReader {
                delivered_first: false,
                buffered: VecDeque::from(vec![vec![5, 6, 7, 8], vec![9, 10, 11, 12]]),
            })),
        },
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        options,
    )
    .expect("pipeline must start");

    let deadline = Instant::now() + Duration::from_secs(10);
    while controller.stats_snapshot().bytes_total < 4 {
        assert!(Instant::now() < deadline, "first packet never arrived");
        thread::sleep(Duration::from_millis(1));
    }

    controller.request_stop();
    let final_stats = controller
        .shutdown_with_stats()
        .expect("pipeline must shut down");

    let written = std::fs::read(&output_path).expect("recording file must exist");
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(output_path.with_extension("toml"));
    assert_eq!(
        written,
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
        "data the device already delivered to the host must not be dropped at stop",
    );
    assert_eq!(final_stats.bytes_total, written.len() as u64);
    assert_eq!(final_stats.stop_drain_packets, 2);
    assert!(final_stats.disk_write_timing_samples > 0);
    assert!(final_stats.disk_write_p99_us >= final_stats.disk_write_p95_us);
}

struct ServiceCountingWorker {
    services: u64,
}

impl StreamWorker for ServiceCountingWorker {
    fn start(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }

    fn poll_control(&mut self, _error_tx: &Sender<PipelineWarning>) {}

    fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Err(CameraError::Timeout("unused".into()))
    }

    fn service(&mut self, _budget: Duration) {
        self.services += 1;
    }

    fn take_buffered_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Ok(0)
    }

    fn finish(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }
}

#[test]
fn empty_buffer_pool_keeps_the_transport_serviced_and_is_recorded() {
    // Keep the sender alive: a disconnected pool is a different path.
    let (_pool_tx, pool_rx) = bounded::<UsbBuffer>(4);
    let mut pool = RawBufferPool::new(pool_rx, 4, 4);
    let stop = AtomicBool::new(false);
    let stats = Mutex::new(PipelineStatsInner::new());
    let mut worker = ServiceCountingWorker { services: 0 };

    let outcome = acquire_raw_buffer(&mut worker, &stop, &stats, &mut pool);

    assert!(matches!(outcome, RawBufferWait::Timeout));
    assert!(
        worker.services > 0,
        "queued transfers must keep being serviced while the pipeline cannot accept data",
    );
    let snapshot = stats.lock().expect("stats").snapshot();
    assert_eq!(snapshot.raw_pool_starvation_events, 1);
    assert!(
        snapshot.raw_pool_starvation_max_us > 0,
        "the stall duration must be measurable",
    );
    assert!(
        snapshot.recording_may_have_gaps(),
        "a stalled recording path must be reported as a possible gap",
    );
}

#[test]
fn an_available_raw_buffer_is_taken_without_reporting_a_stall() {
    let (pool_tx, pool_rx) = bounded::<UsbBuffer>(4);
    pool_tx
        .send(Box::new([0_u8; BUF_SIZE]))
        .expect("pool must accept the buffer");
    let mut pool = RawBufferPool::new(pool_rx, 4, 4);
    let stop = AtomicBool::new(false);
    let stats = Mutex::new(PipelineStatsInner::new());
    let mut worker = ServiceCountingWorker { services: 0 };

    let outcome = acquire_raw_buffer(&mut worker, &stop, &stats, &mut pool);

    assert!(matches!(outcome, RawBufferWait::Buffer(_)));
    assert_eq!(worker.services, 0);
    assert!(!stats
        .lock()
        .expect("stats")
        .snapshot()
        .recording_may_have_gaps());
}

#[test]
fn preview_pipeline_splits_multiple_frames_within_one_packet() {
    let mut config = CameraConfig::default();
    config.global.acq_time_ms = 1;

    let controller = spawn_pipeline(
        ScriptedPacketCamera {
            packets: vec![vec![1]],
            next_packet: 0,
            release_after_first: None,
        },
        TaggedEventDecoder::new(vec![(
            1,
            vec![
                CdEvent {
                    x: 0,
                    y: 0,
                    timestamp: 0,
                    polarity: true,
                },
                CdEvent {
                    x: 1,
                    y: 0,
                    timestamp: 600,
                    polarity: false,
                },
                CdEvent {
                    x: 2,
                    y: 0,
                    timestamp: 1_200,
                    polarity: true,
                },
                CdEvent {
                    x: 3,
                    y: 0,
                    timestamp: 1_800,
                    polarity: false,
                },
                CdEvent {
                    x: 4,
                    y: 0,
                    timestamp: 2_400,
                    polarity: true,
                },
                CdEvent {
                    x: 5,
                    y: 0,
                    timestamp: 3_000,
                    polarity: false,
                },
            ],
        )]),
        config,
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    let first = recv_preview_frame(&controller);
    let second = recv_preview_frame(&controller);

    assert_eq!(first.window_start_us, 0);
    assert_eq!(first.window_end_us, 1_200);
    assert_eq!(first.on_count + first.off_count, 3);
    assert_eq!(second.window_start_us, 1_800);
    assert_eq!(second.window_end_us, 3_000);
    assert_eq!(second.on_count + second.off_count, 3);
    assert!(
        controller
            .frame_rx
            .recv_timeout(Duration::from_millis(50))
            .is_err(),
        "partial trailing windows should not emit a frame"
    );

    controller.shutdown().expect("pipeline must shut down");
}

#[test]
fn preview_pipeline_applies_runtime_acquisition_time_to_later_packets() {
    let release_after_first = Arc::new(AtomicBool::new(false));
    let mut config = CameraConfig::default();
    config.global.acq_time_ms = 1;

    let controller = spawn_pipeline(
        ScriptedPacketCamera {
            packets: vec![vec![1], vec![2]],
            next_packet: 0,
            release_after_first: Some(Arc::clone(&release_after_first)),
        },
        TaggedEventDecoder::new(vec![
            (
                1,
                vec![
                    CdEvent {
                        x: 0,
                        y: 0,
                        timestamp: 0,
                        polarity: true,
                    },
                    CdEvent {
                        x: 1,
                        y: 0,
                        timestamp: 600,
                        polarity: false,
                    },
                    CdEvent {
                        x: 2,
                        y: 0,
                        timestamp: 1_200,
                        polarity: true,
                    },
                ],
            ),
            (
                2,
                vec![
                    CdEvent {
                        x: 3,
                        y: 0,
                        timestamp: 2_000,
                        polarity: false,
                    },
                    CdEvent {
                        x: 4,
                        y: 0,
                        timestamp: 2_600,
                        polarity: true,
                    },
                    CdEvent {
                        x: 5,
                        y: 0,
                        timestamp: 3_200,
                        polarity: false,
                    },
                    CdEvent {
                        x: 6,
                        y: 0,
                        timestamp: 3_800,
                        polarity: true,
                    },
                    CdEvent {
                        x: 7,
                        y: 0,
                        timestamp: 4_400,
                        polarity: false,
                    },
                    CdEvent {
                        x: 8,
                        y: 0,
                        timestamp: 5_000,
                        polarity: true,
                    },
                    CdEvent {
                        x: 9,
                        y: 0,
                        timestamp: 5_600,
                        polarity: false,
                    },
                ],
            ),
        ]),
        config,
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    let first = recv_preview_frame(&controller);
    assert_eq!(first.on_count + first.off_count, 3);

    controller.acq_time_us.store(2_000, Ordering::Relaxed);
    release_after_first.store(true, Ordering::Relaxed);

    let second = recv_preview_frame(&controller);
    assert_eq!(second.window_start_us, 2_000);
    assert_eq!(second.window_end_us, 4_400);
    assert_eq!(second.on_count + second.off_count, 5);
    assert!(
        controller
            .frame_rx
            .recv_timeout(Duration::from_millis(50))
            .is_err(),
        "the remaining events stay below the larger acquisition window"
    );

    controller.shutdown().expect("pipeline must shut down");
}

#[test]
fn preview_pipeline_assigns_triggers_to_frame_windows() {
    let mut config = CameraConfig::default();
    config.global.acq_time_ms = 1;

    // One packet: CD at t=0, trigger at t=600, CD at t=1200 closes the
    // 1 ms window; the trigger must ride inside that frame.
    let packet = words_to_bytes(&[
        (0x8 << 12),         // TIME_HIGH 0
        (0x6 << 12),         // TIME_LOW 0
        8,                   // ADDR_Y
        (0x2 << 12) | 4,     // CD event t=0
        (0x6 << 12) | 600,   // TIME_LOW 600
        (0xA << 12) | 1,     // trigger rising, id=0, t=600
        (0x6 << 12) | 1_200, // TIME_LOW 1200
        8,                   // ADDR_Y
        (0x2 << 12) | 5,     // CD event t=1200
    ]);

    let controller = spawn_pipeline(
        ScriptedPacketCamera {
            packets: vec![packet],
            next_packet: 0,
            release_after_first: None,
        },
        Evt3CorePreviewDecoder::default(),
        config,
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    let frame = recv_preview_frame(&controller);
    assert_eq!(frame.window_start_us, 0);
    assert_eq!(frame.window_end_us, 1_200);
    assert_eq!(frame.on_count + frame.off_count, 2);
    assert_eq!(frame.external_triggers.len(), 1);
    assert_eq!(frame.external_triggers[0].timestamp_us, 600);
    assert!(frame.external_triggers[0].is_rising());

    controller.shutdown().expect("pipeline must shut down");
}

#[test]
fn preview_pipeline_flushes_trigger_only_edges_at_eof() {
    let mut config = CameraConfig::default();
    config.global.acq_time_ms = 1;

    // No CD events at all: triggers do not force frames mid-stream in the
    // annotations-only preview, but they must never be silently dropped —
    // the EOF flush emits a single frame carrying every pending edge.
    let packet = words_to_bytes(&[
        (0x8 << 12),         // TIME_HIGH 0
        (0x6 << 12) | 100,   // TIME_LOW 100
        (0xA << 12) | 1,     // trigger rising t=100
        (0x6 << 12) | 200,   // TIME_LOW 200
        (0xA << 12),         // trigger falling t=200
        (0x6 << 12) | 1_500, // TIME_LOW 1500
        (0xA << 12) | 1,     // trigger rising t=1500
    ]);

    let controller = spawn_pipeline(
        ScriptedPacketCamera {
            packets: vec![packet],
            next_packet: 0,
            release_after_first: None,
        },
        Evt3CorePreviewDecoder::default(),
        config,
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    // A single EOF-flushed frame carries all three edges; there is no
    // mid-stream trigger-forced frame anymore.
    let flushed = recv_preview_frame(&controller);
    assert_eq!(flushed.window_start_us, 100);
    assert_eq!(flushed.on_count + flushed.off_count, 0);
    assert_eq!(flushed.external_triggers.len(), 3);
    assert!(flushed.external_triggers[0].is_rising());
    assert!(!flushed.external_triggers[1].is_rising());
    assert_eq!(flushed.external_triggers[2].timestamp_us, 1_500);

    assert!(
        controller
            .frame_rx
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "no mid-stream trigger-forced frames"
    );

    controller.shutdown().expect("pipeline must shut down");
}

// Regression (preview flicker): a trigger sitting more than one acquisition
// window ahead of a sparse CD stream must NOT force an extra empty (black)
// frame. The edges ride along on the CD-driven frame instead. Previously the
// trigger-close loop emitted a black frame per acq step up to the edge,
// which showed up as flicker whenever external triggers were enabled.
#[test]
fn triggers_ride_along_without_forcing_empty_frames() {
    let mut config = CameraConfig::default();
    config.global.acq_time_ms = 1; // 1 ms accumulation window

    // One CD event at t=0, then two triggers at t=1500 and t=2500 with no
    // CD events near them (sparse scene between edges).
    let packet = words_to_bytes(&[
        (0x8 << 12),         // TIME_HIGH 0
        (0x6 << 12),         // TIME_LOW 0
        8,                   // ADDR_Y
        (0x2 << 12) | 4,     // CD event t=0
        (0x6 << 12) | 1_500, // TIME_LOW 1500
        (0xA << 12) | 1,     // trigger rising t=1500
        (0x6 << 12) | 2_500, // TIME_LOW 2500
        (0xA << 12) | 1,     // trigger rising t=2500
    ]);

    let controller = spawn_pipeline(
        ScriptedPacketCamera {
            packets: vec![packet],
            next_packet: 0,
            release_after_first: None,
        },
        Evt3CorePreviewDecoder::default(),
        config,
        PipelineOptions::preview_only(1280, 720),
    )
    .expect("pipeline must start");

    // Exactly one frame: it carries the CD content AND both edges as
    // annotations — no separate black frame.
    let frame = recv_preview_frame(&controller);
    assert_eq!(
        frame.on_count + frame.off_count,
        1,
        "frame carries CD content"
    );
    assert_eq!(frame.external_triggers.len(), 2, "both edges ride along");

    assert!(
        controller
            .frame_rx
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "no empty trigger-forced frame is emitted"
    );

    controller.shutdown().expect("pipeline must shut down");
}

#[test]
fn analysis_accumulation_matches_required_preview_fields_and_recycles_buffers() {
    let mut events = vec![CompactEvent::new(0, 0, 10, 1); 70_000];
    events.push(CompactEvent::new(1, 1, 11, 0));
    events.push(CompactEvent::new(4, 0, 12, 1));
    events.push(CompactEvent::new(0, 4, 13, 0));
    let triggers = vec![
        ExternalTriggerEvent::new(9, 0, true),
        ExternalTriggerEvent::new(10, 0, true),
        ExternalTriggerEvent::new(20, 0, false),
        ExternalTriggerEvent::new(21, 0, false),
    ];
    for include_raw in [false, true] {
        let full = accumulate_compact_frame(&events, &triggers, 4, 4, 10, 20, include_raw);
        let analysis =
            accumulate_compact_analysis_frame(&events, &triggers, 4, 4, 10, 20, include_raw);
        assert_eq!(analysis.pixels, full.pixels);
        assert_eq!(analysis.pixels[0], u16::MAX);
        assert_eq!(analysis.on_count, full.on_count);
        assert_eq!(analysis.off_count, full.off_count);
        assert_eq!(analysis.events, full.events);
        assert_eq!(analysis.external_triggers, full.external_triggers);
        assert_eq!(analysis.external_triggers.len(), 2);
        assert_eq!(analysis.on_count + analysis.off_count, 70_001);
        assert!(analysis.pixels_on.is_empty());
        assert!(analysis.pixels_off.is_empty());
        assert!(analysis.cached_total_histogram.is_empty());
        assert!(analysis.cached_signed_histogram.is_empty());
        assert_eq!(analysis.raw_events_available(), include_raw);
        // Return a frame with empty optional planes to the common pool.
        drop(analysis);
        let reused = accumulate_compact_frame(&events[..1], &[], 4, 4, 10, 20, false);
        assert_eq!(reused.pixels_on.len(), 16);
        assert_eq!(reused.pixels_off.len(), 16);
        assert_eq!(reused.cached_total_histogram.iter().sum::<u64>(), 16);
        assert_eq!(reused.cached_signed_histogram.iter().sum::<u64>(), 16);
    }
}

#[test]
fn preview_receive_blocks_until_packet_shutdown_or_disconnection() {
    let (packets_tx, packets_rx) = bounded(4);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    let (completed_tx, completed_rx) = bounded(1);
    let receiver = thread::spawn(move || {
        let mut stopped = false;
        assert!(receive_preview_chunk(&packets_rx, &shutdown_rx, &mut stopped).is_none());
        assert!(stopped);
        completed_tx.send(()).unwrap();
    });
    // Keep the producer connected but idle. No timer causes completion.
    assert!(completed_rx
        .recv_timeout(Duration::from_millis(30))
        .is_err());
    let started = Instant::now();
    shutdown_tx.send(()).unwrap();
    completed_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    receiver.join().unwrap();
    drop(packets_tx);

    let (packets_tx, packets_rx) = bounded(4);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    drop(packets_tx);
    assert!(receive_preview_chunk(&packets_rx, &shutdown_rx, &mut false).is_none());
}

#[test]
fn preview_shutdown_drains_already_queued_packets() {
    let (packets_tx, packets_rx) = bounded(4);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    for value in 0..3 {
        let mut buf = Box::new([0; BUF_SIZE]);
        buf[0] = value;
        packets_tx.send(PreviewChunk { buf, len: 1 }).unwrap();
    }
    shutdown_tx.send(()).unwrap();
    let mut stopped = false;
    let mut values = Vec::new();
    while let Some(chunk) = receive_preview_chunk(&packets_rx, &shutdown_rx, &mut stopped) {
        values.push(chunk.buf[0]);
    }
    assert_eq!(values, [0, 1, 2]);
    assert!(stopped);
}

#[test]
fn disk_write_tail_quantiles_use_bounded_recent_samples() {
    let mut stats = PipelineStatsInner::new();
    assert_eq!(stats.snapshot().disk_write_p95_us, 0);
    for value in 1..=100 {
        stats.record_disk_write_time(Duration::from_micros(value));
    }
    let snapshot = stats.snapshot();
    assert_eq!(snapshot.disk_write_p95_us, 95);
    assert_eq!(snapshot.disk_write_p99_us, 99);
    assert_eq!(snapshot.disk_write_timing_samples, 100);
    for _ in 0..DISK_WRITE_TIMING_CAPACITY {
        stats.record_disk_write_time(Duration::from_micros(7));
    }
    let snapshot = stats.snapshot();
    assert_eq!(
        snapshot.disk_write_timing_samples,
        DISK_WRITE_TIMING_CAPACITY
    );
    assert_eq!(snapshot.disk_write_p95_us, 7);
    assert_eq!(snapshot.disk_write_p99_us, 7);
}

#[test]
fn published_disk_quantiles_keep_the_writer_samples() {
    let mut stats = PipelineStatsInner::new();
    for value in 1..=100 {
        stats.record_disk_write_time(Duration::from_micros(value));
    }
    let stats = Mutex::new(stats);
    let snapshot = pipeline_stats_snapshot(&stats);
    assert_eq!(
        (snapshot.disk_write_p95_us, snapshot.disk_write_p99_us),
        (95, 99)
    );
    assert_eq!(stats.lock().unwrap().disk_write_timings_us.len(), 100);
}

#[test]
#[ignore = "release measurement of writer timing and statistics snapshot overhead"]
fn performance_pipeline_stats_timing_overhead() {
    use std::hint::black_box;
    let repeats = 1_000_000;
    for timed in [false, true] {
        let mut stats = PipelineStatsInner::new();
        let started = Instant::now();
        for index in 0..repeats {
            let elapsed = black_box(index % 10_000);
            if timed {
                stats.record_disk_write_time(Duration::from_micros(elapsed));
            } else {
                stats.disk_write_us = stats.disk_write_us.saturating_add(elapsed);
            }
        }
        let elapsed_ns = started.elapsed().as_nanos() as f64 / repeats as f64;
        black_box(&stats);
        let stats = Mutex::new(stats);
        let started = Instant::now();
        for _ in 0..1000 {
            black_box(pipeline_stats_snapshot(&stats));
        }
        eprintln!("pipeline_stats timed={timed} writer_update_ns={elapsed_ns:.3} snapshot_mean_us={:.3} samples={}", started.elapsed().as_secs_f64() * 1000.0, stats.lock().unwrap().disk_write_timings_us.len());
    }
}

#[test]
#[ignore = "release measurement; run with --release --ignored --nocapture"]
fn performance_analysis_accumulation_comparison() {
    use std::hint::black_box;
    for event_count in [12_000, 1_000_000] {
        let events: Vec<_> = (0..event_count)
            .map(|index| {
                CompactEvent::new(
                    (index % 1280) as u16,
                    ((index / 1280) % 720) as u16,
                    index as u64,
                    (index % 2) as u8,
                )
            })
            .collect();
        for raw in [false, true] {
            // Warm the shared pool before measuring both paths.
            drop(accumulate_compact_frame(
                &events,
                &[],
                1280,
                720,
                0,
                event_count as u64,
                raw,
            ));
            drop(accumulate_compact_analysis_frame(
                &events,
                &[],
                1280,
                720,
                0,
                event_count as u64,
                raw,
            ));
            let repeats = 20;
            let started = Instant::now();
            for _ in 0..repeats {
                black_box(accumulate_compact_frame(
                    black_box(&events),
                    &[],
                    1280,
                    720,
                    0,
                    event_count as u64,
                    raw,
                ));
            }
            let full = started.elapsed();
            let started = Instant::now();
            for _ in 0..repeats {
                black_box(accumulate_compact_analysis_frame(
                    black_box(&events),
                    &[],
                    1280,
                    720,
                    0,
                    event_count as u64,
                    raw,
                ));
            }
            let analysis = started.elapsed();
            eprintln!("accumulation events={event_count} raw={raw} repeats={repeats} full={full:?} analysis={analysis:?} speedup={:.3} removed_plane_bytes={}", full.as_secs_f64() / analysis.as_secs_f64(), 1280 * 720 * 4 + PREVIEW_HISTOGRAM_BINS * 16);
        }
    }
}

#[test]
fn cursor_backlog_covers_delayed_consumer_start_without_gaps_or_duplicates() {
    let source = LiveEventSource::with_capacity(16);
    for timestamp in 0..5 {
        source
            .append_cd_frame(&[test_event(timestamp, 1)], timestamp, timestamp)
            .unwrap();
    }
    let (cursor, batches) = source
        .register_cursor_with_backlog("delayed", CursorPolicy::BestEffort, 1)
        .unwrap();
    assert_eq!(
        batches
            .iter()
            .map(|batch| batch.events[0].timestamp_us())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert_eq!(source.cursor_next_event_idx(cursor), Some(5));
    source.append_cd_frame(&[test_event(5, 1)], 5, 5).unwrap();
    let later = source.drain_cursor_frames(cursor).unwrap();
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].events[0].timestamp_us(), 5);
    assert!(source.drain_cursor_frames(cursor).unwrap().is_empty());
    source.unregister_cursor(cursor);

    let source = LiveEventSource::with_capacity(2);
    for timestamp in 0..5 {
        source
            .append_cd_frame(&[test_event(timestamp, 1)], timestamp, timestamp)
            .unwrap();
    }
    assert_eq!(
        source.register_cursor_with_backlog("evicted", CursorPolicy::BestEffort, 0),
        Err(CursorDrainError::OutOfTimeline)
    );
}
