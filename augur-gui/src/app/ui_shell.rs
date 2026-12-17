use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use augur_core::{analysis::AnalysisOutput, config::CameraConfig, pipeline::PipelineController};
use augur_plugin_api::{ActionScopePayload, PluginDiscontinuity};

use crate::{
    export_dialog::ExportDialogAction,
    host_views::{HostViewProviderKey, ResolvedHostView},
    inspection_3d::{
        draw_investigation_3d, draw_investigation_3d_canvas, Investigation3dViewInput,
        INVESTIGATION_3D_FOOTER_HEIGHT,
    },
    investigation::InvestigationLayout,
    plugin_settings_ui::{render_plugin_settings, PluginSettingAction},
    profile_store::ProfileStore,
    python_ingress::PythonIngressStatus,
    settings::draw_settings,
    viewer_widget::{
        draw_replay_transport, draw_text_placeholder, draw_viewer, draw_viewer_bottom_chrome,
        draw_viewer_canvas, draw_viewer_top_chrome, replay_speed_matches,
        viewer_bottom_chrome_reserve, AppMode, PreviewTool, ViewerInput, ViewerOutput,
        REPLAY_SPEED_OPTIONS,
    },
};

use super::{
    capture_replay::{pipeline_stream_active, sync_acq_time_atomic},
    host_view_dock::host_view_kind_is_dockable,
    investigation_panel::{
        show_investigation_pane, show_investigation_split, show_investigation_split_in_rect,
    },
    *,
};

impl eframe::App for CameraApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let gui_update_started = Instant::now();
        let ctx = &ui.ctx().clone();
        self.apply_theme_to_ctx(ctx);
        self.poll_replay_open_task();
        self.poll_python_ingress_requests();
        self.poll_tiff_stack_export_task();
        self.poll_analysis_runs();
        self.sync_live_control_execution();
        self.poll_live_control_results();
        self.poll_live_analysis_results();
        self.update_preview_texture(ctx);
        self.preview_renderer
            .collect_gpu_perf(&mut self.preview_perf);
        if self.preview_renderer.histogram_pending() {
            if let Some(frame) = self.latest_frame.clone() {
                self.update_preview_histogram_from_frame(&frame);
            }
        }
        self.poll_pipeline_state();
        // Plugin-initiated recordings finish asynchronously (worker control
        // results + the finalize task), and after StopRecording the app may be
        // Idle with nothing scheduling repaints — without this, the receipts
        // sit unpolled until the next mouse move and the recording looks hung.
        if self.plugin_recording_session.is_some() || self.plugin_recording_finalize_task.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.refresh_host_view_registry_if_dirty();

        let mode = self.mode;
        let settings_locked = self.settings_are_locked();
        let camera_configuration_workflow_active = self.camera_configuration_workflow_active();
        let mut analysis_toggle_changed = false;
        let mut analysis_parameter_changed = false;
        let mut plugin_scan_requested = false;
        let mut open_plugins_dir_requested = false;
        egui::Panel::top("toolbar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                // ── Brand ─────────────────────────────────────────────────────
                let palette = crate::theme::palette_for_visuals(ui.visuals());
                if let Some(handle) = &self.brand_logo {
                    let size = egui::vec2(22.0, 22.0);
                    ui.add(egui::Image::new((handle.id(), size)).fit_to_exact_size(size));
                }
                ui.label(
                    egui::RichText::new("AugurRS")
                        .strong()
                        .size(14.0)
                        .color(palette.ink),
                );
                ui.add(egui::Separator::default().vertical().spacing(crate::theme::sp::SP_2));

                // ── File ──────────────────────────────────────────────────────
                ui.menu_button("File", |ui| {
                    if mode == AppMode::Replaying {
                        if let Some(path) = &self.replay_path {
                            let fname = PathBuf::from(path)
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.clone());
                            ui.add_enabled(
                                false,
                                egui::Label::new(
                                    egui::RichText::new(format!("Replaying: {fname}")).weak(),
                                ),
                            );
                        }
                        if ui
                            .add_enabled(
                                self.replay_file_info.is_some()
                                    && self.replay_path.is_some()
                                    && self.export_task.is_none(),
                                egui::Button::new("Export TIFF Stack…"),
                            )
                            .clicked()
                        {
                            self.open_tiff_stack_export_dialog();
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Close Replay").clicked() {
                            self.stop_pipeline();
                            ui.close();
                        }
                        ui.separator();
                    } else {
                        let output_enabled = mode != AppMode::Recording;
                        ui.horizontal(|ui| {
                            ui.label("Output:");
                            ui.add_enabled(
                                output_enabled,
                                egui::TextEdit::singleline(&mut self.output_path)
                                    .desired_width(180.0),
                            );
                            if ui
                                .add_enabled(output_enabled, egui::Button::new("Browse…"))
                                .clicked()
                            {
                                self.choose_output_path();
                                ui.close();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.add_enabled(
                                output_enabled,
                                egui::Checkbox::new(
                                    &mut self.always_timestamp,
                                    "Always add timestamp",
                                ),
                            );
                        });
                        ui.separator();
                        if ui
                            .add_enabled(
                                mode == AppMode::Idle,
                                egui::Button::new("Open Replay…").shortcut_text("\u{2318}O"),
                            )
                            .clicked()
                        {
                            self.open_replay_file();
                            ui.close();
                        }
                        ui.separator();
                    }
                    if ui
                        .add_enabled(
                            mode != AppMode::Replaying,
                            egui::Button::new("Save Config…"),
                        )
                        .clicked()
                    {
                        self.sync_config_global_from_runtime();
                        if let Some(path) = rfd::FileDialog::new()
                            .set_file_name("augur.toml")
                            .add_filter("TOML", &["toml"])
                            .save_file()
                        {
                            if let Err(e) = self.config.save_to_path(&path) {
                                let msg = format!("save config failed: {e}");
                                self.last_error = Some(msg.clone());
                                self.toast_queue.push(msg, crate::toast::ToastTone::Error);
                            } else {
                                self.toast_queue.push(
                                    format!("Config saved to {}", path.display()),
                                    crate::toast::ToastTone::Success,
                                );
                            }
                        }
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            mode != AppMode::Recording
                                && mode != AppMode::Replaying
                                && !settings_locked,
                            egui::Button::new("Load Config…"),
                        )
                        .clicked()
                    {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("TOML", &["toml"])
                            .pick_file()
                        {
                            match CameraConfig::load_from_path(&path) {
                                Ok(cfg) => {
                                    let mask_file = cfg
                                        .pixel_mask
                                        .mask_file
                                        .as_ref()
                                        .map(|p| p.display().to_string())
                                        .unwrap_or_default();
                                    self.config = cfg;
                                    let global = self.config.global.clone();
                                    self.apply_global_config(&global);
                                    self.mask_file = mask_file;
                                    // Loading a file changes what the panel
                                    // shows, never what the sensor runs. With a
                                    // pipeline up, the two have just diverged,
                                    // so the panel must stay dirty until the
                                    // user pushes the values across.
                                    let camera_running = self.controller.is_some();
                                    self.config_dirty = camera_running;
                                    self.acq_dirty = camera_running;
                                    self.last_error = None;
                                    let message = if camera_running {
                                        format!(
                                            "Config loaded from {} — click Apply Settings to \
                                             send it to the running camera.",
                                            path.display()
                                        )
                                    } else {
                                        format!("Config loaded from {}", path.display())
                                    };
                                    self.toast_queue.push(
                                        message,
                                        if camera_running {
                                            crate::toast::ToastTone::Warn
                                        } else {
                                            crate::toast::ToastTone::Success
                                        },
                                    );
                                }
                                Err(e) => {
                                    let msg = format!("load config failed: {e}");
                                    self.last_error = Some(msg.clone());
                                    self.toast_queue.push(msg, crate::toast::ToastTone::Error);
                                }
                            }
                        }
                        ui.close();
                    }
                    ui.separator();
                    ui.menu_button("Named Profiles", |ui| {
                        ui.label("Profile name");
                        ui.text_edit_singleline(&mut self.profile_name);
                        if ui
                            .add_enabled(
                                mode != AppMode::Replaying && !self.profile_name.trim().is_empty(),
                                egui::Button::new("Save / update current"),
                            )
                            .clicked()
                        {
                            self.sync_config_global_from_runtime();
                            let name = self.profile_name.trim().to_owned();
                            match ProfileStore::in_app_config_dir().and_then(|store| {
                                store.save_with_device(
                                    &name,
                                    &self.config,
                                    self.active_driver_id.as_deref(),
                                    self.camera_info.as_ref().map(|info| info.model.as_str()),
                                    true,
                                )
                            }) {
                                Ok(loaded) => self.toast_queue.push(
                                    format!(
                                        "Profile '{}' saved as revision {}",
                                        loaded.identity.name, loaded.identity.revision
                                    ),
                                    crate::toast::ToastTone::Success,
                                ),
                                Err(error) => {
                                    self.last_error = Some(error.clone());
                                    self.toast_queue
                                        .push(error, crate::toast::ToastTone::Error);
                                }
                            }
                        }
                        ui.separator();
                        match ProfileStore::in_app_config_dir().and_then(|store| store.list()) {
                            Ok(entries) if entries.is_empty() => {
                                ui.weak("No saved profiles");
                            }
                            Ok(entries) => {
                                for entry in entries {
                                    ui.horizontal(|ui| {
                                        let mut button = ui.add_enabled(
                                            mode != AppMode::Recording
                                                && mode != AppMode::Replaying
                                                && !settings_locked,
                                            egui::Button::new(format!(
                                                "{} (r{})",
                                                entry.name, entry.revision
                                            )),
                                        );
                                        let provenance_parts: Vec<String> = [
                                            entry
                                                .driver_id
                                                .as_deref()
                                                .map(|d| format!("Driver: {d}")),
                                            entry
                                                .sensor_model
                                                .as_deref()
                                                .map(|s| format!("Sensor: {s}")),
                                        ]
                                        .into_iter()
                                        .flatten()
                                        .collect();
                                        if !provenance_parts.is_empty() {
                                            button =
                                                button.on_hover_text(provenance_parts.join(" · "));
                                        }
                                        if button.clicked() {
                                            match ProfileStore::in_app_config_dir()
                                                .and_then(|store| store.load(&entry.name))
                                            {
                                                Ok(loaded) => {
                                                    let driver_mismatch_note = match (
                                                        loaded.profile.driver_id.as_deref(),
                                                        self.active_driver_id.as_deref(),
                                                    ) {
                                                        (Some(saved_driver), Some(active_driver))
                                                            if saved_driver != active_driver =>
                                                        {
                                                            Some(format!(
                                                                "saved for driver '{saved_driver}', active '{active_driver}'"
                                                            ))
                                                        }
                                                        _ => None,
                                                    };
                                                    self.config = loaded.profile.camera;
                                                    let global = self.config.global.clone();
                                                    self.apply_global_config(&global);
                                                    self.mask_file = self
                                                        .config
                                                        .pixel_mask
                                                        .mask_file
                                                        .as_ref()
                                                        .map(|path| path.display().to_string())
                                                        .unwrap_or_default();
                                                    let running = self.controller.is_some();
                                                    self.config_dirty = running;
                                                    self.acq_dirty = running;
                                                    self.profile_name = entry.name.clone();
                                                    let mut msg = format!(
                                                        "Profile '{}' loaded",
                                                        entry.name
                                                    );
                                                    if let Some(note) = &driver_mismatch_note {
                                                        msg.push_str(&format!(" ({note})"));
                                                    }
                                                    if running {
                                                        msg.push_str(" — click Apply Settings");
                                                    }
                                                    self.toast_queue.push(
                                                        msg,
                                                        if running || driver_mismatch_note.is_some()
                                                        {
                                                            crate::toast::ToastTone::Warn
                                                        } else {
                                                            crate::toast::ToastTone::Success
                                                        },
                                                    );
                                                }
                                                Err(error) => {
                                                    self.last_error = Some(error.clone());
                                                    self.toast_queue.push(
                                                        error,
                                                        crate::toast::ToastTone::Error,
                                                    );
                                                }
                                            }
                                        }
                                        if ui.small_button("Delete").clicked() {
                                            match ProfileStore::in_app_config_dir()
                                                .and_then(|store| store.delete(&entry.name))
                                            {
                                                Ok(()) => self.toast_queue.push(
                                                    format!("Profile '{}' deleted", entry.name),
                                                    crate::toast::ToastTone::Info,
                                                ),
                                                Err(error) => {
                                                    self.last_error = Some(error.clone());
                                                    self.toast_queue.push(
                                                        error,
                                                        crate::toast::ToastTone::Error,
                                                    );
                                                }
                                            }
                                        }
                                    });
                                }
                            }
                            Err(error) => {
                                ui.colored_label(ui.visuals().error_fg_color, error);
                            }
                        }
                    });
                });

                // ── Analysis ──────────────────────────────────────────────────
                // Deterministic analysis runs and the live-preview toggles are
                // two different things, but they are both "analysis" to the
                // user — one menu, two labelled groups, so the menu bar never
                // shows the same word twice.
                let has_runtime_plugins = self
                    .plugin_ui_descriptors
                    .iter()
                    .any(|descriptor| descriptor.load_error.is_none());
                ui.menu_button("Analysis", |ui| {
                    if ui
                        .add_enabled(
                            mode != AppMode::Recording,
                            egui::Button::new("New Analysis…"),
                        )
                        .clicked()
                    {
                        self.open_analysis_dialog();
                        ui.close();
                    }
                    let runs_label = if self.analysis_runs.runs().is_empty() {
                        "Analysis Runs".to_owned()
                    } else {
                        format!("Analysis Runs ({})", self.analysis_runs.runs().len())
                    };
                    if ui.button(runs_label).clicked() {
                        self.analysis_runs.panel_open = true;
                        ui.close();
                    }
                    if self.analysis_runs.any_running() {
                        ui.separator();
                        ui.add_enabled(
                            false,
                            egui::Label::new(
                                egui::RichText::new("An analysis is running…").weak(),
                            ),
                        );
                    }

                    if self.hotpixel_detection.enabled() || has_runtime_plugins {
                        ui.separator();
                        crate::theme::section_subhead(ui, "Live analysis");
                        let mut hotpixel_enabled = self.hotpixel_detection.enabled();
                        if ui
                            .checkbox(&mut hotpixel_enabled, "Hotpixel Detection")
                            .changed()
                        {
                            self.hotpixel_detection.set_enabled(hotpixel_enabled);
                            analysis_toggle_changed = true;
                        }
                        let plugin_toggles: Vec<(usize, String, bool)> = self
                            .plugin_ui_descriptors
                            .iter()
                            .enumerate()
                            .filter(|(_, descriptor)| descriptor.load_error.is_none())
                            .map(|(index, descriptor)| {
                                (index, descriptor.name.clone(), descriptor.enabled)
                            })
                            .collect();
                        let mut toggled_plugin = None;
                        for (index, name, mut enabled) in plugin_toggles {
                            if ui
                                .add_enabled(
                                    !camera_configuration_workflow_active,
                                    egui::Checkbox::new(&mut enabled, name),
                                )
                                .changed()
                            {
                                toggled_plugin = Some((index, enabled));
                            }
                        }
                        if let Some((index, enabled)) = toggled_plugin {
                            self.set_plugin_enabled(index, enabled);
                            analysis_toggle_changed = true;
                        }
                    }
                });

                // ── Camera ────────────────────────────────────────────────────
                let camera_drivers: Vec<(String, String, bool)> = self
                    .camera_registry
                    .drivers()
                    .iter()
                    .map(|driver| {
                        (
                            driver.driver_id().to_owned(),
                            driver.display_name().to_owned(),
                            driver.is_virtual(),
                        )
                    })
                    .collect();
                ui.menu_button("Camera", |ui| {
                    if ui
                        .add_enabled(mode == AppMode::Idle, egui::Button::new("Probe Camera"))
                        .clicked()
                    {
                        self.probe_camera();
                        ui.close();
                    }
                    ui.separator();
                    for virtual_group in [false, true] {
                        if !camera_drivers
                            .iter()
                            .any(|(_, _, is_virtual)| *is_virtual == virtual_group)
                        {
                            continue;
                        }
                        if virtual_group {
                            ui.separator();
                            ui.label("Virtual / plugin sources");
                        } else {
                            ui.label("Hardware drivers");
                        }
                        for (driver_id, display_name, _) in camera_drivers
                            .iter()
                            .filter(|(_, _, is_virtual)| *is_virtual == virtual_group)
                        {
                            let active = self.active_driver_id.as_deref() == Some(driver_id);
                            let indicator = if active { "✓ " } else { "" };
                            if ui
                                .add_enabled(
                                    mode == AppMode::Idle,
                                    egui::Button::new(format!(
                                        "{indicator}{display_name} ({driver_id})"
                                    )),
                                )
                                .clicked()
                            {
                                self.probe_camera_driver(Some(driver_id));
                                ui.close();
                            }
                        }
                    }
                    ui.separator();
                    if ui
                        .add_enabled(
                            mode == AppMode::Idle
                                && self.camera_info.is_some()
                                && !camera_configuration_workflow_active,
                            egui::Button::new("Preview").shortcut_text("\u{2318}P"),
                        )
                        .clicked()
                    {
                        self.start_preview();
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            (mode == AppMode::Idle || mode == AppMode::Previewing)
                                && self.camera_info.is_some()
                                && !camera_configuration_workflow_active,
                            egui::Button::new("Record").shortcut_text("\u{2318}R"),
                        )
                        .clicked()
                    {
                        self.start_recording();
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            mode != AppMode::Idle
                                && (mode == AppMode::Recording
                                    || !camera_configuration_workflow_active),
                            egui::Button::new("Stop").shortcut_text("\u{2318}."),
                        )
                        .clicked()
                    {
                        self.stop_pipeline();
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            (mode == AppMode::Previewing || mode == AppMode::Recording)
                                && !settings_locked,
                            crate::theme::primary_button("Apply Settings"),
                        )
                        .clicked()
                    {
                        self.apply_runtime_changes();
                        ui.close();
                    }
                    if mode == AppMode::Replaying {
                        ui.separator();
                        let play_pause_label = if self.replay_paused { "Play" } else { "Pause" };
                        if ui
                            .add_enabled(!self.replay_finished, egui::Button::new(play_pause_label))
                            .clicked()
                        {
                            self.set_replay_paused(!self.replay_paused);
                            ui.close();
                        }
                        if ui.button("Restart").clicked() {
                            self.restart_replay();
                            ui.close();
                        }
                        ui.separator();
                        ui.label("Speed:");
                        for (speed, label) in REPLAY_SPEED_OPTIONS {
                            if ui
                                .selectable_label(
                                    replay_speed_matches(self.replay_speed, speed),
                                    label,
                                )
                                .clicked()
                            {
                                self.set_replay_speed(speed);
                            }
                        }
                    }
                });

                // ── Settings ────────────────────────────────────────────────
                ui.menu_button("Settings", |ui| {
                    const PIXEL_SCALE_TOOLTIP: &str = "Physical size of one sensor pixel in nanometers. Defaults to the connected camera's reported pixel pitch when known. Shared with plugins for coordinate conversion and used by the ruler/scale bar. Set this to the calibrated physical scale of your optical setup when measuring real-world distances.";
                    const SENSOR_DIMENSIONS_TOOLTIP: &str = "Sensor pixel dimensions. Must match the connected camera or replay source. Seeded from the active camera driver's reported geometry. Used for ROI validation and plugin coordinate systems. Only editable when idle.";
                    const ACQ_TIME_TOOLTIP: &str = "Duration of each preview frame's accumulation window. Lower values give finer temporal resolution but fewer events per frame. Higher values integrate more events for a brighter preview but reduce temporal detail.";
                    const EVENT_HISTORY_TOOLTIP: &str = "Maximum memory for retained decoded event history. Plugins can access past frames from this buffer. Increase for longer analysis windows; decrease to save RAM.";
                    const PREVIEW_UPDATE_TOOLTIP: &str = "Maximum redraw interval for the 2D preview. Lower values give a smoother display but higher CPU/GPU load. Does not affect recording or replay timing. Default 33 ms is about 30 fps.";
                    const POINT_CLOUD_UPDATE_TOOLTIP: &str = "Maximum redraw interval for the 3D point cloud view. Lower values are smoother but more GPU-intensive. Default 67 ms is about 15 fps.";
                    const DISK_WRITER_BUFFER_TOOLTIP: &str = "Write buffer size for the recording output file. Larger buffers reduce disk I/O pressure during high-bandwidth recordings. Only editable when idle.";
                    const PREVIEW_RENDERER_TOOLTIP: &str = "Developer-facing diagnostics for the active graphics backend and preview timings. For glow versus wgpu, compare the same replay or live workload with matching preview mode, zoom, and window size.";
                    const REQUESTED_RENDERER_TOOLTIP: &str = "The renderer preference requested through AUGUR_RENDERER. In auto mode this is the preferred backend, not necessarily the one that ended up active.";
                    const ACTIVE_APP_RENDERER_TOOLTIP: &str = "The renderer backend currently used by eframe for the app window. This is the high-level GUI backend, for example glow or wgpu.";
                    const ACTIVE_PREVIEW_RENDERER_TOOLTIP: &str = "The renderer currently generating preview textures. On a wgpu app run this can still fall back to the CPU path if the preview shader pipeline fails.";
                    const BACKEND_TOOLTIP: &str = "The low-level graphics API backend selected by wgpu, such as Metal, Vulkan, D3D12, or the OpenGL compatibility path.";
                    const ADAPTER_TOOLTIP: &str = "The GPU adapter string reported by wgpu for the active device and driver.";
                    const PERF_STAGE_TOOLTIP: &str = "Rolling timings for the accepted preview-frame hot path. Use Frame total as the main glow versus wgpu comparison, then use the rows below it to explain where time goes.";
                    const PERF_LAST_TOOLTIP: &str = "Duration of the most recent sample for this stage in milliseconds.";
                    const PERF_AVG_TOOLTIP: &str = "Rolling arithmetic mean for this stage since app start or the last timing reset.";
                    const PERF_MAX_TOOLTIP: &str = "Slowest observed sample for this stage since app start or the last timing reset.";
                    const FRAME_TOTAL_TOOLTIP: &str = "Primary apples-to-apples comparison metric for glow versus wgpu. This measures the end-to-end CPU-side work for one accepted preview frame after throttling has allowed it through, including analysis, optional derived work, bridge send, and preview rendering when the 2D viewer is active.";
                    const DEQUEUE_TOOLTIP: &str = "Time spent draining pending preview frames and keeping only the newest one. Useful for backlog diagnosis, but not the main glow versus wgpu comparison metric because queue pressure can vary with workload.";
                    const ANALYSIS_TOOLTIP: &str = "Time spent in host-side frame analysis, including built-in analysis and enabled plugin processing.";
                    const HISTOGRAM_TOOLTIP: &str = "Time spent computing the preview histogram when auto-contrast or the histogram window requires it.";
                    const LINE_PROFILE_TOOLTIP: &str = "Time spent recomputing the ON/OFF line profile for the active measurement line.";
                    const CPU_FALLBACK_RENDER_TOOLTIP: &str = "CPU time to convert prepared preview payloads into an egui ColorImage. This is specific to the glow path and CPU fallback path, so treat it as a supporting diagnostic rather than the cross-backend headline number.";
                    const UPLOAD_SUBMIT_TOOLTIP: &str = "CPU-side time to stage preview image or payload data and submit render work to the active backend. This does not wait for GPU completion, so it is useful for pipeline breakdowns but not as the main renderer A/B metric.";
                    const RESET_PREVIEW_TIMINGS_TOOLTIP: &str = "Clear the rolling preview timing history so the next samples reflect the current replay, mode, zoom, and window size.";
                    let mut global_settings_changed = false;

                    ui.menu_button("Acquisition time…", |ui| {
                        ui.label("Acquisition time [ms]")
                            .on_hover_text(ACQ_TIME_TOOLTIP);
                        let acq_time_locked = camera_configuration_workflow_active
                            || (mode == AppMode::Recording && settings_locked);
                        let response = ui
                            .add_enabled(
                                !acq_time_locked,
                                egui::Slider::new(&mut self.acq_time_ms, 1..=1000),
                            )
                            .on_hover_text(ACQ_TIME_TOOLTIP);
                        if response.changed() {
                            global_settings_changed = true;
                            // The acquisition window is a host-side preview
                            // parameter, not a sensor setting: apply it to the
                            // running pipeline immediately instead of waiting
                            // for Apply Settings, which replay mode locks out.
                            if let Some(ctrl) = &self.controller {
                                sync_acq_time_atomic(&ctrl.acq_time_us, self.acq_time_ms);
                                self.acq_dirty = false;
                            } else {
                                self.acq_dirty = true;
                            }
                            if self.mode == AppMode::Replaying && self.replay_paused {
                                self.replay_acq_reopen_pending = true;
                            }
                        }
                        // A paused replay frame was built with the old window;
                        // rebuild it at the same position once the slider
                        // interaction ends.
                        if self.replay_acq_reopen_pending
                            && (response.drag_stopped() || response.lost_focus())
                        {
                            self.replay_acq_reopen_pending = false;
                            if self.mode == AppMode::Replaying && self.replay_paused {
                                self.reopen_replay_at_fraction(
                                    self.current_replay_fraction(),
                                    true,
                                );
                            }
                        }
                    });

                    let pixel_scale_label = if self.pixel_scale_calibrated {
                        "Pixel scale (nm/px)\u{2026}".to_owned()
                    } else {
                        "Pixel scale (nm/px) \u{2014} uncalibrated\u{2026}".to_owned()
                    };
                    ui.menu_button(pixel_scale_label, |ui| {
                        ui.label("Physical pixel scale")
                            .on_hover_text(PIXEL_SCALE_TOOLTIP);
                        let response = ui
                            .add_enabled(
                                !camera_configuration_workflow_active,
                                egui::DragValue::new(&mut self.nm_per_pixel)
                                    .speed(1.0)
                                    .range(0.1..=1_000_000_000.0),
                            )
                            .on_hover_text(PIXEL_SCALE_TOOLTIP);
                        if response.changed() {
                            global_settings_changed = true;
                        }
                        // Physical length readouts come from this scale. The
                        // default is the bare sensor pitch, which only matches
                        // unmagnified/direct sensor coordinates, so readouts
                        // stay marked until calibrated for the active setup.
                        if ui
                            .add_enabled(
                                !camera_configuration_workflow_active,
                                egui::Checkbox::new(
                                    &mut self.pixel_scale_calibrated,
                                    "Calibrated for this setup",
                                ),
                            )
                            .on_hover_text(
                                "Tick this once the value above reflects your calibrated physical \
                                 pixel scale. Until then, the scale bar, ruler, and line profile \
                                 mark their physical length readings as uncalibrated.",
                            )
                            .changed()
                        {
                            global_settings_changed = true;
                        }
                        if !self.pixel_scale_calibrated {
                            ui.small(crate::viewer_tools::UNCALIBRATED_TOOLTIP);
                        }
                    });

                    ui.menu_button("Sensor geometry…", |ui| {
                        ui.label("Sensor dimensions")
                            .on_hover_text(SENSOR_DIMENSIONS_TOOLTIP);
                        ui.horizontal(|ui| {
                            let width_response = ui
                                .add_enabled(
                                    mode == AppMode::Idle
                                        && !camera_configuration_workflow_active,
                                    egui::DragValue::new(&mut self.sensor_width)
                                        .prefix("w ")
                                        .range(1..=u16::MAX),
                                )
                                .on_hover_text(SENSOR_DIMENSIONS_TOOLTIP);
                            if width_response.changed() {
                                global_settings_changed = true;
                            }
                            let height_response = ui
                                .add_enabled(
                                    mode == AppMode::Idle
                                        && !camera_configuration_workflow_active,
                                    egui::DragValue::new(&mut self.sensor_height)
                                        .prefix("h ")
                                        .range(1..=u16::MAX),
                                )
                                .on_hover_text(SENSOR_DIMENSIONS_TOOLTIP);
                            if height_response.changed() {
                                global_settings_changed = true;
                            }
                        });
                    });

                    ui.menu_button("EventStore budget…", |ui| {
                        let mut event_store_budget_mb = self.event_store_budget_mib();
                        ui.label("Budget [MB]").on_hover_text(EVENT_HISTORY_TOOLTIP);
                        let event_store_response = ui
                            .add_enabled(
                                !camera_configuration_workflow_active,
                                egui::Slider::new(&mut event_store_budget_mb, 1..=1024),
                            )
                            .on_hover_text(EVENT_HISTORY_TOOLTIP);
                        if event_store_response.changed() {
                            let budget_bytes = mib_to_bytes(event_store_budget_mb);
                            self.event_store_budget_bytes = budget_bytes;
                            self.live_analysis_worker.set_memory_budget(budget_bytes);
                            global_settings_changed = true;
                        }
                        ui.small(format!(
                            "Retained {:.1} MiB across {} frame(s).",
                            self.event_store_usage_bytes as f32 / EVENT_STORE_MEBIBYTE as f32,
                            self.event_store_frame_count
                        ));
                    });

                    ui.separator();
                    crate::theme::collapse(ui, "settings_menu_advanced", "Advanced", false, None, |ui| {
                        ui.horizontal(|ui| {
                            let mut preview_hz = interval_ms_to_hz(self.preview_interval_ms);
                            ui.label("Preview update [Hz]")
                                .on_hover_text(PREVIEW_UPDATE_TOOLTIP);
                            let response = ui
                                .add_enabled(
                                    !camera_configuration_workflow_active,
                                    egui::DragValue::new(&mut preview_hz)
                                        .range(5.0..=100.0)
                                        .speed(0.5),
                                )
                                .on_hover_text(PREVIEW_UPDATE_TOOLTIP);
                            if response.changed() {
                                self.preview_interval_ms =
                                    hz_to_interval_ms(preview_hz, 5.0..=100.0);
                                global_settings_changed = true;
                            }
                        });
                        if mode == AppMode::Replaying {
                            ui.small(format!(
                                "Effective display rate: {:.1} Hz (auto from speed × acq time).",
                                interval_ms_to_hz(self.effective_preview_interval_ms())
                            ));
                        }
                        ui.horizontal(|ui| {
                            let mut point_cloud_hz = interval_ms_to_hz(self.point_cloud_interval_ms);
                            ui.label("Point cloud update [Hz]")
                                .on_hover_text(POINT_CLOUD_UPDATE_TOOLTIP);
                            let response = ui
                                .add_enabled(
                                    !camera_configuration_workflow_active,
                                    egui::DragValue::new(&mut point_cloud_hz)
                                        .range(2.0..=50.0)
                                        .speed(0.5),
                                )
                                .on_hover_text(POINT_CLOUD_UPDATE_TOOLTIP);
                            if response.changed() {
                                self.point_cloud_interval_ms =
                                    hz_to_interval_ms(point_cloud_hz, 2.0..=50.0);
                                global_settings_changed = true;
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Disk writer buffer [MB]")
                                .on_hover_text(DISK_WRITER_BUFFER_TOOLTIP);
                            let response = ui
                                .add_enabled(
                                    mode == AppMode::Idle
                                        && !camera_configuration_workflow_active,
                                    egui::DragValue::new(&mut self.disk_writer_buffer_mib)
                                        .range(1..=64),
                                )
                                .on_hover_text(DISK_WRITER_BUFFER_TOOLTIP);
                            if response.changed() {
                                global_settings_changed = true;
                            }
                        });

                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.label("Preview renderer")
                                .on_hover_text(PREVIEW_RENDERER_TOOLTIP);
                            if ui
                                .small_button("Reset timings")
                                .on_hover_text(RESET_PREVIEW_TIMINGS_TOOLTIP)
                                .clicked()
                            {
                                self.preview_perf.reset();
                            }
                        });
                        let gpu_timing_supported = self.preview_renderer.gpu_timing_supported();
                        if ui.add_enabled(gpu_timing_supported, egui::Checkbox::new(&mut self.gpu_timing_enabled, "Measure GPU render pass"))
                            .on_hover_text("Optional asynchronous pass-boundary timestamps. Adds query and readback work while enabled.")
                            .changed() {
                            self.preview_renderer.set_gpu_timing_enabled(self.gpu_timing_enabled);
                        }
                        if !gpu_timing_supported { ui.weak("GPU timestamps unavailable on this device."); }
                        egui::Grid::new("preview_renderer_info_grid")
                            .num_columns(2)
                            .spacing([10.0, 4.0])
                            .show(ui, |ui| {
                                ui.small("Requested renderer")
                                    .on_hover_text(REQUESTED_RENDERER_TOOLTIP);
                                ui.monospace(self.renderer_info.requested.label());
                                ui.end_row();

                                ui.small("App renderer")
                                    .on_hover_text(ACTIVE_APP_RENDERER_TOOLTIP);
                                ui.monospace(&self.renderer_info.active_renderer);
                                ui.end_row();

                                ui.small("Preview renderer")
                                    .on_hover_text(ACTIVE_PREVIEW_RENDERER_TOOLTIP);
                                ui.monospace(self.preview_renderer.label());
                                ui.end_row();

                                ui.small("Backend").on_hover_text(BACKEND_TOOLTIP);
                                ui.monospace(&self.renderer_info.backend);
                                ui.end_row();

                                ui.small("Adapter").on_hover_text(ADAPTER_TOOLTIP);
                                ui.monospace(&self.renderer_info.adapter);
                                ui.end_row();
                            });
                        if let Some(notice) = &self.preview_renderer_notice {
                            ui.colored_label(ui.visuals().warn_fg_color, notice);
                        }

                        let perf = self.preview_perf.snapshot();
                        egui::Grid::new("preview_perf_grid")
                            .num_columns(6)
                            .spacing([10.0, 4.0])
                            .show(ui, |ui| {
                                ui.strong("Stage").on_hover_text(PERF_STAGE_TOOLTIP);
                                ui.strong("Last [ms]").on_hover_text(PERF_LAST_TOOLTIP);
                                ui.strong("Avg [ms]").on_hover_text(PERF_AVG_TOOLTIP);
                                ui.strong("Max [ms]").on_hover_text(PERF_MAX_TOOLTIP);
                                ui.strong("p95 [ms]").on_hover_text("Nearest rank over the last 512 samples.");
                                ui.strong("p99 [ms]").on_hover_text("Nearest rank over the last 512 samples.");
                                ui.end_row();
                                draw_preview_perf_row(ui, "GPU render pass", "Completed GPU render-pass timestamps, when supported. Excludes event accumulation, texture staging, UI rendering and presentation.", perf.gpu_render_pass);
                                draw_preview_perf_row(ui, "GUI update", "Complete root UI update, including 3D, panels, and update servicing. CPU duration only.", perf.gui_update);
                                draw_preview_perf_row(ui, "Frame input age", "Age from producer publication to GUI acceptance. Includes queue and throttle delay; sampled once per accepted frame.", perf.frame_input_age);
                                draw_preview_perf_row(ui, "Latest frame age", "Age since producer publication at each GUI update. Includes paused time; excludes sensor acquisition and presentation latency.", perf.frame_age);
                                draw_preview_perf_row(
                                    ui,
                                    "Frame total",
                                    FRAME_TOTAL_TOOLTIP,
                                    perf.frame_total,
                                );
                                draw_preview_perf_row(
                                    ui,
                                    "Dequeue",
                                    DEQUEUE_TOOLTIP,
                                    perf.dequeue,
                                );
                                draw_preview_perf_row(
                                    ui,
                                    "Analysis",
                                    ANALYSIS_TOOLTIP,
                                    perf.analysis,
                                );
                                draw_preview_perf_row(
                                    ui,
                                    "Histogram",
                                    HISTOGRAM_TOOLTIP,
                                    perf.histogram,
                                );
                                draw_preview_perf_row(
                                    ui,
                                    "Line profile",
                                    LINE_PROFILE_TOOLTIP,
                                    perf.line_profile,
                                );
                                draw_preview_perf_row(
                                    ui,
                                    "CPU fallback render",
                                    CPU_FALLBACK_RENDER_TOOLTIP,
                                    perf.cpu_fallback_render,
                                );
                                draw_preview_perf_row(
                                    ui,
                                    "Texture stage/submit",
                                    UPLOAD_SUBMIT_TOOLTIP,
                                    perf.upload_submit,
                                );
                            });
                    });

                    if global_settings_changed {
                        self.sync_config_global_from_runtime();
                        self.notify_live_discontinuity(PluginDiscontinuity::SettingsChanged);
                    }
                });

                // ── View ──────────────────────────────────────────────────────
                ui.menu_button("View", |ui| {
                    ui.checkbox(&mut self.host_views_frozen_all, "Freeze live views")
                        .on_hover_text(
                            "Pin every plugin view's snapshot at once for a consistent \
                             cross-plugin cut. Acquisition keeps running; unchecking \
                             jumps back to live data.",
                        );
                    ui.separator();
                    if ui
                        .add(
                            egui::Button::new(if self.settings_panel_open {
                                "Hide Settings panel"
                            } else {
                                "Show Settings panel"
                            })
                            .shortcut_text("\u{2318}["),
                        )
                        .clicked()
                    {
                        self.settings_panel_open = !self.settings_panel_open;
                        ui.close();
                    }
                    if ui
                        .add(
                            egui::Button::new(if self.analysis_panel_open {
                                "Hide Analysis panel"
                            } else {
                                "Show Analysis panel"
                            })
                            .shortcut_text("\u{2318}]"),
                        )
                        .clicked()
                    {
                        self.analysis_panel_open = !self.analysis_panel_open;
                        ui.close();
                    }
                    let mut scale_bar_show =
                        self.with_active_viewer(|viewer| viewer.scale_bar_settings.show);
                    if ui.checkbox(&mut scale_bar_show, "Show Scale Bar").changed() {
                        self.with_active_viewer_mut(|viewer| {
                            viewer.scale_bar_settings.show = scale_bar_show;
                        });
                    }
                    let mut dark_mode = self.theme_preference.is_dark();
                    if ui
                        .checkbox(&mut dark_mode, "Dark Mode")
                        .on_hover_text("Switch between the light and dark GUI themes.")
                        .changed()
                    {
                        self.set_theme_preference(
                            ctx,
                            UiThemePreference::from_dark_mode(dark_mode),
                        );
                    }
                    ui.separator();
                    let window_views: Vec<ResolvedHostView> =
                        self.host_view_registry
                            .window_views()
                            .filter(|view| host_view_kind_is_dockable(&view.descriptor.kind))
                            .cloned()
                            .collect();
                    for view in window_views {
                        let open = self
                            .host_view_window_open
                            .entry(view.descriptor.id.clone())
                            .or_insert(false);
                        ui.checkbox(open, &view.descriptor.title);
                    }
                    ui.separator();
                    let mut layout = self.active_investigation_layout();
                    let layout_items = [
                        (InvestigationLayout::Preview2dOnly, "2D only", "1"),
                        (InvestigationLayout::Split2d3d, "Split 2D + 3D", "2"),
                        (InvestigationLayout::Inspection3dOnly, "3D only", "3"),
                    ];
                    for (candidate, label, kbd) in layout_items {
                        let enabled = self.investigation_renderer.is_wgpu()
                            || candidate == InvestigationLayout::Preview2dOnly;
                        let response = ui.add_enabled(
                            enabled,
                            egui::RadioButton::new(
                                layout == candidate,
                                format!("{label}        {kbd}"),
                            ),
                        );
                        if response.clicked() {
                            layout = candidate;
                        }
                    }
                    if layout != self.active_investigation_layout() {
                        self.set_active_investigation_layout(ctx, layout);
                    }
                });

                // ── Tools ─────────────────────────────────────────────────────
                ui.menu_button("Tools", |ui| {
                    match self.python_ingress_status() {
                        Some(status) => {
                            ui.label(egui::RichText::new(format!(
                                "Python ingress: {}",
                                status.label()
                            )));
                            if ui.button("Stop Python Ingress").clicked() {
                                self.stop_python_ingress_listener();
                                ui.close();
                            }
                        }
                        None => {
                            if ui.button("Listen for Python Events…").clicked() {
                                self.start_python_ingress_listener(ctx);
                                ui.close();
                            }
                        }
                    }
                });

                // ── Plugins ───────────────────────────────────────────────────
                ui.menu_button("Plugins", |ui| {
                    if ui
                        .button("Plugin Manager…")
                        .clicked()
                    {
                        self.plugins_window_open = !self.plugins_window_open;
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !camera_configuration_workflow_active,
                            egui::Button::new("Scan for New Plugins"),
                        )
                        .clicked()
                    {
                        plugin_scan_requested = true;
                        ui.close();
                    }
                    if ui.button("Open Plugins Folder").clicked() {
                        open_plugins_dir_requested = true;
                        ui.close();
                    }
                });

                // ── Help ──────────────────────────────────────────────────────
                ui.menu_button("Help", |ui| {
                    ui.label(
                        egui::RichText::new(format!("AugurRS {}", env!("CARGO_PKG_VERSION")))
                            .strong(),
                    );
                    ui.separator();
                    self.updates.menu(ui);
                    ui.separator();
                    if ui.button("Documentation").clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(
                            "https://github.com/muthmann/augur-rs#readme",
                        ));
                        ui.close();
                    }
                    if ui.button("Report an issue").clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(
                            "https://github.com/muthmann/augur-rs/issues",
                        ));
                        ui.close();
                    }
                });

                // ── Right-aligned status area ────────────────────────────────
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mode_tone = match mode {
                        AppMode::Idle => crate::theme::Tone::Neutral,
                        AppMode::Previewing => crate::theme::Tone::Info,
                        AppMode::Recording => crate::theme::Tone::Error,
                        AppMode::Replaying => crate::theme::Tone::Success,
                    };
                    let mut tooltip = self.camera_status.clone();
                    if self.config_dirty || self.acq_dirty {
                        let mut dirty = Vec::new();
                        if self.config_dirty {
                            dirty.push("settings");
                        }
                        if self.acq_dirty {
                            dirty.push("acq timing");
                        }
                        tooltip.push_str(&format!("\nApply pending: {}", dirty.join(", ")));
                    }
                    let status_label = self.menubar_status_text();
                    let chip_response = ui
                        .scope(|ui| {
                            if mode == AppMode::Recording {
                                let phase = (ctx.input(|i| i.time) * 0.83).fract();
                                let pulse = if phase < 0.5 { "●" } else { "○" };
                                let pulse = format!("{pulse} {status_label}");
                                crate::theme::chip(ui, &pulse, crate::theme::Tone::Error);
                                ctx.request_repaint_after(std::time::Duration::from_millis(120));
                            } else {
                                crate::theme::chip(
                                    ui,
                                    &format!("● {status_label}"),
                                    mode_tone,
                                );
                            }
                        })
                        .response;
                    if !tooltip.is_empty() {
                        chip_response.on_hover_text(tooltip);
                    }
                    ui.separator();
                    if let Some(status) = self.python_ingress_status() {
                        crate::theme::chip(
                            ui,
                            &format!("Python: {}", status.label()),
                            match status {
                                PythonIngressStatus::Error(_) => crate::theme::Tone::Error,
                                _ => crate::theme::Tone::Info,
                            },
                        );
                        ui.separator();
                    }
                    // Layout pill cluster — single connected segmented control.
                    let mut layout = self.active_investigation_layout();
                    let labels = ["2D", "Split", "3D"];
                    let layouts = [
                        InvestigationLayout::Preview2dOnly,
                        InvestigationLayout::Split2d3d,
                        InvestigationLayout::Inspection3dOnly,
                    ];
                    let selected = layouts.iter().position(|l| *l == layout).unwrap_or(0);
                    let enabled = [
                        true,
                        self.investigation_renderer.is_wgpu(),
                        self.investigation_renderer.is_wgpu(),
                    ];
                    // The keyboard shortcut is taught here, on the control it
                    // drives, rather than as a standing hint in the viewer head.
                    let tooltips = [
                        "2D preview only  (1)",
                        "Split 2D + 3D  (2)",
                        "3D inspection only  (3)",
                    ];
                    if let Some(i) =
                        crate::theme::pill_cluster(ui, &labels, selected, &enabled, &tooltips)
                    {
                        layout = layouts[i];
                        self.set_active_investigation_layout(ctx, layout);
                    }
                });
            });
        });

        if plugin_scan_requested && !self.block_plugin_lifecycle_change_if_needed() {
            self.last_error = None;
            self.reset_analysis();
            self.scan_plugins();
            analysis_toggle_changed = true;
            self.toast_queue
                .push("Scanning plugins directory", crate::toast::ToastTone::Info);
        }

        if open_plugins_dir_requested {
            if let Err(err) = self.open_plugins_dir() {
                self.last_error = Some(err.clone());
                self.toast_queue.push(err, crate::toast::ToastTone::Error);
            }
        }

        if analysis_toggle_changed {
            self.reset_analysis();
        }

        if ctx.input(|input| {
            input.key_pressed(egui::Key::Delete) || input.key_pressed(egui::Key::Backspace)
        }) {
            self.with_active_viewer_mut(|viewer| {
                if let Some(annotation_id) = viewer.annotation_manager.delete_selected() {
                    viewer
                        .workspace
                        .clear_crop_target_if_annotation(annotation_id);
                }
            });
        }

        if settings_locked {
            self.with_active_viewer_mut(|viewer| {
                if viewer.workspace.tool == PreviewTool::SelectRoi {
                    viewer.workspace.clear_selection();
                }
            });
        }

        if self.settings_panel_open {
            egui::Panel::left("settings")
                .exact_size(224.0)
                .resizable(false)
                .show_separator_line(false)
                .show(ui, |ui| {
                    if crate::theme::panel_header(
                        ui,
                        Some(egui_phosphor::regular::SLIDERS_HORIZONTAL),
                        "Camera Settings",
                        Some(crate::theme::PanelToggle {
                            glyph: egui_phosphor::regular::CARET_LEFT,
                            tooltip: "Collapse settings panel",
                        }),
                    ) {
                        self.settings_panel_open = false;
                    }
                    self.draw_capture_controls(ui, mode);
                    ui.add_space(crate::theme::sp::SP_2);

                    // The footer is claimed *before* the scroll area, not
                    // appended after it. `auto_shrink([false, false])` makes the
                    // scroll area take every remaining pixel, which used to push
                    // Apply Settings and the recording lock past the bottom of
                    // the window at 1210x768 — reachable by screen readers,
                    // invisible to everyone else.
                    if mode != AppMode::Replaying {
                        egui::Panel::bottom("settings_footer")
                            .frame(egui::Frame::NONE)
                            .show_separator_line(false)
                            .show(ui, |ui| {
                                ui.separator();
                                if matches!(mode, AppMode::Previewing | AppMode::Recording) {
                                    let dirty = self.config_dirty || self.acq_dirty;
                                    let apply = ui
                                        .add_enabled(
                                            !settings_locked && dirty,
                                            crate::theme::primary_button("Apply Settings"),
                                        )
                                        .on_hover_text(if settings_locked {
                                            "Settings are locked for this recording"
                                        } else if dirty {
                                            "Send the edited settings to the running camera"
                                        } else {
                                            "No local edits to send — the camera already \
                                             runs these settings"
                                        });
                                    if apply.clicked() {
                                        self.apply_runtime_changes();
                                    }
                                }
                                ui.checkbox(
                                    &mut self.lock_settings_while_recording,
                                    "Lock settings while recording",
                                );
                            });
                    }

                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Mode note banner — styled as panel-note.
                            match mode {
                                AppMode::Replaying => {
                                    ui.vertical(|ui| {
                                        ui.small("Replay mode — camera controls shown as read-only reference.");
                                        if let Some(notice) = &self.replay_notice {
                                            ui.colored_label(ui.visuals().warn_fg_color, notice);
                                        }
                                    });
                                    ui.separator();
                                }
                                AppMode::Recording if settings_locked => {
                                    ui.small("Recording: settings are locked.");
                                    ui.separator();
                                }
                                AppMode::Recording => {
                                    ui.small("Recording: edits stay local until you click Apply Settings.");
                                    ui.separator();
                                }
                                AppMode::Previewing => {
                                    ui.small("Previewing: edits stay local until you click Apply Settings.");
                                    ui.separator();
                                }
                                AppMode::Idle => {
                                    ui.small("Idle: edits change the local config for the next recording.");
                                    ui.separator();
                                }
                            }

                            let trigger_stats = self
                                .controller
                                .as_ref()
                                .map(PipelineController::stats_snapshot);
                            let sensor_monitoring = self
                                .controller
                                .as_ref()
                                .and_then(PipelineController::sensor_monitoring);
                            // Locking disables the *controls*, not the sections
                            // themselves: replay advertises these values as a
                            // read-only reference, so every section must still
                            // open (see `settings::section`).
                            let changed = draw_settings(
                                ui,
                                &mut self.config,
                                &self.camera_capabilities,
                                &mut self.mask_x,
                                &mut self.mask_y,
                                &mut self.mask_file,
                                self.sensor_width,
                                self.sensor_height,
                                trigger_stats,
                                sensor_monitoring.as_ref(),
                                settings_locked,
                            );
                            if changed {
                                self.config_dirty = true;
                            }
                        });
                });
        } else {
            egui::Panel::left("settings-collapsed")
                .exact_size(COLLAPSED_PANEL_WIDTH)
                .resizable(false)
                .show_separator_line(false)
                .frame({
                    // Zero inner margin: keeps set_min_width(32) within panel_rect
                    // so allocate_left_panel allocates exactly 32px, not 48px.
                    let mut f = egui::Frame::side_top_panel(&ctx.style_of(ctx.theme()));
                    f.inner_margin = egui::Margin::ZERO;
                    f
                })
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(crate::theme::sp::SP_2);
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("▶")
                                        .size(14.0)
                                        .color(ui.visuals().weak_text_color()),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            self.settings_panel_open = true;
                        }
                    });
                });
        }

        let enabled_plugin_names = self.enabled_plugin_names();
        let hotpixel_enabled = self.hotpixel_detection.enabled();
        let has_analysis_extensions = hotpixel_enabled || !enabled_plugin_names.is_empty();
        if self.analysis_panel_open {
            egui::Panel::right("analysis")
                .default_size(ANALYSIS_PANEL_WIDTH)
                .min_size(320.0)
                .max_size(420.0)
                .resizable(true)
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                    ui.vertical(|ui| {
                        if crate::theme::panel_header(
                            ui,
                            Some(egui_phosphor::regular::STACK),
                            "Analysis",
                            Some(crate::theme::PanelToggle {
                                glyph: egui_phosphor::regular::CARET_RIGHT,
                                tooltip: "Collapse analysis panel",
                            }),
                        ) {
                            self.analysis_panel_open = false;
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("analysis_panel_scroll")
                            .hscroll(false)
                            .horizontal_scroll_offset(0.0)
                            // `auto_shrink: [false, false]` — keep the
                            // panel's horizontal extent stable when content
                            // height changes (e.g. when a collapse opens).
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin {
                                        left: crate::theme::sp::SP_3 as i8,
                                        right: crate::theme::sp::SP_4 as i8,
                                        top: 0,
                                        bottom: crate::theme::sp::SP_3 as i8,
                                    })
                                    .show(ui, |ui| {
                                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                                        self.render_investigation_inspector(ui);

                                        if has_analysis_extensions {
                                            ui.separator();
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    egui::RichText::new(
                                                        egui_phosphor::regular::LIGHTNING,
                                                    )
                                                    .size(12.0)
                                                    .color(
                                                        crate::theme::palette_for_visuals(
                                                            ui.visuals(),
                                                        )
                                                        .fg_2,
                                                    ),
                                                );
                                                crate::theme::section_subhead(ui, "Extensions");
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if crate::theme::icon_button(
                                                            ui,
                                                            egui_phosphor::regular::GEAR,
                                                            "Plugin Manager",
                                                        )
                                                        .clicked()
                                                        {
                                                            self.plugins_window_open =
                                                                !self.plugins_window_open;
                                                        }
                                                    },
                                                );
                                            });
                                    ui.add_space(crate::theme::sp::SP_1);

                                    if hotpixel_enabled {
                                        let mut stage_changed = false;
                                        ui.push_id("hotpixel_card", |ui| {
                                            crate::theme::card_frame(ui).show(ui, |ui| {
                                                // Compact one-row title: eye toggle + plugin name +
                                                // right-aligned `● active` status chip. Matches the
                                                // design's `.plugin-card-title` row.
                                                let row_width = ui.available_width();
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(row_width, 22.0),
                                                    egui::Layout::left_to_right(egui::Align::Center),
                                                    |ui| {
                                                        let palette =
                                                            crate::theme::palette_for_visuals(
                                                                ui.visuals(),
                                                            );
                                                        if crate::theme::icon_button(
                                                            ui,
                                                            egui_phosphor::regular::EYE,
                                                            "Disable hotpixel detection",
                                                        )
                                                        .clicked()
                                                        {
                                                            self.hotpixel_detection
                                                                .set_enabled(false);
                                                            analysis_toggle_changed = true;
                                                        }
                                                        ui.add_space(crate::theme::sp::SP_1);
                                                        ui.label(
                                                            egui::RichText::new("hotpixel-detection")
                                                                .strong()
                                                                .size(13.0)
                                                                .color(palette.ink),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                crate::theme::chip(
                                                                    ui,
                                                                    "\u{25CF} active",
                                                                    crate::theme::Tone::Success,
                                                                );
                                                                if self.hotpixel_detection.is_dirty() {
                                                                    stage_dirty_badge(ui, true);
                                                                }
                                                            },
                                                        );
                                                    },
                                                );
                                                ui.add_space(crate::theme::sp::SP_1);
                                                stage_changed =
                                                    self.hotpixel_detection.render_ui(ui, false);
                                            });
                                        });
                                        analysis_parameter_changed |= stage_changed;
                                        if !enabled_plugin_names.is_empty() {
                                            ui.separator();
                                        }
                                    }

                                    let descriptors = self.plugin_ui_descriptors.clone();
                                    let enabled_ids: Vec<String> = descriptors
                                        .iter()
                                        .filter(|d| d.enabled)
                                        .flat_map(|d| {
                                            d.id.iter().cloned().chain(std::iter::once(d.name.clone()))
                                        })
                                        .collect();
                                    let mut pending_toggle: Option<(usize, bool)> = None;
                                    let mut pending_actions: Vec<(usize, PluginSettingAction)> =
                                        Vec::new();

                                    for descriptor in &descriptors {
                                        if descriptor.load_error.is_some() {
                                            continue;
                                        }
                                        let index = descriptor.index;
                                        let provider = HostViewProviderKey::Runtime(index);
                                        let dataset_count = self
                                            .host_view_registry
                                            .datasets()
                                            .filter(|dataset| dataset.provider == provider)
                                            .count();
                                        let panel_view_count = self
                                            .host_view_registry
                                            .panel_views_for_provider(provider)
                                            .count();
                                        let phase_label = descriptor.phase_label;
                                        let plugin_name = descriptor.name.as_str();
                                        let authoritative_status = descriptor
                                            .id
                                            .as_deref()
                                            .and_then(|id| self.live_control_status.get(id))
                                            .map(|status| status.status_entries.clone());

                                        if !descriptor.enabled {
                                            ui.push_id(
                                                ("plugin_card_off", index, plugin_name),
                                                |ui| {
                                                    ui.scope(|ui| {
                                                        ui.set_opacity(0.72);
                                                        crate::theme::card_frame(ui).show(
                                                            ui,
                                                            |ui| {
                                                                let row_w = ui.available_width();
                                                                ui.allocate_ui_with_layout(
                                                                    egui::vec2(row_w, 22.0),
                                                                    egui::Layout::left_to_right(
                                                                        egui::Align::Center,
                                                                    ),
                                                                    |ui| {
                                                                        let p = crate::theme::palette_for_visuals(
                                                                            ui.visuals(),
                                                                        );
                                                                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                                                                        if ui
                                                                            .add_enabled_ui(
                                                                                !camera_configuration_workflow_active,
                                                                                |ui| crate::theme::icon_button(
                                                                                    ui,
                                                                                    egui_phosphor::regular::EYE_SLASH,
                                                                                    "Enable plugin",
                                                                                ),
                                                                            )
                                                                            .inner
                                                                            .clicked()
                                                                        {
                                                                            pending_toggle = Some((index, true));
                                                                            analysis_toggle_changed = true;
                                                                        }
                                                                        ui.add_space(crate::theme::sp::SP_1);
                                                                        ui.with_layout(
                                                                            egui::Layout::right_to_left(
                                                                                egui::Align::Center,
                                                                            ),
                                                                            |ui| {
                                                                                crate::theme::chip(
                                                                                    ui,
                                                                                    "off",
                                                                                    crate::theme::Tone::Neutral,
                                                                                );
                                                                                ui.add(
                                                                                    egui::Label::new(
                                                                                        egui::RichText::new(
                                                                                            plugin_name,
                                                                                        )
                                                                                        .strong()
                                                                                        .size(13.0)
                                                                                        .color(p.fg_2),
                                                                                    )
                                                                                    .truncate(),
                                                                                );
                                                                            },
                                                                        );
                                                                    },
                                                                );
                                                                ui.small(
                                                                    "Enable here or from Analysis to configure.",
                                                                );
                                                            },
                                                        );
                                                    });
                                                },
                                            );
                                            continue;
                                        }

                                        let missing_dependencies: Vec<&str> = descriptor
                                            .dependencies
                                            .iter()
                                            .filter(|dependency| {
                                                !enabled_ids
                                                    .iter()
                                                    .any(|id| id == *dependency)
                                            })
                                            .map(String::as_str)
                                            .collect();

                                        ui.push_id(("plugin_card", index, plugin_name), |ui| {
                                            crate::theme::card_frame(ui).show(ui, |ui| {
                                                let row_w = ui.available_width();
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(row_w, 22.0),
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        let p = crate::theme::palette_for_visuals(
                                                            ui.visuals(),
                                                        );
                                                        ui.style_mut().wrap_mode =
                                                            Some(egui::TextWrapMode::Extend);
                                                        if ui
                                                            .add_enabled_ui(
                                                                !camera_configuration_workflow_active,
                                                                |ui| {
                                                                    crate::theme::icon_button(
                                                                        ui,
                                                                        egui_phosphor::regular::EYE,
                                                                        "Disable plugin",
                                                                    )
                                                                },
                                                            )
                                                            .inner
                                                            .clicked()
                                                        {
                                                            pending_toggle = Some((index, false));
                                                            analysis_toggle_changed = true;
                                                        }
                                                        ui.add_space(crate::theme::sp::SP_1);
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                crate::theme::chip(
                                                                    ui,
                                                                    "\u{25CF} active",
                                                                    crate::theme::Tone::Success,
                                                                );
                                                                crate::theme::chip(
                                                                    ui,
                                                                    phase_label,
                                                                    crate::theme::Tone::Info,
                                                                );
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        egui::RichText::new(
                                                                            plugin_name,
                                                                        )
                                                                        .strong()
                                                                        .size(13.0)
                                                                        .color(p.ink),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                            },
                                                        );
                                                    },
                                                );
                                                ui.horizontal_wrapped(|ui| {
                                                    crate::theme::chip(
                                                        ui,
                                                        &format!("{dataset_count} datasets"),
                                                        crate::theme::Tone::Neutral,
                                                    );
                                                    crate::theme::chip(
                                                        ui,
                                                        &format!("{panel_view_count} views"),
                                                        crate::theme::Tone::Neutral,
                                                    );
                                                    crate::theme::chip(
                                                        ui,
                                                        &format!(
                                                            "{} deps",
                                                            descriptor.dependencies.len()
                                                        ),
                                                        crate::theme::Tone::Neutral,
                                                    );
                                                });
                                                if !descriptor.description.is_empty() {
                                                    ui.weak(&descriptor.description);
                                                }
                                                if !descriptor.dependencies.is_empty() {
                                                    ui.small(format!(
                                                        "Dependencies: {}",
                                                        descriptor.dependencies.join(", ")
                                                    ));
                                                }
                                                if !missing_dependencies.is_empty() {
                                                    ui.colored_label(
                                                        ui.visuals().warn_fg_color,
                                                        format!(
                                                            "Missing dependency: {}",
                                                            missing_dependencies.join(", ")
                                                        ),
                                                    );
                                                }
                                                ui.separator();
                                                for action in render_plugin_settings(
                                                    ui,
                                                    descriptor,
                                                    authoritative_status.as_deref(),
                                                    false,
                                                    plugin_name,
                                                ) {
                                                    pending_actions.push((index, action));
                                                }

                                                self.render_provider_view_chips(ui, provider);
                                                self.render_provider_host_views(ctx, ui, provider);
                                            });
                                        });
                                        ui.separator();
                                    }
                                    if let Some((index, enabled)) = pending_toggle {
                                        self.set_plugin_enabled(index, enabled);
                                    }
                                    for (index, action) in pending_actions {
                                        match action {
                                            PluginSettingAction::SetValue { key, value } => {
                                                self.set_plugin_setting(index, key, value);
                                                analysis_parameter_changed = true;
                                            }
                                            PluginSettingAction::TriggerButton { key } => {
                                                self.invoke_plugin_action(
                                                    index,
                                                    key,
                                                    ActionScopePayload::Plugin,
                                                    serde_json::Value::Null,
                                                );
                                            }
                                        }
                                    }
                                }
                            });
                        });
                    });
                });
        } else {
            egui::Panel::right("analysis_collapsed")
                .exact_size(COLLAPSED_PANEL_WIDTH)
                .resizable(false)
                .show_separator_line(false)
                .frame({
                    let mut f = egui::Frame::side_top_panel(&ctx.style_of(ctx.theme()));
                    f.inner_margin = egui::Margin::ZERO;
                    f
                })
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(crate::theme::sp::SP_2);
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("◀")
                                        .size(14.0)
                                        .color(ui.visuals().weak_text_color()),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            self.analysis_panel_open = true;
                        }
                    });
                });
        }

        let mut reload_requested = None;
        let mut rescan_requested = false;
        let mut open_dir_requested = false;
        let mut manager_toggle: Option<(usize, bool)> = None;
        let mut plugin_update_check_requested = false;
        let mut plugin_download_requested: Option<(PathBuf, Option<String>)> = None;
        let manager_descriptors = self.plugin_ui_descriptors.clone();
        let plugins_dir_display = self.plugins_dir.display().to_string();
        let plugin_updates_enabled = self.plugin_updates.is_enabled();
        let plugin_updates_checking = self.plugin_updates.is_checking();
        let plugin_update_busy = mode != AppMode::Idle
            || self.update_blocker().is_some()
            || camera_configuration_workflow_active;
        let plugin_updates = &self.plugin_updates;
        let mut plugins_window_open = self.plugins_window_open;
        egui::Window::new("Plugin Manager")
            .open(&mut plugins_window_open)
            .resizable(true)
            .default_width(760.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Directory: {plugins_dir_display}"));
                    if ui
                        .add_enabled(
                            !camera_configuration_workflow_active,
                            egui::Button::new("Scan for New Plugins"),
                        )
                        .clicked()
                    {
                        rescan_requested = true;
                    }
                    if ui
                        .add_enabled(
                            plugin_updates_enabled
                                && !plugin_updates_checking
                                && !camera_configuration_workflow_active,
                            egui::Button::new(if plugin_updates_checking {
                                "Checking Plugin Updates…"
                            } else {
                                "Check Plugin Updates"
                            }),
                        )
                        .on_disabled_hover_text(if plugin_updates_enabled {
                            "Wait for the current check or camera configuration workflow to finish."
                        } else {
                            "This build was compiled without plugin update support."
                        })
                        .clicked()
                    {
                        plugin_update_check_requested = true;
                    }
                    if ui.button("Open Plugins Folder").clicked() {
                        open_dir_requested = true;
                    }
                });
                ui.separator();

                if manager_descriptors.is_empty() {
                    ui.label("No plugins found. Build a plugin cdylib and copy it together with plugin.toml into the plugins directory.");
                    return;
                }

                egui::Grid::new("plugin_manager_grid")
                    .striped(true)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.strong("Name");
                        ui.strong("Version");
                        ui.strong("Domain");
                        ui.strong("Phase");
                        ui.strong("Status");
                        ui.strong("Enabled");
                        ui.strong("Action");
                        ui.strong("Update");
                        ui.end_row();

                        for descriptor in &manager_descriptors {
                            let index = descriptor.index;
                            let response = ui.label(&descriptor.name);
                            if !descriptor.description.is_empty() {
                                response.on_hover_text(&descriptor.description);
                            }
                            ui.label(&descriptor.version);
                            ui.label(&descriptor.domain);
                            ui.horizontal(|ui| {
                                ui.label(descriptor.phase_label);
                                if descriptor.has_source_extension {
                                    ui.label("[Source]").on_hover_text(
                                        "Provides a decoded camera/event source in the Camera menu",
                                    );
                                }
                            });
                            let status_color = if descriptor.load_error.is_some() {
                                ui.visuals().warn_fg_color
                            } else {
                                status_success_color()
                            };
                            ui.colored_label(status_color, descriptor.status_label);

                            if descriptor.load_error.is_none() {
                                let mut enabled = descriptor.enabled;
                                if ui
                                    .add_enabled(
                                        !camera_configuration_workflow_active,
                                        egui::Checkbox::new(&mut enabled, ""),
                                    )
                                    .changed()
                                {
                                    manager_toggle = Some((index, enabled));
                                }
                            } else {
                                ui.label("-");
                            }

                            if ui
                                .add_enabled(
                                    !camera_configuration_workflow_active,
                                    egui::Button::new("Reload"),
                                )
                                .clicked()
                            {
                                reload_requested = Some(index);
                            }

                            if descriptor.update.is_none() {
                                ui.label("—");
                            } else {
                                match plugin_updates.status_for(&descriptor.entry_dir) {
                                    crate::updates::PluginUpdateRowState::Disabled
                                    | crate::updates::PluginUpdateRowState::Idle => {
                                    ui.label("—");
                                }
                                crate::updates::PluginUpdateRowState::Checking => {
                                    ui.label("Checking…");
                                }
                                crate::updates::PluginUpdateRowState::UpToDate => {
                                    ui.colored_label(status_success_color(), "Up to date");
                                }
                                crate::updates::PluginUpdateRowState::Available(version) => {
                                    ui.horizontal(|ui| {
                                        ui.label(format!("v{version}"));
                                        if ui
                                            .add_enabled(
                                                !plugin_update_busy,
                                                egui::Button::new("Update"),
                                            )
                                            .clicked()
                                        {
                                            plugin_download_requested = Some((
                                                descriptor.entry_dir.clone(),
                                                descriptor
                                                    .update
                                                    .as_ref()
                                                    .and_then(|config| config.token_env.clone()),
                                            ));
                                        }
                                    });
                                }
                                crate::updates::PluginUpdateRowState::Downloading => {
                                    ui.label("Downloading…");
                                }
                                crate::updates::PluginUpdateRowState::Installing => {
                                    ui.label("Installing…");
                                }
                                    crate::updates::PluginUpdateRowState::Error(error) => {
                                        ui.colored_label(ui.visuals().error_fg_color, "Error")
                                            .on_hover_text(error);
                                    }
                                }
                            }
                            ui.end_row();

                            if let Some(error) = descriptor.load_error.as_deref() {
                                ui.colored_label(ui.visuals().warn_fg_color, error);
                                ui.label("");
                                ui.label("");
                                ui.label("");
                                ui.label("");
                                ui.label("");
                                ui.label("");
                                ui.label("");
                                ui.end_row();
                            }
                        }
                    });
            });
        self.plugins_window_open = plugins_window_open;

        if plugin_update_check_requested {
            self.plugin_updates.check_all(&self.plugin_ui_descriptors);
        }
        if let Some((entry_dir, token_env)) = plugin_download_requested {
            self.plugin_updates
                .start_available_download(entry_dir, token_env);
        }

        if let Some((index, enabled)) = manager_toggle {
            self.set_plugin_enabled(index, enabled);
            analysis_toggle_changed = true;
        }

        if let Some(index) = reload_requested {
            if !self.block_plugin_lifecycle_change_if_needed() {
                self.last_error = None;
                self.reset_analysis();
                self.reload_plugin(index);
                analysis_toggle_changed = true;
            }
        }

        if rescan_requested && !self.block_plugin_lifecycle_change_if_needed() {
            self.last_error = None;
            self.reset_analysis();
            self.scan_plugins();
            analysis_toggle_changed = true;
        }

        if open_dir_requested {
            if let Err(err) = self.open_plugins_dir() {
                self.last_error = Some(err);
            }
        }

        if analysis_toggle_changed {
            self.analysis_output = AnalysisOutput::default();
            self.note_analysis_change(ctx, "analysis stage enablement");
        }
        if analysis_parameter_changed {
            self.note_analysis_change(ctx, "analysis parameters");
        }

        let external_streaming = false;
        let external_streaming_label = "";
        let pipeline_stats = self
            .controller
            .as_ref()
            .map(PipelineController::stats_snapshot);
        let sensor_monitoring = self
            .controller
            .as_ref()
            .and_then(PipelineController::sensor_monitoring);
        let detected_hotpixels = self.latest_detected_hotpixels();
        let mut main_viewer_output: Option<ViewerOutput> = None;
        let mut main_3d_output = None;
        let mut return_preview_to_main = false;
        let mut transport_output = ViewerOutput::default();
        let investigation_points_2d = self.build_investigation_points_2d();
        let investigation_scene_3d = self.build_investigation_scene_3d();
        // Auto-fit camera to scene bounds when data first appears
        if !self.viewer.investigation_3d.auto_fitted && !investigation_scene_3d.is_empty() {
            self.viewer
                .investigation_3d
                .fit_to_scene(&investigation_scene_3d);
            self.viewer.investigation_3d.auto_fitted = true;
        }
        self.handle_investigation_shortcuts(ctx, &investigation_scene_3d);

        // Global camera and panel shortcuts shown by the menus.
        if !ctx.egui_wants_keyboard_input() {
            let (start_preview, start_recording, stop_capture, toggle_settings, toggle_analysis) =
                ctx.input_mut(|input| {
                    (
                        input.consume_key(egui::Modifiers::COMMAND, egui::Key::P),
                        input.consume_key(egui::Modifiers::COMMAND, egui::Key::R),
                        input.consume_key(egui::Modifiers::COMMAND, egui::Key::Period),
                        input.consume_key(egui::Modifiers::COMMAND, egui::Key::OpenBracket),
                        input.consume_key(egui::Modifiers::COMMAND, egui::Key::CloseBracket),
                    )
                });
            if start_preview
                && mode == AppMode::Idle
                && self.camera_info.is_some()
                && !camera_configuration_workflow_active
            {
                self.start_preview();
            }
            if start_recording
                && matches!(mode, AppMode::Idle | AppMode::Previewing)
                && self.camera_info.is_some()
                && !camera_configuration_workflow_active
            {
                self.start_recording();
            }
            if stop_capture
                && mode != AppMode::Idle
                && (mode == AppMode::Recording || !camera_configuration_workflow_active)
            {
                self.stop_pipeline();
            }
            if toggle_settings {
                self.settings_panel_open = !self.settings_panel_open;
            }
            if toggle_analysis {
                self.analysis_panel_open = !self.analysis_panel_open;
            }
        }

        if self.popup_open {
            self.sync_popup_shared(
                settings_locked,
                external_streaming,
                external_streaming_label,
                &investigation_points_2d,
                &investigation_scene_3d,
            );
        }

        if !self.popup_open {
            self.render_host_view_dock(ui);
        }

        egui::CentralPanel::default().show(ui, |ui| {
            if self.popup_open {
                let max_image_height = (ui.available_size().y - 56.0).max(180.0);
                draw_text_placeholder(ui, max_image_height, "Preview open in separate window");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(crate::theme::primary_button("Return preview"))
                        .clicked()
                    {
                        return_preview_to_main = true;
                    }
                });
            } else {
                let latest_frame_for_hover = self.latest_frame.clone();
                let main_time_surface_hover_value = self.preview_time_surface_hover_value(
                    self.viewer.preview_mode,
                    self.viewer.workspace.hover_sensor,
                    self.viewer.time_surface_tau_us,
                    latest_frame_for_hover.as_ref(),
                );
                let selected_row = self.viewer.investigation.primary_selection().cloned();
                let replay_state = self.viewer_replay_state();
                // Copied out before the closure: calling `self.pixel_scale()`
                // inside it would borrow all of `*self` for as long as
                // `make_input` lives.
                let pixel_scale = self.pixel_scale();
                let make_input = |viewer_id: &'static str| ViewerInput {
                    texture: self.texture.as_ref(),
                    frame: self.latest_frame.as_ref(),
                    time_surface_hover_value: main_time_surface_hover_value,
                    overlays: &self.analysis_output.overlays,
                    camera_info: self.camera_info.as_ref(),
                    pixel_scale,
                    config: &self.config,
                    investigation_points_2d: &investigation_points_2d,
                    selected_row: selected_row.as_ref(),
                    mode: self.mode,
                    settings_locked,
                    pipeline_stats: pipeline_stats.as_ref(),
                    sensor_monitoring: sensor_monitoring.as_ref(),
                    replay: replay_state,
                    analysis_warnings: &self.analysis_output.warnings,
                    analysis_notice: self.analysis_notice.as_deref(),
                    detected_hotpixels: &detected_hotpixels,
                    config_dirty: self.config_dirty,
                    acq_dirty: self.acq_dirty,
                    replay_open_task_active: self.replay_open_task.is_some(),
                    replay_notice: self.replay_notice.as_deref(),
                    last_error: self.last_error.as_deref(),
                    external_streaming,
                    external_streaming_label,
                    popup_active: false,
                    popup_button_tooltip: "Open in separate window",
                    viewer_id,
                };

                let raw_history_anchor_end_us =
                    self.latest_frame.as_ref().map(|frame| frame.window_end_us);
                match self.viewer.investigation.layout {
                    InvestigationLayout::Preview2dOnly => {
                        main_viewer_output =
                            Some(draw_viewer(ctx, ui, &mut self.viewer, make_input("main")));
                    }
                    InvestigationLayout::Inspection3dOnly => {
                        let transport_reserve = if replay_state.active { 34.0 } else { 0.0 };
                        // max_height is the cap for the canvas only; draw_investigation_3d
                        // adds INVESTIGATION_3D_FOOTER_HEIGHT below it, so both must fit.
                        let max_3d_height = (ui.available_size().y
                            - transport_reserve
                            - INVESTIGATION_3D_FOOTER_HEIGHT)
                            .clamp(100.0, 800.0 - INVESTIGATION_3D_FOOTER_HEIGHT);
                        main_3d_output = Some(draw_investigation_3d(
                            ui,
                            &mut self.investigation_renderer,
                            &mut self.viewer.investigation_3d,
                            Investigation3dViewInput {
                                viewer_id: "main",
                                scene: &investigation_scene_3d,
                                selected: selected_row.as_ref(),
                                raw_history: Some(&mut self.viewer.workspace.point_cloud),
                                raw_history_anchor_end_us,
                                max_height: max_3d_height,
                            },
                        ));
                        if replay_state.active {
                            draw_replay_transport(
                                ui,
                                &mut self.viewer,
                                replay_state,
                                "central_transport",
                                &mut transport_output,
                            );
                        }
                    }
                    InvestigationLayout::Split2d3d => {
                        let mut viewer_output = draw_viewer_top_chrome(
                            ctx,
                            ui,
                            &mut self.viewer,
                            &make_input("main_split"),
                        );
                        let bottom_reserve =
                            viewer_bottom_chrome_reserve(&self.viewer, replay_state);
                        let split_height = (ui.available_height() - bottom_reserve)
                            .max(180.0)
                            .min(ui.available_height());
                        let split_rect = egui::Rect::from_min_size(
                            ui.cursor().min,
                            egui::vec2(
                                ui.available_width().min(ui.clip_rect().width()).max(1.0),
                                split_height,
                            ),
                        )
                        .intersect(ui.clip_rect());
                        let parent_clip = split_rect;
                        // Cap the 2D pane width to the image's natural display width.
                        // Once the image is height-limited, no additional whitespace is added.
                        let max_2d_width = {
                            let w = self.config.roi.width as f32;
                            let h = self.config.roi.height as f32;
                            if h > 0.0 && w > 0.0 {
                                Some(split_height * w / h)
                            } else {
                                None
                            }
                        };
                        let (left_rect, right_rect) = show_investigation_split_in_rect(
                            ui,
                            "investigation_split",
                            &mut self.viewer.investigation.split_ratio,
                            split_rect,
                            max_2d_width,
                        );
                        let canvas_output = show_investigation_pane(
                            ui,
                            "main_split_2d_pane",
                            left_rect,
                            parent_clip,
                            |ui| {
                                draw_viewer_canvas(
                                    ui,
                                    &mut self.viewer,
                                    &make_input("main_split_canvas"),
                                    left_rect.height(),
                                )
                            },
                        );
                        viewer_output.merge(canvas_output);
                        let canvas_3d_output = show_investigation_pane(
                            ui,
                            "main_split_3d_pane",
                            right_rect,
                            parent_clip,
                            |ui| {
                                draw_investigation_3d_canvas(
                                    ui,
                                    &mut self.investigation_renderer,
                                    &mut self.viewer.investigation_3d,
                                    Investigation3dViewInput {
                                        viewer_id: "main_split",
                                        scene: &investigation_scene_3d,
                                        selected: selected_row.as_ref(),
                                        raw_history: Some(&mut self.viewer.workspace.point_cloud),
                                        raw_history_anchor_end_us,
                                        max_height: right_rect.height(),
                                    },
                                )
                            },
                        );
                        ui.allocate_rect(split_rect, egui::Sense::hover());
                        viewer_output.merge(draw_viewer_bottom_chrome(
                            ui,
                            &mut self.viewer,
                            &make_input("main_split_bottom"),
                        ));
                        main_viewer_output = Some(viewer_output);
                        main_3d_output = Some(canvas_3d_output.output);
                    }
                }
            }
        });

        if return_preview_to_main {
            self.close_popup_viewer();
        }

        if let Some(ref mut output) = main_viewer_output {
            output.merge(transport_output);
        } else if transport_output.has_replay_actions() {
            main_viewer_output = Some(transport_output);
        }
        if let Some(output) = main_viewer_output {
            self.handle_viewer_output(ctx, output, false);
        }
        if let Some(output) = main_3d_output {
            if let Some(target) = output.focus_target {
                self.viewer.investigation_3d.focus_on(target);
            }
            if let Some(selected) = output.selected {
                self.viewer
                    .investigation
                    .set_single_selection(selected.clone());
                self.maybe_auto_seek_to_row(&selected);
            }
            self.viewer.investigation.hovered_row = output.hovered;
        }
        if !self.popup_open {
            let pixel_scale = self.pixel_scale();
            let aux = self.viewer.show_aux_windows(ctx, pixel_scale);
            self.apply_aux_window_changes(ctx, aux);
        }
        self.handle_analysis_ui(ctx);
        if let Some(action) = self.export_dialog.show(ctx) {
            match action {
                ExportDialogAction::Export(params) => self.start_tiff_stack_export(params),
                ExportDialogAction::Cancel => {}
            }
        }

        if self.popup_open {
            let shared = Arc::clone(&self.popup_shared);
            let viewport_visuals = ctx.style_of(ctx.theme()).visuals.clone();
            ctx.show_viewport_deferred(
                egui::ViewportId::from_hash_of("popup_preview"),
                egui::ViewportBuilder::default()
                    .with_title("Preview \u{2014} AugurRS")
                    .with_inner_size([1280.0, 820.0]),
                move |ui, class| {
                    let ctx = &ui.ctx().clone();
                    ctx.set_visuals(viewport_visuals.clone());
                    match class {
                        egui::viewport::ViewportClass::Deferred => {
                            let mut root_repaint_requested = false;
                            let mut repaint_after = None;
                            if let Ok(mut data) = shared.lock() {
                                egui::CentralPanel::default().show(ui, |ui| {
                                    let PopupSharedData {
                                        viewer,
                                        investigation_renderer,
                                        investigation_points_2d,
                                        investigation_scene_3d,
                                        texture,
                                        frame,
                                        time_surface_hover_value,
                                        overlays,
                                        camera_info,
                                        pixel_scale,
                                        config,
                                        mode,
                                        settings_locked,
                                        pipeline_stats,
                                        replay,
                                        analysis_warnings,
                                        analysis_notice,
                                        detected_hotpixels,
                                        config_dirty,
                                        acq_dirty,
                                        replay_open_task_active,
                                        replay_notice,
                                        last_error,
                                        external_streaming,
                                        external_streaming_label,
                                        preview_interval_ms,
                                        point_cloud_interval_ms,
                                        close_requested: _,
                                        output,
                                    } = &mut *data;
                                    let selected_row =
                                        viewer.investigation.primary_selection().cloned();
                                    let make_input = |viewer_id: &'static str| ViewerInput {
                                        texture: texture.as_ref(),
                                        frame: frame.as_ref(),
                                        time_surface_hover_value: *time_surface_hover_value,
                                        overlays,
                                        camera_info: camera_info.as_ref(),
                                        pixel_scale: *pixel_scale,
                                        config,
                                        investigation_points_2d: investigation_points_2d.as_slice(),
                                        selected_row: selected_row.as_ref(),
                                        mode: *mode,
                                        settings_locked: *settings_locked,
                                        pipeline_stats: pipeline_stats.as_ref(),
                                        sensor_monitoring: sensor_monitoring.as_ref(),
                                        replay: *replay,
                                        analysis_warnings,
                                        analysis_notice: analysis_notice.as_deref(),
                                        detected_hotpixels,
                                        config_dirty: *config_dirty,
                                        acq_dirty: *acq_dirty,
                                        replay_open_task_active: *replay_open_task_active,
                                        replay_notice: replay_notice.as_deref(),
                                        last_error: last_error.as_deref(),
                                        external_streaming: *external_streaming,
                                        external_streaming_label: external_streaming_label.as_str(),
                                        popup_active: true,
                                        popup_button_tooltip: "Return viewer to main window",
                                        viewer_id,
                                    };
                                    let mut popup_transport_output = ViewerOutput::default();
                                    if *mode == AppMode::Replaying
                                        && viewer.investigation.layout
                                            == InvestigationLayout::Inspection3dOnly
                                    {
                                        draw_replay_transport(
                                            ui,
                                            viewer,
                                            *replay,
                                            "popup_transport",
                                            &mut popup_transport_output,
                                        );
                                        ui.separator();
                                    }
                                    let raw_history_anchor_end_us =
                                        frame.as_ref().map(|frame| frame.window_end_us);
                                    let mut popup_output = match viewer.investigation.layout {
                                        InvestigationLayout::Preview2dOnly => {
                                            draw_viewer(ctx, ui, viewer, make_input("popup"))
                                        }
                                        InvestigationLayout::Inspection3dOnly => {
                                            let output = draw_investigation_3d(
                                                ui,
                                                investigation_renderer,
                                                &mut viewer.investigation_3d,
                                                Investigation3dViewInput {
                                                    viewer_id: "popup",
                                                    scene: investigation_scene_3d,
                                                    selected: selected_row.as_ref(),
                                                    raw_history: Some(
                                                        &mut viewer.workspace.point_cloud,
                                                    ),
                                                    raw_history_anchor_end_us,
                                                    max_height: ui.available_size().y,
                                                },
                                            );
                                            if let Some(target) = output.focus_target {
                                                viewer.investigation_3d.focus_on(target);
                                            }
                                            if let Some(selected) = output.selected {
                                                viewer.investigation.set_single_selection(selected);
                                            }
                                            viewer.investigation.hovered_row = output.hovered;
                                            ViewerOutput::default()
                                        }
                                        InvestigationLayout::Split2d3d => {
                                            let parent_clip = ui.clip_rect();
                                            let (left_rect, right_rect) = show_investigation_split(
                                                ui,
                                                "popup_investigation_split",
                                                &mut viewer.investigation.split_ratio,
                                                None,
                                            );
                                            let viewer_output = show_investigation_pane(
                                                ui,
                                                "popup_split_2d_pane",
                                                left_rect,
                                                parent_clip,
                                                |ui| {
                                                    draw_viewer(
                                                        ctx,
                                                        ui,
                                                        viewer,
                                                        make_input("popup_split"),
                                                    )
                                                },
                                            );
                                            show_investigation_pane(
                                                ui,
                                                "popup_split_3d_pane",
                                                right_rect,
                                                parent_clip,
                                                |ui| {
                                                    let output = draw_investigation_3d(
                                                        ui,
                                                        investigation_renderer,
                                                        &mut viewer.investigation_3d,
                                                        Investigation3dViewInput {
                                                            viewer_id: "popup_split",
                                                            scene: investigation_scene_3d,
                                                            selected: selected_row.as_ref(),
                                                            raw_history: Some(
                                                                &mut viewer.workspace.point_cloud,
                                                            ),
                                                            raw_history_anchor_end_us,
                                                            max_height: right_rect.height(),
                                                        },
                                                    );
                                                    if let Some(target) = output.focus_target {
                                                        viewer.investigation_3d.focus_on(target);
                                                    }
                                                    if let Some(selected) = output.selected {
                                                        viewer
                                                            .investigation
                                                            .set_single_selection(selected);
                                                    }
                                                    viewer.investigation.hovered_row =
                                                        output.hovered;
                                                },
                                            );
                                            viewer_output
                                        }
                                    };
                                    popup_output.merge(popup_transport_output);
                                    let aux = viewer.show_aux_windows(ctx, *pixel_scale);
                                    popup_output.contrast_changed |= aux.contrast_changed;
                                    popup_output.histogram_visibility_changed |=
                                        aux.histogram_visibility_changed;
                                    root_repaint_requested = popup_output.requests_root_update();
                                    output
                                        .get_or_insert_with(Default::default)
                                        .merge(popup_output);
                                    repaint_after = child_viewport_repaint_after(
                                        viewport_stream_active(*mode, *replay),
                                        *replay_open_task_active,
                                        process_interval_for_layout(
                                            viewer.investigation.layout,
                                            *preview_interval_ms,
                                            *point_cloud_interval_ms,
                                        ),
                                        *preview_interval_ms,
                                    );
                                });
                            }
                            if let Some(duration) = repaint_after {
                                ctx.request_repaint_after(duration);
                            }
                            if root_repaint_requested {
                                request_root_repaint(ctx);
                            }
                            if ctx.input(|i| i.viewport().close_requested()) {
                                if let Ok(mut d) = shared.lock() {
                                    d.close_requested = true;
                                }
                                request_root_repaint(ctx);
                            }
                        }
                        egui::viewport::ViewportClass::EmbeddedWindow => {
                            let mut open = true;
                            egui::Window::new("Preview \u{2014} AugurRS")
                                .open(&mut open)
                                .default_size([1100.0, 760.0])
                                .show(ctx, |ui| {
                                    if let Ok(mut data) = shared.lock() {
                                        let PopupSharedData {
                                            viewer,
                                            investigation_renderer,
                                            investigation_points_2d,
                                            investigation_scene_3d,
                                            texture,
                                            frame,
                                            time_surface_hover_value,
                                            overlays,
                                            camera_info,
                                            pixel_scale,
                                            config,
                                            mode,
                                            settings_locked,
                                            pipeline_stats,
                                            replay,
                                            analysis_warnings,
                                            analysis_notice,
                                            detected_hotpixels,
                                            config_dirty,
                                            acq_dirty,
                                            replay_open_task_active,
                                            replay_notice,
                                            last_error,
                                            external_streaming,
                                            external_streaming_label,
                                            preview_interval_ms: _,
                                            point_cloud_interval_ms: _,
                                            close_requested: _,
                                            output,
                                        } = &mut *data;
                                        let selected_row =
                                            viewer.investigation.primary_selection().cloned();
                                        let make_input = |viewer_id: &'static str| ViewerInput {
                                            texture: texture.as_ref(),
                                            frame: frame.as_ref(),
                                            time_surface_hover_value: *time_surface_hover_value,
                                            overlays,
                                            camera_info: camera_info.as_ref(),
                                            pixel_scale: *pixel_scale,
                                            config,
                                            investigation_points_2d: investigation_points_2d
                                                .as_slice(),
                                            selected_row: selected_row.as_ref(),
                                            mode: *mode,
                                            settings_locked: *settings_locked,
                                            pipeline_stats: pipeline_stats.as_ref(),
                                            sensor_monitoring: sensor_monitoring.as_ref(),
                                            replay: *replay,
                                            analysis_warnings,
                                            analysis_notice: analysis_notice.as_deref(),
                                            detected_hotpixels,
                                            config_dirty: *config_dirty,
                                            acq_dirty: *acq_dirty,
                                            replay_open_task_active: *replay_open_task_active,
                                            replay_notice: replay_notice.as_deref(),
                                            last_error: last_error.as_deref(),
                                            external_streaming: *external_streaming,
                                            external_streaming_label: external_streaming_label
                                                .as_str(),
                                            popup_active: true,
                                            popup_button_tooltip: "Return viewer to main window",
                                            viewer_id,
                                        };
                                        let mut popup_transport_output = ViewerOutput::default();
                                        if *mode == AppMode::Replaying
                                            && viewer.investigation.layout
                                                == InvestigationLayout::Inspection3dOnly
                                        {
                                            draw_replay_transport(
                                                ui,
                                                viewer,
                                                *replay,
                                                "popup_embedded_transport",
                                                &mut popup_transport_output,
                                            );
                                            ui.separator();
                                        }
                                        let raw_history_anchor_end_us =
                                            frame.as_ref().map(|frame| frame.window_end_us);
                                        let mut popup_output = match viewer.investigation.layout {
                                            InvestigationLayout::Preview2dOnly => {
                                                draw_viewer(ctx, ui, viewer, make_input("popup"))
                                            }
                                            InvestigationLayout::Inspection3dOnly => {
                                                let output = draw_investigation_3d(
                                                    ui,
                                                    investigation_renderer,
                                                    &mut viewer.investigation_3d,
                                                    Investigation3dViewInput {
                                                        viewer_id: "popup_embedded",
                                                        scene: investigation_scene_3d,
                                                        selected: selected_row.as_ref(),
                                                        raw_history: Some(
                                                            &mut viewer.workspace.point_cloud,
                                                        ),
                                                        raw_history_anchor_end_us,
                                                        max_height: ui.available_size().y,
                                                    },
                                                );
                                                if let Some(target) = output.focus_target {
                                                    viewer.investigation_3d.focus_on(target);
                                                }
                                                if let Some(selected) = output.selected {
                                                    viewer
                                                        .investigation
                                                        .set_single_selection(selected);
                                                }
                                                viewer.investigation.hovered_row = output.hovered;
                                                ViewerOutput::default()
                                            }
                                            InvestigationLayout::Split2d3d => {
                                                let parent_clip = ui.clip_rect();
                                                let (left_rect, right_rect) =
                                                    show_investigation_split(
                                                        ui,
                                                        "popup_embedded_investigation_split",
                                                        &mut viewer.investigation.split_ratio,
                                                        None,
                                                    );
                                                let viewer_output = show_investigation_pane(
                                                    ui,
                                                    "popup_embedded_split_2d_pane",
                                                    left_rect,
                                                    parent_clip,
                                                    |ui| {
                                                        draw_viewer(
                                                            ctx,
                                                            ui,
                                                            viewer,
                                                            make_input("popup_split"),
                                                        )
                                                    },
                                                );
                                                show_investigation_pane(
                                                    ui,
                                                    "popup_embedded_split_3d_pane",
                                                    right_rect,
                                                    parent_clip,
                                                    |ui| {
                                                        let output = draw_investigation_3d(
                                                            ui,
                                                            investigation_renderer,
                                                            &mut viewer.investigation_3d,
                                                            Investigation3dViewInput {
                                                                viewer_id: "popup_embedded_split",
                                                                scene: investigation_scene_3d,
                                                                selected: selected_row.as_ref(),
                                                                raw_history: Some(
                                                                    &mut viewer
                                                                        .workspace
                                                                        .point_cloud,
                                                                ),
                                                                raw_history_anchor_end_us,
                                                                max_height: right_rect.height(),
                                                            },
                                                        );
                                                        if let Some(target) = output.focus_target {
                                                            viewer
                                                                .investigation_3d
                                                                .focus_on(target);
                                                        }
                                                        if let Some(selected) = output.selected {
                                                            viewer
                                                                .investigation
                                                                .set_single_selection(selected);
                                                        }
                                                        viewer.investigation.hovered_row =
                                                            output.hovered;
                                                    },
                                                );
                                                viewer_output
                                            }
                                        };
                                        popup_output.merge(popup_transport_output);
                                        let aux = viewer.show_aux_windows(ctx, *pixel_scale);
                                        popup_output.contrast_changed |= aux.contrast_changed;
                                        popup_output.histogram_visibility_changed |=
                                            aux.histogram_visibility_changed;
                                        if popup_output.requests_root_update() {
                                            request_root_repaint(ctx);
                                        }
                                        output
                                            .get_or_insert_with(Default::default)
                                            .merge(popup_output);
                                    }
                                });
                            if !open {
                                if let Ok(mut d) = shared.lock() {
                                    d.close_requested = true;
                                }
                                request_root_repaint(ctx);
                            }
                        }
                        _ => {}
                    }
                },
            );

            let (close, popup_output) = {
                let mut data = self.popup_shared.lock().unwrap();
                let close = data.close_requested;
                data.close_requested = false;
                (close, data.output.take())
            };
            if close {
                self.close_popup_viewer();
            }
            if let Some(output) = popup_output {
                self.handle_viewer_output(ctx, output, true);
            }
        }

        self.render_host_view_windows(ctx);
        self.render_action_modal(ctx);
        self.render_apply_settings_confirm(ctx);

        self.sync_active_pipeline_requirements();

        let stream_active = pipeline_stream_active(
            self.mode,
            self.replay_paused,
            self.replay_finished,
            self.replay_pause_after_seek_frame,
        );
        let process_interval = self.active_preview_process_interval();
        self.poll_plugin_updates(ctx);
        self.drive_updates(ctx);
        self.toast_queue.show(ctx);

        if self.plugin_recording_finalize_task.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if self.replay_open_task.is_some() || self.python_ingress.is_some() {
            ctx.request_repaint_after(Duration::from_millis(self.preview_interval_ms));
        } else if stream_active && self.controller.is_some() {
            ctx.request_repaint_after(process_interval);
        } else if !self.live_worker_outputs_active()
            && self.host_view_registry.datasets().next().is_some()
        {
            // Plugin datasets can update from their own threads (serial
            // readers, mocks) without any camera or replay stream driving
            // repaints; keep polling so their views, windows, and status
            // entries stay live instead of freezing until the next input
            // event.
            ctx.request_repaint_after(HOST_VIEW_LIVE_POLL_INTERVAL);
        }
        self.preview_perf
            .record_gui_update(gui_update_started.elapsed());
        if let Some(frame) = &self.latest_frame {
            self.preview_perf
                .record_frame_age(frame.produced_at.elapsed());
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if let Ok(value) = serde_json::to_string(&self.theme_preference) {
            storage.set_string(UI_THEME_STORAGE_KEY, value);
        }
        storage.set_string(DOCK_HEIGHT_STORAGE_KEY, format!("{:.0}", self.dock_height));
        storage.set_string(DOCK_OPEN_STORAGE_KEY, self.dock_open.to_string());
        storage.set_string(DOCK_TABS_STORAGE_KEY, self.dock_tabs.join("\n"));
        storage.set_string(
            DOCK_ACTIVE_STORAGE_KEY,
            self.dock_active.clone().unwrap_or_default(),
        );
        storage.set_string(
            DOCK_DEFAULTS_SEEDED_STORAGE_KEY,
            self.dock_defaults_seeded.to_string(),
        );
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }
}
