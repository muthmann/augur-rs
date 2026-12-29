use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use augur_core::{
    analysis::AnalysisOutput,
    camera::DeviceInfo,
    config::CameraConfig,
    decoded_replay::DecodedEventData,
    io::ReplaySourceHandle,
    metadata::RecordingMetadata,
    pipeline::{CdEvent, PipelineController, PipelineOptions, PreviewFrame},
    replay::ReplayFileInfo,
    PACKED_EVENT_RECORD_BYTES,
};
use augur_plugin_api::{
    ActionScopePayload, ExecutionContext, ExecutionMode, PluginActionRequest, PluginDiscontinuity,
    PluginInput,
};
use augur_runtime::{
    json_value_to_toml, open_directory, LiveAnalysisJob, LivePluginHostSnapshot,
    OfflineAnalysisConfig, OfflinePluginConfig,
};

use crate::{
    analysis_runs::{
        AnalysisDialogContext, AnalysisPanelAction, AnalysisRunEvent, AnalysisRunState,
        AnalysisStartRequest, PluginChoice,
    },
    preview::reset_preview_render_cache,
    python_ingress::{
        PythonIngressDatasetInfo, PythonIngressDatasetRequest, PythonIngressServer,
        PythonIngressStartRequest, PythonIngressStatus, DEFAULT_PYTHON_INGRESS_PORT,
    },
    viewer_widget::{AppMode, ViewerState},
};

use super::{
    capture_replay::sync_acq_time_atomic,
    host_view_dock::{
        is_newer_host_snapshot_sequence, live_snapshot_generations_equal,
        live_snapshot_registries_equal,
    },
    *,
};

pub(super) fn live_worker_active_for_state(
    mode: AppMode,
    replay_paused: bool,
    replay_finished: bool,
    replay_pause_after_seek_frame: bool,
) -> bool {
    matches!(mode, AppMode::Previewing | AppMode::Recording)
        || (mode == AppMode::Replaying
            && !replay_paused
            && !replay_finished
            && !replay_pause_after_seek_frame)
}

/// Describes how much of the live stream actually reached the plugins.
///
/// Live series are built one accumulation window at a time, so a dispatch
/// ratio below 100 % means the series has that many missing samples. Saying so
/// in numbers is the only way a researcher can tell a complete measurement
/// from a sparsely sampled one.
pub(super) fn live_analysis_coverage_text(dispatched: u64, seen: u64) -> String {
    if seen == 0 || dispatched >= seen {
        return String::new();
    }
    let percent = dispatched as f64 / seen as f64 * 100.0;
    format!(
        " covering {dispatched} of {seen} accumulation windows ({percent:.0} %), so live series \
         have gaps"
    )
}

/// Identifies a plugin across sessions: its manifest id, or its folder name for
/// plugins without one.
pub(super) fn plugin_key(descriptor: &PluginUiDescriptor) -> String {
    descriptor.id.clone().unwrap_or_else(|| {
        descriptor
            .entry_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    })
}

pub(super) fn should_dispatch_live_analysis_for_state(
    mode: AppMode,
    replay_paused: bool,
    replay_finished: bool,
    replay_pause_after_seek_frame: bool,
    runtime_plugins_enabled: bool,
) -> bool {
    runtime_plugins_enabled
        && live_worker_active_for_state(
            mode,
            replay_paused,
            replay_finished,
            replay_pause_after_seek_frame,
        )
}

pub(super) fn python_ingress_pipeline_config(
    info: &PythonIngressDatasetInfo,
    acq_time_ms: u64,
    nm_per_pixel: f64,
) -> CameraConfig {
    let mut config = CameraConfig::default();
    config.roi.width = info.width;
    config.roi.height = info.height;
    config.global.sensor_width = info.width;
    config.global.sensor_height = info.height;
    config.global.acq_time_ms = acq_time_ms.max(1);
    config.global.nm_per_pixel = nm_per_pixel;
    config
}

pub(super) fn python_ingress_dataset_label(info: &PythonIngressDatasetInfo) -> String {
    info.name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "NumPy event stream".into())
}

#[cfg(feature = "self-update")]
fn existing_plugin_library_file_name(entry_dir: &Path) -> Result<Option<String>, String> {
    let mut libraries = Vec::new();
    for entry in fs::read_dir(entry_dir).map_err(|error| {
        format!(
            "reading plugin directory {} failed: {error}",
            entry_dir.display()
        )
    })? {
        let entry = entry.map_err(|error| format!("reading plugin file failed: {error}"))?;
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        let path = entry.path();
        if matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("dylib" | "so" | "dll")
        ) {
            libraries.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    libraries.sort();
    match libraries.len() {
        0 => Ok(None),
        1 => Ok(libraries.pop()),
        _ => Err(format!(
            "multiple plugin libraries found in {}; specify exactly one before updating",
            entry_dir.display()
        )),
    }
}

pub(super) fn python_ingress_replay_info(
    info: &PythonIngressDatasetInfo,
    events: &[CdEvent],
) -> ReplayFileInfo {
    let first_timestamp_us = events
        .first()
        .map(|event| event.timestamp)
        .unwrap_or(info.timestamp_start_us);
    let last_timestamp_us = events
        .last()
        .map(|event| event.timestamp)
        .unwrap_or(first_timestamp_us);
    let total_bytes = events.len() as u64 * PACKED_EVENT_RECORD_BYTES as u64;
    let total_duration_us = last_timestamp_us.saturating_sub(first_timestamp_us);
    let nominal_bytes_per_sec = (total_duration_us > 0)
        .then_some(total_bytes as f64 / (total_duration_us as f64 / 1_000_000.0));

    ReplayFileInfo {
        file_size: total_bytes,
        data_offset: 0,
        width: info.width,
        height: info.height,
        metadata: RecordingMetadata::default(),
        total_duration_us,
        first_timestamp_us,
        nominal_bytes_per_sec,
        time_index: Default::default(),
    }
}

impl CameraApp {
    pub(super) fn python_ingress_status(&self) -> Option<PythonIngressStatus> {
        self.python_ingress
            .as_ref()
            .map(PythonIngressServer::status)
    }

    pub(super) fn start_python_ingress_listener(&mut self, ctx: &egui::Context) {
        if self.python_ingress.is_some() {
            return;
        }

        match PythonIngressServer::start(ctx.clone(), DEFAULT_PYTHON_INGRESS_PORT) {
            Ok(server) => {
                let port = server.port();
                self.python_ingress = Some(server);
                self.last_error = None;
                self.camera_status = format!("Waiting for events from Python on 127.0.0.1:{port}.");
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                self.toast_queue.push(err, crate::toast::ToastTone::Error);
            }
        }
    }

    pub(super) fn stop_python_ingress_listener(&mut self) {
        if let Some(mut server) = self.python_ingress.take() {
            server.stop();
        }
        if self.python_stream_name.is_none() {
            self.camera_status = "No longer waiting for events from Python.".into();
        }
    }

    pub(super) fn poll_python_ingress_requests(&mut self) {
        loop {
            let Some(request) = self
                .python_ingress
                .as_ref()
                .and_then(PythonIngressServer::try_recv_start_request)
            else {
                break;
            };
            self.handle_python_ingress_start_request(request);
        }

        loop {
            let Some(request) = self
                .python_ingress
                .as_ref()
                .and_then(PythonIngressServer::try_recv_dataset_request)
            else {
                break;
            };
            self.handle_python_ingress_dataset_request(request);
        }
    }

    pub(super) fn handle_python_ingress_start_request(
        &mut self,
        request: PythonIngressStartRequest,
    ) {
        let PythonIngressStartRequest { info, reply_tx } = request;
        let result = if self.can_accept_python_ingress_dataset() {
            self.camera_status = format!(
                "Receiving Python events: {} ({} events, {}x{}, {}..{} us).",
                python_ingress_dataset_label(&info),
                info.event_count,
                info.width,
                info.height,
                info.timestamp_start_us,
                info.timestamp_end_us
            );
            Ok(())
        } else {
            Err("Augur is busy; close the current camera preview, recording, or non-Python replay before publishing Python events".into())
        };
        let _ = reply_tx.send(result);
    }

    pub(super) fn handle_python_ingress_dataset_request(
        &mut self,
        request: PythonIngressDatasetRequest,
    ) {
        let PythonIngressDatasetRequest {
            info,
            events,
            reply_tx,
        } = request;
        let result = self.open_python_ingress_replay(info, events);
        let _ = reply_tx.send(result);
    }

    pub(super) fn can_accept_python_ingress_dataset(&self) -> bool {
        self.replay_open_task.is_none()
            && self.export_task.is_none()
            && (self.mode == AppMode::Idle
                || (self.mode == AppMode::Replaying && self.python_stream_name.is_some()))
    }

    pub(super) fn open_python_ingress_replay(
        &mut self,
        info: PythonIngressDatasetInfo,
        events: Vec<CdEvent>,
    ) -> std::result::Result<(), String> {
        if !self.can_accept_python_ingress_dataset() {
            return Err("Augur is busy; close the current camera preview, recording, or non-Python replay before publishing Python events".into());
        }
        if u64::try_from(events.len()).unwrap_or(u64::MAX) != info.event_count {
            return Err(format!(
                "Python ingress received {} events, but start_events declared {}",
                events.len(),
                info.event_count
            ));
        }
        if events.is_empty() {
            return Err("Python ingress dataset is empty".into());
        }

        if let Some(controller) = self.controller.take() {
            self.reset_plugin_analysis_after_discontinuity(PluginDiscontinuity::SourceChanged);
            if let Err(err) = controller.shutdown() {
                self.last_error = Some(format!("pipeline shutdown failed: {err}"));
            }
        }

        let stream_label = python_ingress_dataset_label(&info);
        let replay_info = python_ingress_replay_info(&info, events.as_slice());
        let events_data: DecodedEventData = Arc::new(events).into();
        let source = ReplaySourceHandle::from_decoded_events(events_data, replay_info.clone());

        let mut options = PipelineOptions::preview_only(replay_info.width, replay_info.height);
        options.plugin_event_history = false;
        options.raw_events = self.raw_events_required();
        let config = python_ingress_pipeline_config(&info, self.acq_time_ms, self.nm_per_pixel);
        let (controller, controls) = source
            .open_batch_pipeline(self.acq_time_ms, options)
            .map_err(|err| format!("Python ingress replay open failed: {err}"))?;
        sync_acq_time_atomic(&controller.acq_time_us, self.acq_time_ms);
        self.sync_pipeline_requirements(&controller);

        if self.saved_live_state.is_none() {
            self.saved_live_state = Some(SavedLiveState {
                config: self.config.clone(),
                mask_file: self.mask_file.clone(),
                active_driver_id: self.active_driver_id.clone(),
                selected_device_id: self.selected_device_id.clone(),
                active_source_is_virtual: self.active_source_is_virtual,
                active_source_decoded_recording: self.active_source_decoded_recording,
                camera_info: self.camera_info.clone(),
            });
        }
        self.set_replay_paused_internal(&controls, false);
        self.set_replay_speed_internal(&controls, 1.0);
        // Coverage is a per-session statement about this stream's live series.
        self.live_analysis_windows_seen = 0;
        self.live_analysis_windows_dispatched = 0;
        self.controller = Some(controller);
        self.mode = AppMode::Replaying;
        self.sync_live_control_execution();
        self.python_stream_name = Some(stream_label.clone());
        self.config = config;
        let global = self.config.global.clone();
        self.apply_global_config(&global);
        self.clear_active_source_provenance();
        self.camera_info = Some(DeviceInfo {
            vendor: "Python".into(),
            model: stream_label.clone(),
            serial: None,
            firmware: None,
            compatible: Some("packed_xypt_v1".into()),
        });
        self.with_active_viewer_mut(ViewerState::clear_session_state);
        self.reset_analysis();
        self.replay_path = Some(format!("Python: {stream_label}"));
        self.replay_controls = Some(controls);
        self.replay_file_info = Some(replay_info);
        self.replay_source = Some(source);
        self.replay_paused = true;
        self.replay_finished = false;
        self.replay_pause_after_seek_frame = true;
        self.replay_pause_after_seek_target_timestamp_us = None;
        self.replay_pending_fraction = Some(0.0);
        self.clear_replay_frame_history();
        self.replay_speed = 1.0;
        self.replay_notice = Some(
            "These events came from Python and are only in memory. Default settings are shown."
                .into(),
        );
        self.texture = None;
        self.latest_frame = None;
        self.last_preview_process_at = None;
        self.preview_renderer.reset();
        self.investigation_scene_cache = None;
        reset_preview_render_cache();
        self.config_dirty = false;
        self.acq_dirty = false;
        self.last_error = None;
        self.camera_status = format!(
            "Loaded Python events: {stream_label} ({} events, {}x{}, {}..{} us). Paused at the first frame.",
            info.event_count,
            info.width,
            info.height,
            info.timestamp_start_us,
            info.timestamp_end_us
        );
        Ok(())
    }

    pub(super) fn reset_analysis(&mut self) {
        self.natural_eof_analysis = None;
        self.plugin_context_data.clear();
        self.persistent_context_data.clear();
        self.pending_persistent_updates.clear();
        // The worker's persistent map must be wiped too, and in-flight
        // results computed against the old bus must be dropped — otherwise
        // the next result resurrects pre-reset (possibly cross-source) data.
        let epoch = self.bump_analysis_epoch();
        self.live_analysis_worker.clear_persistent(epoch);
        // A session boundary is a discontinuity for the worker as well: its
        // plugins hold state accumulated against the previous source, and its
        // retained event history still describes that source's timeline.
        self.live_analysis_worker
            .discontinuity(epoch, PluginDiscontinuity::SourceChanged);
        self.clear_runtime_snapshots();
        self.analysis_output = AnalysisOutput::default();
        self.analysis_notice = None;
        self.clear_host_view_dataset_cache();
        self.refresh_host_view_registry();
    }

    pub(super) fn current_analysis_epoch(&self) -> u64 {
        self.analysis_epoch.load(Ordering::Acquire)
    }

    pub(super) fn bump_analysis_epoch(&self) -> u64 {
        self.analysis_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(super) fn live_worker_outputs_active(&self) -> bool {
        self.runtime_snapshot_source.is_some() && !self.live_host_snapshots.is_empty()
    }

    pub(super) fn clear_runtime_snapshots(&mut self) {
        self.live_host_snapshots.clear();
        self.live_host_snapshot_sequence = 0;
        self.runtime_snapshot_source = None;
    }

    pub(super) fn apply_live_worker_host_snapshots(
        &mut self,
        sequence: u64,
        snapshots: Vec<LivePluginHostSnapshot>,
    ) {
        if !is_newer_host_snapshot_sequence(self.live_host_snapshot_sequence, sequence) {
            return;
        }
        let registries_changed = self.runtime_snapshot_source
            != Some(RuntimeSnapshotSource::Worker)
            || !live_snapshot_registries_equal(&self.live_host_snapshots, &snapshots);
        // The worker publishes every 50 ms whether or not anything changed.
        // Dataset generations are content-derived in the worker, so an
        // unchanged dataset keeps its generation and this comparison is exact.
        let datasets_changed = registries_changed
            || !live_snapshot_generations_equal(&self.live_host_snapshots, &snapshots);
        self.live_host_snapshot_sequence = sequence;
        self.live_host_snapshots = snapshots;
        self.runtime_snapshot_source = Some(RuntimeSnapshotSource::Worker);
        if registries_changed {
            self.host_view_registry_dirty = true;
        }
        if datasets_changed {
            self.host_dataset_refresh_seq = self.host_dataset_refresh_seq.wrapping_add(1);
        }
        self.refresh_host_view_registry_if_dirty();
    }

    pub(super) fn set_plugin_enabled(&mut self, index: usize, enabled: bool) {
        let epoch = self.bump_analysis_epoch();
        if let Some(descriptor) = self.plugin_ui_descriptors.get_mut(index) {
            descriptor.enabled = enabled;
        }
        self.ui_choices_changed = true;
        self.live_analysis_worker
            .set_plugin_enabled(index, enabled, epoch);
        self.after_live_epoch_bump();
    }

    pub(super) fn set_plugin_setting(
        &mut self,
        index: usize,
        key: String,
        value: serde_json::Value,
    ) {
        let epoch = self.bump_analysis_epoch();
        if let Some(descriptor) = self.plugin_ui_descriptors.get_mut(index) {
            descriptor.setting_values.insert(key.clone(), value.clone());
        }
        self.live_analysis_worker
            .set_plugin_setting(index, key, value, epoch);
        self.after_live_epoch_bump();
    }

    pub(super) fn invoke_plugin_action(
        &mut self,
        plugin_index: usize,
        action_id: String,
        scope: ActionScopePayload,
        params: serde_json::Value,
    ) {
        let request_id = self.next_action_request_id;
        self.next_action_request_id = self.next_action_request_id.saturating_add(1);
        let request = PluginActionRequest {
            request_id,
            action_id,
            scope,
            params,
        };
        let execution = self.plugin_execution_context(true);
        self.live_analysis_worker
            .invoke_plugin_action(plugin_index, request, execution);
    }

    pub(super) fn scan_plugins(&mut self) {
        let epoch = self.bump_analysis_epoch();
        self.live_analysis_worker.scan_plugins(epoch);
        self.after_live_epoch_bump();
    }

    pub(super) fn reload_plugin(&mut self, index: usize) {
        let epoch = self.bump_analysis_epoch();
        self.live_analysis_worker.reload_plugin(index, epoch);
        self.after_live_epoch_bump();
    }

    /// Switch on every loaded plugin that is waiting for it.
    pub(super) fn enable_requested_plugins(&mut self) {
        if self.plugins_to_enable.is_empty() {
            return;
        }
        let ready: Vec<(usize, String, bool)> = self
            .plugin_ui_descriptors
            .iter()
            .filter(|descriptor| descriptor.load_error.is_none())
            .map(|descriptor| (descriptor.index, plugin_key(descriptor), descriptor.enabled))
            .filter(|(_, key, _)| self.plugins_to_enable.contains(key))
            .collect();
        for (index, key, enabled) in ready {
            self.plugins_to_enable.remove(&key);
            if !enabled {
                self.set_plugin_enabled(index, true);
            }
        }
    }

    /// Keys of the plugins that should be on in the next session. A plugin that
    /// could not be loaded this time keeps its place.
    pub(super) fn enabled_plugin_keys(&self) -> BTreeSet<String> {
        self.plugin_ui_descriptors
            .iter()
            .filter(|descriptor| descriptor.enabled)
            .map(plugin_key)
            .chain(self.plugins_to_enable.iter().cloned())
            .collect()
    }

    /// `label`, followed by "New" while there are plugins to discover.
    pub(super) fn with_news_mark(
        &self,
        ui: &egui::Ui,
        label: &'static str,
    ) -> egui::Atoms<'static> {
        let mut atoms = egui::Atoms::new(label);
        if self.plugin_picker.has_news() {
            let color = crate::theme::palette_for_visuals(ui.visuals()).status_info;
            atoms.push_right(egui::RichText::new("New").small().strong().color(color));
        }
        atoms
    }

    /// The one entry point to the plugin picker, used in every place.
    pub(super) fn add_plugins_button(&self, ui: &mut egui::Ui) -> egui::Response {
        ui.add_enabled(
            self.plugin_picker.is_available(),
            egui::Button::new(self.with_news_mark(ui, "Add Plugins…")),
        )
        .on_hover_text("Choose plugins and install them from GitHub")
        .on_disabled_hover_text(
            "Downloads are switched off here. Copy a plugin folder into the plugins folder instead.",
        )
    }

    /// Show the plugin picker and load what it installed.
    pub(super) fn drive_plugin_picker(&mut self, ctx: &egui::Context) {
        let present: Vec<String> = self
            .plugin_ui_descriptors
            .iter()
            .filter_map(|descriptor| descriptor.id.clone())
            .collect();
        let memory_before = self.plugin_picker.memory().clone();
        if self.plugin_registry_catalog_received {
            self.plugin_picker.open_on_first_start(&present);
            if let Some(message) = self.plugin_picker.news(&present) {
                self.toast_queue
                    .push(message, crate::toast::ToastTone::Info);
            }
        }
        let output = self.plugin_picker.show(ctx, &self.plugins_dir, &present);
        if *self.plugin_picker.memory() != memory_before {
            self.ui_choices_changed = true;
        }
        if !output.installed.is_empty() {
            self.plugins_to_enable.extend(output.installed);
            self.plugin_rescan_pending = true;
        }

        // Loading plugins resets the running analysis and is impossible while a
        // camera source is open, so it waits until nothing is running.
        if self.plugin_rescan_pending
            && self.mode == AppMode::Idle
            && self.update_blocker().is_none()
            && !self.camera_configuration_workflow_active()
        {
            self.plugin_rescan_pending = false;
            self.reset_analysis();
            self.scan_plugins();
        }
    }

    pub(super) fn poll_plugin_updates(&mut self, ctx: &egui::Context) {
        self.plugin_updates.poll(ctx);
        self.plugin_updates
            .clear_stale_for_unconfigured(&self.plugin_ui_descriptors);

        #[cfg(feature = "self-update")]
        self.advance_plugin_update_installation();
    }

    /// Move one staged update through acknowledged unload, atomic replacement,
    /// and acknowledged reload. A successful file write is not a successful
    /// update until the expected replacement is loaded with its prior enabled
    /// state restored.
    #[cfg(feature = "self-update")]
    pub(super) fn advance_plugin_update_installation(&mut self) {
        if self.mode != AppMode::Idle
            || self.update_blocker().is_some()
            || self.camera_configuration_workflow_active()
        {
            return;
        }

        if let Some(entry_dir) = self.plugin_updates.next_ready_to_unload() {
            let Some(descriptor) = self
                .plugin_ui_descriptors
                .iter()
                .find(|descriptor| descriptor.entry_dir == entry_dir)
            else {
                self.plugin_updates.discard(&entry_dir);
                return;
            };
            if let Some((index, result)) = self.plugin_updates.begin_unload(&entry_dir, descriptor)
            {
                let epoch = self.bump_analysis_epoch();
                self.live_analysis_worker
                    .unload_plugin_with_result(index, epoch, result);
                self.after_live_epoch_bump();
            }
            return;
        }

        if let Some(entry_dir) = self.plugin_updates.next_ready_to_apply() {
            let Some(descriptor) = self
                .plugin_ui_descriptors
                .iter()
                .find(|descriptor| descriptor.entry_dir == entry_dir)
                .cloned()
            else {
                self.plugin_updates.discard(&entry_dir);
                return;
            };
            let Some((staged, was_enabled)) = self
                .plugin_updates
                .take_ready_to_apply(&entry_dir, &descriptor)
            else {
                return;
            };

            let result = existing_plugin_library_file_name(&descriptor.entry_dir).and_then(
                |existing_library| {
                    augur_update::apply_staged_plugin(
                        &staged,
                        &descriptor.entry_dir,
                        existing_library.as_deref(),
                    )
                    .map_err(|error| error.to_string())
                },
            );
            // `apply_staged_plugin` already discards on both success and error;
            // this also covers a failure to inspect the installed directory.
            augur_update::discard_staged_plugin(&staged);
            let epoch = self.bump_analysis_epoch();
            match result {
                Ok(()) => {
                    let reload_result =
                        self.plugin_updates
                            .begin_reload(&entry_dir, &staged, was_enabled);
                    self.live_analysis_worker.reload_plugin_with_result(
                        descriptor.index,
                        was_enabled,
                        epoch,
                        reload_result,
                    );
                }
                Err(error) => {
                    let message = format!("Plugin update for {} failed: {error}", descriptor.name);
                    self.last_error = Some(message.clone());
                    self.plugin_updates.fail_apply(&entry_dir, error);
                    self.toast_queue
                        .push(message, crate::toast::ToastTone::Error);
                    // The updater rolls back both installed files on failure.
                    // Best-effort reload returns the original plugin to service.
                    self.live_analysis_worker.reload_plugin_restoring_enabled(
                        descriptor.index,
                        was_enabled,
                        epoch,
                    );
                }
            }
            self.after_live_epoch_bump();
            return;
        }

        if let Some(entry_dir) = self.plugin_updates.next_ready_to_finish() {
            let Some(descriptor) = self
                .plugin_ui_descriptors
                .iter()
                .find(|descriptor| descriptor.entry_dir == entry_dir)
                .cloned()
            else {
                self.plugin_updates.discard(&entry_dir);
                return;
            };
            match self.plugin_updates.finish_reload(&entry_dir, &descriptor) {
                Ok(Some(version)) => {
                    self.last_error = None;
                    self.toast_queue.push(
                        format!("{} updated to v{version}.", descriptor.name),
                        crate::toast::ToastTone::Success,
                    );
                }
                Ok(None) => {}
                Err(message) => {
                    self.last_error = Some(message.clone());
                    self.toast_queue
                        .push(message, crate::toast::ToastTone::Error);
                }
            }
        }
    }

    pub(super) fn reset_plugin(&mut self, index: usize) {
        let epoch = self.bump_analysis_epoch();
        self.live_analysis_worker.reset_plugin(index, epoch);
        self.after_live_epoch_bump();
    }

    pub(super) fn open_plugins_dir(&self) -> Result<(), String> {
        fs::create_dir_all(&self.plugins_dir)
            .map_err(|err| format!("creating plugin directory failed: {err}"))?;
        open_directory(&self.plugins_dir)
    }

    pub(super) fn notify_live_discontinuity(&mut self, reason: PluginDiscontinuity) {
        let epoch = self.bump_analysis_epoch();
        self.live_analysis_worker.discontinuity(epoch, reason);
        self.after_live_epoch_bump();
    }

    pub(super) fn after_live_epoch_bump(&mut self) {
        self.clear_runtime_snapshots();
        self.host_view_registry_dirty = true;
        self.clear_host_view_dataset_cache();
    }

    pub(super) fn poll_live_analysis_results(&mut self) {
        let current_epoch = self.current_analysis_epoch();
        let mut latest = None;
        while let Ok(result) = self.live_analysis_rx.try_recv() {
            if result.epoch < current_epoch {
                continue;
            }
            latest = Some(result);
        }

        let Some(result) = latest else {
            return;
        };
        let result_epoch = result.epoch;
        self.analysis_output = result.output;
        self.plugin_context_data = result.context_data;
        self.persistent_context_data = result.persistent_data;
        // Keep host-authored updates that are still in flight visible in the
        // GUI's local view of the bus.
        for (key, value) in &self.pending_persistent_updates {
            match value {
                Some(value) => {
                    self.persistent_context_data
                        .insert(key.clone(), value.clone());
                }
                None => {
                    self.persistent_context_data.remove(key);
                }
            }
        }
        self.apply_live_worker_host_snapshots(result.host_snapshot_sequence, result.host_snapshots);
        if self.natural_eof_analysis == Some(NaturalEofAnalysis::AwaitingResult(result_epoch)) {
            self.natural_eof_analysis = Some(NaturalEofAnalysis::Applied);
        }
    }

    pub(super) fn sync_live_control_execution(&mut self) {
        let execution = self.plugin_execution_context(true);
        if execution == self.live_control_execution {
            return;
        }
        self.live_control_execution = execution.clone();
        self.live_analysis_worker.set_control_execution(execution);
    }

    pub(super) fn sync_plugin_camera_sources(
        &mut self,
        sources: Vec<augur_runtime::PluginCameraSourceSummary>,
    ) {
        if sources == self.plugin_camera_sources {
            return;
        }
        self.plugin_camera_sources = sources;

        let mut camera_registry = default_camera_registry();
        for summary in &self.plugin_camera_sources {
            camera_registry
                .replace_or_register(self.live_analysis_worker.make_camera_driver(summary));
        }
        self.camera_registry = camera_registry;
        self.forget_connected_cameras();

        self.revalidate_idle_driver_selection();
    }

    pub(super) fn apply_live_control_result(&mut self, result: augur_runtime::LiveControlResult) {
        // Host commands are routed regardless of epoch. The worker has
        // already recorded each one as in-flight, and re-emission is
        // deduplicated there, so dropping one here would strand the
        // plugin with no reply and no timeout. `begin_recording` and
        // `start_preview` both bump the epoch, so a plugin-driven
        // start/stop cycle reliably lands in that window. The individual
        // handlers validate host state, so a stale command is rejected
        // rather than misapplied.
        for routed in result.host_requests {
            self.execute_plugin_host_command(routed.source_plugin_id, routed.request);
        }
        for outcome in result.action_outcomes {
            if let Err(err) = outcome.result {
                let message = format!(
                    "{}: {} failed: {err}",
                    outcome.plugin_name, outcome.action_id
                );
                eprintln!("plugin action failed: {message}");
                self.last_error = Some(message.clone());
                self.toast_queue
                    .push(message, crate::toast::ToastTone::Error);
            }
        }
        for warning in result.warnings {
            eprintln!("plugin control warning: {warning}");
        }
        // Camera-source catalogs are independent of analysis epochs: control
        // results are ordered and carry complete catalogs, so every catalog is
        // applied before stale analysis snapshots are filtered.
        self.sync_plugin_camera_sources(result.camera_sources);
        // The worker's first registry catalog uses epoch 0 while the GUI starts
        // at 1. Accept that first catalog, then apply the same staleness rule as
        // analysis results so a delayed epoch-0 result cannot erase newer UI
        // descriptors. Registry/catalog state is otherwise independent of the
        // analysis event-store and host snapshots below.
        let current_epoch = self.current_analysis_epoch();
        if !self.plugin_registry_catalog_received || result.epoch >= current_epoch {
            self.plugin_ui_descriptors = result.ui_descriptors;
            self.plugin_registry_catalog_received = true;
            self.enable_requested_plugins();
        }
        // Analysis snapshots and status describe worker state computed
        // against a superseded epoch, so they are dropped.
        if result.epoch < current_epoch {
            return;
        }
        self.event_store_usage_bytes = result.event_store_usage_bytes;
        self.event_store_frame_count = result.event_store_frame_count;
        // A deliberately selected finished analysis run owns the workspace
        // until cleared.
        if !matches!(
            self.runtime_snapshot_source,
            Some(RuntimeSnapshotSource::Run(_))
        ) {
            self.apply_live_worker_host_snapshots(
                result.host_snapshot_sequence,
                result.host_snapshots,
            );
        }
        // `result.plugins` is the full set of enabled plugins each tick,
        // so replacing the map retires entries for plugins that were
        // disabled or unloaded since the last tick.
        self.live_control_status = result
            .plugins
            .into_iter()
            .map(|status| (status.plugin_id.clone(), status))
            .collect();
    }

    pub(super) fn poll_live_control_results(&mut self) {
        self.poll_plugin_recording_finalize();
        self.poll_pending_camera_configuration();
        while let Ok(result) = self.live_analysis_worker.try_recv_control() {
            self.apply_live_control_result(result);
        }
    }

    pub(super) fn reset_plugin_analysis_after_discontinuity(
        &mut self,
        reason: PluginDiscontinuity,
    ) {
        self.notify_live_discontinuity(reason);
        self.plugin_context_data.clear();
        self.analysis_output = AnalysisOutput::default();
        self.host_view_registry_dirty = true;
        self.clear_host_view_dataset_cache();
    }

    pub(super) fn plugins_need_raw_events(&self) -> bool {
        self.plugin_ui_descriptors
            .iter()
            .any(|descriptor| descriptor.enabled && descriptor.input_kind == PluginInput::RawEvents)
    }

    pub(super) fn plugins_need_retained_event_history(&self) -> bool {
        self.plugin_ui_descriptors
            .iter()
            .any(|descriptor| descriptor.enabled && descriptor.capabilities.retained_event_history)
    }

    pub(super) fn runtime_plugins_enabled(&self) -> bool {
        self.plugin_ui_descriptors
            .iter()
            .any(|descriptor| descriptor.enabled)
    }

    pub(super) fn should_dispatch_live_analysis(&self) -> bool {
        should_dispatch_live_analysis_for_state(
            self.mode,
            self.replay_paused,
            self.replay_finished,
            self.replay_pause_after_seek_frame,
            self.runtime_plugins_enabled(),
        )
    }

    pub(super) fn raw_events_required(&self) -> bool {
        let preview_mode = self.with_active_viewer(|viewer| viewer.preview_mode);
        let layout = self.active_investigation_layout();
        layout.shows_3d()
            || preview_mode.requires_raw_events()
            || (layout.shows_2d() && self.preview_renderer.prefers_raw_events(preview_mode))
            || self.plugins_need_raw_events()
            || self.plugins_need_retained_event_history()
    }

    pub(super) fn sync_pipeline_requirements(&self, controller: &PipelineController) {
        controller
            .raw_events_needed
            .store(self.raw_events_required(), Ordering::Relaxed);
        // Poll while something can consume the values: the settings panel
        // renders them, and live plugins receive them on the context bus. A
        // collapsed panel with no live plugins costs no USB control transfers.
        // A configuration change in flight is waiting on a reading to confirm
        // it, so it pins polling on regardless of what else is open.
        controller.sensor_monitoring_needed.store(
            // A file has no sensor to ask.
            self.mode != AppMode::Replaying
                && (self.settings_panel_open
                    || self.runtime_plugins_enabled()
                    || self.pending_camera_configuration.is_some()),
            Ordering::Relaxed,
        );
    }

    pub(super) fn sync_active_pipeline_requirements(&self) {
        if let Some(controller) = &self.controller {
            self.sync_pipeline_requirements(controller);
        }
    }

    /// Plugins the runtime could not load, phrased for the health summary.
    ///
    /// These belong in `Status & warnings`, not only in the Plugin Manager: a
    /// plugin that never loaded is a capability the session does not have, and
    /// "All clear" must not be able to hide one.
    pub(super) fn plugin_load_failures(&self) -> Vec<String> {
        self.plugin_ui_descriptors
            .iter()
            .filter_map(|descriptor| {
                descriptor
                    .load_error
                    .as_deref()
                    .map(|error| format!("{} \u{00B7} not loaded: {error}", descriptor.name))
            })
            .collect()
    }

    pub(super) fn enabled_plugin_names(&self) -> Vec<String> {
        self.plugin_ui_descriptors
            .iter()
            .filter(|descriptor| descriptor.enabled)
            .map(|descriptor| descriptor.name.clone())
            .collect()
    }

    /// Open the run-configuration dialog, seeded with the open replay (when
    /// there is one) and the current plugin enablement.
    pub(super) fn open_analysis_dialog(&mut self) {
        let plugins: Vec<PluginChoice> = self
            .plugin_ui_descriptors
            .iter()
            .filter(|descriptor| descriptor.load_error.is_none())
            .map(|descriptor| PluginChoice {
                name: descriptor.name.clone(),
                phase: descriptor.phase_label,
                selected: descriptor.enabled,
            })
            .collect();
        let (input, timeline) = if self.mode == AppMode::Replaying {
            let path = self.replay_path.as_ref().map(PathBuf::from);
            let timeline = self.replay_file_info.as_ref().map(|info| {
                let first = info.first_timestamp_us;
                (first, first.saturating_add(info.total_duration_us))
            });
            (path, timeline)
        } else {
            // What was just recorded is the likely subject.
            let recorded = self.last_recording.as_ref();
            (recorded.map(|report| report.path.clone()), None)
        };
        self.analysis_runs
            .open_dialog(input, timeline, self.acq_time_ms, plugins);
    }

    /// Turn a validated dialog request into a full offline config by
    /// snapshotting the selected plugins' current GUI settings, then start
    /// the background run.
    pub(super) fn start_analysis_run(&mut self, request: AnalysisStartRequest) {
        let mut plugins = BTreeMap::new();
        for descriptor in &self.plugin_ui_descriptors {
            if descriptor.load_error.is_some() {
                continue;
            }
            let selected = request
                .selected_plugins
                .iter()
                .any(|name| name == &descriptor.name);
            let mut settings = BTreeMap::new();
            if selected {
                for section in &descriptor.settings_schema.sections {
                    for item in &section.items {
                        if let Some(value) = descriptor.setting_values.get(&item.key) {
                            if let Some(value) = json_value_to_toml(value) {
                                settings.insert(item.key.clone(), value);
                            }
                        }
                    }
                }
            }
            plugins.insert(
                descriptor.name.clone(),
                OfflinePluginConfig {
                    enabled: Some(selected),
                    settings,
                    ..OfflinePluginConfig::default()
                },
            );
        }
        let config = OfflineAnalysisConfig {
            t_start_us: request.t_start_us,
            t_end_us: request.t_end_us,
            acq_time_us: Some(request.acq_time_us),
            acq_time_ms: None,
            plugins,
        };
        self.analysis_runs.start_run(&request, config);
        self.analysis_notice = Some(format!("Analysis run '{}' started.", request.name));
    }

    pub(super) fn poll_analysis_runs(&mut self) {
        for event in self.analysis_runs.poll() {
            match event {
                AnalysisRunEvent::Finished { id } => {
                    let Some(run) = self.analysis_runs.run(id) else {
                        continue;
                    };
                    let warning_count = match &run.state {
                        AnalysisRunState::Completed { warnings, .. } => warnings.len(),
                        _ => 0,
                    };
                    let completion = if warning_count == 0 {
                        format!("Analysis run '{}' completed.", run.name)
                    } else {
                        format!(
                            "Analysis run '{}' completed with {}. The results were kept.",
                            run.name,
                            crate::statistics::plural(warning_count, "warning")
                        )
                    };
                    self.analysis_notice = Some(completion);
                    let has_results = run.has_results();
                    self.toast_queue.push(
                        if has_results {
                            format!(
                                "Analysis '{}' is finished. Results are in the folder {}",
                                run.name,
                                run.output_dir
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                            )
                        } else {
                            format!(
                                "Analysis '{}' is finished. The plugins produced no results for \
                                 this range.",
                                run.name
                            )
                        },
                        if warning_count == 0 {
                            crate::toast::ToastTone::Success
                        } else {
                            crate::toast::ToastTone::Warn
                        },
                    );
                    // Only take over the workspace when nothing is actively
                    // streaming into it; otherwise the next live result would
                    // immediately replace the run's results again.
                    let playback_active = match self.mode {
                        AppMode::Replaying => !self.replay_paused,
                        AppMode::Idle => false,
                        _ => true,
                    };
                    if !playback_active && has_results {
                        self.show_analysis_run_results(id);
                    }
                }
                AnalysisRunEvent::Failed { id, error } => {
                    let name = self
                        .analysis_runs
                        .run(id)
                        .map(|run| run.name.clone())
                        .unwrap_or_else(|| "analysis".to_owned());
                    let message = format!("Analysis '{name}' failed: {error}");
                    crate::diagnostics::error(&message);
                    self.analysis_notice = Some(message.clone());
                    self.toast_queue
                        .push(message, crate::toast::ToastTone::Error);
                }
            }
        }
    }

    /// Publish a finished run's host-view snapshots to the workspace. Pauses
    /// replay first so the next live result does not overwrite them.
    pub(super) fn show_analysis_run_results(&mut self, id: u64) {
        let Some(run) = self.analysis_runs.run(id) else {
            return;
        };
        let AnalysisRunState::Completed {
            host_snapshots,
            warnings,
            ..
        } = &run.state
        else {
            return;
        };
        let snapshots = host_snapshots.clone();
        let warning_count = warnings.len();
        let name = run.name.clone();
        // Pausing bumps the analysis epoch and clears runtime snapshots, so
        // it must happen before the run's snapshots are published.
        if self.mode == AppMode::Replaying && !self.replay_paused {
            self.set_replay_paused(true);
        }
        self.live_host_snapshots = snapshots;
        self.runtime_snapshot_source = Some(RuntimeSnapshotSource::Run(id));
        self.host_view_registry_dirty = true;
        self.clear_host_view_dataset_cache();
        self.refresh_host_view_registry_if_dirty();
        self.analysis_notice = Some(if warning_count == 0 {
            format!("Showing results of analysis run '{name}'.")
        } else {
            format!(
                "Showing results of analysis run '{name}', finished with {}.",
                crate::statistics::plural(warning_count, "warning")
            )
        });
    }

    /// Draw the Analysis Runs panel and the New Analysis dialog, and apply
    /// the actions they request.
    pub(super) fn handle_analysis_ui(&mut self, ctx: &egui::Context) {
        let viewed_run = match self.runtime_snapshot_source {
            Some(RuntimeSnapshotSource::Run(id)) => Some(id),
            _ => None,
        };
        for action in self.analysis_runs.show_panel(ctx, viewed_run) {
            match action {
                AnalysisPanelAction::NewAnalysis => self.open_analysis_dialog(),
                AnalysisPanelAction::ViewResults(id) => self.show_analysis_run_results(id),
                AnalysisPanelAction::OpenFolder(id) => {
                    if let Some(run) = self.analysis_runs.run(id) {
                        if let Err(err) = open_directory(&run.output_dir) {
                            self.toast_queue.push(err, crate::toast::ToastTone::Error);
                        }
                    }
                }
                AnalysisPanelAction::Remove(id) => {
                    self.analysis_runs.remove_run(id);
                    if viewed_run == Some(id) {
                        self.clear_runtime_snapshots();
                        self.host_view_registry_dirty = true;
                        self.clear_host_view_dataset_cache();
                        self.refresh_host_view_registry_if_dirty();
                    }
                }
            }
        }

        let playhead_us = if self.mode == AppMode::Replaying {
            match (
                self.analysis_runs.dialog.input_path(),
                self.replay_path.as_deref(),
                self.latest_frame.as_ref(),
            ) {
                (Some(input), Some(replay), Some(frame)) if input == Path::new(replay) => {
                    Some(frame.window_end_us)
                }
                _ => None,
            }
        } else {
            None
        };
        let dialog_ctx = AnalysisDialogContext {
            playhead_us,
            run_active: self.analysis_runs.any_running(),
        };
        if let Some(request) = self.analysis_runs.show_dialog(ctx, &dialog_ctx) {
            self.start_analysis_run(request);
        }
        // Keep progress and probe results flowing while nothing else drives
        // repaints (e.g. paused replay with a run executing).
        if self.analysis_runs.any_running() || self.analysis_runs.dialog.open {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Execution context for plugin passes started by this GUI instance.
    ///
    /// `request_effects` is honored only for live-capture execution;
    /// replay and offline passes stay effects-free so a replayed recording
    /// can never re-arm laboratory hardware.
    pub(super) fn plugin_execution_context(&self, request_effects: bool) -> ExecutionContext {
        let mode = if self.mode == AppMode::Replaying {
            ExecutionMode::Replay
        } else {
            ExecutionMode::LiveCapture
        };
        ExecutionContext {
            mode,
            effects_allowed: request_effects && mode == ExecutionMode::LiveCapture,
            session_id: None,
        }
    }

    pub(super) fn run_analysis(&mut self, frame: &PreviewFrame) {
        self.analysis_output = AnalysisOutput::default();
        if self.runtime_plugins_enabled() {
            let epoch = self.current_analysis_epoch();
            let stream_metadata_json = self.cached_stream_metadata_json();
            let sensor_monitoring_json = self.sensor_monitoring_json();
            self.live_analysis_worker.analyze(LiveAnalysisJob {
                epoch,
                frame: frame.clone(),
                execution: self.plugin_execution_context(false),
                stream_metadata_json,
                sensor_monitoring_json,
                persistent_seed: None,
                persistent_updates: std::mem::take(&mut self.pending_persistent_updates),
            });
        }
    }

    pub(super) fn dispatch_live_analysis(&mut self, frame: &PreviewFrame) {
        self.live_analysis_windows_dispatched =
            self.live_analysis_windows_dispatched.saturating_add(1);
        self.analysis_notice = Some(format!(
            "Live plugin output is a preview{} — start an analysis (Analysis \u{25B8} New \
             Analysis…) for exact, gap-free results.",
            live_analysis_coverage_text(
                self.live_analysis_windows_dispatched,
                self.live_analysis_windows_seen,
            )
        ));
        let epoch = self.current_analysis_epoch();
        let stream_metadata_json = self.cached_stream_metadata_json();
        let sensor_monitoring_json = self.sensor_monitoring_json();
        self.live_analysis_worker.analyze(LiveAnalysisJob {
            epoch,
            frame: frame.clone(),
            execution: self.plugin_execution_context(true),
            stream_metadata_json,
            sensor_monitoring_json,
            persistent_seed: None,
            persistent_updates: std::mem::take(&mut self.pending_persistent_updates),
        });
    }

    pub(super) fn rerun_current_analysis_frame(
        &mut self,
        ctx: &egui::Context,
        reason: &str,
    ) -> bool {
        let Some(frame) = self.latest_frame.clone() else {
            self.analysis_notice = Some(format!(
                "{reason} changed. Results appear with the first image."
            ));
            return false;
        };

        // A plugin that was switched on just now needs the events, but the
        // paused image was built without them.
        if self.plugins_need_raw_events()
            && !frame.raw_events_available()
            && self.mode == AppMode::Replaying
            && self.replay_paused
            && !self.replay_has_display_override()
        {
            self.reopen_replay_at_fraction(self.current_replay_fraction(), true);
            return true;
        }

        self.run_analysis(&frame);
        self.analysis_notice = Some(format!(
            "{reason} changed. The results of this image are up to date."
        ));
        ctx.request_repaint();
        true
    }

    pub(super) fn note_analysis_change(&mut self, ctx: &egui::Context, reason: &str) {
        if self.mode == AppMode::Replaying && self.replay_paused {
            self.rerun_current_analysis_frame(ctx, reason);
        } else {
            self.analysis_notice = Some(format!(
                "{reason} changed. Results update with the next image."
            ));
            self.host_view_registry_dirty = true;
            self.mark_host_view_datasets_stale();
            ctx.request_repaint();
        }
    }
}
