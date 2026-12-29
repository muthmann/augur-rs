use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::c_void,
    fs,
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use augur_core::{
    analysis::AnalysisOutput,
    camera::{CameraDriver, CameraStream},
    config::CameraConfig,
    pipeline::{
        spawn_batch_pipeline, CdEvent, LiveEventFrameBatch, LiveEventSource, PipelineOptions,
        PreviewFrame,
    },
};
use augur_event_types::{BackpressureBehavior, CursorPolicy, ExternalTriggerEvent};
use augur_plugin_api::{
    BiasCodeReadbackV1, CameraConfigurationSnapshotV1, CameraSourceCapabilitiesV1,
    CameraSourceDescriptorV1, CameraSourceDeviceInfoV1, CameraSourceDeviceV1, EventBatchSink,
    ExecutionContext, FfiBatchReadStatus, FfiCdEvent, FfiEventBatchSink, FfiEventFrame,
    FfiEventStoreHandle, FfiOutputCallbacks, FfiPluginContext, FfiPluginControlContext,
    FfiPreviewFrame, FfiSlice, FfiString, HostCommand, HostCommandReply, HostCommandRequest,
    HostDatasetDescriptor, HostDatasetKind, MonitoringSelectionV1, PluginActionRequest,
    PluginCapabilities, PluginControlVTable, PluginDiscontinuity, PluginInput,
    PluginServiceOutcome, PluginServiceReply, PluginServiceRequest, PluginSourceVTable,
    PluginVTable, SensorBiasReadbackV1, SensorMonitoringV1, SettingsSchema, PLUGIN_ABI_VERSION,
};

use crate::{
    control_plane::*, datasets::*, event_history::*, loader::*, manager::*, manifest::*, worker::*,
};

fn event(timestamp: u64, x: u16) -> FfiCdEvent {
    FfiCdEvent::new(x, 0, timestamp, 1)
}

fn retained_frame(events: &[FfiCdEvent], window_start_us: u64, window_end_us: u64) -> PreviewFrame {
    let source = LiveEventSource::default();
    let cd_events: Vec<_> = events
        .iter()
        .copied()
        .map(|event| CdEvent {
            x: event.x,
            y: event.y,
            timestamp: event.timestamp_us(),
            polarity: event.is_on(),
        })
        .collect();
    let event_range = source
        .append_cd_frame(&cd_events, window_start_us, window_end_us)
        .expect("test events fit in default live event source");

    PreviewFrame {
        produced_at: Instant::now(),
        width: 4,
        height: 4,
        pixels: vec![0; 16],
        pixels_on: vec![0; 16],
        pixels_off: vec![0; 16],
        cached_total_histogram: vec![0; 1],
        cached_signed_histogram: vec![0; 1],
        on_count: events.len() as u64,
        off_count: 0,
        events: None,
        event_range: Some(event_range),
        event_source: Some(source),
        external_triggers: Vec::new(),
        window_start_us,
        window_end_us,
    }
}

fn empty_preview_frame() -> PreviewFrame {
    PreviewFrame {
        produced_at: Instant::now(),
        width: 4,
        height: 4,
        pixels: vec![0; 16],
        pixels_on: vec![0; 16],
        pixels_off: vec![0; 16],
        cached_total_histogram: vec![0; 1],
        cached_signed_histogram: vec![0; 1],
        on_count: 0,
        off_count: 0,
        events: None,
        event_range: None,
        event_source: None,
        external_triggers: Vec::new(),
        window_start_us: 0,
        window_end_us: 1,
    }
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("system clock should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "augur-runtime-{label}-{}-{nanos}",
        std::process::id()
    ))
}

#[test]
fn event_store_callbacks_expose_retained_history() {
    let mut store = PluginEventHistory::default();
    store.push_frame(&retained_frame(&[event(10, 1), event(20, 2)], 10, 20));
    store.push_frame(&retained_frame(&[event(30, 3)], 30, 30));
    let cache = EventHistoryMaterializationCache::default();
    let bridge = EventStoreBridge {
        store: &store,
        cache: &cache,
    };
    let mut out = FfiEventFrame::empty();

    unsafe {
        frame_at_callback((&bridge as *const EventStoreBridge).cast(), 0, &mut out);
        frame_at_callback((&bridge as *const EventStoreBridge).cast(), 0, &mut out);
    }

    let slice = unsafe { out.as_slice() };
    assert_eq!(slice, &[event(10, 1), event(20, 2)]);
    assert_eq!(
        unsafe { (*cache.frames.get()).len() },
        1,
        "upstream history materializes once per analysis pass"
    );
    assert_eq!(
        unsafe { oldest_timestamp_callback((&bridge as *const EventStoreBridge).cast()) },
        10
    );
    assert_eq!(
        unsafe { frame_count_callback((&bridge as *const EventStoreBridge).cast()) },
        2
    );
}

#[test]
fn range_callback_filters_event_history() {
    let mut store = PluginEventHistory::default();
    store.push_frame(&retained_frame(&[event(10, 1), event(20, 2)], 10, 20));
    store.push_frame(&retained_frame(&[event(30, 3), event(40, 4)], 30, 40));
    let cache = EventHistoryMaterializationCache::default();
    let bridge = EventStoreBridge {
        store: &store,
        cache: &cache,
    };
    let mut out_start = usize::MAX;
    let mut out_end = usize::MAX;

    unsafe {
        frame_range_for_timestamps_callback(
            (&bridge as *const EventStoreBridge).cast(),
            15,
            35,
            &mut out_start,
            &mut out_end,
        );
    }

    assert_eq!((out_start, out_end), (0, 2));
}

#[test]
fn sync_from_upstream_captures_frames_without_preview_delivery() {
    let source = LiveEventSource::default();
    let cursor = source.register_cursor(
        "plugin:test",
        CursorPolicy::Lossless {
            backpressure: BackpressureBehavior::FailLoud,
        },
    );
    let first = [CdEvent {
        timestamp: 10,
        x: 1,
        y: 0,
        polarity: true,
    }];
    let second = [CdEvent {
        timestamp: 20,
        x: 2,
        y: 0,
        polarity: false,
    }];
    source
        .append_cd_frame(&first, 10, 10)
        .expect("first frame fits");
    source
        .append_cd_frame(&second, 20, 20)
        .expect("second frame fits");
    let mut store = PluginEventHistory::default();
    store.attach_upstream(source, Some(cursor));

    store.sync_from_upstream().expect("sync succeeds");

    assert_eq!(store.frame_count(), 2);
    assert_eq!(
        store.materialize_frame(0).as_deref(),
        Some(&[event(10, 1)][..])
    );
    assert_eq!(
        store.materialize_frame(1).as_deref(),
        Some(&[FfiCdEvent::new(2, 0, 20, 0)][..])
    );
}

#[test]
fn synced_upstream_frames_survive_ring_eviction_after_cursor_advance() {
    let source = LiveEventSource::with_capacity(3);
    let cursor = source.register_cursor(
        "plugin:test",
        CursorPolicy::Lossless {
            backpressure: BackpressureBehavior::FailLoud,
        },
    );
    source
        .append_cd_frame(
            &[
                CdEvent {
                    timestamp: 10,
                    x: 1,
                    y: 0,
                    polarity: true,
                },
                CdEvent {
                    timestamp: 20,
                    x: 2,
                    y: 0,
                    polarity: true,
                },
            ],
            10,
            20,
        )
        .expect("seed frame fits");
    let mut store = PluginEventHistory::default();
    store.attach_upstream(source.clone(), Some(cursor));
    store.sync_from_upstream().expect("sync advances cursor");

    source
        .append_cd_frame(
            &[
                CdEvent {
                    timestamp: 30,
                    x: 3,
                    y: 0,
                    polarity: true,
                },
                CdEvent {
                    timestamp: 40,
                    x: 4,
                    y: 0,
                    polarity: true,
                },
            ],
            30,
            40,
        )
        .expect("advanced cursor permits eviction");

    assert_eq!(
        store.materialize_frame(0).as_deref(),
        Some(&[event(10, 1), event(20, 2)][..])
    );
}

#[test]
fn missing_manifest_uses_directory_name_for_display() {
    let record = ManagedPlugin {
        spec: PluginSpec {
            entry_dir: PathBuf::from("/tmp/example-plugin"),
            manifest: None,
            display_name: "example-plugin".into(),
        },
        plugin: None,
        load_error: Some("manifest missing".into()),
        enabled: false,
    };

    assert_eq!(record.name(), "example-plugin");
    assert_eq!(record.description(), "");
    assert_eq!(record.domain(), "-");
    assert_eq!(record.version(), "-");
}

#[test]
fn manifest_accepts_stable_control_plane_identity_and_host_capabilities() {
    let plugins_dir = unique_temp_dir("manifest-control-id");
    fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
    fs::write(
        plugins_dir.join("plugin.toml"),
        r#"
id = "example.device"
name = "Example Device"
version = "1.0.0"
min_augur_version = "1.0.0"
host_commands = ["start_recording", "stop_recording"]
"#,
    )
    .expect("manifest is written");

    let manifest = read_manifest(&plugins_dir).expect("manifest is valid");
    assert_eq!(manifest.id.as_deref(), Some("example.device"));
    assert_eq!(manifest.min_augur_version.as_deref(), Some("1.0.0"));
    assert_eq!(
        manifest.host_commands,
        ["start_recording", "stop_recording"]
    );

    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn manifest_defaults_to_no_update_config() {
    let manifest: PluginManifest = toml::from_str(
        r#"
name = "Example Plugin"
version = "1.0.0"
"#,
    )
    .expect("manifest without update metadata is valid");

    assert_eq!(manifest.update, None);
    assert!(!manifest.provides_camera_source);
}

#[test]
fn manifest_parses_minimal_update_config() {
    let manifest: PluginManifest = toml::from_str(
        r#"
name = "Example Plugin"
version = "1.0.0"

[update]
github_repo = "org/repo"
"#,
    )
    .expect("minimal update metadata is valid");

    assert_eq!(
        manifest.update,
        Some(PluginUpdateConfig {
            github_repo: "org/repo".into(),
            asset_prefix: None,
            token_env: None,
        })
    );
}

#[test]
fn manifest_parses_full_update_config() {
    let manifest: PluginManifest = toml::from_str(
        r#"
name = "Example Plugin"
version = "1.0.0"

[update]
github_repo = "org/repo"
asset_prefix = "example-plugin"
token_env = "GITHUB_TOKEN"
"#,
    )
    .expect("full update metadata is valid");

    assert_eq!(
        manifest.update,
        Some(PluginUpdateConfig {
            github_repo: "org/repo".into(),
            asset_prefix: Some("example-plugin".into()),
            token_env: Some("GITHUB_TOKEN".into()),
        })
    );
}

#[test]
fn manifest_rejects_a_newer_host_requirement_before_loading_the_library() {
    let plugins_dir = unique_temp_dir("manifest-newer-host");
    fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
    fs::write(
        plugins_dir.join("plugin.toml"),
        "name = \"Future Plugin\"\nversion = \"1.0.0\"\nmin_augur_version = \"999.0.0\"\n",
    )
    .expect("manifest is written");

    let error = read_manifest(&plugins_dir).expect_err("newer host requirement must fail");
    assert!(error.contains("requires Augur 999.0.0 or newer"), "{error}");
    assert!(error.contains("update Augur"), "{error}");

    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn manifest_rejects_an_invalid_host_requirement() {
    let plugins_dir = unique_temp_dir("manifest-invalid-host-version");
    fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
    fs::write(
        plugins_dir.join("plugin.toml"),
        "name = \"Broken Plugin\"\nversion = \"1.0.0\"\nmin_augur_version = \"current\"\n",
    )
    .expect("manifest is written");

    let error = read_manifest(&plugins_dir).expect_err("invalid semver must fail");
    assert!(
        error.contains("invalid min_augur_version `current`"),
        "{error}"
    );

    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn manifest_rejects_ambiguous_control_plane_identity() {
    let plugins_dir = unique_temp_dir("manifest-invalid-id");
    fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
    fs::write(
        plugins_dir.join("plugin.toml"),
        "id = \"Example Plugin\"\nname = \"Example Plugin\"\nversion = \"1.0.0\"\n",
    )
    .expect("manifest is written");

    let error = read_manifest(&plugins_dir).expect_err("invalid id must fail");
    assert!(error.contains("must start with a lowercase ASCII letter or digit"));

    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn backward_window_jump_drops_the_pre_jump_timeline() {
    let mut store = PluginEventHistory::default();
    store.push_frame(&retained_frame(&[event(100, 1)], 100, 100));
    store.push_frame(&retained_frame(&[event(200, 2)], 200, 200));

    // A restarted source replays low timestamps without an intervening
    // clear. Interleaving them would break the ordering the range queries
    // binary search over.
    store.push_frame(&retained_frame(&[event(50, 3)], 50, 50));

    assert_eq!(store.frame_count(), 1);
    assert_eq!(store.frame_window(0), Some((50, 50)));
    assert_eq!(store.frame_range_for_timestamps(0, 1_000), Some((0, 1)));
    assert_eq!(
        store.materialize_frame(0).as_deref(),
        Some(&[event(50, 3)][..])
    );
}

#[test]
fn attaching_a_different_upstream_drops_the_previous_timeline() {
    let first = LiveEventSource::default();
    let second = LiveEventSource::default();

    let mut store = PluginEventHistory::default();
    store.attach_upstream(first, None);
    store.push_frame(&retained_frame(&[event(1_000, 1)], 1_000, 1_000));
    assert_eq!(store.frame_count(), 1);

    store.attach_upstream(second, None);

    assert_eq!(store.frame_count(), 0);
    assert_eq!(store.memory_usage_bytes(), 0);
    assert_eq!(store.frame_range_for_timestamps(0, 10_000), None);
}

#[test]
fn clearing_history_on_backward_seek_prevents_pre_seek_ranges_from_surviving() {
    let mut store = PluginEventHistory::default();
    store.push_frame(&retained_frame(&[event(100, 1)], 100, 100));
    store.push_frame(&retained_frame(&[event(200, 2)], 200, 200));

    store.clear();
    store.push_frame(&retained_frame(&[event(50, 3)], 50, 50));
    store.push_frame(&retained_frame(&[event(60, 4)], 60, 60));

    assert_eq!(store.frame_count(), 2);
    assert_eq!(store.frame_range_for_timestamps(0, 1_000), Some((0, 2)));
    assert_eq!(
        store.materialize_frame(0).as_deref(),
        Some(&[event(50, 3)][..])
    );
    assert_eq!(
        store.materialize_frame(1).as_deref(),
        Some(&[event(60, 4)][..])
    );
}

#[test]
fn live_worker_drops_stale_epoch_jobs_but_publishes_current_jobs() {
    let plugins_dir = unique_temp_dir("worker-epochs");
    let (worker, rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);
    worker.discontinuity(2, PluginDiscontinuity::SettingsChanged);
    worker.analyze(LiveAnalysisJob {
        epoch: 1,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::new(),
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "stale epoch jobs must not publish results"
    );

    worker.analyze(LiveAnalysisJob {
        epoch: 2,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::new(),
    });
    let result = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("current epoch job should publish a result");
    assert_eq!(result.epoch, 2);

    drop(worker);
    let _ = fs::remove_dir_all(plugins_dir);
}

/// Wait for a frame-independent control result instead of assuming one has already been
/// published.
///
/// The worker ticks the control plane on its own thread every `CONTROL_TICK_INTERVAL`, so
/// sleeping a fixed multiple of that interval and polling once asserts on scheduler latency
/// rather than on behaviour: spawning the thread and scanning the plugin directory can
/// exceed the interval on a loaded CI runner. Polling to a generous deadline still fails if
/// the tick never happens, without turning runner load into a failure.
fn await_control_result(worker: &LiveAnalysisWorker) -> LiveControlResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match worker.try_recv_control() {
            Ok(result) => return result,
            Err(mpsc::TryRecvError::Disconnected) => {
                panic!("worker control channel closed before a periodic result arrived")
            }
            Err(mpsc::TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "no periodic control result within 10s of spawning the worker"
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[test]
fn live_worker_ticks_control_plane_without_analysis_frames() {
    let plugins_dir = unique_temp_dir("worker-control-tick");
    let (worker, _rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);

    let result = await_control_result(&worker);
    assert_eq!(result.execution, ExecutionContext::fail_closed());
    assert!(
        result.host_snapshot_sequence > 0,
        "frame-independent results carry an ordered host-view snapshot"
    );

    drop(worker);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn control_execution_changes_are_acknowledged_before_returning() {
    let plugins_dir = unique_temp_dir("worker-control-revoke");
    let (worker, _rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);
    let live = ExecutionContext {
        mode: augur_plugin_api::ExecutionMode::LiveCapture,
        effects_allowed: true,
        session_id: Some("test".into()),
    };

    worker.set_control_execution(live.clone());
    let mut observed = Vec::new();
    while let Ok(result) = worker.try_recv_control() {
        observed.push(result.execution);
    }
    assert!(observed.contains(&live));

    worker.set_control_execution(ExecutionContext::fail_closed());
    let mut observed = Vec::new();
    while let Ok(result) = worker.try_recv_control() {
        observed.push(result.execution);
    }
    assert!(observed.contains(&ExecutionContext::fail_closed()));

    drop(worker);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn clear_persistent_drops_worker_state_and_stale_echoes() {
    let plugins_dir = unique_temp_dir("worker-clear-persistent");
    let (worker, rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);

    let mut seed = HashMap::new();
    seed.insert("plugin.state".to_owned(), b"old-source".to_vec());
    worker.analyze(LiveAnalysisJob {
        epoch: 1,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: Some(seed),
        persistent_updates: HashMap::new(),
    });
    let seeded = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("seeded job publishes");
    assert_eq!(
        seeded.persistent_data.get("plugin.state"),
        Some(&b"old-source".to_vec())
    );

    worker.clear_persistent(2);
    worker.analyze(LiveAnalysisJob {
        epoch: 2,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::new(),
    });
    let cleared = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("post-clear job publishes");
    assert!(
        cleared.persistent_data.is_empty(),
        "cleared persistent bus must not resurrect old-source values"
    );

    drop(worker);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn coalesced_jobs_take_the_newest_sensor_monitoring_reading() {
    let mut job = LiveAnalysisJob {
        epoch: 1,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: Some(b"older-reading".to_vec()),
        persistent_seed: None,
        persistent_updates: HashMap::new(),
    };
    job.coalesce_with(LiveAnalysisJob {
        epoch: 2,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: Some(b"newer-reading".to_vec()),
        persistent_seed: None,
        persistent_updates: HashMap::new(),
    });

    assert_eq!(
        job.sensor_monitoring_json.as_deref(),
        Some(b"newer-reading".as_slice()),
        "a coalesced job must carry the freshest measurement, not the one it superseded",
    );

    // A host that stopped reporting (panel closed, camera gone) must clear
    // the value rather than pin the last reading onto every later frame.
    job.coalesce_with(LiveAnalysisJob {
        epoch: 3,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::new(),
    });
    assert_eq!(job.sensor_monitoring_json, None);
}

#[test]
fn coalesced_jobs_keep_superseded_persistent_updates() {
    let mut job = LiveAnalysisJob {
        epoch: 1,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::from([("host.queue".to_owned(), Some(b"first".to_vec()))]),
    };
    job.coalesce_with(LiveAnalysisJob {
        epoch: 2,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::from([("host.other".to_owned(), None)]),
    });

    assert_eq!(job.epoch, 2);
    assert_eq!(
        job.persistent_updates.get("host.queue"),
        Some(&Some(b"first".to_vec())),
        "updates from superseded jobs must survive coalescing"
    );
    assert_eq!(job.persistent_updates.get("host.other"), Some(&None));

    let mut persistent = HashMap::new();
    job.apply_persistent_changes(&mut persistent);
    assert_eq!(persistent.get("host.queue"), Some(&b"first".to_vec()));
    assert!(!persistent.contains_key("host.other"));
}

#[test]
fn seeded_coalesce_replaces_older_seed_and_updates() {
    let mut job = LiveAnalysisJob {
        epoch: 1,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: Some(HashMap::from([("stale".to_owned(), b"a".to_vec())])),
        persistent_updates: HashMap::from([("stale.update".to_owned(), Some(b"b".to_vec()))]),
    };
    job.coalesce_with(LiveAnalysisJob {
        epoch: 2,
        frame: empty_preview_frame(),
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: Some(HashMap::from([("fresh".to_owned(), b"c".to_vec())])),
        persistent_updates: HashMap::new(),
    });

    let mut persistent = HashMap::from([("pre".to_owned(), b"x".to_vec())]);
    job.apply_persistent_changes(&mut persistent);
    assert_eq!(
        persistent,
        HashMap::from([("fresh".to_owned(), b"c".to_vec())]),
        "a newer full seed supersedes older seeds, updates, and worker state"
    );
}

fn decoded_series() -> Result<HostDatasetSnapshot, String> {
    Ok(HostDatasetSnapshot::Series1d(Arc::new(
        augur_plugin_api::Series1dV1::default(),
    )))
}

#[test]
fn snapshot_cache_skips_refetch_for_unchanged_nonzero_generations() {
    let mut cache = HostSnapshotCache::default();
    let key = (0usize, "table.demo".to_owned());

    let mut fetches = 0;
    let fetch_once = |cache: &mut HostSnapshotCache, generation: u64, fetches: &mut i32| {
        cache.resolve(
            key.clone(),
            generation,
            || {
                *fetches += 1;
                Ok(Some(b"{}".to_vec()))
            },
            |_| decoded_series(),
        )
    };

    fetch_once(&mut cache, 7, &mut fetches);
    fetch_once(&mut cache, 7, &mut fetches);
    assert_eq!(fetches, 1, "unchanged generation must reuse the payload");

    fetch_once(&mut cache, 8, &mut fetches);
    assert_eq!(fetches, 2, "a changed generation must refetch");
}

#[test]
fn snapshot_cache_derives_a_stable_generation_from_content() {
    let mut cache = HostSnapshotCache::default();
    let key = (0usize, "table.genless".to_owned());

    let mut decodes = 0;
    let resolve = |cache: &mut HostSnapshotCache, bytes: &'static [u8], decodes: &mut i32| {
        cache.resolve(
            key.clone(),
            0,
            || Ok(Some(bytes.to_vec())),
            |_| {
                *decodes += 1;
                decoded_series()
            },
        )
    };

    let (first, _) = resolve(&mut cache, b"{\"a\":1}", &mut decodes);
    let (second, _) = resolve(&mut cache, b"{\"a\":1}", &mut decodes);
    assert_ne!(
        first, 0,
        "a provider without a counter still reports a nonzero generation"
    );
    assert_eq!(
        first, second,
        "identical bytes must map to the same generation so consumers can cache"
    );
    assert_eq!(decodes, 1, "unchanged bytes must skip the JSON decode");

    let (third, _) = resolve(&mut cache, b"{\"a\":2}", &mut decodes);
    assert_ne!(second, third, "changed bytes must change the generation");
    assert_eq!(decodes, 2, "changed bytes must be decoded");
}

#[test]
fn reset_requests_lets_a_recycled_request_id_reach_the_target_again() {
    let mut state = ControlPlaneState::default();
    let key = ("workflow".to_owned(), 1u64);
    let request = HostCommandRequest {
        request_id: 1,
        command: HostCommand::StopRecording,
    };
    state.record_host_request(key.clone(), request.clone());
    state.resolve_host_request(
        "workflow".to_owned(),
        HostCommandReply {
            request_id: 1,
            outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                code: "no_plugin_recording".into(),
                message: String::new(),
            },
        },
    );
    assert!(state.host_requests.contains_key(&key));

    // A reload recreates the plugin, whose counter restarts at 1.
    state.reset_requests();
    assert!(
        !state.host_requests.contains_key(&key),
        "a recycled request id must not alias the previous instance's entry"
    );
}

#[test]
fn host_reply_cache_is_write_once() {
    let mut state = ControlPlaneState::default();
    let key = ("workflow".to_owned(), 1u64);
    state.record_host_request(
        key.clone(),
        HostCommandRequest {
            request_id: 1,
            command: HostCommand::StartRecording {
                run_id: "run-1".into(),
                base_path: "/tmp".into(),
                root_dir: None,
                metadata: Default::default(),
            },
        },
    );
    let started = HostCommandReply {
        request_id: 1,
        outcome: augur_plugin_api::HostCommandOutcome::RecordingStarted {
            actual_raw_path: "/tmp/run-1.raw".into(),
            started_at: "2026-07-24T00:00:00Z".into(),
        },
    };
    state.resolve_host_request("workflow".to_owned(), started);
    // The operator stopped the run, so finalization is delivered under the
    // *start* id; it must not displace the cached start outcome.
    state.resolve_host_request(
        "workflow".to_owned(),
        HostCommandReply {
            request_id: 1,
            outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                code: "later".into(),
                message: String::new(),
            },
        },
    );
    let (_, cached) = &state.host_requests[&key];
    assert!(
        matches!(
            cached,
            Some(HostCommandReply {
                outcome: augur_plugin_api::HostCommandOutcome::RecordingStarted { .. },
                ..
            })
        ),
        "the first reply wins so a duplicate emission replays the start outcome"
    );
    assert_eq!(
        state.host_replies["workflow"].len(),
        2,
        "both replies are still delivered to the plugin inbox"
    );
}

#[test]
fn answered_host_requests_are_evicted_but_in_flight_ones_survive() {
    let mut state = ControlPlaneState::default();
    let in_flight = ("workflow".to_owned(), 0u64);
    state.record_host_request(
        in_flight.clone(),
        HostCommandRequest {
            request_id: 0,
            command: HostCommand::StopRecording,
        },
    );
    for request_id in 1..=(MAX_RETAINED_CONTROL_REQUESTS as u64 + 64) {
        let key = ("workflow".to_owned(), request_id);
        state.record_host_request(
            key,
            HostCommandRequest {
                request_id,
                command: HostCommand::StopRecording,
            },
        );
        state.resolve_host_request(
            "workflow".to_owned(),
            HostCommandReply {
                request_id,
                outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                    code: "no_plugin_recording".into(),
                    message: String::new(),
                },
            },
        );
    }
    assert!(
        state.host_requests.len() <= MAX_RETAINED_CONTROL_REQUESTS + 1,
        "answered entries must be evicted, got {}",
        state.host_requests.len()
    );
    assert!(
        state.host_requests.contains_key(&in_flight),
        "a request still awaiting its reply must never be evicted"
    );
}

#[test]
fn decode_dataset_snapshot_validates_tables_against_schema() {
    let descriptor = HostDatasetDescriptor {
        id: "table.demo".into(),
        title: "Demo".into(),
        kind: HostDatasetKind::TableV1(augur_plugin_api::TableSchema {
            columns: vec![augur_plugin_api::TableColumn {
                id: "x".into(),
                title: "X".into(),
                value_type: augur_plugin_api::TableValueType::F64,
            }],
            ..Default::default()
        }),
        empty_message: String::new(),
        display: None,
        relations: Vec::new(),
    };

    let valid = serde_json::json!({
        "columns": [{ "column_id": "x", "values": { "value_type": "f64", "values": [1.5] } }]
    });
    let decoded = decode_dataset_snapshot(&descriptor, &serde_json::to_vec(&valid).unwrap())
        .expect("valid table decodes");
    let HostDatasetSnapshot::Table(table) = decoded else {
        panic!("expected table payload");
    };
    assert_eq!(table.row_count(), 1);

    let wrong_type = serde_json::json!({
        "columns": [{ "column_id": "x", "values": { "value_type": "u64", "values": [1] } }]
    });
    let err = decode_dataset_snapshot(&descriptor, &serde_json::to_vec(&wrong_type).unwrap())
        .expect_err("schema mismatch must fail");
    assert!(err.contains("has type"));
}

#[test]
fn detach_keeps_borrowed_cursors_registered() {
    let source = LiveEventSource::default();
    let controller_cursor = source.register_cursor(
        "plugin-runtime",
        CursorPolicy::Lossless {
            backpressure: BackpressureBehavior::FailLoud,
        },
    );

    let mut store = PluginEventHistory::default();
    store.attach_upstream(source.clone(), Some(controller_cursor));
    store.detach_upstream();

    assert!(
        source.drain_cursor_frames(controller_cursor).is_ok(),
        "borrowed controller cursor must survive detach so it can be re-attached"
    );

    store.attach_upstream(source.clone(), None);
    let owned_cursor = store.upstream_cursor.expect("owned cursor registered");
    store.detach_upstream();
    assert!(
        source.drain_cursor_frames(owned_cursor).is_err(),
        "self-registered cursors are unregistered on detach"
    );
}

unsafe extern "C" fn stub_create() -> *mut c_void {
    std::ptr::null_mut()
}

unsafe extern "C" fn stub_destroy(_: *mut c_void) {}

unsafe extern "C" fn stub_string(_: *const c_void) -> FfiString {
    FfiString::default()
}

unsafe extern "C" fn stub_reset(_: *mut c_void) {}

unsafe extern "C" fn stub_on_discontinuity(_: *mut c_void, _: PluginDiscontinuity) {}

unsafe extern "C" fn stub_input_kind(_: *const c_void) -> PluginInput {
    PluginInput::FrameOnly
}

unsafe extern "C" fn stub_capabilities(_: *const c_void) -> PluginCapabilities {
    PluginCapabilities::default()
}

unsafe extern "C" fn stub_num_dependencies(_: *const c_void) -> usize {
    0
}

unsafe extern "C" fn stub_dependency(_: *const c_void, _: usize) -> FfiString {
    FfiString::default()
}

unsafe extern "C" fn stub_process_frame(
    _: *mut c_void,
    _: *const FfiPreviewFrame,
    _: *mut FfiOutputCallbacks,
    _: *mut FfiPluginContext,
    _: *const FfiEventStoreHandle,
) {
}

unsafe extern "C" fn stub_on_action(
    _: *mut c_void,
    _: FfiSlice<u8>,
    _: augur_plugin_api::FfiExecutionContext,
    _: *mut *const u8,
    _: *mut usize,
) -> bool {
    true
}

unsafe extern "C" fn stub_json(_: *const c_void, _: *mut *const u8, _: *mut usize) {}

unsafe extern "C" fn stub_get_setting(
    _: *const c_void,
    _: FfiString,
    _: *mut *const u8,
    _: *mut usize,
) -> bool {
    false
}

unsafe extern "C" fn stub_set_setting(_: *mut c_void, _: FfiString, _: FfiSlice<u8>) -> bool {
    false
}

unsafe extern "C" fn stub_host_view_dataset(
    _: *const c_void,
    _: FfiString,
    _: *mut *const u8,
    _: *mut usize,
) -> bool {
    false
}

unsafe extern "C" fn stub_host_view_dataset_generation(_: *const c_void, _: FfiString) -> u64 {
    0
}

pub(super) fn test_vtable() -> PluginVTable {
    PluginVTable {
        vtable_size: std::mem::size_of::<PluginVTable>(),
        abi_version: PLUGIN_ABI_VERSION,
        create: stub_create,
        destroy: stub_destroy,
        name: stub_string,
        description: stub_string,
        reset: stub_reset,
        on_discontinuity: stub_on_discontinuity,
        input_kind: stub_input_kind,
        capabilities: stub_capabilities,
        num_dependencies: stub_num_dependencies,
        dependency: stub_dependency,
        process_frame: stub_process_frame,
        on_action: stub_on_action,
        settings_schema: stub_json,
        get_setting: stub_get_setting,
        set_setting: stub_set_setting,
        status_entries: stub_json,
        host_views: stub_json,
        host_view_dataset: stub_host_view_dataset,
        host_view_dataset_generation: stub_host_view_dataset_generation,
        control_vtable: std::ptr::null(),
        source_vtable: std::ptr::null(),
    }
}

#[test]
fn validate_plugin_vtable_rejects_abi_mismatches() {
    let mut vtable = test_vtable();
    vtable.abi_version = PLUGIN_ABI_VERSION - 1;

    let err = match validate_plugin_vtable(&vtable) {
        Ok(_) => panic!("abi mismatch should fail"),
        Err(err) => err,
    };
    assert!(err.contains("plugin ABI mismatch"));
}

#[test]
fn validate_plugin_vtable_rejects_invalid_function_pointers() {
    let mut vtable = test_vtable();
    vtable.create =
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> *mut c_void>(0xa0) };

    let err = match validate_plugin_vtable(&vtable) {
        Ok(_) => panic!("obviously invalid function pointer should fail"),
        Err(err) => err,
    };
    assert!(err.contains("invalid function pointers"));
}

fn analysis_job(epoch: u64, timestamp_us: u64) -> LiveAnalysisJob {
    let mut frame = empty_preview_frame();
    frame.window_start_us = timestamp_us;
    frame.window_end_us = timestamp_us + 1;
    LiveAnalysisJob {
        epoch,
        frame,
        execution: ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::new(),
    }
}

#[test]
fn admission_bounds_pending_frames_and_preserves_clear_barriers() {
    let inbox = SharedWorkerInbox::default();
    for index in 0..1_000 {
        let mut job = analysis_job(1, index);
        job.persistent_updates
            .insert(format!("key{index}"), Some(index.to_le_bytes().to_vec()));
        assert!(inbox.send(LiveAnalysisCommand::Analyze(Box::new(job))));
    }
    {
        let state = inbox.state.lock().unwrap();
        assert_eq!(state.replaced_frames, 999);
        assert!(state.commands.is_empty());
        assert_eq!(
            state.pending_frame.as_ref().unwrap().frame.window_start_us,
            999
        );
        assert_eq!(
            state
                .pending_frame
                .as_ref()
                .unwrap()
                .persistent_updates
                .len(),
            1_000
        );
    }
    inbox.send(LiveAnalysisCommand::ClearPersistent { epoch: 2 });
    let mut fresh = analysis_job(2, 1_000);
    fresh
        .persistent_updates
        .insert("after_clear".into(), Some(b"new".to_vec()));
    inbox.send(LiveAnalysisCommand::Analyze(Box::new(fresh)));
    // A delayed stale producer cannot replace the newest epoch/frame.
    inbox.send(LiveAnalysisCommand::Analyze(Box::new(analysis_job(
        1, 9_999,
    ))));
    assert!(matches!(
        inbox.recv_timeout(Duration::ZERO),
        Some(LiveAnalysisCommand::ClearPersistent { epoch: 2 })
    ));
    let Some(LiveAnalysisCommand::Analyze(mut job)) = inbox.recv_timeout(Duration::ZERO) else {
        panic!("newest frame is pending")
    };
    let mut persistent = HashMap::new();
    job.apply_persistent_changes(&mut persistent);
    assert_eq!(job.epoch, 2);
    assert_eq!(job.frame.window_start_us, 1_000);
    assert_eq!(
        persistent,
        HashMap::from([("after_clear".to_owned(), b"new".to_vec())])
    );
    inbox.close();
    assert!(
        !inbox.send(LiveAnalysisCommand::Analyze(Box::new(analysis_job(
            2, 2_000
        ))))
    );
}

#[test]
fn replacing_control_display_preserves_host_requests_across_epochs() {
    let mailbox = SnapshotMailbox::default();
    for epoch in 1..=100 {
        mailbox.publish(
            LiveControlResult {
                epoch,
                execution: ExecutionContext::fail_closed(),
                ui_descriptors: Vec::new(),
                plugins: Vec::new(),
                camera_sources: Vec::new(),
                host_snapshot_sequence: epoch,
                host_snapshots: Vec::new(),
                host_requests: vec![RoutedHostCommandRequest {
                    source_plugin_id: "fixture".into(),
                    request: HostCommandRequest {
                        request_id: epoch,
                        command: HostCommand::StopRecording,
                    },
                }],
                action_outcomes: Vec::new(),
                warnings: vec![format!("warning{epoch}")],
                event_store_usage_bytes: 0,
                event_store_frame_count: 0,
            },
            merge_control_results,
        );
    }
    let result = mailbox.try_recv().unwrap();
    assert_eq!(result.epoch, 100);
    assert_eq!(
        result
            .host_requests
            .iter()
            .map(|request| request.request.request_id)
            .collect::<Vec<_>>(),
        (1..=100).collect::<Vec<_>>()
    );
    assert_eq!(result.warnings.len(), 100);
    assert!(matches!(mailbox.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert_eq!(mailbox.state.lock().unwrap().replaced, 99);
}

#[test]
fn inline_history_ffi_borrows_stable_segments_across_plugins_and_passes() {
    let mut store = PluginEventHistory::default();
    store.push_upstream_batch(LiveEventFrameBatch {
        events: vec![event(10, 1), event(20, 2)],
        event_range: 0..2,
        window_start_us: 10,
        window_end_us: 20,
    });
    let PluginEventFrameData::Inline(events) = &store.frames[0].data else {
        panic!("inline batch")
    };
    let expected = events.as_ptr();
    for _pass in 0..3 {
        let cache = EventHistoryMaterializationCache::default();
        let bridge = EventStoreBridge {
            store: &store,
            cache: &cache,
        };
        let mut out = FfiEventFrame::empty();
        for _plugin in 0..4 {
            // SAFETY: the bridge and immutable store outlive all descriptors.
            assert!(unsafe {
                frame_at_callback((&bridge as *const EventStoreBridge).cast(), 0, &mut out)
            });
            let actual = unsafe { out.as_slice() };
            assert_eq!(actual.as_ptr(), expected);
            assert_eq!(actual, &[event(10, 1), event(20, 2)]);
        }
        assert_eq!(
            cache.read_stats(),
            EventHistoryReadStats {
                borrowed_bytes: (8 * std::mem::size_of::<FfiCdEvent>()) as u64,
                copied_bytes: 0
            }
        );
        assert!(unsafe { &*cache.frames.get() }.is_empty());
    }
    // Eviction and reset occur only after every call-scoped descriptor expires.
    store.set_memory_budget(1);
    store.push_upstream_batch(LiveEventFrameBatch {
        events: vec![event(30, 3)],
        event_range: 2..3,
        window_start_us: 30,
        window_end_us: 30,
    });
    assert_eq!(store.frame_count(), 1);
    assert_eq!(store.oldest_timestamp_us(), Some(30));
    store.clear();
    assert_eq!(store.frame_count(), 0);
}

#[test]
fn stable_control_service_ticks_do_not_request_repaint() {
    let plugins_dir = unique_temp_dir("worker-notifications");
    let mut state = WorkerState::new(plugins_dir.clone(), 1024);
    let mailbox = SnapshotMailbox::default();
    let notifications = WorkerNotifications::default();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let callback_count = Arc::clone(&count);
    *notifications.repaint.lock().unwrap() = Some(Arc::new(move || {
        callback_count.fetch_add(1, Ordering::Relaxed);
    }));
    for _ in 0..20 {
        state.publish_control(&mailbox, &notifications);
    }
    assert_eq!(count.load(Ordering::Relaxed), 1);
    state.active_epoch = 1;
    state.publish_control(&mailbox, &notifications);
    assert_eq!(count.load(Ordering::Relaxed), 2);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn analysis_results_are_replaced_without_blocking_a_paused_consumer() {
    let plugins_dir = unique_temp_dir("worker-results-bound");
    let (worker, receiver) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024);
    for index in 0..20 {
        worker.analyze(analysis_job(1, index));
        let deadline = Instant::now() + Duration::from_secs(2);
        while worker.queue_stats().pending_frames != 0 {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(result) = receiver.try_recv() {
            if !result.output.warnings.is_empty() || worker.queue_stats().replaced_results > 0 {
                break;
            }
            if result.epoch == 1 {
                // Any published result proves non-blocking slot replacement.
            }
        }
        if worker.queue_stats().replaced_results > 0 && receiver.try_recv().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert!(worker.queue_stats().replaced_results > 0);
    drop(worker);
    // Mailbox closure does not discard the latest already-published result.
    // Drain that value before checking the separate disconnected semantics.
    while receiver.try_recv().is_ok() {}
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
#[ignore = "release measurement; run with --release --ignored --nocapture"]
fn performance_history_borrow_comparison() {
    use std::hint::black_box;
    let mut store = PluginEventHistory::default();
    for frame in 0..50_u64 {
        store.push_upstream_batch(LiveEventFrameBatch {
            events: (0..10_000)
                .map(|index| event(frame * 10_000 + index, index as u16))
                .collect(),
            event_range: frame * 10_000..(frame + 1) * 10_000,
            window_start_us: frame * 10_000,
            window_end_us: (frame + 1) * 10_000 - 1,
        });
    }
    let passes = 30;
    let copied = (store.memory_usage_bytes() * passes) as u64;
    let before = Instant::now();
    for _ in 0..passes {
        for index in 0..store.frame_count() {
            black_box(store.materialize_frame(index).unwrap());
        }
    }
    let clone_time = before.elapsed();
    let before = Instant::now();
    let mut total = EventHistoryReadStats::default();
    for _ in 0..passes {
        let cache = EventHistoryMaterializationCache::default();
        let bridge = EventStoreBridge {
            store: &store,
            cache: &cache,
        };
        for index in 0..store.frame_count() {
            let mut out = FfiEventFrame::empty();
            unsafe {
                assert!(frame_at_callback(
                    (&bridge as *const EventStoreBridge).cast(),
                    index,
                    &mut out
                ));
            }
            black_box(unsafe { out.as_slice() });
        }
        total.borrowed_bytes += cache.read_stats().borrowed_bytes;
        total.copied_bytes += cache.read_stats().copied_bytes;
    }
    let borrow_time = before.elapsed();
    assert_eq!(total.copied_bytes, 0);
    assert_eq!(total.borrowed_bytes, copied);
    eprintln!("history clone={clone_time:?} borrow={borrow_time:?} baseline_copied_bytes={copied} optimized_copied_bytes={} passes={passes} events=500000", total.copied_bytes);
}

struct SlowPluginFixture {
    entered: mpsc::Sender<()>,
    gate: Arc<(Mutex<bool>, Condvar)>,
    seen: Arc<Mutex<Vec<(u64, usize)>>>,
    first_call: bool,
}

unsafe extern "C" fn slow_fixture_process(
    instance: *mut c_void,
    frame: *const FfiPreviewFrame,
    _: *mut FfiOutputCallbacks,
    _: *mut FfiPluginContext,
    history: *const FfiEventStoreHandle,
) {
    // SAFETY: the test owns this instance until the worker drops the plugin.
    let fixture = unsafe { &mut *instance.cast::<SlowPluginFixture>() };
    let frame = unsafe { &*frame };
    let history = unsafe { &*history };
    let count = unsafe { (history.frame_count)(history.ctx) };
    fixture
        .seen
        .lock()
        .unwrap()
        .push((frame.window_start_us, count));
    if !fixture.first_call {
        fixture.first_call = true;
        let _ = fixture.entered.send(());
        let (gate, ready) = &*fixture.gate;
        let guard = gate.lock().unwrap();
        drop(ready.wait_while(guard, |released| !*released).unwrap());
    }
}

unsafe extern "C" fn slow_fixture_destroy(instance: *mut c_void) {
    // SAFETY: the fixture was allocated with Box::into_raw exactly once.
    drop(unsafe { Box::from_raw(instance.cast::<SlowPluginFixture>()) });
}

pub(super) fn test_fixture_plugin(
    name: &str,
    instance: *mut c_void,
    vtable: PluginVTable,
    input_kind: PluginInput,
    capabilities: PluginCapabilities,
) -> ManagedPlugin {
    #[cfg(unix)]
    let library = libloading::os::unix::Library::this().into();
    #[cfg(windows)]
    let library = libloading::os::windows::Library::this().unwrap().into();
    let manifest = PluginManifest {
        id: None,
        name: name.into(),
        version: "1.0.0".into(),
        min_augur_version: None,
        description: None,
        help: None,
        domain: None,
        library: None,
        host_commands: Vec::new(),
        provides_camera_source: false,
        update: None,
    };
    ManagedPlugin {
        spec: PluginSpec {
            entry_dir: PathBuf::new(),
            manifest: Some(manifest.clone()),
            display_name: manifest.name.clone(),
        },
        load_error: None,
        enabled: false,
        plugin: Some(DynPlugin {
            lib: Arc::new(library),
            vtable,
            control_vtable: None,
            source_vtable: None,
            active_source_sessions: Arc::new(AtomicUsize::new(0)),
            instance,
            manifest,
            cached_name: name.into(),
            cached_description: String::new(),
            cached_schema: SettingsSchema::default(),
            cached_dependencies: Vec::new(),
            input_kind,
            capabilities,
            cached_setting_values: HashMap::new(),
            cached_status_entries: None,
            schema_fetched_at: None,
        }),
    }
}

fn slow_fixture_plugin(fixture: SlowPluginFixture) -> ManagedPlugin {
    let mut vtable = test_vtable();
    vtable.process_frame = slow_fixture_process;
    vtable.destroy = slow_fixture_destroy;
    let mut record = test_fixture_plugin(
        "slow-fixture",
        Box::into_raw(Box::new(fixture)).cast(),
        vtable,
        PluginInput::FrameOnly,
        PluginCapabilities {
            retained_event_history: true,
        },
    );
    record.set_enabled(true);
    record
}

#[test]
fn slow_plugin_bounds_backlog_keeps_history_and_acknowledges_control() {
    let plugins_dir = unique_temp_dir("slow-plugin");
    let inbox = Arc::new(SharedWorkerInbox::default());
    let results = Arc::new(SnapshotMailbox::default());
    let control = Arc::new(SnapshotMailbox::default());
    let (entered_tx, entered_rx) = mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let fixture = SlowPluginFixture {
        entered: entered_tx,
        gate: Arc::clone(&gate),
        seen: Arc::clone(&seen),
        first_call: false,
    };
    let worker_inbox = Arc::clone(&inbox);
    let worker_results = Arc::clone(&results);
    let worker_control = Arc::clone(&control);
    let join = thread::spawn(move || {
        let mut state = WorkerState::new(plugins_dir, 1024 * 1024);
        state.manager.records.push(slow_fixture_plugin(fixture));
        run_live_analysis_loop(
            state,
            &worker_inbox,
            &worker_results,
            &worker_control,
            &WorkerNotifications::default(),
            &AtomicBool::new(false),
        );
    });
    let mut first = analysis_job(1, 0);
    first.frame = retained_frame(&[event(0, 1)], 0, 0);
    let source = first.frame.event_source.clone().unwrap();
    for timestamp in 1..=10 {
        source
            .append_cd_frame(
                &[CdEvent {
                    x: 1,
                    y: 0,
                    timestamp,
                    polarity: true,
                }],
                timestamp,
                timestamp,
            )
            .unwrap();
    }
    inbox.send(LiveAnalysisCommand::Analyze(Box::new(first)));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    for timestamp in 11..=110 {
        let range = source
            .append_cd_frame(
                &[CdEvent {
                    x: 1,
                    y: 0,
                    timestamp,
                    polarity: true,
                }],
                timestamp,
                timestamp,
            )
            .unwrap();
        let mut job = analysis_job(1, timestamp);
        job.frame.event_source = Some(source.clone());
        job.frame.event_range = Some(range);
        job.persistent_updates
            .insert(format!("update{timestamp}"), Some(vec![1]));
        inbox.send(LiveAnalysisCommand::Analyze(Box::new(job)));
    }
    {
        let pending = inbox.state.lock().unwrap();
        assert!(pending.pending_frame.is_some());
        assert_eq!(pending.replaced_frames, 99);
        assert_eq!(
            pending
                .pending_frame
                .as_ref()
                .unwrap()
                .persistent_updates
                .len(),
            100
        );
    }
    let (ack_tx, ack_rx) = mpsc::sync_channel(0);
    inbox.send(LiveAnalysisCommand::SetControlExecution {
        execution: ExecutionContext::fail_closed(),
        ack: ack_tx,
    });
    let started = Instant::now();
    *gate.0.lock().unwrap() = true;
    gate.1.notify_one();
    ack_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    let receiver = LiveAnalysisReceiver {
        mailbox: Arc::clone(&results),
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let latest = loop {
        let result = receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if result.persistent_data.len() == 100 {
            break result;
        }
    };
    assert_eq!(latest.persistent_data.len(), 100);
    assert_eq!(&*seen.lock().unwrap(), &[(0, 11), (110, 111)]);
    inbox.send(LiveAnalysisCommand::Stop);
    join.join().unwrap();
}

#[test]
fn epoch_controls_preserve_updates_until_an_explicit_clear_or_seed() {
    for command in [
        LiveAnalysisCommand::SetPluginEnabled {
            epoch: 2,
            index: 0,
            enabled: false,
        },
        LiveAnalysisCommand::ScanPlugins { epoch: 2 },
        LiveAnalysisCommand::Discontinuity {
            epoch: 2,
            reason: PluginDiscontinuity::SettingsChanged,
        },
    ] {
        let inbox = SharedWorkerInbox::default();
        let mut old = analysis_job(1, 1);
        old.persistent_updates
            .insert("before".into(), Some(vec![1]));
        inbox.send(LiveAnalysisCommand::Analyze(Box::new(old)));
        inbox.send(command);
        inbox.send(LiveAnalysisCommand::Analyze(Box::new(analysis_job(2, 2))));
        assert!(!matches!(
            inbox.recv_timeout(Duration::ZERO),
            Some(LiveAnalysisCommand::Analyze(_))
        ));
        let Some(LiveAnalysisCommand::Analyze(job)) = inbox.recv_timeout(Duration::ZERO) else {
            panic!("latest job")
        };
        assert_eq!(job.epoch, 2);
        assert!(job.persistent_updates.contains_key("before"));
    }
}

#[test]
#[ignore = "60 second idle/process-CPU measurement; run alone with --release --ignored --nocapture"]
fn performance_idle_worker_notifications() {
    let plugins_dir = unique_temp_dir("idle-worker");
    let (worker, receiver) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024);
    let notifications = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&notifications);
    worker.set_repaint_callback(Arc::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    await_control_result(&worker);
    let baseline = notifications.load(Ordering::Relaxed);
    let process = || {
        Command::new("ps")
            .args(["-o", "time=,rss=", "-p", &std::process::id().to_string()])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let before_cpu_rss = process();
    let started = Instant::now();
    thread::sleep(Duration::from_secs(60));
    let idle_duration = started.elapsed();
    let after_cpu_rss = process();
    assert_eq!(notifications.load(Ordering::Relaxed), baseline);
    let control = worker.try_recv_control().unwrap();
    let update_started = Instant::now();
    worker.analyze(analysis_job(1, 1));
    receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    let update_latency = update_started.elapsed();
    let stop_started = Instant::now();
    drop(worker);
    let stop_latency = stop_started.elapsed();
    eprintln!("idle_worker elapsed={idle_duration:?} initial_notifications={baseline} idle_repaints=0 service_ticks={} update_latency={update_latency:?} stop_latency={stop_latency:?} before_cpu_time_rss={before_cpu_rss:?} after_cpu_time_rss={after_cpu_rss:?} baseline_gui_poll_checks=1200", control.host_snapshot_sequence);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
#[ignore = "release backlog/RSS comparison; AUGUR_ANALYSIS_BACKLOG_MODE=unbounded or slot"]
fn performance_backlog_admission() {
    let mode = std::env::var("AUGUR_ANALYSIS_BACKLOG_MODE").unwrap_or_else(|_| "slot".into());
    assert!(matches!(mode.as_str(), "unbounded" | "slot"));
    let (sender, receiver) = mpsc::channel();
    let inbox = SharedWorkerInbox::default();
    let mut admission_us = Vec::new();
    let mut frame_bytes = 0;
    for index in 0..64 {
        let mut job = analysis_job(1, index);
        job.frame = augur_core::pipeline::accumulate_compact_frame(
            &[],
            &[],
            1280,
            720,
            index,
            index + 1,
            false,
        );
        // Touch the pages so the separate-process RSS probe includes them.
        job.frame.pixels.fill(1);
        job.frame.pixels_on.fill(1);
        job.frame.pixels_off.fill(1);
        frame_bytes = (job.frame.pixels.len()
            + job.frame.pixels_on.len()
            + job.frame.pixels_off.len())
            * std::mem::size_of::<u16>()
            + (job.frame.cached_total_histogram.len() + job.frame.cached_signed_histogram.len())
                * std::mem::size_of::<u64>();
        let started = Instant::now();
        if mode == "unbounded" {
            sender.send(job).unwrap();
        } else {
            assert!(inbox.send(LiveAnalysisCommand::Analyze(Box::new(job))));
        }
        admission_us.push(started.elapsed().as_secs_f64() * 1e6);
    }
    thread::sleep(Duration::from_millis(20));
    let (pending, replaced, oldest_age_ms) = if mode == "unbounded" {
        let oldest = receiver.try_recv().unwrap();
        let age = oldest.frame.produced_at.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(oldest.frame.window_start_us, 0);
        (64, 0, age)
    } else {
        let state = inbox.state.lock().unwrap();
        let latest = state.pending_frame.as_ref().unwrap();
        assert_eq!(latest.frame.window_start_us, 63);
        (
            1,
            state.replaced_frames,
            latest.frame.produced_at.elapsed().as_secs_f64() * 1000.0,
        )
    };
    admission_us.sort_by(f64::total_cmp);
    eprintln!("analysis_backlog mode={mode} submitted=64 pending={pending} replaced={replaced} pending_payload_bytes={} oldest_age_ms={oldest_age_ms:.3} admission_median_us={:.3} admission_p95_us={:.3}", frame_bytes * pending, admission_us[32], admission_us[60]);
}

struct OrderFixture {
    name: &'static str,
    deps: &'static [&'static str],
    log: Arc<Mutex<Vec<(&'static str, usize)>>>,
    discontinuities: Arc<Mutex<Vec<PluginDiscontinuity>>>,
    action_log: Arc<Mutex<Vec<String>>>,
    action_error: Option<&'static str>,
}

unsafe extern "C" fn order_fixture_name(instance: *const c_void) -> FfiString {
    let fixture = unsafe { &*instance.cast::<OrderFixture>() };
    FfiString::from(fixture.name)
}

unsafe extern "C" fn order_fixture_num_deps(instance: *const c_void) -> usize {
    let fixture = unsafe { &*instance.cast::<OrderFixture>() };
    fixture.deps.len()
}

unsafe extern "C" fn order_fixture_dep(instance: *const c_void, index: usize) -> FfiString {
    let fixture = unsafe { &*instance.cast::<OrderFixture>() };
    fixture
        .deps
        .get(index)
        .copied()
        .map(FfiString::from)
        .unwrap_or_default()
}

unsafe extern "C" fn order_fixture_process(
    instance: *mut c_void,
    frame: *const FfiPreviewFrame,
    _: *mut FfiOutputCallbacks,
    _: *mut FfiPluginContext,
    _: *const FfiEventStoreHandle,
) {
    let fixture = unsafe { &*instance.cast::<OrderFixture>() };
    let frame = unsafe { &*frame };
    let events_len = unsafe { frame.events.as_slice() }.len();
    fixture.log.lock().unwrap().push((fixture.name, events_len));
}

unsafe extern "C" fn order_fixture_discontinuity(
    instance: *mut c_void,
    reason: PluginDiscontinuity,
) {
    let fixture = unsafe { &*instance.cast::<OrderFixture>() };
    fixture.discontinuities.lock().unwrap().push(reason);
}

unsafe extern "C" fn order_fixture_on_action(
    instance: *mut c_void,
    request_json: FfiSlice<u8>,
    _: augur_plugin_api::FfiExecutionContext,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    let fixture = unsafe { &mut *instance.cast::<OrderFixture>() };
    let req: PluginActionRequest =
        serde_json::from_slice(unsafe { request_json.as_slice() }).unwrap();
    fixture.action_log.lock().unwrap().push(req.action_id);
    if let Some(msg) = fixture.action_error {
        unsafe {
            *out_ptr = msg.as_ptr();
            *out_len = msg.len();
        }
        false
    } else {
        unsafe {
            *out_ptr = std::ptr::null();
            *out_len = 0;
        }
        true
    }
}

unsafe extern "C" fn order_fixture_destroy(instance: *mut c_void) {
    drop(unsafe { Box::from_raw(instance.cast::<OrderFixture>()) });
}

type DagRecordTuple = (
    ManagedPlugin,
    Arc<Mutex<Vec<PluginDiscontinuity>>>,
    Arc<Mutex<Vec<String>>>,
);

fn make_dag_record(
    id: Option<&str>,
    name: &'static str,
    input_kind: PluginInput,
    deps: &'static [&'static str],
    log: Arc<Mutex<Vec<(&'static str, usize)>>>,
    enabled: bool,
) -> DagRecordTuple {
    let discontinuities = Arc::new(Mutex::new(Vec::new()));
    let action_log = Arc::new(Mutex::new(Vec::new()));
    let fixture = Box::new(OrderFixture {
        name,
        deps,
        log,
        discontinuities: Arc::clone(&discontinuities),
        action_log: Arc::clone(&action_log),
        action_error: None,
    });
    let mut vtable = test_vtable();
    vtable.name = order_fixture_name;
    vtable.num_dependencies = order_fixture_num_deps;
    vtable.dependency = order_fixture_dep;
    vtable.process_frame = order_fixture_process;
    vtable.on_discontinuity = order_fixture_discontinuity;
    vtable.on_action = order_fixture_on_action;
    vtable.destroy = order_fixture_destroy;
    let mut record = test_fixture_plugin(
        name,
        Box::into_raw(fixture).cast(),
        vtable,
        input_kind,
        Default::default(),
    );
    record.spec.manifest.as_mut().unwrap().id = id.map(str::to_owned);
    if let Some(plugin) = record.plugin_mut() {
        plugin.manifest.id = id.map(str::to_owned);
        plugin.cached_dependencies = deps.iter().map(|s| (*s).to_owned()).collect();
    }
    record.set_enabled(enabled);
    (record, discontinuities, action_log)
}

#[test]
fn host_managed_enable_toggle_delivers_disabled_discontinuity_once() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (mut record, discontinuities, _) = make_dag_record(
        Some("test.toggle"),
        "Toggle",
        PluginInput::FrameOnly,
        &[],
        log,
        false,
    );
    assert!(!record.enabled());
    assert!(!record.set_enabled(false));
    assert!(discontinuities.lock().unwrap().is_empty());

    assert!(record.set_enabled(true));
    assert!(record.enabled());
    assert!(discontinuities.lock().unwrap().is_empty());

    assert!(record.set_enabled(false));
    assert!(!record.enabled());
    assert_eq!(
        *discontinuities.lock().unwrap(),
        vec![PluginDiscontinuity::Disabled]
    );
}

#[test]
fn an_image_without_its_events_is_not_analyzed_as_an_empty_one() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (record, _, _) = make_dag_record(
        None,
        "Counter",
        PluginInput::RawEvents,
        &[],
        Arc::clone(&log),
        true,
    );
    let plugins_dir = unique_temp_dir("image-without-events");
    let mut state = WorkerState::new(plugins_dir, 1024 * 1024);
    state.manager.records.push(record);
    let mut analyze = |frame: PreviewFrame| {
        process_live_analysis_job(
            &mut state.manager,
            &mut state.event_store,
            &mut HashMap::new(),
            &mut state.host_snapshot_cache,
            &mut state.host_snapshot_sequence,
            &LiveAnalysisJob {
                epoch: 1,
                frame,
                execution: ExecutionContext::fail_closed(),
                stream_metadata_json: None,
                sensor_monitoring_json: None,
                persistent_seed: None,
                persistent_updates: HashMap::new(),
            },
        )
    };

    let mut shown_only = empty_preview_frame();
    shown_only.on_count = 3;
    let result = analyze(shown_only);
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(result.output.warnings.len(), 1);

    let result = analyze(empty_preview_frame());
    assert_eq!(*log.lock().unwrap(), vec![("Counter", 0)]);
    assert!(result.output.warnings.is_empty());
}

#[test]
fn unload_plugin_releases_the_plugin_and_marks_it_unloaded() {
    let (record, discontinuities, _) = make_dag_record(
        Some("test.unload"),
        "Unload",
        PluginInput::FrameOnly,
        &[],
        Arc::new(Mutex::new(Vec::new())),
        true,
    );
    let mut manager = PluginManager::new(unique_temp_dir("unload-plugin"));
    manager.records.push(record);

    manager.unload_plugin(0).expect("loaded plugin unloads");

    let record = &manager.records()[0];
    assert!(record.plugin().is_none());
    assert!(!record.enabled);
    assert_eq!(record.status_label(), "unloaded");
    assert_eq!(
        *discontinuities.lock().unwrap(),
        vec![PluginDiscontinuity::Disabled]
    );

    let error = manager
        .unload_plugin(1)
        .expect_err("out-of-range plugin index is rejected");
    assert_eq!(error, "plugin index 1 is out of range");
}

#[test]
fn update_reload_restores_requested_enabled_state_only_after_success() {
    for enabled in [true, false] {
        let (record, _, _) = make_dag_record(
            Some("test.update-enabled"),
            "Update enabled",
            PluginInput::FrameOnly,
            &[],
            Arc::new(Mutex::new(Vec::new())),
            !enabled,
        );
        let mut manager = PluginManager::new(unique_temp_dir("update-enabled"));
        manager.records.push(record);
        manager.unload_plugin(0).expect("fixture unloads");

        manager
            .reload_plugin_using_with_enabled(0, Some(enabled), |_| {
                make_dag_record(
                    Some("test.update-enabled"),
                    "Update enabled",
                    PluginInput::FrameOnly,
                    &[],
                    Arc::new(Mutex::new(Vec::new())),
                    false,
                )
                .0
            })
            .expect("replacement loads");

        assert_eq!(manager.records()[0].enabled(), enabled);
        let (order, _) = manager.resolve_execution_order();
        assert_eq!(order, if enabled { vec![0] } else { Vec::new() });
    }

    let (record, _, _) = make_dag_record(
        Some("test.update-reload-failure"),
        "Update reload failure",
        PluginInput::FrameOnly,
        &[],
        Arc::new(Mutex::new(Vec::new())),
        true,
    );
    let mut manager = PluginManager::new(unique_temp_dir("update-reload-failure"));
    manager.records.push(record);
    manager.unload_plugin(0).expect("fixture unloads");
    let error = manager
        .reload_plugin_using_with_enabled(0, Some(true), |_| {
            let (mut failed, _, _) = make_dag_record(
                Some("test.update-reload-failure"),
                "Update reload failure",
                PluginInput::FrameOnly,
                &[],
                Arc::new(Mutex::new(Vec::new())),
                true,
            );
            failed.plugin = None;
            failed.load_error = Some("injected reload failure".into());
            failed
        })
        .expect_err("load failure is returned");
    assert_eq!(error, "injected reload failure");
    assert!(!manager.records()[0].enabled());
    assert!(manager.records()[0].plugin().is_none());
}

#[test]
fn update_unload_acknowledges_success_and_active_source_failure() {
    let plugins_dir = unique_temp_dir("update-unload-ack");
    let mut state = WorkerState::new(plugins_dir.clone(), 1024 * 1024);
    let (record, _, _) = make_dag_record(
        Some("test.update-unload"),
        "Update unload",
        PluginInput::FrameOnly,
        &[],
        Arc::new(Mutex::new(Vec::new())),
        true,
    );
    state.manager.records.push(record);
    let control = SnapshotMailbox::default();
    let notifications = WorkerNotifications::default();
    let mut tick = Instant::now();
    let (result_tx, result_rx) = mpsc::channel();
    state.handle_command(
        LiveAnalysisCommand::UnloadPlugin {
            epoch: 1,
            index: 0,
            result: Some(result_tx),
        },
        &control,
        &notifications,
        &mut tick,
    );
    assert_eq!(result_rx.recv().unwrap(), Ok(()));
    assert!(state.manager.records()[0].plugin().is_none());
    assert_eq!(
        control.try_recv().unwrap().ui_descriptors[0].status_label,
        "unloaded"
    );

    let (record, _, _) = source_fixture_record();
    state.manager.records.clear();
    state.manager.records.push(record);
    let reader = state.manager.records_mut()[0]
        .plugin_mut()
        .unwrap()
        .open_camera_source("fixture-0")
        .expect("fixture source opens");
    let (result_tx, result_rx) = mpsc::channel();
    state.handle_command(
        LiveAnalysisCommand::UnloadPlugin {
            epoch: 2,
            index: 0,
            result: Some(result_tx),
        },
        &control,
        &notifications,
        &mut tick,
    );
    let error = result_rx
        .recv()
        .unwrap()
        .expect_err("active source blocks unload");
    assert!(error.contains("camera source session"));
    assert!(state.manager.records()[0].plugin().is_some());
    drop(reader);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn stopped_worker_acknowledges_update_lifecycle_failure() {
    let inbox = Arc::new(SharedWorkerInbox::default());
    inbox.close();
    let worker = LiveAnalysisWorker::from_inbox_for_test(inbox, thread::spawn(|| {}));
    let (result_tx, result_rx) = mpsc::channel();
    worker.unload_plugin_with_result(0, 1, result_tx);
    let error = result_rx.recv().unwrap().expect_err("stopped worker fails");
    assert!(error.contains("worker is stopped"));

    let (result_tx, result_rx) = mpsc::channel();
    worker.reload_plugin_with_result(0, true, 2, result_tx);
    let error = result_rx.recv().unwrap().expect_err("stopped worker fails");
    assert!(error.contains("worker is stopped"));
}

#[test]
fn execute_pass_respects_dag_dependencies_and_raw_event_gating() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut manager = PluginManager::new(unique_temp_dir("dag-order"));
    // Plugin "consumer" is FrameOnly but depends on "producer" which is RawEvents,
    // so DAG ordering must run producer before consumer regardless of phase rank.
    let (consumer, _, _) = make_dag_record(
        Some("org.test.consumer"),
        "A-Consumer",
        PluginInput::FrameOnly,
        &["org.test.producer"],
        Arc::clone(&log),
        true,
    );
    let (producer, _, _) = make_dag_record(
        Some("org.test.producer"),
        "Z-Producer",
        PluginInput::RawEvents,
        &[],
        Arc::clone(&log),
        true,
    );
    manager.records.push(consumer);
    manager.records.push(producer);

    let frame = empty_preview_frame();
    let history = PluginEventHistory::default();
    let cache = EventHistoryMaterializationCache::default();
    let execution = ExecutionContext::fail_closed();
    let pass = AnalysisPassContext {
        event_store: &history,
        history_cache: &cache,
        execution: &execution,
    };
    let mut output = AnalysisOutput::default();
    let mut context = HashMap::new();
    let mut persistent = HashMap::new();
    manager.execute_pass(
        &frame,
        &[event(1, 2), event(2, 3)],
        &pass,
        &mut output,
        &mut context,
        &mut persistent,
    );

    assert!(output.warnings.is_empty());
    assert_eq!(
        *log.lock().unwrap(),
        vec![("Z-Producer", 2), ("A-Consumer", 0)]
    );
}

#[test]
fn resolve_execution_order_warns_on_missing_disabled_and_cyclic_dependencies() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut manager = PluginManager::new(unique_temp_dir("dag-warnings"));
    let (disabled_dep, _, _) = make_dag_record(
        Some("dep.off"),
        "DisabledDep",
        PluginInput::FrameOnly,
        &[],
        Arc::clone(&log),
        false,
    );
    let (alpha, _, _) = make_dag_record(
        Some("cycle.a"),
        "Alpha",
        PluginInput::FrameOnly,
        &["cycle.b", "dep.off", "missing.id"],
        Arc::clone(&log),
        true,
    );
    let (beta, _, _) = make_dag_record(
        Some("cycle.b"),
        "Beta",
        PluginInput::FrameOnly,
        &["cycle.a"],
        Arc::clone(&log),
        true,
    );
    manager.records.push(disabled_dep);
    manager.records.push(alpha);
    manager.records.push(beta);

    let (order, warnings) = manager.resolve_execution_order();
    assert_eq!(order, vec![1, 2]);
    let messages: Vec<&str> = warnings.iter().map(|w| w.message.as_str()).collect();
    assert!(messages.iter().any(|m| m.contains("is disabled")));
    assert!(messages.iter().any(|m| m.contains("is not loaded")));
    assert!(messages.iter().any(|m| m.contains("dependency cycle")));
}

#[test]
fn invoke_plugin_action_and_control_vtable_validation_work() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (mut record, _, action_log) = make_dag_record(
        Some("org.test.action"),
        "ActionPlugin",
        PluginInput::FrameOnly,
        &[],
        log,
        true,
    );
    let request = PluginActionRequest {
        request_id: 7,
        action_id: "export".into(),
        scope: augur_plugin_api::ActionScopePayload::Plugin,
        params: serde_json::Value::Null,
    };
    record
        .plugin_mut()
        .unwrap()
        .on_action(&request, &ExecutionContext::fail_closed())
        .expect("action succeeds");
    assert_eq!(*action_log.lock().unwrap(), vec!["export".to_owned()]);

    let control = PluginControlVTable {
        vtable_size: std::mem::size_of::<PluginControlVTable>() - 1,
        process_control: stub_process_control,
        handle_service_request: stub_handle_service_request,
        control_snapshots: stub_json,
    };
    let mut vtable = test_vtable();
    vtable.control_vtable = &control;
    let err = match validate_plugin_vtable(&vtable) {
        Ok(_) => panic!("control vtable size mismatch should fail"),
        Err(err) => err,
    };
    assert!(err.contains("control vtable size mismatch"), "{err}");
}

unsafe extern "C" fn stub_process_control(_: *mut c_void, _: *mut FfiPluginControlContext) {}

unsafe extern "C" fn stub_handle_service_request(
    _: *mut c_void,
    _: FfiSlice<u8>,
    _: FfiSlice<u8>,
    _: augur_plugin_api::FfiExecutionContext,
    _: *mut *const u8,
    _: *mut usize,
) {
}

#[derive(Default)]
struct SourceFixtureState {
    starts: AtomicUsize,
    stops: AtomicUsize,
    destroys: AtomicUsize,
    configurations: Mutex<Vec<CameraConfigurationSnapshotV1>>,
    monitoring_selections: Mutex<Vec<MonitoringSelectionV1>>,
}

struct SourcePluginFixture {
    state: Arc<SourceFixtureState>,
    device_id: String,
    descriptor_json: Vec<u8>,
    capabilities_json: Vec<u8>,
    devices_json: Vec<u8>,
}

struct SourceSessionFixture {
    state: Arc<SourceFixtureState>,
    reads: usize,
    monitoring_json: Vec<u8>,
}

unsafe fn fixture_out_bytes(bytes: &[u8], out_ptr: *mut *const u8, out_len: *mut usize) {
    unsafe {
        *out_ptr = bytes.as_ptr();
        *out_len = bytes.len();
    }
}

unsafe extern "C" fn fixture_source_descriptor(
    instance: *const c_void,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) {
    let fixture = unsafe { &*instance.cast::<SourcePluginFixture>() };
    unsafe { fixture_out_bytes(&fixture.descriptor_json, out_ptr, out_len) };
}

unsafe extern "C" fn fixture_source_capabilities(
    instance: *const c_void,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) {
    let fixture = unsafe { &*instance.cast::<SourcePluginFixture>() };
    unsafe { fixture_out_bytes(&fixture.capabilities_json, out_ptr, out_len) };
}

unsafe extern "C" fn fixture_source_devices(
    instance: *const c_void,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) {
    let fixture = unsafe { &*instance.cast::<SourcePluginFixture>() };
    unsafe { fixture_out_bytes(&fixture.devices_json, out_ptr, out_len) };
}

unsafe extern "C" fn fixture_source_open_session(
    instance: *mut c_void,
    device_id: FfiString,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> *mut c_void {
    let fixture = unsafe { &*instance.cast::<SourcePluginFixture>() };
    if unsafe { device_id.as_str() }.ok() != Some(fixture.device_id.as_str()) {
        unsafe { fixture_out_bytes(b"unknown fixture device", out_ptr, out_len) };
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(SourceSessionFixture {
        state: Arc::clone(&fixture.state),
        reads: 0,
        monitoring_json: Vec::new(),
    }))
    .cast()
}

unsafe extern "C" fn fixture_source_destroy_session(session: *mut c_void) {
    let session = unsafe { Box::from_raw(session.cast::<SourceSessionFixture>()) };
    session.state.destroys.fetch_add(1, Ordering::AcqRel);
}

unsafe extern "C" fn fixture_source_start_session(
    session: *mut c_void,
    _: *mut *const u8,
    _: *mut usize,
) -> bool {
    let session = unsafe { &*session.cast::<SourceSessionFixture>() };
    session.state.starts.fetch_add(1, Ordering::AcqRel);
    true
}

unsafe extern "C" fn fixture_source_stop_session(
    session: *mut c_void,
    _: *mut *const u8,
    _: *mut usize,
) -> bool {
    let session = unsafe { &*session.cast::<SourceSessionFixture>() };
    session.state.stops.fetch_add(1, Ordering::AcqRel);
    true
}

unsafe extern "C" fn fixture_source_configure_session(
    session: *mut c_void,
    config_json: FfiSlice<u8>,
    _: *mut *const u8,
    _: *mut usize,
) -> bool {
    let session = unsafe { &*session.cast::<SourceSessionFixture>() };
    let config = serde_json::from_slice(unsafe { config_json.as_slice() })
        .expect("fixture receives a valid camera configuration");
    session.state.configurations.lock().unwrap().push(config);
    true
}

unsafe extern "C" fn fixture_source_read_batch(
    session: *mut c_void,
    _: u32,
    sink: *mut FfiEventBatchSink,
    _: *mut *const u8,
    _: *mut usize,
) -> FfiBatchReadStatus {
    let session = unsafe { &mut *session.cast::<SourceSessionFixture>() };
    if session.reads == 0 {
        session.reads += 1;
        let cd_events = [
            FfiCdEvent::new(1, 1, 1_000, 1),
            FfiCdEvent::new(2, 2, 2_000, 0),
        ];
        let triggers = [ExternalTriggerEvent::new(1_500, 3, true)];
        let mut sink = EventBatchSink::new(unsafe { &mut *sink });
        sink.emit(&cd_events, &triggers);
        return FfiBatchReadStatus::Ready;
    }
    let configured_twice = session.state.configurations.lock().unwrap().len() >= 2;
    let monitored_twice = session.state.monitoring_selections.lock().unwrap().len() >= 2;
    if configured_twice && monitored_twice {
        FfiBatchReadStatus::Eof
    } else {
        FfiBatchReadStatus::Timeout
    }
}

unsafe extern "C" fn fixture_source_read_monitoring(
    session: *mut c_void,
    selection_json: FfiSlice<u8>,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    let session = unsafe { &mut *session.cast::<SourceSessionFixture>() };
    let selection: MonitoringSelectionV1 =
        serde_json::from_slice(unsafe { selection_json.as_slice() })
            .expect("fixture receives a valid monitoring selection");
    session
        .state
        .monitoring_selections
        .lock()
        .unwrap()
        .push(selection);
    let monitoring = SensorMonitoringV1 {
        pixel_dead_time_us: Some(12.5),
        illumination_lux: Some(345.0),
        temperature_c: Some(41.25),
        bias_codes: Some(SensorBiasReadbackV1 {
            biases: BTreeMap::from([
                (
                    "diff_on".into(),
                    BiasCodeReadbackV1 {
                        current: 11,
                        factory_default: 1,
                    },
                ),
                (
                    "diff_off".into(),
                    BiasCodeReadbackV1 {
                        current: 12,
                        factory_default: 2,
                    },
                ),
                (
                    "fo".into(),
                    BiasCodeReadbackV1 {
                        current: 13,
                        factory_default: 3,
                    },
                ),
                (
                    "hpf".into(),
                    BiasCodeReadbackV1 {
                        current: 14,
                        factory_default: 4,
                    },
                ),
                (
                    "refr".into(),
                    BiasCodeReadbackV1 {
                        current: 15,
                        factory_default: 5,
                    },
                ),
            ]),
        }),
        age_s: 0.0,
    };
    session.monitoring_json = serde_json::to_vec(&monitoring).unwrap();
    unsafe { fixture_out_bytes(&session.monitoring_json, out_ptr, out_len) };
    true
}

unsafe extern "C" fn fixture_source_read_packet(
    _: *mut c_void,
    _: u32,
    _: *mut u8,
    _: usize,
    _: *mut usize,
    _: *mut *const u8,
    _: *mut usize,
) -> FfiBatchReadStatus {
    panic!("the host must not read packets from a decoded source")
}

unsafe extern "C" fn fixture_source_read_loss(
    _: *mut c_void,
    out: *mut augur_plugin_api::SourceLoss,
) -> bool {
    unsafe { (*out).dropped_packets = 4 };
    true
}

unsafe extern "C" fn fixture_source_destroy_plugin(instance: *mut c_void) {
    drop(unsafe { Box::from_raw(instance.cast::<SourcePluginFixture>()) });
}

fn test_source_vtable() -> PluginSourceVTable {
    PluginSourceVTable {
        vtable_size: std::mem::size_of::<PluginSourceVTable>(),
        descriptor: fixture_source_descriptor,
        capabilities: fixture_source_capabilities,
        list_devices: fixture_source_devices,
        open_session: fixture_source_open_session,
        destroy_session: fixture_source_destroy_session,
        start_session: fixture_source_start_session,
        stop_session: fixture_source_stop_session,
        configure_session: fixture_source_configure_session,
        read_batch: fixture_source_read_batch,
        read_monitoring: fixture_source_read_monitoring,
        read_packet: fixture_source_read_packet,
        read_loss: fixture_source_read_loss,
    }
}

fn source_fixture_record_with_state(
    state: Arc<SourceFixtureState>,
) -> (ManagedPlugin, Arc<AtomicUsize>) {
    source_fixture_record_with_identity(state, "fixture-source", "fixture-0")
}

fn source_fixture_record_with_identity(
    state: Arc<SourceFixtureState>,
    driver_id: &str,
    device_id: &str,
) -> (ManagedPlugin, Arc<AtomicUsize>) {
    let descriptor = CameraSourceDescriptorV1 {
        driver_id: driver_id.into(),
        display_name: format!("Fixture Source {driver_id}"),
        is_virtual: true,
    };
    let capabilities = CameraSourceCapabilitiesV1 {
        monitoring: augur_plugin_api::SensorMonitoringCapabilitiesV1 {
            pixel_dead_time: true,
            illumination: true,
            temperature: true,
            bias_codes: true,
        },
        ..CameraSourceCapabilitiesV1::generic_unknown(4, 4)
    };
    let devices = vec![CameraSourceDeviceV1 {
        device_id: device_id.into(),
        display_name: Some(format!("Fixture Device {device_id}")),
        info: CameraSourceDeviceInfoV1 {
            vendor: "Test Vendor".into(),
            model: "Test Model".into(),
            serial: Some("serial-0".into()),
            firmware: Some("firmware-1".into()),
            compatible: None,
        },
        capabilities: None,
    }];
    let fixture = SourcePluginFixture {
        state: Arc::clone(&state),
        device_id: device_id.into(),
        descriptor_json: serde_json::to_vec(&descriptor).unwrap(),
        capabilities_json: serde_json::to_vec(&capabilities).unwrap(),
        devices_json: serde_json::to_vec(&devices).unwrap(),
    };
    let mut vtable = test_vtable();
    vtable.destroy = fixture_source_destroy_plugin;
    let mut record = test_fixture_plugin(
        "Source Fixture",
        Box::into_raw(Box::new(fixture)).cast(),
        vtable,
        PluginInput::FrameOnly,
        PluginCapabilities::default(),
    );
    let plugin_id = format!("fixture.{driver_id}");
    let manifest = record.spec.manifest.as_mut().unwrap();
    manifest.provides_camera_source = true;
    manifest.id = Some(plugin_id.clone());
    let plugin = record.plugin_mut().unwrap();
    plugin.manifest.provides_camera_source = true;
    plugin.manifest.id = Some(plugin_id);
    plugin.source_vtable = Some(test_source_vtable());
    let active = Arc::clone(&plugin.active_source_sessions);
    (record, active)
}

fn set_source_fixture_plugin_id(record: &mut ManagedPlugin, plugin_id: &str) {
    record.spec.manifest.as_mut().unwrap().id = Some(plugin_id.into());
    record.plugin_mut().unwrap().manifest.id = Some(plugin_id.into());
}

fn source_fixture_record() -> (ManagedPlugin, Arc<SourceFixtureState>, Arc<AtomicUsize>) {
    let state = Arc::new(SourceFixtureState::default());
    let (record, active) = source_fixture_record_with_state(Arc::clone(&state));
    (record, state, active)
}

fn two_source_fixture_manager() -> (
    PluginManager,
    crate::camera_source::PluginCameraSourceSummary,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let (first, first_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "fixture-a",
        "fixture-a-0",
    );
    let (second, second_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "fixture-b",
        "fixture-b-0",
    );
    let mut manager = PluginManager::new(unique_temp_dir("stale-camera-driver"));
    manager.records.push(first);
    manager.records.push(second);
    let summary = manager
        .camera_source_summaries(&mut Vec::new())
        .into_iter()
        .find(|summary| summary.driver_id() == "fixture-a")
        .expect("first source summary");
    (manager, summary, first_active, second_active)
}

#[test]
fn monitoring_conversion_preserves_known_and_generic_bias_keys() {
    let readback = |current, factory_default| BiasCodeReadbackV1 {
        current,
        factory_default,
    };
    let monitoring = SensorMonitoringV1 {
        bias_codes: Some(SensorBiasReadbackV1 {
            biases: BTreeMap::from([
                ("diff_on".into(), readback(11, 1)),
                ("gain".into(), readback(42, 7)),
                ("vendor_offset".into(), readback(200, 100)),
            ]),
        }),
        ..Default::default()
    };

    let converted = crate::camera_source::monitoring_from_api(&monitoring);
    let biases = converted.biases.expect("bias readback");
    assert_eq!(biases.code_by_key("diff_on"), Some((11, 1)));
    assert_eq!(biases.code_by_key("gain"), Some((42, 7)));
    assert_eq!(biases.code_by_key("vendor_offset"), Some((200, 100)));
    assert_eq!(biases.code_by_key("refr"), None);
    assert_eq!(
        biases.reported,
        BTreeSet::from(["diff_on".into(), "gain".into(), "vendor_offset".into(),])
    );
    assert_eq!(
        biases.additional,
        BTreeMap::from([
            ("gain".into(), (42, 7)),
            ("vendor_offset".into(), (200, 100)),
        ])
    );

    let unknown_only = SensorMonitoringV1 {
        bias_codes: Some(SensorBiasReadbackV1 {
            biases: BTreeMap::from([("gain".into(), readback(99, 9))]),
        }),
        ..Default::default()
    };
    let converted = crate::camera_source::monitoring_from_api(&unknown_only);
    let biases = converted.biases.expect("unknown-only bias readback");
    assert_eq!(
        biases.additional,
        BTreeMap::from([("gain".into(), (99, 9))])
    );
    assert_eq!(biases.reported, BTreeSet::from(["gain".into()]));
    assert_eq!(biases.code_by_key("gain"), Some((99, 9)));
    assert_eq!(biases.code_by_key("diff_on"), None);
}

#[test]
fn monitoring_conversion_does_not_fabricate_missing_or_empty_standard_keys() {
    let monitoring = SensorMonitoringV1 {
        bias_codes: Some(SensorBiasReadbackV1 {
            biases: BTreeMap::from([(
                "diff_on".into(),
                BiasCodeReadbackV1 {
                    current: 11,
                    factory_default: 1,
                },
            )]),
        }),
        ..Default::default()
    };
    let converted = crate::camera_source::monitoring_from_api(&monitoring);
    let biases = converted.biases.expect("partial legacy readback");
    assert_eq!(biases.code_by_key("diff_on"), Some((11, 1)));
    for missing in ["diff_off", "fo", "hpf", "refr"] {
        assert_eq!(biases.code_by_key(missing), None, "missing key: {missing}");
    }

    let empty = SensorMonitoringV1 {
        bias_codes: Some(SensorBiasReadbackV1 {
            biases: BTreeMap::new(),
        }),
        ..Default::default()
    };
    let converted = crate::camera_source::monitoring_from_api(&empty);
    assert!(
        converted.biases.is_none(),
        "an empty dynamic map contains no bias readings"
    );
}

#[test]
fn source_vtable_validation_rejects_bad_size_and_function_pointers() {
    let bad_size = PluginSourceVTable {
        vtable_size: std::mem::size_of::<PluginSourceVTable>() - 1,
        ..test_source_vtable()
    };
    let mut main = test_vtable();
    main.source_vtable = &bad_size;
    let err = match validate_plugin_vtable(&main) {
        Ok(_) => panic!("source size mismatch must fail"),
        Err(err) => err,
    };
    assert!(err.contains("source vtable size mismatch"), "{err}");

    let mut bad_pointer = test_source_vtable();
    bad_pointer.descriptor = unsafe {
        std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *mut *const u8, *mut usize)>(
            0xa0,
        )
    };
    main.source_vtable = &bad_pointer;
    let err = match validate_plugin_vtable(&main) {
        Ok(_) => panic!("invalid source pointer must fail"),
        Err(err) => err,
    };
    assert!(err.contains("source vtable contains invalid function pointers"));
}

#[test]
fn plugin_manager_and_camera_driver_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<Arc<Mutex<PluginManager>>>();
    assert_send_sync::<crate::camera_source::PluginCameraDriver>();
}

#[test]
fn stale_camera_driver_cannot_open_a_reordered_plugin_index() {
    // Direct CLI-style opener: retain drivers discovered as [A, B], then
    // simulate a rescan replacing the order with [B, A].
    let (manager, _, first_active, second_active) = two_source_fixture_manager();
    let manager = Arc::new(Mutex::new(manager));
    let drivers = camera_drivers(Arc::clone(&manager));
    assert_eq!(drivers[0].driver_id(), "fixture-a");
    manager.lock().unwrap().records.reverse();
    let Err(err) = drivers[0].open(None) else {
        panic!("stale direct driver must not open the plugin now at its old index")
    };
    assert!(err
        .to_string()
        .contains("expected plugin ID 'fixture.fixture-a'"));
    assert_eq!(first_active.load(Ordering::Acquire), 0);
    assert_eq!(second_active.load(Ordering::Acquire), 0);
    drop(drivers);
    drop(manager);

    // Worker opener: use the real command/reply bridge and reorder the
    // worker-owned records after the open command was emitted.
    let (manager, summary, first_active, second_active) = two_source_fixture_manager();
    let plugins_dir = unique_temp_dir("stale-worker-camera-driver");
    let mut state = WorkerState::new(plugins_dir.clone(), 1024);
    state.manager = manager;
    let inbox = Arc::new(SharedWorkerInbox::default());
    let driver = crate::camera_source::PluginCameraDriver::worker(&summary, Arc::clone(&inbox));
    let open = thread::spawn(move || driver.open(None));
    let command = inbox
        .recv_timeout(Duration::from_secs(2))
        .expect("worker receives the source open command");
    state.manager.records.reverse();
    state.handle_command(
        command,
        &SnapshotMailbox::default(),
        &WorkerNotifications::default(),
        &mut Instant::now(),
    );
    let opened = open.join().expect("driver open call joins");
    let Err(err) = opened else {
        panic!("stale worker driver must not open the plugin now at its old index")
    };
    assert!(err
        .to_string()
        .contains("expected plugin ID 'fixture.fixture-a'"));
    assert_eq!(first_active.load(Ordering::Acquire), 0);
    assert_eq!(second_active.load(Ordering::Acquire), 0);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn direct_camera_driver_rejects_same_index_same_driver_different_plugin() {
    let (record, original_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "original-device",
    );
    let mut manager = PluginManager::new(unique_temp_dir("direct-source-plugin-identity"));
    manager.records.push(record);
    let manager = Arc::new(Mutex::new(manager));
    let drivers = camera_drivers(Arc::clone(&manager));
    assert_eq!(drivers.len(), 1);
    assert_eq!(drivers[0].driver_id(), "shared-driver");

    let (mut replacement, replacement_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "replacement-device",
    );
    set_source_fixture_plugin_id(&mut replacement, "fixture.replacement");
    manager.lock().unwrap().records[0] = replacement;

    let Err(err) = drivers[0].open(None) else {
        panic!("a different plugin with the same driver ID must not open");
    };
    assert!(err
        .to_string()
        .contains("expected plugin ID 'fixture.shared-driver', found 'fixture.replacement'"));
    assert_eq!(original_active.load(Ordering::Acquire), 0);
    assert_eq!(replacement_active.load(Ordering::Acquire), 0);
}

#[test]
fn worker_camera_driver_rejects_same_index_same_driver_different_plugin() {
    let (record, original_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "original-device",
    );
    let plugins_dir = unique_temp_dir("worker-source-plugin-identity");
    let mut state = WorkerState::new(plugins_dir.clone(), 1024);
    state.manager.records.push(record);
    let summary = state
        .manager
        .camera_source_summaries(&mut Vec::new())
        .remove(0);
    assert_eq!(summary.driver_id(), "shared-driver");

    let inbox = Arc::new(SharedWorkerInbox::default());
    let driver = crate::camera_source::PluginCameraDriver::worker(&summary, Arc::clone(&inbox));
    let open = thread::spawn(move || driver.open(None));
    let command = inbox
        .recv_timeout(Duration::from_secs(2))
        .expect("worker receives the source open command");
    let (mut replacement, replacement_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "replacement-device",
    );
    set_source_fixture_plugin_id(&mut replacement, "fixture.replacement");
    state.manager.records[0] = replacement;
    state.handle_command(
        command,
        &SnapshotMailbox::default(),
        &WorkerNotifications::default(),
        &mut Instant::now(),
    );

    let opened = open.join().expect("driver open call joins");
    let Err(err) = opened else {
        panic!("a different plugin with the same driver ID must not open");
    };
    assert!(err
        .to_string()
        .contains("expected plugin ID 'fixture.shared-driver', found 'fixture.replacement'"));
    assert_eq!(original_active.load(Ordering::Acquire), 0);
    assert_eq!(replacement_active.load(Ordering::Acquire), 0);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn direct_camera_driver_rejects_same_identity_from_an_older_generation() {
    let (record, original_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "original-device",
    );
    let mut manager = PluginManager::new(unique_temp_dir("direct-source-generation"));
    manager.records.push(record);
    let manager = Arc::new(Mutex::new(manager));
    let drivers = camera_drivers(Arc::clone(&manager));
    assert_eq!(manager.lock().unwrap().source_generation, 0);

    let (replacement, replacement_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "replacement-device",
    );
    manager
        .lock()
        .unwrap()
        .reload_plugin_using(0, move |_| replacement)
        .expect("same-ID/same-driver replacement loads");
    assert_eq!(manager.lock().unwrap().source_generation, 1);

    let Err(err) = drivers[0].open(None) else {
        panic!("a stale generation must not open the replacement device mapping");
    };
    assert!(err
        .to_string()
        .contains("expected source generation 0, found 1"));
    assert_eq!(original_active.load(Ordering::Acquire), 0);
    assert_eq!(replacement_active.load(Ordering::Acquire), 0);
}

#[test]
fn worker_camera_driver_rejects_same_identity_from_an_older_generation() {
    let (record, original_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "original-device",
    );
    let plugins_dir = unique_temp_dir("worker-source-generation");
    let mut state = WorkerState::new(plugins_dir.clone(), 1024);
    state.manager.records.push(record);
    let summary = state
        .manager
        .camera_source_summaries(&mut Vec::new())
        .remove(0);
    let expected_generation = summary.source_generation;

    let inbox = Arc::new(SharedWorkerInbox::default());
    let driver = crate::camera_source::PluginCameraDriver::worker(&summary, Arc::clone(&inbox));
    let open = thread::spawn(move || driver.open(None));
    let command = inbox
        .recv_timeout(Duration::from_secs(2))
        .expect("worker receives the source open command");
    let (replacement, replacement_active) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "shared-driver",
        "replacement-device",
    );
    state
        .manager
        .reload_plugin_using(0, move |_| replacement)
        .expect("same-ID/same-driver replacement loads");
    assert_eq!(state.manager.source_generation, expected_generation + 1);
    let refreshed_summary = state
        .manager
        .camera_source_summaries(&mut Vec::new())
        .remove(0);
    assert_ne!(summary, refreshed_summary);
    state.handle_command(
        command,
        &SnapshotMailbox::default(),
        &WorkerNotifications::default(),
        &mut Instant::now(),
    );

    let opened = open.join().expect("driver open call joins");
    let Err(err) = opened else {
        panic!("a stale generation must not open the replacement device mapping");
    };
    let expected_error = format!(
        "expected source generation {expected_generation}, found {}",
        expected_generation + 1
    );
    assert!(err.to_string().contains(&expected_error));
    assert_eq!(original_active.load(Ordering::Acquire), 0);
    assert_eq!(replacement_active.load(Ordering::Acquire), 0);
    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn camera_source_discovery_rejects_empty_and_duplicate_driver_ids() {
    let mut manager = PluginManager::new(unique_temp_dir("source-driver-id-validation"));
    let (empty, _) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "   ",
        "empty-device",
    );
    manager.records.push(empty);
    let (first, _) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "duplicate-driver",
        "first-device",
    );
    let (mut second, _) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "duplicate-driver",
        "second-device",
    );
    set_source_fixture_plugin_id(&mut second, "fixture.second");
    manager.records.push(first);
    manager.records.push(second);
    let (unique, _) = source_fixture_record_with_identity(
        Arc::new(SourceFixtureState::default()),
        "unique-driver",
        "unique-device",
    );
    manager.records.push(unique);

    let mut warnings = Vec::new();
    let summaries = manager.camera_source_summaries(&mut warnings);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].driver_id(), "unique-driver");
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("driver ID must not be empty")),
        "missing empty-ID warning: {warnings:?}"
    );
    assert!(
        warnings.iter().any(|warning| {
            warning.contains("duplicate driver ID 'duplicate-driver'")
                && warning.contains("every source with this ID is ignored")
        }),
        "missing duplicate-ID warning: {warnings:?}"
    );
}

#[test]
fn source_sessions_block_unload_reload_and_rescan_until_reader_drop() {
    let plugins_dir = unique_temp_dir("source-session-lifecycle-guard");
    let (record, _, active) = source_fixture_record();
    let mut manager = PluginManager::new(plugins_dir.clone());
    manager.records.push(record);
    let reader = manager.records_mut()[0]
        .plugin_mut()
        .unwrap()
        .open_camera_source("fixture-0")
        .expect("fixture source opens");
    assert_eq!(active.load(Ordering::Acquire), 1);
    assert_eq!(manager.source_generation, 0);

    let unload_err = manager
        .unload_plugin(0)
        .expect_err("open session blocks unload");
    assert!(unload_err.contains("active") || unload_err.contains("open"));
    let reload_err = manager
        .reload_plugin(0)
        .expect_err("open session blocks reload");
    assert!(reload_err.contains("camera source session"));
    let scan_err = manager
        .scan_and_load()
        .expect_err("open session blocks rescan");
    assert!(scan_err.contains("active camera source session"));
    assert_eq!(
        manager.records().len(),
        1,
        "failed rescan preserves records"
    );
    assert_eq!(
        manager.source_generation, 0,
        "blocked operations do not change the source generation"
    );

    drop(reader);
    assert_eq!(active.load(Ordering::Acquire), 0);

    manager
        .reload_plugin_using(0, |_| source_fixture_record().0)
        .expect("reload succeeds after the reader drops");
    assert_eq!(manager.source_generation, 1);
    manager
        .unload_plugin(0)
        .expect("unload succeeds after the reader drops");
    assert_eq!(manager.source_generation, 2);
    manager
        .unload_plugin(0)
        .expect("unloading an already unloaded plugin is idempotent");
    assert_eq!(
        manager.source_generation, 2,
        "a no-op unload does not churn the source generation"
    );
    manager.records.push(source_fixture_record().0);
    manager
        .scan_and_load()
        .expect("rescan succeeds without active source sessions");
    assert!(manager.records().is_empty());
    assert_eq!(manager.source_generation, 3);

    let _ = fs::remove_dir_all(plugins_dir);
}

#[test]
fn failed_reload_advances_generation_when_it_replaces_the_record() {
    let (record, _, _) = source_fixture_record();
    let mut manager = PluginManager::new(unique_temp_dir("failed-reload-generation"));
    manager.records.push(record);
    let (mut failed, _, _) = source_fixture_record();
    failed.plugin = None;
    failed.enabled = false;
    failed.load_error = Some("replacement failed to load".into());

    let err = manager
        .reload_plugin_using(0, move |_| failed)
        .expect_err("the replacement's load error is returned");
    assert!(err.contains("replacement failed to load"));
    assert_eq!(manager.source_generation, 1);
    assert_eq!(
        manager.records()[0].load_error(),
        Some("replacement failed to load")
    );
}

#[test]
fn worker_camera_driver_streams_configures_monitors_and_releases_session() {
    let plugins_dir = unique_temp_dir("worker-camera-source");
    let source_state = Arc::new(SourceFixtureState::default());
    let worker_state = Arc::clone(&source_state);
    let (source_tx, source_rx) = mpsc::sync_channel(1);

    let inbox = Arc::new(SharedWorkerInbox::default());
    let worker_inbox = Arc::clone(&inbox);
    let worker_plugins_dir = plugins_dir.clone();
    let join = thread::spawn(move || {
        let mut state = WorkerState::new(worker_plugins_dir, 1024 * 1024);
        let (record, active) = source_fixture_record_with_state(worker_state);
        assert!(
            !record.enabled(),
            "camera opening must not require analysis enablement"
        );
        state.manager.records.push(record);
        let summary = state
            .manager
            .camera_source_summaries(&mut Vec::new())
            .remove(0);
        source_tx.send((active, summary)).unwrap();
        run_live_analysis_loop(
            state,
            &worker_inbox,
            &SnapshotMailbox::default(),
            &SnapshotMailbox::default(),
            &WorkerNotifications::default(),
            &AtomicBool::new(false),
        );
    });
    let (active, summary) = source_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let worker = LiveAnalysisWorker::from_inbox_for_test(inbox, join);
    let driver = worker.make_camera_driver(&summary);
    assert_eq!(driver.driver_id(), "fixture-source");
    assert!(driver.is_virtual());
    assert_eq!(driver.enumerate().unwrap()[0].device_id, "fixture-0");

    let opened = driver.open(None).expect("disabled source plugin opens");
    assert_eq!(active.load(Ordering::Acquire), 1);
    let mut initial = CameraConfig::for_capabilities(opened.capabilities());
    initial.global.acq_time_ms = 1;
    let reader = match opened.stream {
        CameraStream::DecodedBatches { reader, .. } => reader,
        CameraStream::NativePackets { .. } => panic!("plugin source must use decoded batches"),
    };
    let controller =
        spawn_batch_pipeline(reader, initial.clone(), PipelineOptions::preview_only(4, 4))
            .expect("batch pipeline starts");
    controller
        .sensor_monitoring_needed
        .store(true, Ordering::Relaxed);

    let frame = controller
        .frame_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("source emits a CD/trigger frame");
    assert_eq!((frame.on_count, frame.off_count), (1, 1));
    assert_eq!(frame.external_triggers.len(), 1);
    assert_eq!(frame.external_triggers[0].id, 3);

    let mut updated = initial;
    updated.biases.set("diff_on", 7);
    controller
        .try_apply_settings(updated)
        .expect("live reconfiguration is queued");

    let deadline = Instant::now() + Duration::from_secs(2);
    while source_state.destroys.load(Ordering::Acquire) == 0 {
        assert!(Instant::now() < deadline, "source did not reach EOF");
        thread::yield_now();
    }
    let monitoring = controller
        .sensor_monitoring()
        .expect("monitoring was read through the plugin session");
    assert_eq!(monitoring.values.pixel_dead_time_us, Some(12.5));
    assert_eq!(monitoring.values.illumination_lux, Some(345.0));
    assert_eq!(monitoring.values.temperature_c, Some(41.25));
    let biases = monitoring.values.biases.expect("bias readback");
    assert_eq!(biases.code_by_key("diff_on"), Some((11, 1)));
    assert_eq!(biases.code_by_key("refr"), Some((15, 5)));

    let stats = controller
        .shutdown_with_stats()
        .expect("EOF pipeline shuts down cleanly");
    assert_eq!(stats.source_packets_dropped, Some(4));
    assert_eq!(active.load(Ordering::Acquire), 0);
    assert_eq!(source_state.starts.load(Ordering::Acquire), 1);
    assert_eq!(source_state.stops.load(Ordering::Acquire), 1);
    let configurations = source_state.configurations.lock().unwrap();
    assert_eq!(configurations.len(), 2);
    assert_eq!(configurations[1].biases.get("diff_on"), Some(&7));
    let selections = source_state.monitoring_selections.lock().unwrap();
    assert!(selections.len() >= 2);
    assert!(selections.iter().all(|selection| *selection
        == MonitoringSelectionV1 {
            pixel_dead_time: true,
            illumination: true,
            temperature: true,
            biases: true,
        }));
    drop((configurations, selections));
    drop(driver);
    drop(worker);
    let _ = fs::remove_dir_all(plugins_dir);
}

/// What the raw-packet camera below did. Global because the host creates the
/// plugin through its vtable; only one test uses it.
static PACKET_CAMERA: Mutex<PacketCameraLog> = Mutex::new(PacketCameraLog {
    sent: Vec::new(),
    configurations: Vec::new(),
    stopped: false,
});

struct PacketCameraLog {
    sent: Vec<u8>,
    configurations: Vec<CameraConfigurationSnapshotV1>,
    stopped: bool,
}

#[derive(Default)]
struct PacketCameraPlugin;

impl augur_plugin_api::Plugin for PacketCameraPlugin {
    fn name(&self) -> &'static str {
        "Packet Camera"
    }

    fn reset(&mut self) {}

    fn process_frame(
        &mut self,
        _: &augur_plugin_api::PluginFrame<'_>,
        _: &mut augur_plugin_api::HostOutput<'_>,
        _: &mut augur_plugin_api::HostContext<'_>,
        _: &augur_plugin_api::EventStoreHandle<'_>,
    ) {
    }
}

impl augur_plugin_api::CameraSourcePlugin for PacketCameraPlugin {
    fn source_descriptor(&self) -> CameraSourceDescriptorV1 {
        CameraSourceDescriptorV1 {
            driver_id: "packet-camera".into(),
            display_name: "Packet Camera".into(),
            is_virtual: false,
        }
    }

    // The plugin's default is a decoded camera; the device overrides it.
    fn source_capabilities(&self) -> CameraSourceCapabilitiesV1 {
        CameraSourceCapabilitiesV1::generic_unknown(4, 4)
    }

    fn list_devices(&self) -> Vec<CameraSourceDeviceV1> {
        vec![CameraSourceDeviceV1 {
            device_id: "packet-0".into(),
            display_name: None,
            info: CameraSourceDeviceInfoV1::default(),
            capabilities: Some(CameraSourceCapabilitiesV1 {
                stream_format: augur_plugin_api::CameraStreamFormatV1::Evt3,
                extra_parameters: vec![augur_plugin_api::CameraParameterSpecV1 {
                    key: "exposure_us".into(),
                    label: "Exposure".into(),
                    description: String::new(),
                    kind: augur_plugin_api::CameraParameterKindV1::Integer {
                        min: 1,
                        max: 100,
                        default: 40,
                        unit: Some("µs".into()),
                    },
                }],
                ..CameraSourceCapabilitiesV1::generic_unknown(64, 48)
            }),
        }]
    }

    fn open_source(
        &mut self,
        _: &str,
    ) -> Result<Box<dyn augur_plugin_api::CameraSourceSession>, String> {
        Ok(Box::new(PacketCameraSession { tail: 3 }))
    }
}

struct PacketCameraSession {
    /// Packets the driver still holds when the recording ends.
    tail: usize,
}

impl augur_plugin_api::CameraSourceSession for PacketCameraSession {
    fn stop(&mut self) -> Result<(), String> {
        PACKET_CAMERA.lock().unwrap().stopped = true;
        Ok(())
    }

    fn configure(&mut self, config: &CameraConfigurationSnapshotV1) -> Result<(), String> {
        PACKET_CAMERA
            .lock()
            .unwrap()
            .configurations
            .push(config.clone());
        Ok(())
    }

    fn read_packet(
        &mut self,
        timeout_ms: u32,
        buffer: &mut [u8],
    ) -> Result<augur_plugin_api::PacketReadStatus, String> {
        if timeout_ms == 0 {
            if self.tail == 0 {
                return Ok(augur_plugin_api::PacketReadStatus::Timeout);
            }
            self.tail -= 1;
        } else {
            // Hold the session for as long as the host allows, back to back.
            thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
        }
        let mut log = PACKET_CAMERA.lock().unwrap();
        let counter = (log.sent.len() / 2) as u16;
        // EVT 3.0 TIME_HIGH words with a running number as payload.
        let word = (0x8000 | (counter & 0x0fff)).to_le_bytes();
        buffer[..2].copy_from_slice(&word);
        log.sent.extend_from_slice(&word);
        Ok(augur_plugin_api::PacketReadStatus::Ready(2))
    }

    fn loss(&mut self) -> Option<augur_plugin_api::SourceLoss> {
        Some(augur_plugin_api::SourceLoss { dropped_packets: 2 })
    }
}

#[test]
fn raw_packet_plugin_camera_records_unchanged_bytes_and_applies_settings_while_reading() {
    let vtable = augur_plugin_api::__private::build_vtable::<PacketCameraPlugin>(
        std::ptr::null(),
        std::ptr::null(),
    );
    let mut record = test_fixture_plugin(
        "Packet Camera",
        unsafe { (vtable.create)() },
        vtable,
        PluginInput::FrameOnly,
        PluginCapabilities::default(),
    );
    record
        .spec
        .manifest
        .as_mut()
        .unwrap()
        .provides_camera_source = true;
    let plugin = record.plugin_mut().unwrap();
    plugin.manifest.provides_camera_source = true;
    plugin.source_vtable = Some(augur_plugin_api::__private::build_source_vtable::<
        PacketCameraPlugin,
    >());
    let active = Arc::clone(&plugin.active_source_sessions);

    let directory = unique_temp_dir("raw-packet-camera");
    fs::create_dir_all(&directory).unwrap();
    let mut manager = PluginManager::new(directory.clone());
    manager.records.push(record);
    let manager = Arc::new(Mutex::new(manager));
    let driver = crate::camera_drivers(manager).remove(0);
    let opened = driver.open(None).expect("packet camera opens");
    assert!(matches!(
        opened.stream,
        CameraStream::NativePackets {
            write_evt3_header: true,
            ..
        }
    ));

    let opened_geometry = opened.capabilities().geometry;
    let mut config = CameraConfig::for_capabilities(opened.capabilities());
    let path = directory.join("capture.raw");
    let controller = opened
        .spawn_pipeline(
            config.clone(),
            PipelineOptions::for_recording(&path, opened_geometry),
        )
        .expect("recording starts");
    let wait_for = |what: &str, ready: &dyn Fn(&PacketCameraLog) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready(&PACKET_CAMERA.lock().unwrap()) {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    };
    wait_for("no packets arrived", &|log| log.sent.len() >= 4);

    config.parameters.insert(
        "exposure_us".into(),
        augur_core::camera::CameraParameterValue::Integer(77),
    );
    let requested_at = Instant::now();
    controller.try_apply_settings(config).unwrap();
    wait_for("the stream reader starved the settings change", &|log| {
        log.configurations.len() == 2
    });
    assert!(
        requested_at.elapsed() < Duration::from_secs(1),
        "a settings change waits for one read, not for many"
    );

    let stats = controller.shutdown_with_stats().expect("clean shutdown");
    let log = PACKET_CAMERA.lock().unwrap();
    assert_eq!(
        log.configurations
            .iter()
            .map(|config| config.parameters["exposure_us"].clone())
            .collect::<Vec<_>>(),
        [40, 77].map(augur_plugin_api::CameraParameterValueV1::Integer)
    );
    assert!(log.stopped);
    assert_eq!(active.load(Ordering::Acquire), 0);
    assert_eq!(stats.source_packets_dropped, Some(2));
    assert_eq!(stats.stop_drain_packets, 3);

    let recorded = fs::read(&path).unwrap();
    let header_end = recorded
        .windows(6)
        .position(|window| window == b"% end\n")
        .expect("raw recording starts with an EVT 3.0 header")
        + 6;
    assert_eq!(
        &recorded[header_end..],
        &log.sent[..],
        "every byte the camera delivered must be in the file, in order"
    );
    drop(log);
    let _ = fs::remove_dir_all(directory);
}

enum ControlFixtureRole {
    Source {
        request: PluginServiceRequest,
        binary: Arc<Mutex<Vec<u8>>>,
    },
    Target,
}

struct ControlFixture {
    role: ControlFixtureRole,
    received: Arc<Mutex<Vec<Vec<u8>>>>,
    reply_json: Vec<u8>,
}

unsafe extern "C" fn control_fixture_process(
    instance: *mut c_void,
    context: *mut FfiPluginControlContext,
) {
    let fixture = unsafe { &*instance.cast::<ControlFixture>() };
    let ControlFixtureRole::Source { request, binary } = &fixture.role else {
        return;
    };
    let context = unsafe { &mut *context };
    let json = serde_json::to_vec(request).unwrap();
    let binary = binary.lock().unwrap();
    unsafe {
        (context.emit_service_request_binary)(
            context.ctx,
            FfiSlice::from_slice(&json),
            FfiSlice::from_slice(&binary),
        );
    }
}

unsafe extern "C" fn control_fixture_handle(
    instance: *mut c_void,
    request_json: FfiSlice<u8>,
    binary: FfiSlice<u8>,
    _: augur_plugin_api::FfiExecutionContext,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) {
    let fixture = unsafe { &mut *instance.cast::<ControlFixture>() };
    let request: PluginServiceRequest =
        serde_json::from_slice(unsafe { request_json.as_slice() }).unwrap();
    let bytes = unsafe { binary.as_slice() }.to_vec();
    fixture.received.lock().unwrap().push(bytes.clone());
    let reply = PluginServiceReply {
        request_id: request.request_id,
        source_plugin_id: request.source_plugin_id,
        target_plugin_id: request.target_plugin_id,
        service: request.service,
        outcome: PluginServiceOutcome::Accepted {
            payload: serde_json::json!({ "received": bytes.len() }),
        },
    };
    fixture.reply_json = serde_json::to_vec(&reply).unwrap();
    unsafe { fixture_out_bytes(&fixture.reply_json, out_ptr, out_len) };
}

unsafe extern "C" fn control_fixture_snapshots(
    _: *const c_void,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) {
    unsafe { fixture_out_bytes(b"[]", out_ptr, out_len) };
}

unsafe extern "C" fn control_fixture_destroy(instance: *mut c_void) {
    drop(unsafe { Box::from_raw(instance.cast::<ControlFixture>()) });
}

fn control_fixture_record(
    id: &str,
    role: ControlFixtureRole,
    received: Arc<Mutex<Vec<Vec<u8>>>>,
) -> ManagedPlugin {
    let fixture = ControlFixture {
        role,
        received,
        reply_json: Vec::new(),
    };
    let mut vtable = test_vtable();
    vtable.destroy = control_fixture_destroy;
    let mut record = test_fixture_plugin(
        id,
        Box::into_raw(Box::new(fixture)).cast(),
        vtable,
        PluginInput::FrameOnly,
        PluginCapabilities::default(),
    );
    record.spec.manifest.as_mut().unwrap().id = Some(id.into());
    let plugin = record.plugin_mut().unwrap();
    plugin.manifest.id = Some(id.into());
    plugin.control_vtable = Some(PluginControlVTable {
        vtable_size: std::mem::size_of::<PluginControlVTable>(),
        process_control: control_fixture_process,
        handle_service_request: control_fixture_handle,
        control_snapshots: control_fixture_snapshots,
    });
    record.set_enabled(true);
    record
}

#[test]
fn binary_service_payloads_route_exactly_without_raw_cache_retention() {
    let binary = Arc::new(Mutex::new(vec![0, 255, 1, 128, 42, 0, 254]));
    let received = Arc::new(Mutex::new(Vec::new()));
    let request = PluginServiceRequest {
        request_id: 42,
        source_plugin_id: String::new(),
        target_plugin_id: "target".into(),
        service: "fixture.binary.v1".into(),
        payload: serde_json::json!({ "frame": 7 }),
    };
    let source = control_fixture_record(
        "source",
        ControlFixtureRole::Source {
            request,
            binary: Arc::clone(&binary),
        },
        Arc::clone(&received),
    );
    let target =
        control_fixture_record("target", ControlFixtureRole::Target, Arc::clone(&received));
    let plugins_dir = unique_temp_dir("binary-service-routing");
    let mut manager = PluginManager::new(plugins_dir.clone());
    manager.records.push(source);
    manager.records.push(target);
    let mut state = ControlPlaneState::default();
    let mut snapshots = HostSnapshotCache::default();
    let mut sequence = 0;

    tick_control_plane(&mut manager, &mut state, &mut snapshots, &mut sequence);
    assert_eq!(
        &*received.lock().unwrap(),
        &[vec![0, 255, 1, 128, 42, 0, 254]]
    );
    let reply = state.service_replies["source"].last().unwrap();
    assert!(matches!(
        reply.outcome,
        PluginServiceOutcome::Accepted { .. }
    ));
    let cached = &state.service_cache[&("source".into(), 42)].0;
    assert_eq!(cached.binary_len, 7);
    assert_eq!(
        cached.binary_hash,
        ServiceCacheKey::new(&cached.request, &[0, 255, 1, 128, 42, 0, 254]).binary_hash
    );

    tick_control_plane(&mut manager, &mut state, &mut snapshots, &mut sequence);
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "exact retry uses cached reply"
    );

    *binary.lock().unwrap() = vec![9, 8, 7];
    tick_control_plane(&mut manager, &mut state, &mut snapshots, &mut sequence);
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "changed bytes never reach target as a retry"
    );
    let reply = state.service_replies["source"].last().unwrap();
    assert!(matches!(
        &reply.outcome,
        PluginServiceOutcome::Rejected { code, .. } if code == "request_id_conflict"
    ));

    let _ = fs::remove_dir_all(plugins_dir);
}

/// A plugin whose controls depend on a setting, like a list the user extends.
struct GrowingSchema {
    schema: Vec<u8>,
}

fn growing_schema(steps: usize) -> Vec<u8> {
    let schema = augur_plugin_api::SettingsSchema {
        sections: (1..=steps)
            .map(|step| augur_plugin_api::SettingsSection {
                label: format!("Step {step}"),
                description: None,
                default_open: true,
                items: Vec::new(),
            })
            .collect(),
    };
    serde_json::to_vec(&schema).unwrap()
}

unsafe extern "C" fn growing_schema_read(
    instance: *const c_void,
    ptr: *mut *const u8,
    len: *mut usize,
) {
    // SAFETY: the test owns the instance for the lifetime of the plugin.
    let state = unsafe { &*instance.cast::<GrowingSchema>() };
    unsafe {
        *ptr = state.schema.as_ptr();
        *len = state.schema.len();
    }
}

unsafe extern "C" fn growing_schema_set(
    instance: *mut c_void,
    _: augur_plugin_api::FfiString,
    _: FfiSlice<u8>,
) -> bool {
    // SAFETY: as above; the host never calls a plugin concurrently.
    unsafe { &mut *instance.cast::<GrowingSchema>() }.schema = growing_schema(2);
    true
}

unsafe extern "C" fn growing_schema_destroy(instance: *mut c_void) {
    // SAFETY: allocated once below and destroyed once by DynPlugin.
    drop(unsafe { Box::from_raw(instance.cast::<GrowingSchema>()) });
}

#[test]
fn a_changed_setting_refreshes_the_control_layout_at_once() {
    let mut vtable = test_vtable();
    vtable.settings_schema = growing_schema_read;
    vtable.set_setting = growing_schema_set;
    vtable.destroy = growing_schema_destroy;
    let mut record = test_fixture_plugin(
        "growing",
        Box::into_raw(Box::new(GrowingSchema {
            schema: growing_schema(1),
        }))
        .cast(),
        vtable,
        PluginInput::RawEvents,
        Default::default(),
    );
    let plugin = record.plugin_mut().unwrap();
    plugin.refresh_settings_schema_if_stale().unwrap();
    assert_eq!(plugin.settings_schema().sections.len(), 1);

    assert!(plugin
        .set_setting_value("add", &serde_json::json!(1))
        .unwrap());
    // Well within the cache interval, yet the new layout has to be there.
    plugin.refresh_settings_schema_if_stale().unwrap();
    assert_eq!(plugin.settings_schema().sections.len(), 2);
}
