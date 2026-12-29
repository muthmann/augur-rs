use super::{
    camera_session::*, capture_replay::*, host_view_dock::*, investigation_panel::*,
    plugin_analysis::*, *,
};
use crate::host_views::{HostDatasetSnapshot, HostWindowFrameData, SeriesWindowViewportData};
use augur_core::io::replay_pipeline_config;
use augur_runtime::{LiveAnalysisJob, LiveHostDatasetSnapshot, LivePluginHostSnapshot};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};

fn unique_recording_test_dir() -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("system clock is valid")
        .as_nanos();
    let pid = std::process::id();
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("augur-recording-contract-{pid}-{nanos}-{seq}"))
}

fn camera_app_for_test() -> (CameraApp, PathBuf) {
    let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
    let directory = unique_recording_test_dir();
    let app = CameraApp::new_with_plugins_dir(&cc, directory.clone(), false);
    (app, directory)
}

fn assert_replay_provenance(
    app: &mut CameraApp,
    info: &ReplayFileInfo,
    expected_driver_id: &str,
    expected_virtual: bool,
) {
    app.mode = AppMode::Replaying;
    app.active_driver_id = Some("previous-live-driver".into());
    app.active_source_is_virtual = expected_driver_id.is_empty();
    app.replay_file_info = Some(info.clone());
    let metadata = app.current_stream_metadata();
    assert_eq!(metadata.driver_id, expected_driver_id);
    assert_eq!(metadata.source_is_virtual, expected_virtual);
}

struct NonVirtualDecodedDriver(augur_core::simulated_camera::SimulatedCameraDriver);

impl augur_core::camera::CameraDriver for NonVirtualDecodedDriver {
    fn driver_id(&self) -> &str {
        "simulated"
    }

    fn display_name(&self) -> &str {
        "Nonvirtual decoded test source"
    }

    fn is_virtual(&self) -> bool {
        false
    }

    fn default_capabilities(&self) -> augur_core::camera::CameraCapabilities {
        augur_core::camera::CameraDriver::default_capabilities(&self.0)
    }

    fn enumerate(&self) -> augur_core::Result<Vec<augur_core::camera::CameraDescriptor>> {
        augur_core::camera::CameraDriver::enumerate(&self.0)
    }

    fn open(
        &self,
        device_id: Option<&str>,
    ) -> augur_core::Result<augur_core::camera::OpenedCamera> {
        augur_core::camera::CameraDriver::open(&self.0, device_id)
    }
}

struct FiniteDecodedDriver;

impl FiniteDecodedDriver {
    fn capabilities() -> augur_core::camera::CameraCapabilities {
        augur_core::camera::CameraCapabilities::generic_unknown(
            augur_core::camera::SensorGeometry::new(64, 48),
        )
    }
}

impl augur_core::camera::CameraDriver for FiniteDecodedDriver {
    fn driver_id(&self) -> &str {
        "finite-decoded"
    }

    fn display_name(&self) -> &str {
        "Finite decoded test source"
    }

    fn default_capabilities(&self) -> augur_core::camera::CameraCapabilities {
        Self::capabilities()
    }

    fn enumerate(&self) -> augur_core::Result<Vec<augur_core::camera::CameraDescriptor>> {
        Ok(vec![augur_core::camera::CameraDescriptor {
            driver_id: self.driver_id().into(),
            display_name: self.display_name().into(),
            device_id: "finite-0".into(),
            info: augur_core::camera::DeviceInfo {
                model: "Finite decoded test source".into(),
                ..Default::default()
            },
            capabilities: Self::capabilities(),
        }])
    }

    fn open(
        &self,
        _device_id: Option<&str>,
    ) -> augur_core::Result<augur_core::camera::OpenedCamera> {
        struct FiniteReader(usize);

        impl augur_core::pipeline::EventBatchReader for FiniteReader {
            fn read_batch(
                &mut self,
                out: &mut augur_event_types::EventBatch,
            ) -> augur_core::Result<bool> {
                let timestamp = match self.0 {
                    0 => 1_000,
                    1 => 3_000_000,
                    _ => return Ok(false),
                };
                self.0 += 1;
                *out = augur_event_types::EventBatch {
                    events: vec![augur_event_types::CompactEvent::new(1, 1, timestamp, 1)],
                    triggers: Vec::new(),
                };
                Ok(true)
            }
        }

        Ok(augur_core::camera::OpenedCamera {
            descriptor: self.enumerate()?.remove(0),
            stream: augur_core::camera::CameraStream::DecodedBatches {
                reader: Box::new(FiniteReader(0)),
                geometry: augur_core::camera::SensorGeometry::new(64, 48),
            },
        })
    }
}

fn live_control_result(
    epoch: u64,
    ui_descriptors: Vec<augur_runtime::PluginUiDescriptor>,
    camera_sources: Vec<augur_runtime::PluginCameraSourceSummary>,
) -> augur_runtime::LiveControlResult {
    augur_runtime::LiveControlResult {
        epoch,
        execution: augur_plugin_api::ExecutionContext::fail_closed(),
        ui_descriptors,
        plugins: Vec::new(),
        camera_sources,
        host_snapshot_sequence: 0,
        host_snapshots: Vec::new(),
        host_requests: Vec::new(),
        action_outcomes: Vec::new(),
        warnings: Vec::new(),
        event_store_usage_bytes: 123,
        event_store_frame_count: 45,
    }
}

fn plugin_ui_descriptor(name: &str) -> augur_runtime::PluginUiDescriptor {
    augur_runtime::PluginUiDescriptor {
        index: 0,
        entry_dir: PathBuf::from(name),
        update: None,
        name: name.into(),
        id: Some(format!("org.example.{name}")),
        description: String::new(),
        help: None,
        domain: String::new(),
        version: "1.0.0".into(),
        phase_label: "test",
        status_label: "loaded",
        load_error: None,
        enabled: true,
        input_kind: augur_plugin_api::PluginInput::RawEvents,
        capabilities: augur_plugin_api::PluginCapabilities::default(),
        dependencies: Vec::new(),
        declared_host_commands: Vec::new(),
        settings_schema: augur_plugin_api::SettingsSchema::default(),
        setting_values: HashMap::new(),
        status_entries: Vec::new(),
        has_control_extension: false,
        has_source_extension: false,
    }
}

fn plugin_camera_source(
    driver_id: &str,
    is_virtual: bool,
) -> augur_runtime::PluginCameraSourceSummary {
    augur_runtime::PluginCameraSourceSummary {
        plugin_index: 0,
        plugin_id: Some("org.example.source".into()),
        plugin_name: "Example Source".into(),
        descriptor: augur_plugin_api::CameraSourceDescriptorV1 {
            driver_id: driver_id.into(),
            display_name: "Example Source".into(),
            is_virtual,
        },
        capabilities: augur_core::camera::CameraCapabilities::default(),
        devices: Vec::new(),
        is_virtual,
        source_generation: 0,
    }
}

#[test]
fn configured_recordings_finish_without_reopening_preview() {
    assert!(!should_resume_plugin_preview(true, false, true));
    assert!(should_resume_plugin_preview(true, false, false));
    assert!(!should_resume_plugin_preview(false, false, false));
    assert!(!should_resume_plugin_preview(true, true, false));
}

#[test]
fn live_analysis_coverage_reports_skipped_windows() {
    // Full coverage says nothing: the notice already calls live output a
    // preview, and a "100 %" claim would be noise.
    assert_eq!(live_analysis_coverage_text(0, 0), "");
    assert_eq!(live_analysis_coverage_text(4, 4), "");
    // Anything less must be quantified, because the missing windows are
    // exactly the missing samples in the plugin's live series.
    let text = live_analysis_coverage_text(1, 16);
    assert!(text.contains("1 of 16"), "unexpected coverage text: {text}");
    assert!(text.contains("6 %"), "unexpected coverage text: {text}");
    assert!(text.contains("gaps"), "unexpected coverage text: {text}");
}

#[test]
fn worker_host_snapshot_sequence_rejects_cross_channel_reordering() {
    assert!(is_newer_host_snapshot_sequence(0, 1));
    assert!(is_newer_host_snapshot_sequence(7, 8));
    assert!(!is_newer_host_snapshot_sequence(8, 8));
    assert!(!is_newer_host_snapshot_sequence(8, 7));
}

#[test]
fn plugin_recording_paths_are_confined_and_never_overwritten() {
    let root = unique_recording_test_dir();
    fs::create_dir_all(root.join("runs")).expect("test directory exists");
    let configured = root.join("manual.raw");

    let path =
        resolve_plugin_recording_path(&configured, None, "runs/point", "run-1", false, false, true)
            .expect("relative child path is accepted");
    assert_eq!(
        path,
        fs::canonicalize(&root).unwrap().join("runs/point.raw")
    );
    fs::write(&path, b"existing").expect("collision fixture is written");
    let (code, _) =
        resolve_plugin_recording_path(&configured, None, "runs/point", "run-1", false, false, true)
            .expect_err("existing path is rejected");
    assert_eq!(code, "recording_path_exists");

    let (code, _) =
        resolve_plugin_recording_path(&configured, None, "../escape", "run-1", false, false, true)
            .expect_err("traversal is rejected");
    assert_eq!(code, "path_outside_output_directory");
    let (code, _) = resolve_plugin_recording_path(
        &configured,
        None,
        "/tmp/escape",
        "run-1",
        false,
        false,
        true,
    )
    .expect_err("absolute path is rejected");
    assert_eq!(code, "path_outside_output_directory");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn plugin_camera_source_sync_rebuilds_registry_and_retires_missing_selection() {
    let (mut app, directory) = camera_app_for_test();
    let source = plugin_camera_source("org.example.source", false);

    app.sync_plugin_camera_sources(vec![source.clone()]);
    let driver = app
        .camera_registry
        .driver(source.driver_id())
        .expect("source driver is registered");
    assert_eq!(driver.display_name(), "Example Source");
    assert!(!driver.is_virtual());
    assert!(app.camera_registry.driver("simulated").is_none());
    assert!(app.camera_registry.driver("prophesee-evk4").is_some());

    app.active_driver_id = Some(source.driver_id().to_owned());
    app.camera_info = Some(augur_core::camera::DeviceInfo::default());
    app.sync_plugin_camera_sources(Vec::new());
    assert!(app.camera_registry.driver(source.driver_id()).is_none());
    assert_eq!(app.active_driver_id, None);
    assert!(app.camera_info.is_none());

    app.active_driver_id = Some("prophesee-evk4".into());
    app.camera_info = Some(augur_core::camera::DeviceInfo::default());
    app.sync_plugin_camera_sources(vec![source]);
    assert_eq!(app.active_driver_id.as_deref(), Some("prophesee-evk4"));
    assert!(app.camera_info.is_some());

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn initial_control_catalog_registers_sources_and_descriptors_despite_stale_analysis_epoch() {
    let (mut app, directory) = camera_app_for_test();
    let source = plugin_camera_source("org.example.initial-source", true);
    assert_eq!(app.current_analysis_epoch(), 1);

    app.apply_live_control_result(live_control_result(
        0,
        vec![plugin_ui_descriptor("initial-plugin")],
        vec![source.clone()],
    ));

    assert!(app.camera_registry.driver(source.driver_id()).is_some());
    assert_eq!(app.plugin_ui_descriptors.len(), 1);
    assert_eq!(app.plugin_ui_descriptors[0].name, "initial-plugin");
    assert_eq!(app.event_store_usage_bytes, 0);
    assert_eq!(app.event_store_frame_count, 0);

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn stale_control_result_does_not_roll_back_applied_registry_descriptors() {
    let (mut app, directory) = camera_app_for_test();
    app.apply_live_control_result(live_control_result(
        0,
        vec![plugin_ui_descriptor("initial-plugin")],
        Vec::new(),
    ));
    app.bump_analysis_epoch();

    app.apply_live_control_result(live_control_result(
        0,
        vec![plugin_ui_descriptor("stale-plugin")],
        Vec::new(),
    ));

    assert_eq!(app.plugin_ui_descriptors.len(), 1);
    assert_eq!(app.plugin_ui_descriptors[0].name, "initial-plugin");
    assert_eq!(app.event_store_usage_bytes, 0);

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn stream_metadata_reports_selected_driver_provenance() {
    let (mut app, directory) = camera_app_for_test();

    app.active_driver_id = None;
    let metadata = app.current_stream_metadata();
    assert_eq!(metadata.driver_id, "");
    assert!(!metadata.source_is_virtual);

    app.active_driver_id = Some("simulated".into());
    app.active_source_is_virtual = true;
    let metadata = app.current_stream_metadata();
    assert_eq!(metadata.driver_id, "simulated");
    assert!(metadata.source_is_virtual);

    app.active_driver_id = Some("prophesee-evk4".into());
    app.active_source_is_virtual = false;
    let metadata = app.current_stream_metadata();
    assert_eq!(metadata.driver_id, "prophesee-evk4");
    assert!(!metadata.source_is_virtual);

    let source = plugin_camera_source("org.example.virtual-source", true);
    app.sync_plugin_camera_sources(vec![source.clone()]);
    app.active_driver_id = Some(source.driver_id().to_owned());
    app.active_source_is_virtual = true;
    let metadata = app.current_stream_metadata();
    assert_eq!(metadata.driver_id, source.driver_id());
    assert!(metadata.source_is_virtual);

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn virtual_source_removal_preserves_preview_provenance_until_stop_revalidates_idle() {
    let (mut app, directory) = camera_app_for_test();
    let source = plugin_camera_source("org.example.removed-virtual", true);
    app.sync_plugin_camera_sources(vec![source.clone()]);
    app.active_driver_id = Some(source.driver_id().to_owned());
    app.active_source_is_virtual = true;
    app.active_source_decoded_recording = true;
    app.camera_info = Some(augur_core::camera::DeviceInfo::default());
    app.mode = AppMode::Previewing;

    app.sync_plugin_camera_sources(Vec::new());
    let preview_metadata = app.current_stream_metadata();
    assert_eq!(preview_metadata.driver_id, source.driver_id());
    assert!(preview_metadata.source_is_virtual);
    assert_eq!(app.active_driver_id.as_deref(), Some(source.driver_id()));

    app.stop_pipeline();
    assert_eq!(app.mode, AppMode::Idle);
    assert_eq!(app.active_driver_id, None);
    assert!(app.camera_info.is_none());
    let idle_metadata = app.current_stream_metadata();
    assert_eq!(idle_metadata.driver_id, "");
    assert!(!idle_metadata.source_is_virtual);

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn replay_close_revalidates_saved_driver_and_does_not_restore_removed_source() {
    let (mut app, directory) = camera_app_for_test();
    let source = plugin_camera_source("org.example.removed-source", true);
    app.sync_plugin_camera_sources(vec![source.clone()]);
    app.saved_live_state = Some(SavedLiveState {
        config: app.config.clone(),
        mask_file: app.mask_file.clone(),
        active_driver_id: Some(source.driver_id().to_owned()),
        selected_device_id: None,
        active_source_is_virtual: true,
        active_source_decoded_recording: true,
        camera_info: Some(augur_core::camera::DeviceInfo::default()),
    });

    // Entering replay clears live-driver provenance. The saved selection is
    // restored only if its driver still exists when replay closes.
    app.clear_active_source_provenance();
    app.mode = AppMode::Replaying;
    let metadata = app.current_stream_metadata();
    assert_eq!(metadata.driver_id, "");
    assert!(!metadata.source_is_virtual);

    app.sync_plugin_camera_sources(Vec::new());
    app.restore_saved_live_state();
    assert_eq!(app.active_driver_id, None);
    assert!(app.camera_info.is_none());

    app.saved_live_state = Some(SavedLiveState {
        config: app.config.clone(),
        mask_file: app.mask_file.clone(),
        active_driver_id: Some("prophesee-evk4".into()),
        selected_device_id: Some("serial-7".into()),
        active_source_is_virtual: false,
        active_source_decoded_recording: false,
        camera_info: Some(augur_core::camera::DeviceInfo::default()),
    });
    app.restore_saved_live_state();
    assert_eq!(app.active_driver_id.as_deref(), Some("prophesee-evk4"));
    assert_eq!(app.selected_device_id.as_deref(), Some("serial-7"));
    assert!(app.camera_info.is_some());

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn raw_replay_uses_recorded_header_provenance_and_legacy_unknown() {
    let (mut app, directory) = camera_app_for_test();
    for (name, provenance, expected_driver, expected_virtual) in [
        ("virtual.raw", Some(("simulated", true)), "simulated", true),
        ("legacy.raw", None, "", false),
    ] {
        let path = directory.join(name);
        let metadata =
            provenance.map_or_else(RecordingMetadata::default, |(driver, is_virtual)| {
                RecordingMetadata::default().with_driver_provenance(driver, is_virtual)
            });
        let mut bytes = b"% format EVT3;width=64;height=48\n% geometry 64x48\n% evt 3.0\n".to_vec();
        for line in metadata.to_header_lines() {
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(b"% end\n");
        for word in [0x8000_u16, 0x6000 | 100, 5, 0x2000 | (1 << 11) | 7] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        fs::write(&path, bytes).expect("RAW replay fixture is written");
        let reader = augur_core::io::EventFormatRegistry::default_registry()
            .open_reader(&path, None)
            .expect("RAW replay header is readable");
        assert_replay_provenance(&mut app, reader.info(), expected_driver, expected_virtual);
    }

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn decoded_replay_uses_sidecar_provenance_and_legacy_unknown() {
    let (mut app, directory) = camera_app_for_test();
    for (name, provenance, expected_driver, expected_virtual) in [
        (
            "virtual.es",
            Some(("org.example.virtual", true)),
            "org.example.virtual",
            true,
        ),
        ("legacy.es", None, "", false),
    ] {
        let path = directory.join(name);
        let mut bytes = b"Event Stream".to_vec();
        bytes.extend_from_slice(&[2, 0, 0, 1]);
        bytes.extend_from_slice(&64_u16.to_le_bytes());
        bytes.extend_from_slice(&48_u16.to_le_bytes());
        bytes.extend_from_slice(&[3, 1, 0, 1, 0]);
        fs::write(&path, bytes).expect("decoded replay fixture is written");
        if let Some((driver, is_virtual)) = provenance {
            let sidecar = augur_core::metadata::RecordingSidecar::new(
                app.config.clone(),
                RecordingMetadata::default().with_driver_provenance(driver, is_virtual),
            );
            sidecar
                .save_to_path(path.with_extension("toml"))
                .expect("decoded replay sidecar is written");
        }
        let reader = augur_core::io::EventFormatRegistry::default_registry()
            .open_reader(&path, None)
            .expect("decoded replay is readable");
        assert_replay_provenance(&mut app, reader.info(), expected_driver, expected_virtual);
    }

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn a_double_clicked_app_records_to_the_home_folder() {
    let home = Some(PathBuf::from("/home/someone"));
    assert_eq!(
        default_recording_dir(Some(PathBuf::from("/")), home.clone()),
        PathBuf::from("/home/someone/AugurRS")
    );
    assert_eq!(
        default_recording_dir(Some(PathBuf::from("/data/run")), home),
        PathBuf::from("/data/run")
    );
}

/// "Start Simulation" must not be a dead end behind a probe step, and a source
/// that cannot be opened must not stay selected.
#[test]
fn one_click_starts_a_virtual_source_and_forgets_a_missing_one() {
    let (mut app, directory) = camera_app_for_test();
    app.start_source_preview("no-such-source");
    assert_eq!(app.mode, AppMode::Idle);
    assert_eq!(app.active_driver_id, None);
    assert!(app.last_error.is_some());
    drop(app);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn recording_paths_follow_decoded_and_packet_driver_formats() {
    let (mut app, directory) = camera_app_for_test();
    let root = directory.join("captures");

    app.active_driver_id = Some("simulated".into());
    app.active_source_decoded_recording = true;
    for (requested, expected) in [
        ("manual.raw", "manual.es"),
        ("manual", "manual.es"),
        ("manual.es", "manual.es"),
        ("manual.dat", "manual.dat"),
    ] {
        app.output_path = root.join(requested).display().to_string();
        assert_eq!(
            app.validated_output_path().unwrap(),
            root.join(expected),
            "decoded output normalization failed for {requested}"
        );
    }

    let source = plugin_camera_source("org.example.hardware-source", false);
    app.sync_plugin_camera_sources(vec![source.clone()]);
    app.active_driver_id = Some(source.driver_id().to_owned());
    app.active_source_decoded_recording = true;
    assert!(app.active_driver_uses_decoded_recording());

    let configured = root.join("configured.raw");
    for (requested, expected) in [
        ("plugin", "plugin.es"),
        ("plugin-raw.raw", "plugin-raw.es"),
        ("plugin-es.es", "plugin-es.es"),
        ("plugin-dat.dat", "plugin-dat.dat"),
    ] {
        let path = resolve_plugin_recording_path(
            &configured,
            root.to_str(),
            requested,
            "run",
            false,
            true,
            true,
        )
        .unwrap();
        assert_eq!(path.file_name().unwrap(), expected);
    }

    app.active_driver_id = Some("prophesee-evk4".into());
    app.active_source_decoded_recording = false;
    assert!(!app.active_driver_uses_decoded_recording());
    for (requested, expected) in [
        ("physical", "physical.raw"),
        ("physical-es.es", "physical-es.raw"),
        ("physical-dat.dat", "physical-dat.raw"),
        ("physical-aedat4.aedat4", "physical-aedat4.raw"),
        ("physical-csv.csv", "physical-csv.raw"),
        ("physical-h5.h5", "physical-h5.raw"),
        ("physical-custom.unknown", "physical-custom.raw"),
        ("physical-upper.CSV", "physical-upper.raw"),
        ("physical-raw.raw", "physical-raw.raw"),
        ("physical-upper.RAW", "physical-upper.RAW"),
    ] {
        app.output_path = root.join(requested).display().to_string();
        assert_eq!(
            app.validated_output_path().unwrap(),
            root.join(expected),
            "packet output normalization failed for {requested}"
        );
        let plugin_path = resolve_plugin_recording_path(
            &configured,
            root.to_str(),
            requested,
            "run",
            false,
            false,
            true,
        )
        .unwrap();
        assert_eq!(plugin_path.file_name().unwrap(), expected);
    }
    fs::write(root.join("packet-collision.raw"), b"keep packets").unwrap();
    for requested in ["packet-collision.aedat4", "packet-collision.csv"] {
        let (code, message) = resolve_plugin_recording_path(
            &configured,
            root.to_str(),
            requested,
            "run",
            false,
            false,
            true,
        )
        .expect_err("collision checks must use the normalized .raw path");
        assert_eq!(code, "recording_path_exists");
        assert!(message.contains("packet-collision.raw"));
    }

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn automatic_decoded_fallback_finalizes_es_paths_and_checks_final_collisions() {
    let (mut app, directory) = camera_app_for_test();
    let mut registry = augur_core::camera::CameraDriverRegistry::new();
    registry.register(Box::new(NonVirtualDecodedDriver(
        augur_core::simulated_camera::SimulatedCameraDriver,
    )));
    app.camera_registry = registry;
    let capabilities = app.camera_registry.default_capabilities();
    app.apply_discovered_capabilities(capabilities, true);
    let root = directory.join("fallback");

    // No selection: open_first() discovers the nonvirtual decoded source. The
    // final path is chosen only after that stream's actual kind is known.
    app.active_driver_id = None;
    app.output_path = root.join("manual.raw").display().to_string();
    let actual = app
        .begin_recording(None, std::collections::BTreeMap::new(), None)
        .unwrap();
    assert_eq!(actual, root.join("manual.es"));
    assert_eq!(app.active_driver_id.as_deref(), Some("simulated"));
    app.stop_pipeline();

    // Host-command path resolution happens before the fallback opens. Its
    // timestamp survives extension normalization, and collision checks apply
    // to the final .es target rather than the preliminary .raw request.
    app.active_driver_id = None;
    let requested = resolve_plugin_recording_path(
        &root.join("configured.raw"),
        root.to_str(),
        "host",
        "run",
        true,
        false,
        false,
    )
    .unwrap();
    assert_eq!(requested.extension().unwrap(), "raw");
    let actual = app
        .begin_recording(
            Some(requested.clone()),
            std::collections::BTreeMap::new(),
            None,
        )
        .unwrap();
    assert_eq!(actual.extension().unwrap(), "es");
    assert_eq!(actual.file_stem().unwrap(), requested.file_stem().unwrap());
    app.stop_pipeline();

    // A provisional .raw collision is irrelevant when the actual decoded
    // target is .es. Defer that check instead of rejecting an available path.
    fs::write(root.join("provisional.raw"), b"keep raw").unwrap();
    app.active_driver_id = None;
    let requested = resolve_plugin_recording_path(
        &root.join("configured.raw"),
        root.to_str(),
        "provisional.raw",
        "run",
        false,
        false,
        false,
    )
    .unwrap();
    let actual = app
        .begin_recording(Some(requested), std::collections::BTreeMap::new(), None)
        .unwrap();
    assert_eq!(actual.file_name().unwrap(), "provisional.es");
    app.stop_pipeline();
    assert_eq!(fs::read(root.join("provisional.raw")).unwrap(), b"keep raw");

    fs::write(root.join("collision.es"), b"keep").unwrap();
    app.active_driver_id = None;
    let requested = resolve_plugin_recording_path(
        &root.join("configured.raw"),
        root.to_str(),
        "collision.raw",
        "run",
        false,
        false,
        false,
    )
    .unwrap();
    let error = app
        .begin_recording(Some(requested), std::collections::BTreeMap::new(), None)
        .unwrap_err();
    assert!(error.contains("collision.es"), "unexpected error: {error}");
    assert_eq!(fs::read(root.join("collision.es")).unwrap(), b"keep");

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn automatic_geometry_fallback_records_actual_header_config_and_provenance() {
    let (mut app, directory) = camera_app_for_test();
    let mut registry = augur_core::camera::CameraDriverRegistry::new();
    registry.register(Box::new(NonVirtualDecodedDriver(
        augur_core::simulated_camera::SimulatedCameraDriver,
    )));
    app.camera_registry = registry;
    // Deliberately do not probe or pre-seed the fallback driver's 640x480
    // capabilities. The previous source configuration is 1280x720.
    app.active_driver_id = None;
    app.sensor_width = 1280;
    app.sensor_height = 720;
    app.config.roi = augur_core::config::RoiConfig::full_frame_for(1280, 720);
    let root = directory.join("geometry-fallback");
    app.output_path = root.join("fallback.es").display().to_string();

    let actual = app
        .begin_recording(None, std::collections::BTreeMap::new(), None)
        .expect("fallback configuration is reconciled before validation");
    assert_eq!(app.active_driver_id.as_deref(), Some("simulated"));
    assert!(!app.active_source_is_virtual);
    assert_eq!((app.sensor_width, app.sensor_height), (640, 480));
    assert_eq!(app.config.global.sensor_width, 640);
    assert_eq!(app.config.global.sensor_height, 480);
    assert_eq!(
        app.config.roi,
        augur_core::config::RoiConfig::full_frame_for(640, 480)
    );
    app.stop_pipeline();

    let reader = augur_core::io::EventFormatRegistry::default_registry()
        .open_reader(&actual, None)
        .expect("recorded stream header is readable");
    assert_eq!((reader.info().width, reader.info().height), (640, 480));
    drop(reader);
    let sidecar: augur_core::metadata::RecordingSidecar = toml::from_str(
        &fs::read_to_string(actual.with_extension("toml")).expect("sidecar was written"),
    )
    .expect("sidecar is valid TOML");
    assert_eq!(sidecar.config.global.sensor_width, 640);
    assert_eq!(sidecar.config.global.sensor_height, 480);
    assert_eq!(sidecar.config.roi.width, 640);
    assert_eq!(sidecar.config.roi.height, 480);
    assert_eq!(sidecar.metadata.driver_id.as_deref(), Some("simulated"));
    assert_eq!(sidecar.metadata.source_is_virtual, Some(false));

    let deliberate_roi = augur_core::config::RoiConfig {
        x: 10,
        y: 20,
        width: 100,
        height: 80,
    };
    app.config.roi = deliberate_roi;
    app.start_preview();
    assert_eq!(app.mode, AppMode::Previewing);
    assert_eq!(
        app.config.roi, deliberate_roi,
        "reopening the same driver must not overwrite deliberate ROI edits"
    );
    app.stop_pipeline();

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

fn poll_finite_live_source_to_idle(app: &mut CameraApp) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.mode != AppMode::Idle {
        if let Some(controller) = &app.controller {
            // The regular UI drains frames before polling pipeline state. Do
            // the same here so EOF is observed only after final delivery.
            while controller.frame_rx.try_recv().is_ok() {}
        }
        app.poll_pipeline_state();
        assert!(
            std::time::Instant::now() < deadline,
            "finite decoded source did not return to Idle"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert!(app.controller.is_none());
    assert_eq!(app.last_error, None);
}

#[test]
fn natural_decoded_eof_finalizes_recording_and_preview_without_reopening() {
    let (mut app, directory) = camera_app_for_test();
    let mut registry = augur_core::camera::CameraDriverRegistry::new();
    registry.register(Box::new(FiniteDecodedDriver));
    app.camera_registry = registry;
    app.active_driver_id = None;
    let root = directory.join("natural-eof");
    app.output_path = root.join("finite.es").display().to_string();

    let actual = app
        .begin_recording(None, std::collections::BTreeMap::new(), None)
        .expect("finite recording starts");
    poll_finite_live_source_to_idle(&mut app);
    assert_eq!(app.mode, AppMode::Idle);
    assert!(app.plugin_recording_finalize_task.is_none());
    let sidecar: augur_core::metadata::RecordingSidecar = toml::from_str(
        &fs::read_to_string(actual.with_extension("toml")).expect("EOF finalized the sidecar"),
    )
    .expect("EOF sidecar is valid");
    assert_eq!(sidecar.metadata.total_events, Some(2));

    app.start_preview();
    assert_eq!(app.mode, AppMode::Previewing);
    poll_finite_live_source_to_idle(&mut app);
    assert_eq!(app.mode, AppMode::Idle);
    assert!(app.camera_status.contains("Source finished"));

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

/// One event in every microsecond for 40 ms.
fn write_replay_fixture(path: &Path) {
    let mut bytes =
        b"% format EVT3;width=64;height=48\n% geometry 64x48\n% evt 3.0\n% end\n".to_vec();
    let mut push = |word: u16| bytes.extend_from_slice(&word.to_le_bytes());
    push(0x7);
    for time_us in 0..40_000_u32 {
        if time_us % 4_096 == 0 {
            push((0x8 << 12) | (time_us / 4_096) as u16);
        }
        push((0x6 << 12) | (time_us % 4_096) as u16);
        push((0x2 << 12) | (time_us % 64) as u16);
    }
    fs::write(path, bytes).expect("fixture is written");
}

fn wait_for_image(
    app: &mut CameraApp,
    ctx: &egui::Context,
    wanted: impl Fn(&PreviewFrame) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        app.poll_replay_open_task();
        app.update_preview_texture(ctx);
        if app.latest_frame.as_ref().is_some_and(&wanted) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no such image: {:?}",
            app.last_error
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn the_first_image_of_an_opened_recording_has_all_events() {
    let (mut app, directory) = camera_app_for_test();
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("first.raw");
    write_replay_fixture(&path);
    app.acq_time_ms = 5;
    app.plugin_ui_descriptors = vec![plugin_ui_descriptor("needs-events")];
    let ctx = egui::Context::default();
    app.open_replay_path(path);
    // The replay runs before the window has looked at it.
    thread::sleep(Duration::from_millis(200));
    wait_for_image(&mut app, &ctx, |_| true);
    let frame = app.latest_frame.clone().unwrap();
    assert_eq!(
        frame.event_count(),
        Some((frame.on_count + frame.off_count) as usize)
    );
    app.stop_pipeline();
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn a_plugin_switched_on_in_a_paused_replay_gets_the_events_of_the_image() {
    let (mut app, directory) = camera_app_for_test();
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("paused.raw");
    write_replay_fixture(&path);
    app.acq_time_ms = 5;
    app.viewer.investigation.layout = InvestigationLayout::Preview2dOnly;
    let ctx = egui::Context::default();
    app.open_replay_path(path);
    wait_for_image(&mut app, &ctx, |_| true);
    app.set_replay_paused(true);
    // Whatever the display itself needs: this image has no events.
    let shown_us = {
        let frame = app.latest_frame.as_mut().unwrap();
        frame.events = None;
        frame.event_range = None;
        frame.window_end_us
    };
    app.replay_history_cursor = None;

    app.plugin_ui_descriptors = vec![plugin_ui_descriptor("needs-events")];
    app.note_analysis_change(&ctx, "Active plugins");
    wait_for_image(&mut app, &ctx, PreviewFrame::raw_events_available);
    assert!(app.replay_paused);
    let frame = app.latest_frame.clone().unwrap();
    assert!(
        (frame.window_start_us..=frame.window_end_us).contains(&shown_us),
        "another moment is shown"
    );
    app.stop_pipeline();
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn natural_live_eof_releases_throttled_final_frame_before_stopping() {
    let (mut app, directory) = camera_app_for_test();
    let mut registry = augur_core::camera::CameraDriverRegistry::new();
    registry.register(Box::new(FiniteDecodedDriver));
    app.camera_registry = registry;
    app.active_driver_id = None;
    app.viewer.investigation.layout = InvestigationLayout::Inspection3dOnly;
    app.preview_interval_ms = 60_000;
    app.point_cloud_interval_ms = 60_000;
    app.plugin_ui_descriptors = vec![plugin_ui_descriptor("final-analysis")];
    app.start_preview();
    assert_eq!(app.mode, AppMode::Previewing);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !app
        .controller
        .as_ref()
        .is_some_and(PipelineController::is_stopped)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "finite decoded source did not reach EOF"
        );
        thread::sleep(Duration::from_millis(2));
    }

    // Force the real drain-to-newest/throttle path to retain the final frame.
    app.last_preview_process_at = Some(std::time::Instant::now());
    let ctx = egui::Context::default();
    app.update_preview_texture(&ctx);
    let final_window_end = app
        .pending_preview_frame
        .as_ref()
        .expect("final frame is waiting for the process interval")
        .window_end_us;
    app.poll_pipeline_state();
    assert_eq!(app.mode, AppMode::Previewing);
    assert!(app.controller.is_some());
    assert_eq!(app.live_analysis_windows_dispatched, 0);

    // Once the throttle expires, normal processing dispatches the pending
    // frame before poll_pipeline_state is allowed to finalize EOF.
    app.last_preview_process_at = Some(
        std::time::Instant::now()
            .checked_sub(Duration::from_millis(60_001))
            .expect("test clock supports the process interval"),
    );
    app.update_preview_texture(&ctx);
    assert!(app.pending_preview_frame.is_none());
    assert_eq!(
        app.latest_frame.as_ref().map(|frame| frame.window_end_us),
        Some(final_window_end)
    );
    assert_eq!(app.live_analysis_windows_dispatched, 1);
    assert!(!app
        .plugin_context_data
        .contains_key(augur_plugin_api::CTX_STREAM_METADATA));
    app.poll_pipeline_state();
    assert_eq!(app.mode, AppMode::Previewing);
    assert!(app.controller.is_some());
    assert!(matches!(
        app.natural_eof_analysis,
        Some(NaturalEofAnalysis::AwaitingResult(_))
    ));

    let result_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.live_analysis_worker.queue_stats().pending_results == 0 {
        assert!(
            std::time::Instant::now() < result_deadline,
            "final analysis result was not published"
        );
        thread::yield_now();
    }
    app.poll_live_analysis_results();
    assert_eq!(app.natural_eof_analysis, Some(NaturalEofAnalysis::Applied));
    assert!(app
        .plugin_context_data
        .contains_key(augur_plugin_api::CTX_STREAM_METADATA));
    let final_analysis_epoch = app.current_analysis_epoch();

    app.poll_pipeline_state();
    assert_eq!(app.mode, AppMode::Idle);
    assert!(app.controller.is_none());
    assert_eq!(app.last_error, None);
    assert_eq!(
        app.latest_frame.as_ref().map(|frame| frame.window_end_us),
        Some(final_window_end),
        "the final visible frame must survive natural Idle finalization"
    );
    assert!(app
        .plugin_context_data
        .contains_key(augur_plugin_api::CTX_STREAM_METADATA));
    assert_eq!(app.current_analysis_epoch(), final_analysis_epoch);
    assert_eq!(app.natural_eof_analysis, None);

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn natural_eof_without_plugins_preserves_final_texture_for_idle_draw() {
    let (mut app, directory) = camera_app_for_test();
    let mut registry = augur_core::camera::CameraDriverRegistry::new();
    registry.register(Box::new(FiniteDecodedDriver));
    app.camera_registry = registry;
    app.active_driver_id = None;
    app.start_preview();
    assert_eq!(app.mode, AppMode::Previewing);
    let initial_epoch = app.current_analysis_epoch();
    let ctx = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);

    while app.mode != AppMode::Idle {
        app.update_preview_texture(&ctx);
        app.poll_pipeline_state();
        assert!(
            std::time::Instant::now() < deadline,
            "no-plugin finite source did not finalize"
        );
        thread::yield_now();
    }

    assert_eq!(
        app.latest_frame.as_ref().map(|frame| frame.window_end_us),
        Some(3_000_000)
    );
    assert!(
        app.texture.is_some(),
        "the rendered final texture must survive natural Idle finalization"
    );
    assert!(!app.canvas_cta_visible(AppMode::Idle));
    assert_eq!(app.current_analysis_epoch(), initial_epoch);
    assert_eq!(app.last_error, None);

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn plugin_recording_root_overrides_global_and_rejects_invalid_roots() {
    let root = unique_recording_test_dir();
    let selected = root.join("selected");
    let configured = root.join("wrong/manual.raw");
    let path = resolve_plugin_recording_path(
        &configured,
        selected.to_str(),
        "session/point",
        "run",
        false,
        false,
        true,
    )
    .unwrap();
    assert_eq!(
        path,
        fs::canonicalize(&selected)
            .unwrap()
            .join("session/point.raw")
    );
    assert!(!root.join("wrong").exists());
    for invalid in ["", "relative", "../escape"] {
        assert_eq!(
            resolve_plugin_recording_path(
                &configured,
                Some(invalid),
                "point",
                "run",
                false,
                false,
                true
            )
            .unwrap_err()
            .0,
            "invalid_recording_root"
        );
    }
    assert_eq!(
        resolve_plugin_recording_path(
            &configured,
            selected.to_str(),
            "../escape",
            "run",
            false,
            false,
            true,
        )
        .unwrap_err()
        .0,
        "path_outside_output_directory"
    );
    let file_root = root.join("file");
    fs::write(&file_root, b"file").unwrap();
    assert_eq!(
        resolve_plugin_recording_path(
            &configured,
            file_root.to_str(),
            "point",
            "run",
            false,
            false,
            true,
        )
        .unwrap_err()
        .0,
        "output_directory_unavailable"
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn plugin_recording_rejects_symlink_escape_before_creating_children() {
    use std::os::unix::fs::symlink;
    let root = unique_recording_test_dir();
    let selected = root.join("selected");
    let outside = root.join("outside");
    fs::create_dir_all(&selected).unwrap();
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, selected.join("escape")).unwrap();
    let configured = selected.join("manual.raw");
    assert_eq!(
        resolve_plugin_recording_path(
            &configured,
            None,
            "escape/new/point",
            "run",
            false,
            false,
            true
        )
        .unwrap_err()
        .0,
        "path_outside_output_directory"
    );
    assert!(!outside.join("new").exists());
    symlink(outside.join("missing"), selected.join("dangling.raw")).unwrap();
    assert_eq!(
        resolve_plugin_recording_path(&configured, None, "dangling", "run", false, false, true)
            .unwrap_err()
            .0,
        "recording_path_exists"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn storing_hover_state_never_reenters_the_context_lock() {
    // `Context::data_mut` holds the context RwLock across its closure and
    // `rect_contains_pointer` takes the same lock; parking_lot locks are
    // not reentrant, so the nested form deadlocks the UI thread. That is
    // not a failure a normal test can observe — it hangs forever — so the
    // probe runs on its own thread and the test fails on a timeout.
    let (tx, rx) = mpsc::channel();
    let probe = thread::spawn(move || {
        egui::__run_test_ui(|ui| {
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(80.0, 24.0));
            store_hover_state(ui, egui::Id::new("dock_tab_hover_probe"), rect);
        });
        let _ = tx.send(());
    });

    assert!(
        rx.recv_timeout(Duration::from_secs(10)).is_ok(),
        "store_hover_state deadlocked: the hover probe must be evaluated \
             before Context::data_mut takes the context lock"
    );
    probe.join().expect("probe thread finished");
}

#[test]
fn recording_status_names_the_resolved_file_not_the_configured_one() {
    // What `validated_output_path` produced after timestamping, which is
    // deliberately not what the user typed into the output field.
    let resolved = PathBuf::from("/data/output_20260801_101500.raw");
    assert_eq!(
        recording_target_name(Some(resolved.as_path())),
        "output_20260801_101500.raw"
    );
    assert_eq!(recording_target_name(None), "recording");
}

fn readback(current_on: u8, current_off: u8) -> augur_core::camera::BiasReadback {
    augur_core::camera::BiasReadback {
        current: augur_core::camera::BiasCodes {
            diff_on: current_on,
            diff_off: current_off,
            fo: 55,
            hpf: 0,
            refr: 138,
        },
        factory_default: augur_core::camera::BiasCodes {
            diff_on: 102,
            diff_off: 40,
            fo: 55,
            hpf: 0,
            refr: 138,
        },
        ..Default::default()
    }
}

fn capabilities_with_bias_keys(keys: &[&str]) -> augur_core::camera::CameraCapabilities {
    let mut capabilities = augur_core::camera::CameraCapabilities::default();
    capabilities.monitoring.bias_codes = true;
    capabilities.parameters.biases = keys
        .iter()
        .map(|key| augur_core::camera::BiasParameterSpec {
            key: (*key).into(),
            label: (*key).into(),
            description: String::new(),
            min: -255,
            max: 255,
            default_offset: 0,
            monitored_quantity: None,
        })
        .collect();
    capabilities
}

#[test]
fn an_offset_that_would_leave_the_register_saturates_like_the_sensor_does() {
    assert_eq!(expected_bias_code(102, 12), 114);
    assert_eq!(expected_bias_code(10, -85), 0);
    assert_eq!(expected_bias_code(250, 140), 255);
}

#[test]
fn a_camera_snapshot_roundtrip_includes_the_sensor_recording_switch() {
    let mut config = augur_core::config::CameraConfig::default();
    config.global.record_sensor_telemetry = true;
    let snapshot = camera_configuration_snapshot(&config, Some("prophesee"));
    assert!(snapshot.global.record_sensor_telemetry);
    assert_eq!(snapshot.digital_filter.erc_enabled, Some(false));
    let decoded = camera_config_from_snapshot(&snapshot).expect("valid snapshot");
    assert_eq!(
        camera_configuration_snapshot(&decoded, Some("prophesee")),
        snapshot
    );
}

#[test]
fn camera_snapshot_refuses_missing_or_enabled_erc_state() {
    let config = augur_core::config::CameraConfig::default();
    let mut snapshot = camera_configuration_snapshot(&config, None);
    snapshot.digital_filter.erc_enabled = None;
    assert!(camera_config_from_snapshot(&snapshot)
        .expect_err("missing ERC state must fail closed")
        .contains("does not state the ERC state"));

    snapshot.digital_filter.erc_enabled = Some(true);
    assert!(camera_config_from_snapshot(&snapshot)
        .expect_err("unsupported ERC must be refused")
        .contains("no ERC support"));
}

#[test]
fn resolved_snapshot_contains_file_mask_and_effective_global_values() {
    let root = unique_recording_test_dir();
    fs::create_dir_all(&root).expect("test directory exists");
    let mask_path = root.join("mask.bin");
    fs::write(&mask_path, [0b1000_0010]).expect("mask fixture is written");

    let mut config = augur_core::config::CameraConfig::default();
    config.roi.width = 4;
    config.roi.height = 2;
    config.pixel_mask.masked_pixels = vec![(1, 0), (2, 1)];
    config.pixel_mask.mask_file = Some(mask_path);
    config.global.sensor_width = 4;
    config.global.sensor_height = 2;
    config.global.nm_per_pixel = 0.0;
    config.global.acq_time_ms = 0;
    config.global.event_store_budget_mib = 0;
    config.global.preview_interval_ms = 0;
    config.global.point_cloud_interval_ms = 0;
    config.global.disk_writer_buffer_mib = 0;

    let resolved = resolved_camera_configuration(config).expect("configuration resolves");
    assert_eq!(
        resolved.pixel_mask.masked_pixels,
        vec![(1, 0), (2, 1), (3, 1)]
    );
    assert!(resolved.pixel_mask.mask_file.is_none());
    assert_eq!(resolved.global.nm_per_pixel, 1.0);
    assert_eq!(resolved.global.acq_time_ms, 1);
    assert_eq!(resolved.global.preview_interval_ms, 10);
    assert_eq!(resolved.global.point_cloud_interval_ms, 20);
    assert_eq!(resolved.global.disk_writer_buffer_mib, 1);

    let snapshot = camera_configuration_snapshot(&resolved, None);
    assert_eq!(snapshot.masked_pixels, resolved.pixel_mask.masked_pixels);
    assert_eq!(snapshot.global.preview_interval_ms, 10);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn recording_guard_enforces_pending_state_owner_and_confirmed_snapshot() {
    let config = augur_core::config::CameraConfig::default();
    let snapshot = camera_configuration_snapshot(&config, None);
    let session = CameraConfigurationSession {
        owner_plugin_id: "workflow.plugin".into(),
        original: config.clone(),
        applied: snapshot,
        provenance: augur_plugin_api::CameraConfigurationProvenanceV1 {
            source: "inline_snapshot".into(),
            profile_name: None,
            schema_version: 1,
            profile_revision: None,
            sha256: "test".into(),
        },
    };

    assert!(validate_camera_configuration_recording_start(&config, true, None, None).is_err());
    assert!(
        validate_camera_configuration_recording_start(&config, false, Some(&session), None,)
            .is_err()
    );
    assert!(validate_camera_configuration_recording_start(
        &config,
        false,
        Some(&session),
        Some("workflow.plugin"),
    )
    .is_ok());

    let mut changed = config;
    changed.biases.diff_on += 1;
    assert!(validate_camera_configuration_recording_start(
        &changed,
        false,
        Some(&session),
        Some("workflow.plugin"),
    )
    .is_err());
}

#[test]
fn plugin_configuration_restart_decision_covers_pipeline_owned_settings() {
    let current = augur_core::config::CameraConfig::default();

    let mut live_change = current.clone();
    live_change.biases.diff_on += 1;
    assert!(!camera_configuration_requires_restart(
        &current,
        &live_change
    ));

    let mut trigger_change = current.clone();
    trigger_change.external_triggers.enabled = !current.external_triggers.enabled;
    assert!(camera_configuration_requires_restart(
        &current,
        &trigger_change
    ));

    let mut writer_change = current.clone();
    writer_change.global.disk_writer_buffer_mib += 1;
    assert!(camera_configuration_requires_restart(
        &current,
        &writer_change
    ));
}

#[test]
fn a_complete_camera_apply_needs_a_fresh_match_for_every_bias() {
    let capabilities = capabilities_with_bias_keys(&["diff_on", "diff_off", "fo", "hpf", "refr"]);
    let mut expected = augur_core::config::CameraConfig::default();
    expected.biases.diff_on = 12;
    expected.biases.diff_off = -8;
    expected.biases.fo = 0;
    expected.biases.hpf = 0;
    expected.biases.refr = 0;

    assert_eq!(
        configuration_readback_verdict(
            &expected,
            &capabilities,
            4,
            Some((3, 3, 0.1, Some(readback(114, 32)))),
            Duration::from_secs_f64(0.5),
        ),
        ConfigurationReadbackVerdict::Waiting
    );
    assert_eq!(
        configuration_readback_verdict(
            &expected,
            &capabilities,
            4,
            Some((4, 3, 0.1, Some(readback(114, 32)))),
            Duration::from_secs_f64(0.5),
        ),
        ConfigurationReadbackVerdict::Waiting,
        "matching values from a stale bias generation must not confirm"
    );
    let ConfigurationReadbackVerdict::Confirmed {
        readback: confirmed_readback,
        ..
    } = configuration_readback_verdict(
        &expected,
        &capabilities,
        4,
        Some((4, 4, 0.1, Some(readback(114, 32)))),
        Duration::from_secs_f64(0.5),
    )
    else {
        panic!("all five matching codes must confirm the configuration");
    };
    assert_eq!(confirmed_readback.biases["diff_on"].current, 114);

    let mut wrong = readback(114, 32);
    wrong.current.fo = 54;
    let ConfigurationReadbackVerdict::Refused { code, .. } = configuration_readback_verdict(
        &expected,
        &capabilities,
        4,
        Some((4, 4, 0.1, Some(wrong))),
        Duration::from_secs_f64(0.5),
    ) else {
        panic!("one wrong auxiliary bias must reject the configuration");
    };
    assert_eq!(code, "bias_readback_mismatch");
}

#[test]
fn custom_declared_bias_uses_its_own_readback_without_legacy_zero_readings() {
    let capabilities = capabilities_with_bias_keys(&["gain"]);
    let mut expected = augur_core::config::CameraConfig::default();
    expected.biases.set("gain", 12);
    let readback = augur_core::camera::BiasReadback {
        additional: std::collections::BTreeMap::from([("gain".into(), (114, 102))]),
        ..Default::default()
    };

    let ConfigurationReadbackVerdict::Confirmed {
        readback: confirmed,
        ..
    } = configuration_readback_verdict(
        &expected,
        &capabilities,
        7,
        Some((7, 7, 0.2, Some(readback))),
        Duration::from_secs_f64(0.5),
    )
    else {
        panic!("matching custom gain must confirm the configuration");
    };
    assert_eq!(confirmed.biases.len(), 1);
    assert_eq!(confirmed.biases["gain"].current, 114);
    assert_eq!(confirmed.biases["gain"].factory_default, 102);
    assert!(!confirmed.biases.contains_key("diff_on"));
}

#[test]
fn no_bias_configuration_waits_for_applied_generation_but_not_bias_values() {
    let mut capabilities = augur_core::camera::CameraCapabilities::default();
    capabilities.parameters.biases.clear();
    capabilities.monitoring.bias_codes = false;
    let expected = augur_core::config::CameraConfig::default();

    for snapshot in [None, Some((8, 0, 0.4, None))] {
        assert_eq!(
            configuration_readback_verdict(
                &expected,
                &capabilities,
                9,
                snapshot,
                Duration::from_secs_f64(0.5),
            ),
            ConfigurationReadbackVerdict::Waiting,
            "missing or stale generations must remain pending without bias monitoring"
        );
    }

    let ConfigurationReadbackVerdict::Confirmed { readback, age_s } =
        configuration_readback_verdict(
            &expected,
            &capabilities,
            9,
            Some((10, 0, 0.375, None)),
            Duration::from_secs_f64(0.5),
        )
    else {
        panic!("an applied newer generation must confirm without bias values");
    };
    assert!(readback.biases.is_empty());
    assert_eq!(age_s, 0.375);
}

#[test]
fn finalized_recording_receipt_uses_sha256_and_actual_size() {
    let root = unique_recording_test_dir();
    fs::create_dir_all(&root).expect("test directory exists");
    let path = root.join("recording.raw");
    fs::write(&path, b"abc").expect("test recording is written");

    let (size, digest) = sha256_file(&path).expect("hash is computed");
    assert_eq!(size, 3);
    assert_eq!(
        digest,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn failed_pipeline_shutdown_returns_typed_partial_recording_receipt() {
    let root = unique_recording_test_dir();
    fs::create_dir_all(&root).expect("test directory exists");
    let path = root.join("recording.raw");
    fs::write(&path, b"abc").expect("test recording is written");

    let outcome = recording_finalize_outcome(
        &path,
        42,
        Some("pipeline shutdown failed: writer panic".into()),
    );
    match outcome {
        HostCommandOutcome::RecordingPartial {
            actual_raw_path,
            size,
            sha256,
            duration_us,
            reason,
        } => {
            assert_eq!(actual_raw_path, path.display().to_string());
            assert_eq!(size, Some(3));
            assert!(sha256.is_some());
            assert_eq!(duration_us, 42);
            assert!(reason.contains("writer panic"));
        }
        other => panic!("expected partial receipt, got {other:?}"),
    }

    let _ = fs::remove_dir_all(root);
}

use crate::{
    inspection_3d::{Investigation3dLayer, Investigation3dPoint, Investigation3dScene},
    investigation::{AnalysisRoi, InvestigationLayerStyle, InvestigationState},
    point_cloud::PointCloudState,
    python_ingress::PythonIngressDatasetInfo,
    viewer_widget::{AppMode, ViewerReplayState},
};
use augur_core::{
    metadata::RecordingMetadata,
    pipeline::{CdEvent, LiveEventSource, PreviewFrame},
    replay::ReplayFileInfo,
    PACKED_EVENT_RECORD_BYTES,
};
use augur_plugin_api::{HostCommandOutcome, HostViewKind, MarkerShape as HostMarkerShape};

fn raw_layer_style(title: &str, color: [u8; 4], size: f32) -> InvestigationLayerStyle {
    InvestigationLayerStyle {
        title: title.to_owned(),
        visible: true,
        color,
        marker_shape: HostMarkerShape::Point,
        size,
    }
}

fn host_snapshot(datasets: &[(&str, u64)]) -> LivePluginHostSnapshot {
    LivePluginHostSnapshot {
        index: 0,
        name: "workflow".to_owned(),
        registry: None,
        datasets: datasets
            .iter()
            .map(|(id, generation)| LiveHostDatasetSnapshot {
                id: (*id).to_owned(),
                generation: *generation,
                payload: None,
            })
            .collect(),
        warning: None,
    }
}

#[test]
fn unchanged_dataset_generations_do_not_invalidate_the_gui_cache() {
    // The worker republishes every 50 ms whether or not anything changed,
    // and derives a content hash for providers exposing no counter, so
    // equal generations must be recognised as "nothing to re-parse".
    let previous = vec![host_snapshot(&[("table.a", 7), ("series.b", 991)])];
    let next = vec![host_snapshot(&[("table.a", 7), ("series.b", 991)])];
    assert!(live_snapshot_generations_equal(&previous, &next));

    let changed = vec![host_snapshot(&[("table.a", 7), ("series.b", 992)])];
    assert!(!live_snapshot_generations_equal(&previous, &changed));

    let removed = vec![host_snapshot(&[("table.a", 7)])];
    assert!(!live_snapshot_generations_equal(&previous, &removed));

    let renamed = vec![host_snapshot(&[("table.a", 7), ("series.c", 991)])];
    assert!(
        !live_snapshot_generations_equal(&previous, &renamed),
        "a dataset swapped for another with the same generation must count as changed"
    );
}

#[test]
fn finalize_receipt_targets_the_stop_request_when_the_plugin_stopped_the_run() {
    let mut session = PluginRecordingSession {
        source_plugin_id: "workflow".to_owned(),
        run_id: "run-1".to_owned(),
        raw_path: PathBuf::from("/tmp/run-1.raw"),
        start_request_id: 4,
        stop_request_id: None,
    };
    // Operator Stop or a pipeline failure: the plugin never asked, so the
    // receipt rides on the start request as an end-of-run notification.
    assert_eq!(session.receipt_request_id(), 4);

    session.stop_request_id = Some(9);
    assert_eq!(
        session.receipt_request_id(),
        9,
        "a plugin-requested stop must be answered under its own request id"
    );
}

#[test]
fn scatter3d_host_views_are_scene_layers_not_dock_tabs() {
    assert!(!host_view_kind_is_dockable(
        &HostViewKind::Scatter3dFromTable {
            x_column: "x".into(),
            y_column: "y".into(),
            z_column: "t".into(),
        },
    ));
    assert!(!host_view_kind_is_dockable(&HostViewKind::CompactTable));
    assert!(host_view_kind_is_dockable(&HostViewKind::TableWindow));
    assert!(host_view_kind_is_dockable(
        &HostViewKind::Scatter2dFromTable {
            x_column: "x".into(),
            y_column: "y".into(),
        },
    ));
}

#[test]
fn default_dock_tabs_are_seeded_exactly_once() {
    // First registry with dockable views: seed the dock.
    assert!(should_seed_default_dock_tabs(false, &[], None));
    // The user closed every tab. Any analysis parameter change re-resolves
    // the registry, and that must not bring the closed views back.
    assert!(!should_seed_default_dock_tabs(true, &[], None));
    // Restored/populated dock: nothing to seed.
    let tabs = vec!["view.a".to_owned()];
    assert!(!should_seed_default_dock_tabs(false, &tabs, Some("view.a")));
}

#[test]
fn dock_panel_contents_stay_inside_the_dock() {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 860.0));
    let ctx = egui::Context::default();
    let mut observed = None;
    let _ = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ui| {
            egui::Panel::left("settings")
                .exact_size(224.0)
                .show(ui, |_| {});
            egui::Panel::right("analysis")
                .exact_size(360.0)
                .show(ui, |_| {});
            egui::Panel::bottom("host_view_dock").show(ui, |ui| {
                let inherited = ui.clip_rect();
                clip_to_panel(ui);
                observed = Some((inherited, ui.clip_rect(), ui.max_rect()));
            });
        },
    );

    let (inherited, clipped, panel) = observed.expect("the dock panel ran");
    // Up to egui 0.31 every panel inherited a screen-wide clip rect, so a tab
    // strip wider than the dock painted over the analysis side panel; egui
    // 0.35 narrows the inherited rect to the space the side panels leave.
    // Assert the guarantee the dock depends on rather than either version's
    // starting point: nothing the dock inherits reaches the side panels.
    assert!(
            inherited.right() <= screen.right() - 360.0 + 0.5,
            "expected the inherited panel clip rect to stop at the analysis side panel, got {inherited:?}"
        );
    assert!(
        clipped.right() <= panel.right() + 0.5,
        "dock contents must be clipped to the dock ({clipped:?} vs {panel:?})"
    );
    assert!(
        clipped.right() <= screen.right() - 360.0 + 0.5,
        "dock contents must stop at the analysis side panel, got {clipped:?}"
    );
}

#[test]
fn dock_tab_strip_always_leaves_room_for_the_dock_controls() {
    let wide = dock_tab_strip_width(900.0);
    assert!(
        wide + DOCK_CONTROLS_WIDTH <= 900.0,
        "tabs must not claim the space reserved for the dock controls"
    );
    // Very narrow docks fall back to the minimum strip width rather than a
    // negative width; the strip scrolls instead of overflowing the panel.
    assert_eq!(dock_tab_strip_width(0.0), DOCK_MIN_TAB_STRIP_WIDTH);
}

#[test]
fn window_channel_keeps_requests_raised_after_the_parent_frame() {
    let mut channels: HashMap<String, Arc<Mutex<SeriesWindowViewportData>>> = HashMap::new();
    let cell = publish_window_frame(
        &mut channels,
        "view.series",
        SeriesWindowViewportData::default(),
    );

    // A deferred viewport renders *after* the frame that published its
    // payload, so this is when the window's close button lands.
    cell.lock().unwrap().request_close();

    let next = publish_window_frame(
        &mut channels,
        "view.series",
        SeriesWindowViewportData {
            empty_message: "no data".to_owned(),
            ..SeriesWindowViewportData::default()
        },
    );
    assert!(
        Arc::ptr_eq(&cell, &next),
        "the window must keep writing into one long-lived cell"
    );
    let data = next.lock().unwrap();
    assert!(
        data.close_requested,
        "a close raised by the window must survive the next published frame"
    );
    assert!(data.has_pending_requests());
    assert_eq!(
        data.empty_message, "no data",
        "frame inputs must still be refreshed"
    );
}

#[test]
fn host_view_chip_titles_are_shortened_for_analysis_panel() {
    assert_eq!(
        short_host_view_chip_title("Tracked Features Table"),
        "Tracked Features"
    );
    assert_eq!(
        short_host_view_chip_title("Velocity Field 3D"),
        "Velocity Field"
    );
    assert_eq!(
        short_host_view_chip_title("Very Long Host View Name That Will Wrap"),
        "Very Long Host View..."
    );
}

#[test]
fn host_view_chips_wrap_inside_the_analysis_panel() {
    // Three window views have titles that all reach the
    // 22-character chip budget. Wrapped in a scope they stayed on one line
    // and grew the panel past `max_size`, which pushed the central panel
    // over the panel's left edge and hid a third of the plugin's controls.
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 860.0));
    let ctx = egui::Context::default();
    let mut observed = None;
    let _ = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ui| {
            egui::Panel::right("analysis")
                .exact_size(420.0)
                .show(ui, |ui| {
                    // The analysis panel turns wrapping on for its subtree.
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                    let palette = crate::theme::palette_for_visuals(ui.visuals());
                    let available = ui.available_width();
                    let row_right = crate::theme::wrap_row(ui, |ui| {
                        let mut right = f32::NEG_INFINITY;
                        for title in [
                            "A1 rolling response S_p (ON/OFF)",
                            "A1 response probability q_p (ON/OFF)",
                            "A1 a₀ locks (commanded depth per frequency)",
                        ] {
                            let label = format!(
                                "{}  {}",
                                egui_phosphor::regular::TABLE,
                                short_host_view_chip_title(title)
                            );
                            right =
                                right.max(host_view_chip(ui, &label, false, &palette).rect.right());
                        }
                        right
                    });
                    observed = Some((ui.min_rect().left(), available, row_right));
                });
        },
    );

    let (left, available, row_right) = observed.expect("the analysis panel ran");
    let row = row_right - left;
    assert!(
        row <= available + 0.5,
        "the chip row must stay inside the analysis panel: {row} > {available}"
    );
}

#[test]
fn live_analysis_dispatches_for_live_and_unpaused_replay_only_when_plugins_are_enabled() {
    assert!(should_dispatch_live_analysis_for_state(
        AppMode::Previewing,
        false,
        false,
        false,
        true
    ));
    assert!(should_dispatch_live_analysis_for_state(
        AppMode::Recording,
        false,
        false,
        false,
        true
    ));
    assert!(should_dispatch_live_analysis_for_state(
        AppMode::Replaying,
        false,
        false,
        false,
        true
    ));

    assert!(!should_dispatch_live_analysis_for_state(
        AppMode::Previewing,
        false,
        false,
        false,
        false
    ));
    assert!(!should_dispatch_live_analysis_for_state(
        AppMode::Replaying,
        true,
        false,
        false,
        true
    ));
    assert!(!should_dispatch_live_analysis_for_state(
        AppMode::Replaying,
        false,
        true,
        false,
        true
    ));
    assert!(!should_dispatch_live_analysis_for_state(
        AppMode::Replaying,
        false,
        false,
        true,
        true
    ));
}

fn point_cloud_frame(events: &[CdEvent]) -> PreviewFrame {
    let source = LiveEventSource::default();
    let window_start_us = events.first().map_or(0, |event| event.timestamp);
    let window_end_us = events
        .last()
        .map_or(window_start_us, |event| event.timestamp);
    let event_range = source
        .append_cd_frame(events, window_start_us, window_end_us)
        .expect("test event frame should fit in the default source");
    PreviewFrame {
        produced_at: std::time::Instant::now(),
        width: 128,
        height: 128,
        pixels: Vec::new(),
        pixels_on: Vec::new(),
        pixels_off: Vec::new(),
        cached_total_histogram: Vec::new(),
        cached_signed_histogram: Vec::new(),
        on_count: events.iter().filter(|event| event.polarity).count() as u64,
        off_count: events.iter().filter(|event| !event.polarity).count() as u64,
        events: None,
        event_range: Some(event_range),
        event_source: Some(source),
        external_triggers: Vec::new(),
        window_start_us,
        window_end_us,
    }
}

fn test_scene_with_point(x: f32) -> Arc<Investigation3dScene> {
    Arc::new(Investigation3dScene {
        layers: vec![Investigation3dLayer {
            id: "test.layer".to_owned(),
            title: "Test".to_owned(),
            visible: true,
            points: vec![Investigation3dPoint {
                position: [x, 0.0, 0.0],
                color: [1, 2, 3, 255],
                size: 1.0,
                item_key: None,
                label: "point".into(),
            }],
        }],
        focus_volume: None,
        ..Default::default()
    })
}

#[test]
fn scene_cache_key_invalidates_roi_visibility_style_selection_history_and_datasets() {
    let key = super::InvestigationSceneCacheKey {
        investigation: InvestigationState::default(),
        raw_history: (1, 100.0_f32.to_bits(), 12_000),
        frame: Some((1280, 720, 10, 20)),
        sensor: (1280, 720),
        views: Vec::new(),
        datasets: Vec::new(),
    };
    let mut changes = Vec::new();
    let mut changed = key.clone();
    changed.raw_history.0 += 1;
    changes.push(changed);
    let mut changed = key.clone();
    changed.raw_history.1 = 200.0_f32.to_bits();
    changes.push(changed);
    let mut changed = key.clone();
    changed.raw_history.2 = 100_000;
    changes.push(changed);
    let mut changed = key.clone();
    changed.frame.as_mut().unwrap().3 += 1;
    changes.push(changed);
    let mut changed = key.clone();
    changed.sensor.0 = 640;
    changes.push(changed);
    let mut changed = key.clone();
    changed
        .investigation
        .selected_rows
        .insert(crate::investigation::StableRowKey::new("points", "1"));
    changes.push(changed);
    let mut changed = key.clone();
    changed.investigation.active_analysis_roi = Some(AnalysisRoi {
        x_min: 0.0,
        x_max: 10.0,
        y_min: 0.0,
        y_max: 10.0,
    });
    changes.push(changed);
    let mut changed = key.clone();
    changed
        .investigation
        .layer_visibility
        .insert("points".to_owned(), false);
    changes.push(changed);
    let mut changed = key.clone();
    changed
        .investigation
        .table_views
        .insert("points".to_owned(), Default::default());
    changes.push(changed);
    for changed in changes {
        assert_ne!(key, changed);
    }
}

#[test]
fn replay_preview_interval_scales_with_speed() {
    assert_eq!(derived_replay_preview_interval_ms(50, 1.0), 50);
    assert_eq!(derived_replay_preview_interval_ms(50, 2.0), 25);
    assert_eq!(derived_replay_preview_interval_ms(50, 0.5), 100);
}

#[test]
fn replay_preview_interval_clamps_extremes() {
    assert_eq!(derived_replay_preview_interval_ms(1, 4.0), 10);
    assert_eq!(derived_replay_preview_interval_ms(1_000, 0.25), 200);
    assert_eq!(derived_replay_preview_interval_ms(50, f32::INFINITY), 10);
}

#[test]
fn replay_time_source_prefers_pending_fraction_over_stale_frame() {
    assert_eq!(
        replay_time_from_position_sources(false, Some(0.6), Some(350), 420, 100, 1_000, 0.2,),
        600
    );
}

#[test]
fn replay_time_source_prefers_displayed_frame_over_byte_fraction() {
    let time_us = replay_time_from_position_sources(false, None, Some(850), 920, 100, 1_000, 0.2);

    assert_eq!(time_us, 750);
    assert!((replay_fraction_from_time(time_us, 1_000) - 0.75).abs() < 1e-6);
}

#[test]
fn paused_seek_keeps_decoding_until_target_frame_is_reached() {
    assert!(!replay_seek_target_reached(Some(1_000), 950));
    assert!(replay_seek_target_reached(Some(1_000), 1_000));
    assert!(replay_seek_target_reached(Some(1_000), 1_050));
}

#[test]
fn paused_seek_without_target_accepts_first_frame() {
    assert!(replay_seek_target_reached(None, 50));
}

#[test]
fn replay_step_target_time_clamps_backward_and_forward() {
    assert_eq!(replay_step_target_time_us(500, 100, 1, 1_000), 600);
    assert_eq!(replay_step_target_time_us(500, 100, -6, 1_000), 0);
    assert_eq!(replay_step_target_time_us(950, 100, 2, 1_000), 1_000);
}

#[test]
fn only_paused_forward_steps_keep_the_current_controller() {
    assert!(replay_step_uses_current_controller(1, true, false, true));
    assert!(!replay_step_uses_current_controller(-1, true, false, true));
    assert!(!replay_step_uses_current_controller(1, false, false, true));
    assert!(!replay_step_uses_current_controller(1, true, true, true));
    assert!(!replay_step_uses_current_controller(1, true, false, false));
}

#[test]
fn replay_history_detects_when_display_is_behind_latest() {
    assert!(replay_history_has_display_override(3, Some(1)));
    assert!(!replay_history_has_display_override(3, Some(2)));
    assert!(!replay_history_has_display_override(0, None));
}

#[test]
fn replay_history_step_target_stays_within_cached_frames() {
    assert_eq!(replay_history_step_target(4, Some(2), -1), Some(1));
    assert_eq!(replay_history_step_target(4, Some(1), 2), Some(3));
    assert_eq!(replay_history_step_target(4, Some(0), -1), None);
    assert_eq!(replay_history_step_target(4, Some(3), 1), None);
}

#[test]
fn stepping_through_shown_images_computes_the_plugin_results_again() {
    let (mut app, directory) = camera_app_for_test();
    app.mode = AppMode::Replaying;
    app.replay_paused = true;
    for start in [0, 50, 100] {
        let frame = PreviewFrame {
            produced_at: std::time::Instant::now(),
            width: 4,
            height: 4,
            pixels: vec![0; 16],
            pixels_on: vec![0; 16],
            pixels_off: vec![0; 16],
            cached_total_histogram: vec![0; 1],
            cached_signed_histogram: vec![0; 1],
            on_count: 0,
            off_count: 0,
            events: Some(Vec::new()),
            event_range: None,
            event_source: None,
            external_triggers: Vec::new(),
            window_start_us: start,
            window_end_us: start + 50,
        };
        app.record_replay_frame_snapshot(&frame);
        app.latest_frame = Some(frame);
    }
    let ctx = egui::Context::default();

    // Results that are still on their way belong to the image left behind.
    let before = app.current_analysis_epoch();
    app.step_replay(&ctx, -1);
    assert_eq!(app.latest_frame.as_ref().unwrap().window_start_us, 50);
    assert!(app.current_analysis_epoch() > before);

    // The results of an analysis run cover the whole recording and stay.
    app.runtime_snapshot_source = Some(RuntimeSnapshotSource::Run(1));
    let before = app.current_analysis_epoch();
    app.step_replay(&ctx, -1);
    assert_eq!(app.latest_frame.as_ref().unwrap().window_start_us, 0);
    assert_eq!(app.current_analysis_epoch(), before);
    assert_eq!(
        app.runtime_snapshot_source,
        Some(RuntimeSnapshotSource::Run(1))
    );

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn replay_snapshot_keeps_upstream_events_without_inline_cache() {
    let events = vec![CdEvent {
        x: 2,
        y: 3,
        timestamp: 42,
        polarity: true,
    }];
    let source = LiveEventSource::default();
    let event_range = source
        .append_cd_frame(&events, 40, 45)
        .expect("test frame fits in default source");
    let frame = PreviewFrame {
        produced_at: std::time::Instant::now(),
        width: 4,
        height: 4,
        pixels: vec![0; 16],
        pixels_on: vec![0; 16],
        pixels_off: vec![0; 16],
        cached_total_histogram: vec![0; 1],
        cached_signed_histogram: vec![0; 1],
        on_count: 1,
        off_count: 0,
        events: Some(events.clone()),
        event_range: Some(event_range),
        event_source: Some(source),
        external_triggers: Vec::new(),
        window_start_us: 40,
        window_end_us: 45,
    };

    let snapshot = replay_snapshot_frame(&frame);

    assert!(snapshot.events.is_none());
    assert_eq!(snapshot.events_snapshot(), Some(events));
}

#[test]
fn raw_event_point_position_flips_sensor_y_and_scales_depth_to_history_window() {
    let point = raw_event_point_position(
        CdEvent {
            x: 12,
            y: 10,
            timestamp: 8_000,
            polarity: true,
        },
        10_000,
        720,
        100.0,
    );

    assert_eq!(point[0], 12.0);
    assert_eq!(point[1], 709.0);
    assert!((point[2] + 14.4).abs() < 1e-4);
}

#[test]
fn raw_event_focus_volume_uses_current_time_span() {
    let focus = raw_event_focus_volume(
        &AnalysisRoi {
            x_min: 10.0,
            x_max: 20.0,
            y_min: 30.0,
            y_max: 50.0,
        },
        8_000,
        10_000,
        720,
        100.0,
    );

    assert_eq!(focus.min[0], 10.0);
    assert_eq!(focus.max[0], 20.0);
    assert_eq!(focus.min[1], 669.0);
    assert_eq!(focus.max[1], 689.0);
    assert!((focus.min[2] + 14.4).abs() < 1e-4);
    assert_eq!(focus.max[2], 0.0);
}

#[test]
fn investigation_scene_3d_raw_layers_follow_current_roi_without_new_frame() {
    let events = vec![
        CdEvent {
            x: 12,
            y: 20,
            timestamp: 1_000,
            polarity: true,
        },
        CdEvent {
            x: 70,
            y: 80,
            timestamp: 2_000,
            polarity: false,
        },
    ];
    let style = raw_layer_style("ON", [200, 10, 20, 180], 2.0);
    let investigation = InvestigationState::default();

    let (_, first_focus) = CameraApp::build_raw_event_scene_layers(RawEventSceneInput {
        raw_events: &events,
        effective_time_window_ms: 100.0,
        active_roi: Some(AnalysisRoi {
            x_min: 10.0,
            x_max: 20.0,
            y_min: 15.0,
            y_max: 25.0,
        }),
        on_style: Some(style.clone()),
        off_style: None,
        investigation: &investigation,
        sensor_width: 128,
        sensor_height: 128,
    });
    let (_, second_focus) = CameraApp::build_raw_event_scene_layers(RawEventSceneInput {
        raw_events: &events,
        effective_time_window_ms: 100.0,
        active_roi: Some(AnalysisRoi {
            x_min: 40.0,
            x_max: 90.0,
            y_min: 50.0,
            y_max: 95.0,
        }),
        on_style: Some(style),
        off_style: None,
        investigation: &investigation,
        sensor_width: 128,
        sensor_height: 128,
    });

    assert_eq!(first_focus.expect("partial ROI creates focus").min[0], 10.0);
    assert_eq!(
        second_focus.expect("partial ROI creates focus").min[0],
        40.0
    );
}

#[test]
fn investigation_scene_3d_raw_layers_follow_current_history_window_without_new_frame() {
    let events = vec![
        CdEvent {
            x: 1,
            y: 1,
            timestamp: 0,
            polarity: true,
        },
        CdEvent {
            x: 2,
            y: 2,
            timestamp: 6_000,
            polarity: true,
        },
        CdEvent {
            x: 3,
            y: 3,
            timestamp: 10_000,
            polarity: true,
        },
    ];
    let frame = point_cloud_frame(&events);
    let mut point_cloud = PointCloudState::default();
    point_cloud.time_window_ms = 100.0;
    point_cloud.point_limit = 100;
    point_cloud.push_frame(&frame);
    let wide_summary = point_cloud.visible_summary();
    point_cloud.time_window_ms = 5.0;
    let narrow_summary = point_cloud.visible_summary();
    let style = raw_layer_style("ON", [200, 10, 20, 180], 2.0);
    let investigation = InvestigationState::default();

    let (wide_layers, _) = CameraApp::build_raw_event_scene_layers(RawEventSceneInput {
        raw_events: &wide_summary.events,
        effective_time_window_ms: wide_summary.effective_time_window_ms,
        active_roi: None,
        on_style: Some(style.clone()),
        off_style: None,
        investigation: &investigation,
        sensor_width: 128,
        sensor_height: 128,
    });
    let (narrow_layers, _) = CameraApp::build_raw_event_scene_layers(RawEventSceneInput {
        raw_events: &narrow_summary.events,
        effective_time_window_ms: narrow_summary.effective_time_window_ms,
        active_roi: None,
        on_style: Some(style),
        off_style: None,
        investigation: &investigation,
        sensor_width: 128,
        sensor_height: 128,
    });

    assert_eq!(wide_layers[0].points.len(), 3);
    assert_eq!(narrow_layers[0].points.len(), 2);
}

#[test]
fn investigation_scene_3d_raw_layers_follow_current_layer_visibility_and_style() {
    let events = vec![CdEvent {
        x: 12,
        y: 20,
        timestamp: 1_000,
        polarity: true,
    }];
    let mut investigation = InvestigationState::default();
    investigation.set_layer_visible(RAW_EVENTS_ON_LAYER_ID, false);

    let (hidden_layers, _) = CameraApp::build_raw_event_scene_layers(RawEventSceneInput {
        raw_events: &events,
        effective_time_window_ms: 100.0,
        active_roi: None,
        on_style: Some(raw_layer_style("ON", [200, 10, 20, 180], 2.0)),
        off_style: None,
        investigation: &investigation,
        sensor_width: 128,
        sensor_height: 128,
    });
    investigation.set_layer_visible(RAW_EVENTS_ON_LAYER_ID, true);
    let (visible_layers, _) = CameraApp::build_raw_event_scene_layers(RawEventSceneInput {
        raw_events: &events,
        effective_time_window_ms: 100.0,
        active_roi: None,
        on_style: Some(raw_layer_style("ON", [1, 2, 3, 180], 7.0)),
        off_style: None,
        investigation: &investigation,
        sensor_width: 128,
        sensor_height: 128,
    });

    assert!(hidden_layers.is_empty());
    assert_eq!(visible_layers[0].points[0].color[..3], [1, 2, 3]);
    assert!(visible_layers[0].points[0].size > 7.0);
}

#[test]
fn popup_investigation_payload_updates_when_frame_timestamp_is_unchanged() {
    let frame = point_cloud_frame(&[CdEvent {
        x: 1,
        y: 2,
        timestamp: 42,
        polarity: true,
    }]);
    let mut data = PopupSharedData {
        frame: Some(frame.clone()),
        investigation_scene_3d: test_scene_with_point(1.0),
        ..PopupSharedData::default()
    };
    let replacement_scene = test_scene_with_point(9.0);

    sync_popup_investigation_payload(&mut data, &[], &replacement_scene, Some(frame));

    assert_eq!(
        data.frame.as_ref().map(|frame| frame.window_end_us),
        Some(42)
    );
    assert_eq!(
        data.investigation_scene_3d.layers[0].points[0].position[0],
        9.0
    );
}

#[test]
fn full_frame_roi_detection_ignores_linked_full_sensor_bounds() {
    let full = AnalysisRoi {
        x_min: 0.0,
        x_max: 1279.0,
        y_min: 0.0,
        y_max: 719.0,
    };
    let partial = AnalysisRoi {
        x_min: 10.0,
        x_max: 100.0,
        y_min: 20.0,
        y_max: 120.0,
    };

    assert!(roi_is_effectively_full_frame(&full, 1280, 720));
    assert!(!roi_is_effectively_full_frame(&partial, 1280, 720));
}

#[test]
fn paused_seek_keeps_stream_updates_alive() {
    assert!(pipeline_stream_active(
        AppMode::Replaying,
        true,
        false,
        true,
    ));
    assert!(!pipeline_stream_active(
        AppMode::Replaying,
        true,
        false,
        false,
    ));
}

#[test]
fn paused_seek_keeps_child_viewports_alive() {
    let replay = ViewerReplayState {
        active: true,
        paused: true,
        finished: false,
        stepping: true,
        ..ViewerReplayState::default()
    };
    assert!(viewport_stream_active(AppMode::Replaying, replay));
}

#[test]
fn replay_pipeline_config_preserves_requested_acquisition_time() {
    let info = ReplayFileInfo {
        file_size: 0,
        data_offset: 0,
        width: 640,
        height: 480,
        metadata: RecordingMetadata::default(),
        total_duration_us: 0,
        first_timestamp_us: 0,
        nominal_bytes_per_sec: None,
        time_index: Default::default(),
    };

    let config = replay_pipeline_config(&info, 125);

    assert_eq!(config.global.acq_time_ms, 125);
    assert_eq!(config.global.sensor_width, 640);
    assert_eq!(config.global.sensor_height, 480);
}

#[test]
fn python_ingress_pipeline_config_uses_published_geometry() {
    let info = PythonIngressDatasetInfo {
        name: Some("python".into()),
        width: 320,
        height: 240,
        event_count: 10,
        timestamp_start_us: 1,
        timestamp_end_us: 9,
    };

    let config = python_ingress_pipeline_config(&info, 25, 42.0);

    assert_eq!(config.roi.width, 320);
    assert_eq!(config.roi.height, 240);
    assert_eq!(config.global.sensor_width, 320);
    assert_eq!(config.global.sensor_height, 240);
    assert_eq!(config.global.acq_time_ms, 25);
    assert_eq!(config.global.nm_per_pixel, 42.0);
}

#[test]
fn python_ingress_replay_info_uses_actual_event_timestamps() {
    let info = PythonIngressDatasetInfo {
        name: Some("python".into()),
        width: 320,
        height: 240,
        event_count: 2,
        timestamp_start_us: 1,
        timestamp_end_us: 999,
    };
    let events = vec![
        CdEvent {
            x: 1,
            y: 2,
            timestamp: 100,
            polarity: true,
        },
        CdEvent {
            x: 3,
            y: 4,
            timestamp: 400,
            polarity: false,
        },
    ];

    let replay = python_ingress_replay_info(&info, &events);

    assert_eq!(replay.width, 320);
    assert_eq!(replay.height, 240);
    assert_eq!(replay.first_timestamp_us, 100);
    assert_eq!(replay.total_duration_us, 300);
    assert_eq!(replay.data_len(), 2 * PACKED_EVENT_RECORD_BYTES as u64);
}

#[test]
fn replay_acquisition_time_sync_writes_microseconds() {
    let acq_time_us = Arc::new(AtomicU64::new(50_000));

    sync_acq_time_atomic(&acq_time_us, 125);

    assert_eq!(
        acq_time_us.load(Ordering::Relaxed),
        acq_time_us_from_ms(125)
    );
}

#[test]
fn split_ratio_bounds_follow_the_actual_min_pane_width() {
    let (min_ratio, max_ratio) = investigation_split_ratio_bounds(1_188.0, 280.0);

    assert!((min_ratio - (280.0 / 1_188.0)).abs() < 1e-6);
    assert!((max_ratio - (1.0 - (280.0 / 1_188.0))).abs() < 1e-6);
}

#[test]
fn split_ratio_bounds_collapse_to_center_when_min_panes_fill_the_width() {
    assert_eq!(investigation_split_ratio_bounds(200.0, 120.0), (0.5, 0.5));
}

#[test]
fn split_bounds_stay_ordered_when_a_narrow_roi_caps_the_2d_pane() {
    // A tall, narrow ROI (e.g. 36x720 over a 594 px tall split) makes the 2D image's natural
    // display width ~29.7 px — far under the 280 px minimum pane width. The cap must not
    // invert the clamp range.
    let bounds = InvestigationSplitBounds::new(1_188.0, Some(29.7));

    assert_eq!(bounds.min_pane_width, 280.0);
    assert!(
        bounds.max_left >= bounds.min_pane_width,
        "max_left {} must not fall below min_pane_width {}",
        bounds.max_left,
        bounds.min_pane_width
    );
    // Reproduces the panicking expression from `show_investigation_split_in_rect`.
    let _ = (bounds.max_left * 0.5).clamp(bounds.min_pane_width, bounds.max_left);
}

#[test]
fn split_bounds_honour_a_cap_that_still_leaves_a_usable_pane() {
    let bounds = InvestigationSplitBounds::new(1_188.0, Some(400.0));

    assert_eq!(bounds.max_left, 400.0);
}

#[test]
fn split_bounds_stay_ordered_for_degenerate_widths_and_caps() {
    for (usable_width, cap) in [
        (1_188.0_f32, Some(f32::NAN)),
        (1_188.0, Some(0.0)),
        (1_188.0, Some(-10.0)),
        (1.0, None),
        (0.0, Some(29.7)),
        (f32::NAN, Some(29.7)),
    ] {
        let bounds = InvestigationSplitBounds::new(usable_width, cap);

        assert!(
            bounds.min_pane_width.is_finite() && bounds.max_left.is_finite(),
            "non-finite bounds for width {usable_width} cap {cap:?}"
        );
        assert!(
            bounds.max_left >= bounds.min_pane_width,
            "inverted bounds for width {usable_width} cap {cap:?}"
        );
        assert!(bounds.min_ratio <= bounds.max_ratio);
    }
}

#[cfg(feature = "self-update")]
#[test]
fn blocked_recording_finalization_keeps_plugin_update_staged() {
    let (mut app, directory) = camera_app_for_test();
    let entry_dir = directory.join("demo");
    let staging = directory.join("update-staging");
    fs::create_dir_all(&staging).unwrap();
    let library_path = staging.join("demo.dylib");
    fs::write(&library_path, b"verified update").unwrap();
    let source = augur_update::PluginUpdateSource {
        plugin_id: "org.example.demo".into(),
        installed_version: "1.0.0".into(),
        github_repo: "example/demo".into(),
        asset_prefix: "demo".into(),
        token_env: None,
    };
    let staged = augur_update::StagedPluginUpdate {
        source: source.clone(),
        staging_dir: staging,
        library_path,
        library_name: "demo.dylib".into(),
        manifest_path: None,
        version: augur_update::Version::parse("2.0.0").unwrap(),
    };
    let mut descriptor = plugin_ui_descriptor("demo");
    descriptor.entry_dir = entry_dir.clone();
    descriptor.id = Some(source.plugin_id.clone());
    descriptor.version = source.installed_version.clone();
    descriptor.update = Some(augur_runtime::PluginUpdateConfig {
        github_repo: source.github_repo,
        asset_prefix: Some(source.asset_prefix),
        token_env: source.token_env,
    });
    app.plugin_ui_descriptors = vec![descriptor];
    app.plugin_updates.stage_for_test(entry_dir.clone(), staged);
    // Keep the finalize sender alive: the receipt cannot be submitted until
    // this blocked task completes, so no lifecycle command may be sent.
    let (_finalize_tx, finalize_rx) = mpsc::channel();
    app.plugin_recording_finalize_task = Some(PluginRecordingFinalizeTask { rx: finalize_rx });

    assert_eq!(
        app.update_blocker(),
        Some("Recording finalization and receipt submission")
    );
    app.advance_plugin_update_installation();

    assert_eq!(app.plugin_updates.next_ready_to_unload(), Some(entry_dir));
    assert_eq!(app.plugin_ui_descriptors[0].status_label, "loaded");
    drop(app);
    let _ = fs::remove_dir_all(directory);
}

/// Measures the real root callback with offscreen Metal resources. OS
/// event dispatch, the egui compositor and presentation are not included.
#[test]
#[ignore = "release GUI comparison; requires an accessible GPU adapter"]
fn performance_complete_gui_update() {
    use super::{AppMode, InvestigationLayout, RuntimeSnapshotSource};
    use crate::host_views::HostDatasetSnapshot;
    use augur_core::pipeline::{accumulate_compact_frame, CdEvent, LiveEventSource};
    use augur_event_types::CompactEvent;
    use augur_plugin_api::{
        HostDatasetDescriptor, HostDatasetKind, HostViewDescriptor, HostViewKind, HostViewRegistry,
        Series1dLine, Series1dPoint, Series1dV1,
    };

    let state = crate::preview_renderer::test_render_state().expect("GPU adapter required");
    let ctx = egui::Context::default();
    ctx.set_embed_viewports(true);
    let mut cc = eframe::CreationContext::_new_kittest(ctx.clone());
    cc.wgpu_render_state = Some(state.clone());
    let directory = unique_recording_test_dir();
    let mut app = CameraApp::new_with_plugins_dir(&cc, directory.clone(), false);
    app.settings_panel_open = false;
    app.analysis_panel_open = false;
    app.mode = AppMode::Replaying;
    app.replay_paused = true;
    app.runtime_snapshot_source = Some(RuntimeSnapshotSource::Worker);
    let mut native_frame = eframe::Frame::_new_kittest();
    let mut clock = 0.0;
    for count in [12_000, 100_000] {
        let events: Vec<CdEvent> = (0..count)
            .map(|i| CdEvent {
                x: (i % 1280) as u16,
                y: ((i / 1280) % 720) as u16,
                timestamp: i as u64,
                polarity: i % 2 == 0,
            })
            .collect();
        let compact: Vec<CompactEvent> = events.iter().copied().map(Into::into).collect();
        let source = LiveEventSource::with_capacity(count);
        let range = source.append_cd_frame(&events, 0, count as u64).unwrap();
        let mut frame = accumulate_compact_frame(&compact, &[], 1280, 720, 0, count as u64, false);
        frame.event_source = Some(source);
        frame.event_range = Some(range);
        app.sensor_width = 1280;
        app.sensor_height = 720;
        app.viewer.workspace.point_cloud.clear();
        app.viewer.workspace.point_cloud.point_limit = count;
        app.viewer.workspace.point_cloud.time_window_ms = 1000.0;
        app.viewer.workspace.point_cloud.push_frame(&frame);
        app.render_preview_texture_from_frame(&ctx, &frame).unwrap();
        app.update_preview_histogram_from_frame(&frame);
        app.latest_frame = Some(frame);
        for dataset in [false, true] {
            app.live_host_snapshots = if dataset {
                vec![LivePluginHostSnapshot {
                    index: 0,
                    name: "measurement".into(),
                    warning: None,
                    registry: Some(HostViewRegistry {
                        datasets: vec![HostDatasetDescriptor {
                            id: "line".into(),
                            title: "Line".into(),
                            kind: HostDatasetKind::Series1dV1,
                            ..Default::default()
                        }],
                        views: vec![HostViewDescriptor {
                            id: "line.view".into(),
                            title: "Line".into(),
                            dataset_id: "line".into(),
                            kind: HostViewKind::LineSeriesWindow,
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    datasets: vec![LiveHostDatasetSnapshot {
                        id: "line".into(),
                        generation: 1,
                        payload: Some(Ok(HostDatasetSnapshot::Series1d(Arc::new(Series1dV1 {
                            lines: vec![Series1dLine {
                                name: "fixed".into(),
                                points: (0..1000)
                                    .map(|i| Series1dPoint {
                                        x: i as f64,
                                        y: (i as f64 / 10.0).sin(),
                                    })
                                    .collect(),
                            }],
                            ..Default::default()
                        })))),
                    }],
                }]
            } else {
                Vec::new()
            };
            app.clear_host_view_dataset_cache();
            app.refresh_host_view_registry();
            for layout in [
                InvestigationLayout::Preview2dOnly,
                InvestigationLayout::Split2d3d,
                InvestigationLayout::Inspection3dOnly,
            ] {
                app.viewer.investigation.layout = layout;
                for rebuild in [true, false] {
                    app.preview_perf.reset();
                    for sample in 0..85 {
                        if sample == 5 {
                            app.preview_perf.reset();
                        }
                        if rebuild {
                            app.investigation_scene_cache = None;
                        }
                        app.viewer.investigation_3d.yaw += 0.01;
                        clock += 1.0 / 60.0;
                        let _ = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(egui::Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    egui::vec2(1440.0, 900.0),
                                )),
                                time: Some(clock),
                                ..Default::default()
                            },
                            |ui| eframe::App::ui(&mut app, ui, &mut native_frame),
                        );
                        // Avoid measuring queue growth as callback work.
                        state
                            .device
                            .poll(egui_wgpu::wgpu::PollType::Wait {
                                submission_index: None,
                                timeout: None,
                            })
                            .unwrap();
                    }
                    if layout.shows_3d() {
                        let scene = &app.investigation_scene_cache.as_ref().unwrap().1;
                        assert_eq!(scene.visible_point_count(), count);
                    }
                    let metric = app.preview_perf.snapshot().gui_update;
                    assert!(metric.samples >= 80);
                    println!("gui_update points={count} dataset={dataset} layout={layout:?} rebuild={rebuild} samples={} mean_ms={:.6} p95_ms={:.6} p99_ms={:.6}",
                            metric.samples, metric.avg_ms, metric.p95_ms, metric.p99_ms);
                }
            }
        }
    }
    drop(app);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
#[ignore = "60-second offscreen GUI idle probe; requires an accessible GPU adapter"]
fn performance_idle_gui_notifications() {
    use augur_core::pipeline::accumulate_compact_frame;
    use augur_plugin_api::{
        HostDatasetDescriptor, HostDatasetKind, HostViewDescriptor, HostViewRegistry, Series1dV1,
    };
    use std::time::Instant;
    let paused = std::env::var("AUGUR_GUI_IDLE_MODE").as_deref() == Ok("paused");
    let dataset = std::env::var("AUGUR_GUI_IDLE_DATASET").as_deref() == Ok("1");
    let state = crate::preview_renderer::test_render_state().expect("GPU adapter required");
    let ctx = egui::Context::default();
    ctx.set_embed_viewports(true);
    let mut cc = eframe::CreationContext::_new_kittest(ctx.clone());
    cc.wgpu_render_state = Some(state.clone());
    let directory = unique_recording_test_dir();
    let mut app = CameraApp::new_with_plugins_dir(&cc, directory.clone(), false);
    app.settings_panel_open = false;
    app.analysis_panel_open = false;
    app.viewer.investigation.layout = super::InvestigationLayout::Preview2dOnly;
    app.runtime_snapshot_source = Some(super::RuntimeSnapshotSource::Worker);
    if paused {
        app.mode = AppMode::Replaying;
        app.replay_paused = true;
        let events: Vec<_> = (0..12_000)
            .map(|i| {
                augur_event_types::CompactEvent::new(
                    (i % 1280) as u16,
                    ((i / 1280) % 720) as u16,
                    i,
                    (i % 2) as u8,
                )
            })
            .collect();
        let frame = accumulate_compact_frame(&events, &[], 1280, 720, 0, 12_000, true);
        app.render_preview_texture_from_frame(&ctx, &frame).unwrap();
        app.latest_frame = Some(frame);
    }
    if dataset {
        app.live_host_snapshots = vec![LivePluginHostSnapshot {
            index: 0,
            name: "measurement".into(),
            warning: None,
            registry: Some(HostViewRegistry {
                datasets: vec![HostDatasetDescriptor {
                    id: "line".into(),
                    kind: HostDatasetKind::Series1dV1,
                    ..Default::default()
                }],
                views: vec![HostViewDescriptor {
                    id: "line.view".into(),
                    dataset_id: "line".into(),
                    kind: HostViewKind::LineSeriesWindow,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            datasets: vec![LiveHostDatasetSnapshot {
                id: "line".into(),
                generation: 1,
                payload: Some(Ok(HostDatasetSnapshot::Series1d(Arc::new(
                    Series1dV1::default(),
                )))),
            }],
        }];
        app.refresh_host_view_registry();
    }
    let (tx, rx) = mpsc::channel();
    ctx.set_request_repaint_callback(move |request| {
        let _ = tx.send((Instant::now(), request.delay));
    });
    let origin = Instant::now();
    let mut native_frame = eframe::Frame::_new_kittest();
    let mut tick = |app: &mut CameraApp| {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                time: Some(origin.elapsed().as_secs_f64()),
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut native_frame),
        );
        state
            .device
            .poll(egui_wgpu::wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        output
            .viewport_output
            .values()
            .map(|output| output.repaint_delay)
            .min()
            .unwrap_or(Duration::MAX)
    };
    // Warm fonts, layout, startup control messages and finite animations.
    let mut repaint_delay = Duration::MAX;
    for _ in 0..20 {
        repaint_delay = tick(&mut app);
    }
    rx.try_iter().for_each(drop);
    let process = || {
        std::process::Command::new("ps")
            .args(["-o", "time=,rss=", "-p", &std::process::id().to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap()
    };
    let before = process();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(60);
    let mut next_paint = start + repaint_delay.min(Duration::from_secs(60));
    let mut callbacks = 0;
    let mut updates = 0;
    while Instant::now() < deadline {
        let now = Instant::now();
        if now >= next_paint {
            let delay = tick(&mut app);
            updates += 1;
            rx.try_iter().for_each(drop);
            next_paint =
                Instant::now() + delay.min(deadline.saturating_duration_since(Instant::now()));
        } else if let Ok((requested_at, delay)) =
            rx.recv_timeout(next_paint.saturating_duration_since(now))
        {
            callbacks += 1;
            next_paint = next_paint.min(requested_at + delay.min(Duration::from_secs(60)));
        }
    }
    let elapsed = start.elapsed();
    let after = process();
    assert!(updates < 10, "stable GUI repainted {updates} times");
    let injected_at = Instant::now();
    app.live_analysis_worker.analyze(LiveAnalysisJob {
        epoch: app.current_analysis_epoch(),
        frame: accumulate_compact_frame(&[], &[], 1, 1, 0, 1, false),
        execution: super::ExecutionContext::fail_closed(),
        stream_metadata_json: None,
        sensor_monitoring_json: None,
        persistent_seed: None,
        persistent_updates: HashMap::from([("idle.probe".into(), Some(vec![1]))]),
    });
    let update_deadline = Instant::now() + Duration::from_secs(2);
    while !app.persistent_context_data.contains_key("idle.probe") {
        rx.recv_timeout(update_deadline.saturating_duration_since(Instant::now()))
            .expect("worker did not wake GUI for injected result");
        tick(&mut app);
    }
    let update_age = injected_at.elapsed();
    let stop_at = Instant::now();
    drop(app);
    let stop_latency = stop_at.elapsed();
    eprintln!("gui_idle paused={paused} dataset={dataset} elapsed={elapsed:?} callbacks={callbacks} gui_updates={updates} update_age={update_age:?} stop_latency={stop_latency:?} before_cpu_time_rss={before:?} after_cpu_time_rss={after:?}");
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn every_idle_layout_offers_a_way_to_start() {
    let (mut app, directory) = camera_app_for_test();
    app.texture = None;
    app.latest_frame = None;
    for (layout, canvas) in [
        (InvestigationLayout::Preview2dOnly, true),
        (InvestigationLayout::Split2d3d, true),
        // Nothing in the 3D scene starts a camera, so the header must.
        (InvestigationLayout::Inspection3dOnly, false),
    ] {
        app.viewer.investigation.layout = layout;
        assert_eq!(app.canvas_cta_visible(AppMode::Idle), canvas, "{layout:?}");
    }

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn plugins_can_add_pixels_to_the_mask_up_to_the_sensor_limit() {
    use augur_plugin_api::HostCommandOutcome;

    let (mut app, _directory) = camera_app_for_test();
    app.camera_capabilities.pixel_mask.supported = true;
    app.camera_capabilities.pixel_mask.max_slots = Some(3);
    app.config.pixel_mask.masked_pixels = vec![(1, 1)];

    let outcome = app.add_to_pixel_mask(&[(1, 1), (2, 1), (3, 1), (4, 1)]);
    assert_eq!(
        outcome,
        Ok(HostCommandOutcome::PixelMaskUpdated {
            added: 2,
            already_masked: 1,
            over_limit: 1,
        })
    );
    assert_eq!(
        app.config.pixel_mask.masked_pixels,
        [(1, 1), (2, 1), (3, 1)]
    );

    let outside = (app.sensor_width, 0);
    assert_eq!(
        app.add_to_pixel_mask(&[outside]).unwrap_err().0,
        "pixel_outside_sensor"
    );
    app.mode = AppMode::Replaying;
    assert_eq!(
        app.add_to_pixel_mask(&[(5, 5)]).unwrap_err().0,
        "settings_locked"
    );
    app.mode = AppMode::Idle;
    app.camera_capabilities.pixel_mask.supported = false;
    assert_eq!(
        app.add_to_pixel_mask(&[(5, 5)]).unwrap_err().0,
        "pixel_mask_unsupported"
    );
    assert_eq!(app.config.pixel_mask.masked_pixels.len(), 3);
}

#[test]
fn plugins_keep_their_enabled_state_across_sessions() {
    let (mut app, _directory) = camera_app_for_test();
    let mut on = plugin_ui_descriptor("was-on");
    on.enabled = false;
    let mut off = plugin_ui_descriptor("was-off");
    off.enabled = false;
    off.index = 1;
    app.plugin_ui_descriptors = vec![on, off];
    app.plugins_to_enable = ["org.example.was-on", "org.example.missing"]
        .map(str::to_owned)
        .into();

    app.enable_requested_plugins();

    assert!(app.plugin_ui_descriptors[0].enabled);
    assert!(!app.plugin_ui_descriptors[1].enabled);
    // A plugin that is not loaded right now is still remembered.
    let expected: BTreeSet<String> = ["org.example.was-on", "org.example.missing"]
        .map(str::to_owned)
        .into();
    assert_eq!(app.enabled_plugin_keys(), expected);

    app.set_plugin_enabled(0, false);
    assert!(!app.enabled_plugin_keys().contains("org.example.was-on"));
}

/// One driver with two connected cameras of different models.
struct TwoModelDriver;

impl TwoModelDriver {
    fn descriptor(device_id: &str) -> augur_core::camera::CameraDescriptor {
        use augur_core::camera::*;
        let (model, bias_default) = if device_id == "serial-a" {
            ("Model A", 5)
        } else {
            ("Model B", 115)
        };
        let mut capabilities = capabilities_with_bias_keys(&["diff_on"]);
        capabilities.geometry = SensorGeometry::new(64, 48);
        capabilities.parameters.biases[0].min = 0;
        capabilities.parameters.biases[0].max = 255;
        capabilities.parameters.biases[0].default_offset = bias_default;
        if device_id == "serial-b" {
            capabilities.extra_parameters = vec![CameraParameterSpec {
                key: "exposure_us".into(),
                label: "Exposure".into(),
                description: String::new(),
                kind: CameraParameterKind::Integer {
                    min: 1,
                    max: 100,
                    default: 40,
                    unit: None,
                },
            }];
        }
        CameraDescriptor {
            driver_id: "two-models".into(),
            display_name: "Two models".into(),
            device_id: device_id.into(),
            info: DeviceInfo {
                model: model.into(),
                serial: Some(device_id.into()),
                ..Default::default()
            },
            capabilities,
        }
    }
}

impl augur_core::camera::CameraDriver for TwoModelDriver {
    fn driver_id(&self) -> &str {
        "two-models"
    }

    fn display_name(&self) -> &str {
        "Two models"
    }

    fn default_capabilities(&self) -> augur_core::camera::CameraCapabilities {
        Self::descriptor("serial-a").capabilities
    }

    fn enumerate(&self) -> augur_core::Result<Vec<augur_core::camera::CameraDescriptor>> {
        Ok(vec![
            Self::descriptor("serial-a"),
            Self::descriptor("serial-b"),
        ])
    }

    fn open(
        &self,
        device_id: Option<&str>,
    ) -> augur_core::Result<augur_core::camera::OpenedCamera> {
        let mut opened = augur_core::camera::CameraDriver::open(&FiniteDecodedDriver, None)?;
        opened.descriptor = Self::descriptor(device_id.unwrap_or("serial-a"));
        Ok(opened)
    }
}

#[test]
fn each_camera_model_keeps_its_own_settings_and_the_selected_device_is_opened() {
    let (mut app, directory) = camera_app_for_test();
    let mut registry = augur_core::camera::CameraDriverRegistry::new();
    registry.register(Box::new(TwoModelDriver));
    app.camera_registry = registry;
    app.acq_time_ms = 77;

    let labels: Vec<_> = app
        .connected_cameras()
        .iter()
        .map(camera_selection::camera_device_label)
        .collect();
    assert_eq!(
        labels,
        ["Model A \u{00B7} serial-a", "Model B \u{00B7} serial-b"]
    );

    // The settings shown at startup belong to another camera.
    app.config.biases.set("diff_on", -20);
    app.probe_camera_driver(Some("two-models"), Some("serial-a"));
    assert_eq!(app.config.biases.get("diff_on"), Some(5));
    app.config.biases.set("diff_on", 9);
    app.nm_per_pixel = 100.0;
    app.pixel_scale_calibrated = true;

    app.probe_camera_driver(Some("two-models"), Some("serial-b"));
    assert_eq!(app.config.biases.get("diff_on"), Some(115));
    assert_eq!(
        app.config.parameters.get("exposure_us"),
        Some(&augur_core::camera::CameraParameterValue::Integer(40))
    );
    assert!(
        !app.pixel_scale_calibrated,
        "a calibration does not carry over to another camera"
    );
    assert_eq!(app.acq_time_ms, 77, "display settings stay");

    // Previewing reopens the selected camera, not the driver's first one.
    app.config.biases.set("diff_on", 120);
    app.start_preview();
    assert_eq!(app.last_error, None);
    assert_eq!(app.camera_info.as_ref().unwrap().model, "Model B");
    assert_eq!(app.config.biases.get("diff_on"), Some(120));
    app.stop_pipeline();

    app.probe_camera_driver(Some("two-models"), Some("serial-a"));
    assert_eq!(app.config.biases.get("diff_on"), Some(9));
    assert!(app.config.parameters.is_empty());
    assert!(app.pixel_scale_calibrated);
    assert_eq!(app.nm_per_pixel, 100.0);

    // A configuration from a file without a camera applies to the next one.
    app.config.biases.set("diff_on", 33);
    app.config_camera = None;
    app.probe_camera_driver(Some("two-models"), Some("serial-b"));
    assert_eq!(app.config.biases.get("diff_on"), Some(33));

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn a_new_timestamp_replaces_the_old_one() {
    let stem = |name: &str| {
        insert_timestamp_suffix(Path::new(name))
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let now = "_YYYYMMDD_HHMMSS".len();
    for (name, base) in [
        ("output_20261225_012611.raw", "output"),
        ("coin.raw", "coin"),
        ("run_12_345.raw", "run_12_345"),
        ("_20261225_012611.raw", "_20261225_012611"),
    ] {
        let stem = stem(name);
        assert_eq!(&stem[..stem.len() - now], base);
    }
}

/// Runs one frame of the close guard and returns what it asks the window.
fn guard_close_once(
    app: &mut CameraApp,
    ctx: &egui::Context,
    requested: bool,
) -> Vec<egui::ViewportCommand> {
    let mut input = egui::RawInput::default();
    if requested {
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
    }
    let output = ctx.run_ui(input, |ui| app.guard_close(ui.ctx()));
    output
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map(|viewport| viewport.commands.clone())
        .unwrap_or_default()
}

#[test]
fn closing_never_cuts_off_a_recording() {
    let (mut app, _directory) = camera_app_for_test();
    let ctx = egui::Context::default();
    let cancels =
        |commands: &[egui::ViewportCommand]| commands.contains(&egui::ViewportCommand::CancelClose);
    let closes =
        |commands: &[egui::ViewportCommand]| commands.contains(&egui::ViewportCommand::Close);

    app.mode = AppMode::Recording;
    assert!(cancels(&guard_close_once(&mut app, &ctx, true)));
    assert!(app.close_confirm_open);

    // The recording has ended, but the drive has not answered yet.
    app.mode = AppMode::Idle;
    let answer = app.statistics.wait_for_test_drive();
    assert!(cancels(&guard_close_once(&mut app, &ctx, true)));
    assert!(!closes(&guard_close_once(&mut app, &ctx, false)));
    answer.send(Ok(())).unwrap();
    app.statistics.poll_confirmation(&ctx, None);
    assert!(closes(&guard_close_once(&mut app, &ctx, false)));

    // Whoever asks twice does not want to wait.
    let _answer = app.statistics.wait_for_test_drive();
    assert!(cancels(&guard_close_once(&mut app, &ctx, true)));
    assert!(!cancels(&guard_close_once(&mut app, &ctx, true)));
}

#[test]
fn a_recording_that_was_cut_off_says_so_when_it_is_opened() {
    let (app, directory) = camera_app_for_test();
    fs::create_dir_all(&directory).unwrap();
    let recording = directory.join("run.raw");
    let info = ReplayFileInfo {
        width: 1280,
        height: 720,
        file_size: 0,
        data_offset: 0,
        metadata: RecordingMetadata::default(),
        total_duration_us: 0,
        first_timestamp_us: 0,
        nominal_bytes_per_sec: None,
        time_index: Default::default(),
    };
    let notice = |finished: Option<bool>| {
        augur_core::metadata::RecordingSidecar::new(
            CameraConfig::default(),
            RecordingMetadata {
                finished,
                ..RecordingMetadata::default()
            },
        )
        .save_to_path(directory.join("run.toml"))
        .unwrap();
        app.load_replay_display_settings(&recording, &info).2
    };
    assert_eq!(notice(Some(true)), None);
    assert_eq!(notice(None), None);
    assert!(notice(Some(false)).unwrap().contains("not closed properly"));
    fs::remove_dir_all(&directory).unwrap();
}

/// Position of the first text on screen that equals `text`.
fn find_text(output: &egui::FullOutput, text: &str) -> Option<egui::Pos2> {
    fn find(shape: &egui::Shape, text: &str) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(shape) if shape.galley.text() == text => {
                Some(shape.visual_bounding_rect().center())
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, text)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|clipped| find(&clipped.shape, text))
}

#[test]
fn clicking_the_name_of_a_layer_opens_its_style_editor() {
    let (mut app, directory) = camera_app_for_test();
    app.sync_investigation_layers();
    let ctx = egui::Context::default();
    let mut frame = |events: Vec<egui::Event>| {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 600.0),
                )),
                events,
                ..Default::default()
            },
            |ui| app.render_investigation_inspector(ui),
        )
    };
    let mut click = |pos: egui::Pos2, button: egui::PointerButton| {
        frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        // A menu is measured in its first frame and painted in the next one.
        frame(Vec::new());
        frame(Vec::new())
    };

    let nowhere = egui::pos2(390.0, 590.0);
    let output = click(nowhere, egui::PointerButton::Primary);
    let name = find_text(&output, "Raw Events ON").expect("the layer is listed");
    assert!(find_text(&output, "Shape").is_none());

    let output = click(name, egui::PointerButton::Primary);
    assert!(find_text(&output, "Shape").is_some(), "a click opens it");
    let output = click(name, egui::PointerButton::Primary);
    assert!(find_text(&output, "Shape").is_none(), "a click closes it");

    let output = click(name, egui::PointerButton::Secondary);
    assert!(
        find_text(&output, "Isolate").is_some(),
        "a right-click on the name opens the menu"
    );
    let output = click(nowhere, egui::PointerButton::Primary);
    let eye = find_text(&output, egui_phosphor::regular::EYE).expect("the layers have an eye");
    let output = click(eye, egui::PointerButton::Primary);
    assert!(find_text(&output, egui_phosphor::regular::EYE_SLASH).is_some());
    assert!(
        find_text(&output, "Shape").is_none(),
        "the eye does not open the editor"
    );

    drop(app);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn only_datasets_with_points_are_listed_as_layers() {
    use augur_plugin_api::{
        HostDatasetDescriptor, HostDatasetKind, HostViewDescriptor, HostViewKind, HostViewRegistry,
        TableCoordinateSpace2d, TableSchema,
    };

    let dataset = |id: &str, kind| HostDatasetDescriptor {
        id: id.into(),
        title: id.into(),
        kind,
        ..Default::default()
    };
    let (mut app, directory) = camera_app_for_test();
    app.live_host_snapshots = vec![LivePluginHostSnapshot {
        index: 0,
        name: "plugin".into(),
        warning: None,
        registry: Some(HostViewRegistry {
            datasets: vec![
                dataset("image", HostDatasetKind::RgbImage2dV1),
                dataset("curve", HostDatasetKind::Series1dV1),
                dataset("rows", HostDatasetKind::TableV1(TableSchema::default())),
                dataset(
                    "points",
                    HostDatasetKind::TableV1(TableSchema {
                        coordinate_space_2d: Some(TableCoordinateSpace2d {
                            x_column: "x".into(),
                            y_column: "y".into(),
                            x_min: 0.0,
                            x_max: 1.0,
                            y_min: 0.0,
                            y_max: 1.0,
                        }),
                        ..Default::default()
                    }),
                ),
                dataset("scatter", HostDatasetKind::TableV1(TableSchema::default())),
            ],
            views: vec![HostViewDescriptor {
                id: "scatter.view".into(),
                title: "Scatter".into(),
                dataset_id: "scatter".into(),
                kind: HostViewKind::Scatter3dFromTable {
                    x_column: "x".into(),
                    y_column: "y".into(),
                    z_column: "t".into(),
                },
                ..Default::default()
            }],
            ..Default::default()
        }),
        datasets: Vec::new(),
    }];
    app.runtime_snapshot_source = Some(super::RuntimeSnapshotSource::Worker);
    app.refresh_host_view_registry();
    assert_eq!(app.host_view_registry.datasets().count(), 5);

    let ids: Vec<_> = app.drawable_layer_ids().into_iter().collect();
    assert_eq!(
        ids,
        [
            RAW_EVENTS_OFF_LAYER_ID,
            RAW_EVENTS_ON_LAYER_ID,
            "points",
            "scatter"
        ]
    );

    drop(app);
    let _ = fs::remove_dir_all(directory);
}
