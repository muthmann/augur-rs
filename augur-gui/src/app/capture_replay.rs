use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

use augur_core::{
    analysis::AnalysisOutput,
    camera::{CameraCapabilities, CameraStream},
    config::CameraConfig,
    io::{replay_pipeline_config, EventFormatRegistry, OpenedReplaySession},
    metadata::{RecordingAnnotations, RecordingMetadata, RecordingSidecar},
    pipeline::{
        sensor_telemetry_path, PipelineController, PipelineOptions, PipelineStatsSnapshot,
        PipelineWarning, PreviewFrame, PreviewJump, SensorTelemetryOptions,
    },
    replay::{ReplayControls, ReplayFileInfo},
    CameraError,
};
use augur_plugin_api::{HostCommandReply, HostDatasetKind, PluginDiscontinuity};

use crate::{
    export::{export_tiff_stack, ExportEventSource, TiffStackExportParams},
    export_dialog::ExportDialog,
    help::{self, Topic},
    investigation::{row_key_for_row, StableRowKey},
    preview::{
        cached_frame_histogram, compute_auto_contrast_max, compute_frame_histogram,
        reset_preview_render_cache, PreviewDisplaySettings, PreviewMode,
    },
    preview_renderer::{PreviewDisplayTexture, PreviewRenderRequest, PreviewRenderer},
    statistics::{Health, OnDrive, RecordingReport},
    viewer_widget::{
        AppMode, PreviewHistogramRequest, ViewerAuxChanges, ViewerReplayState, ViewerState,
    },
};

use super::{
    camera_session::{
        format_timestamp_now, insert_timestamp_suffix, normalize_recording_output_path,
        recording_finalize_outcome, should_resume_plugin_preview,
        validate_camera_configuration_recording_start, PluginRecordingFinalizeResult,
        PluginRecordingFinalizeTask, PluginRecordingSession,
    },
    host_view_dock::cached_table,
    *,
};

pub(super) fn derived_replay_preview_interval_ms(acq_time_ms: u64, speed: f32) -> u64 {
    if speed.is_finite() && speed > 0.0 {
        (acq_time_ms as f64 / speed as f64).round() as u64
    } else {
        10
    }
    .clamp(10, 200)
}

pub(super) fn acq_time_us_from_ms(acq_time_ms: u64) -> u64 {
    acq_time_ms.max(1).saturating_mul(1_000)
}

pub(super) fn sync_acq_time_atomic(acq_time_us: &Arc<AtomicU64>, acq_time_ms: u64) {
    acq_time_us.store(acq_time_us_from_ms(acq_time_ms), Ordering::Relaxed);
}

pub(super) fn replay_time_from_fraction(fraction: f32, total_duration_us: u64) -> u64 {
    ((total_duration_us as f64 * fraction.clamp(0.0, 1.0) as f64).round() as u64)
        .min(total_duration_us)
}

pub(super) fn replay_fraction_from_time(time_us: u64, total_duration_us: u64) -> f32 {
    if total_duration_us == 0 {
        0.0
    } else {
        (time_us as f64 / total_duration_us as f64) as f32
    }
    .clamp(0.0, 1.0)
}

pub(super) fn replay_time_from_position_sources(
    finished: bool,
    pending_fraction: Option<f32>,
    displayed_window_end_us: Option<u64>,
    current_timestamp_us: u64,
    first_timestamp_us: u64,
    total_duration_us: u64,
    byte_fraction: f32,
) -> u64 {
    if finished {
        return total_duration_us;
    }
    if let Some(fraction) = pending_fraction {
        return replay_time_from_fraction(fraction, total_duration_us);
    }
    if let Some(window_end_us) = displayed_window_end_us {
        return window_end_us
            .saturating_sub(first_timestamp_us)
            .min(total_duration_us);
    }
    if current_timestamp_us > 0 {
        return current_timestamp_us
            .saturating_sub(first_timestamp_us)
            .min(total_duration_us);
    }
    replay_time_from_fraction(byte_fraction, total_duration_us)
}

pub(super) fn replay_seek_target_reached(
    target_timestamp_us: Option<u64>,
    frame_window_end_us: u64,
) -> bool {
    target_timestamp_us.is_none_or(|target_timestamp_us| frame_window_end_us >= target_timestamp_us)
}

pub(super) fn replay_step_target_time_us(
    current_time_us: u64,
    frame_step_us: u64,
    frame_steps: i64,
    total_duration_us: u64,
) -> u64 {
    if total_duration_us == 0 {
        return 0;
    }

    let step_us = frame_step_us.max(1) as i128;
    (current_time_us as i128 + frame_steps as i128 * step_us).clamp(0, total_duration_us as i128)
        as u64
}

pub(super) fn replay_step_uses_current_controller(
    frame_steps: i64,
    replay_paused: bool,
    replay_finished: bool,
    controller_active: bool,
) -> bool {
    frame_steps > 0 && replay_paused && !replay_finished && controller_active
}

pub(super) fn replay_history_has_display_override(
    history_len: usize,
    cursor: Option<usize>,
) -> bool {
    matches!(cursor, Some(cursor) if history_len > 0 && cursor + 1 < history_len)
}

pub(super) fn replay_history_step_target(
    history_len: usize,
    cursor: Option<usize>,
    frame_steps: i64,
) -> Option<usize> {
    if frame_steps == 0 || history_len == 0 {
        return None;
    }

    let cursor = cursor?;
    let target = cursor as i64 + frame_steps;
    (0..history_len as i64)
        .contains(&target)
        .then_some(target as usize)
}

pub(super) fn pipeline_stream_active(
    mode: AppMode,
    replay_paused: bool,
    replay_finished: bool,
    replay_pause_after_seek_frame: bool,
) -> bool {
    matches!(mode, AppMode::Previewing | AppMode::Recording)
        || (mode == AppMode::Replaying && !replay_paused && !replay_finished)
        || (mode == AppMode::Replaying && replay_pause_after_seek_frame)
}

#[derive(Debug, Clone)]

pub(super) struct ReplayFrameSnapshot {
    pub(super) frame: PreviewFrame,
    pub(super) analysis_output: AnalysisOutput,
}

pub(super) fn replay_snapshot_frame(frame: &PreviewFrame) -> PreviewFrame {
    PreviewFrame {
        produced_at: frame.produced_at,
        width: frame.width,
        height: frame.height,
        pixels: frame.pixels.clone(),
        pixels_on: frame.pixels_on.clone(),
        pixels_off: frame.pixels_off.clone(),
        cached_total_histogram: frame.cached_total_histogram.clone(),
        cached_signed_histogram: frame.cached_signed_histogram.clone(),
        on_count: frame.on_count,
        off_count: frame.off_count,
        events: if frame.event_source.is_some() && frame.event_range.is_some() {
            None
        } else {
            frame.events.clone()
        },
        event_range: frame.event_range.clone(),
        event_source: frame.event_source.clone(),
        external_triggers: frame.external_triggers.clone(),
        window_start_us: frame.window_start_us,
        window_end_us: frame.window_end_us,
    }
}

pub(super) fn replay_config_path(raw_path: &Path) -> Option<PathBuf> {
    let stem = raw_path.file_stem()?.to_string_lossy();
    let parent = raw_path.parent().unwrap_or_else(|| Path::new("."));
    Some(parent.join(format!("{stem}.toml")))
}

impl CameraApp {
    pub(super) fn clear_replay_frame_history(&mut self) {
        self.replay_frame_history.clear();
        self.replay_history_cursor = None;
    }

    pub(super) fn replay_history_cursor(&self) -> Option<usize> {
        self.replay_history_cursor
            .filter(|&cursor| cursor < self.replay_frame_history.len())
    }

    pub(super) fn replay_has_display_override(&self) -> bool {
        replay_history_has_display_override(
            self.replay_frame_history.len(),
            self.replay_history_cursor(),
        )
    }

    pub(super) fn replay_controller_bytes_read(&self) -> u64 {
        self.replay_controls
            .as_ref()
            .map(|controls| controls.bytes_read.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub(super) fn record_replay_frame_snapshot(&mut self, frame: &PreviewFrame) {
        if self.mode != AppMode::Replaying {
            return;
        }

        if self.replay_frame_history.len() == REPLAY_FRAME_HISTORY_CAPACITY {
            self.replay_frame_history.pop_front();
            if let Some(cursor) = self.replay_history_cursor {
                self.replay_history_cursor = cursor.checked_sub(1);
            }
        }

        self.replay_frame_history.push_back(ReplayFrameSnapshot {
            frame: replay_snapshot_frame(frame),
            analysis_output: self.analysis_output.clone(),
        });
        self.replay_history_cursor = self.replay_frame_history.len().checked_sub(1);
    }

    pub(super) fn apply_replay_frame_snapshot(
        &mut self,
        ctx: &egui::Context,
        snapshot: ReplayFrameSnapshot,
        history_cursor: usize,
    ) {
        self.replay_history_cursor = Some(history_cursor);
        self.replay_pause_after_seek_frame = false;
        self.replay_pause_after_seek_target_timestamp_us = None;
        self.replay_pending_fraction = None;
        self.replay_paused = true;
        self.replay_finished = self.controller.is_none()
            && !replay_history_has_display_override(
                self.replay_frame_history.len(),
                self.replay_history_cursor,
            )
            && self
                .replay_file_info
                .as_ref()
                .is_some_and(|info| self.replay_controller_bytes_read() >= info.data_len());
        self.analysis_output = snapshot.analysis_output;
        self.update_preview_histogram_from_frame(&snapshot.frame);

        self.with_active_viewer_mut(|viewer| {
            if viewer.needs_line_profile_refresh() {
                viewer.line_profile_tool.recompute(&snapshot.frame);
            }
            // Keep the retained 3D history when it still spans the snapshot's
            // window: the 3D summary is anchored to the displayed frame's end
            // timestamp, so stepping back shows the full look-back window
            // instead of collapsing to a single acquisition frame. Only fall
            // back to the lone snapshot frame when history no longer covers it.
            if !viewer
                .workspace
                .point_cloud
                .covers_window(snapshot.frame.window_start_us, snapshot.frame.window_end_us)
            {
                viewer.workspace.point_cloud.clear();
                viewer.workspace.point_cloud.push_frame(&snapshot.frame);
            }
        });

        if self.active_investigation_layout().shows_2d() {
            if let Err(err) = self.render_preview_texture_from_frame(ctx, &snapshot.frame) {
                let msg = format!("preview render failed: {err}");
                self.last_error = Some(msg.clone());
                self.toast_queue.push(msg, crate::toast::ToastTone::Error);
            }
        }

        self.latest_frame = Some(snapshot.frame);
        self.pending_preview_frame = None;
        self.last_preview_process_at = Some(Instant::now());
    }

    pub(super) fn viewer_replay_state(&self) -> ViewerReplayState {
        let duration_us = self
            .replay_file_info
            .as_ref()
            .map(|info| info.total_duration_us)
            .unwrap_or(0);
        ViewerReplayState {
            active: self.mode == AppMode::Replaying,
            paused: self.replay_paused,
            finished: self.replay_finished,
            stepping: self.replay_pause_after_seek_frame,
            speed: self.replay_speed,
            fraction: self.current_replay_fraction(),
            duration_us,
            time_us: self.current_replay_time_us(),
        }
    }

    pub(super) fn preview_time_surface_hover_value(
        &mut self,
        preview_mode: PreviewMode,
        hover_sensor: Option<(u16, u16)>,
        time_surface_tau_us: u64,
        frame: Option<&PreviewFrame>,
    ) -> Option<u8> {
        if preview_mode != PreviewMode::TimeSurface {
            return None;
        }
        let (x, y) = hover_sensor?;
        let frame = frame?;
        let width = usize::from(frame.width.max(1));
        let index = usize::from(y) * width + usize::from(x);
        self.preview_renderer
            .query_time_surface_value(frame, time_surface_tau_us, index)
    }

    pub(super) fn active_driver_uses_decoded_recording(&self) -> bool {
        self.active_driver_id.is_some() && self.active_source_decoded_recording
    }

    pub(super) fn clear_active_source_provenance(&mut self) {
        self.active_driver_id = None;
        self.selected_device_id = None;
        self.active_source_is_virtual = false;
        self.active_source_decoded_recording = false;
    }

    /// A catalog can change while an opened session is running. Keep that
    /// session's provenance intact, but never carry a removed selection into
    /// the next Idle recording where `open_first` could silently substitute a
    /// different driver.
    pub(super) fn revalidate_idle_driver_selection(&mut self) {
        if self.mode == AppMode::Idle
            && self
                .active_driver_id
                .as_deref()
                .is_some_and(|driver_id| self.camera_registry.driver(driver_id).is_none())
        {
            self.clear_active_source_provenance();
            self.camera_info = None;
        }
    }

    pub(super) fn validated_output_path(&self) -> Result<PathBuf, String> {
        let p = self.output_path.trim();
        if p.is_empty() {
            return Err("output path must not be empty".into());
        }
        let mut path = normalize_recording_output_path(
            PathBuf::from(p),
            self.active_driver_uses_decoded_recording(),
        );

        if self.always_timestamp {
            path = insert_timestamp_suffix(&path);
        }

        if recording_files_exist(&path) {
            path = insert_timestamp_suffix(&path);
        }
        // Two recordings within one second.
        let stamped = path.clone();
        let mut number = 2;
        while recording_files_exist(&path) {
            let stem = stamped.file_stem().unwrap_or_default().to_string_lossy();
            let extension = stamped.extension().unwrap_or_default().to_string_lossy();
            path = stamped.with_file_name(format!("{stem}_{number}.{extension}"));
            number += 1;
        }

        Ok(path)
    }

    pub(super) fn choose_output_path(&mut self) {
        let decoded_recording = self.active_driver_uses_decoded_recording();
        let extension = if decoded_recording { "es" } else { "raw" };
        let default_name = format!("output_{}.{extension}", format_timestamp_now());
        let mut dialog = rfd::FileDialog::new().set_file_name(&default_name);
        if let Some(folder) = Path::new(self.output_path.trim())
            .parent()
            .filter(|folder| folder.is_dir())
        {
            dialog = dialog.set_directory(folder);
        }
        if decoded_recording {
            dialog = dialog
                .add_filter("Event Stream (.es)", &["es"])
                .add_filter("DAT v2 (.dat)", &["dat"]);
        } else {
            dialog = dialog.add_filter("RAW", &["raw"]);
        }
        if let Some(path) = dialog.save_file() {
            self.output_path = path.display().to_string();
        }
    }

    /// True while the central canvas is showing its empty-state call to
    /// action. The viewer header then leaves its own capture buttons out.
    pub(super) fn canvas_cta_visible(&self, mode: AppMode) -> bool {
        // The 3D scene has no empty state of its own.
        mode == AppMode::Idle
            && self.with_active_viewer(|viewer| viewer.investigation.layout.shows_2d())
            && !(self.texture.is_some() && self.latest_frame.is_some())
    }

    /// Start, record and stop, in the header above the image they act on.
    /// Laid out right to left, so the most important button comes first.
    pub(super) fn draw_capture_controls(&mut self, ui: &mut egui::Ui, mode: AppMode) {
        let ready = !self.camera_configuration_workflow_active();
        match mode {
            // The empty canvas offers the same actions, larger.
            AppMode::Idle if self.canvas_cta_visible(mode) => {}
            AppMode::Idle => {
                if ui
                    .add_enabled(ready, crate::theme::primary_button("Start Preview"))
                    .clicked()
                {
                    self.start_preview();
                }
                if ui.add_enabled(ready, egui::Button::new("Record")).clicked() {
                    self.start_recording();
                }
            }
            AppMode::Previewing => {
                if ui
                    .add_enabled(
                        ready,
                        crate::theme::record_button(&format!(
                            "{} Record",
                            egui_phosphor::regular::RECORD
                        )),
                    )
                    .on_hover_text(format!("Record to {}", self.output_path.trim()))
                    .clicked()
                {
                    self.start_recording();
                }
                if ui.add_enabled(ready, egui::Button::new("Stop")).clicked() {
                    self.stop_pipeline();
                }
            }
            AppMode::Recording => {
                if ui
                    .add(crate::theme::record_button(&format!(
                        "{} Stop Recording",
                        egui_phosphor::regular::STOP
                    )))
                    .clicked()
                {
                    self.stop_pipeline();
                }
            }
            AppMode::Replaying => {
                if ui.button("Close Replay").clicked() {
                    self.stop_pipeline();
                }
            }
        }
    }

    /// Where a recording goes and what is stored with it.
    pub(super) fn draw_recording_section(&mut self, ui: &mut egui::Ui, mode: AppMode) {
        let editable = mode != AppMode::Recording;
        let help = |ui: &mut egui::Ui| help::button(ui, Topic::RECORDING);
        crate::theme::collapse_with(ui, "settings_recording", "Recording", true, help, |ui| {
            let path = PathBuf::from(self.output_path.trim());
            let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
            let mut name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();

            // The ending follows the active camera, so show the one it gets.
            if let Some(actual) =
                normalize_recording_output_path(path, self.active_driver_uses_decoded_recording())
                    .file_name()
                    .filter(|_| !name.is_empty())
            {
                name = actual.to_string_lossy().into_owned();
            }

            crate::theme::field_label(ui, "File name", None);
            if ui
                .add_enabled(
                    editable,
                    egui::TextEdit::singleline(&mut name).desired_width(ui.available_width()),
                )
                .changed()
            {
                // A separator would silently move the recording elsewhere.
                let name = name.replace(['/', '\\'], "_");
                self.output_path = folder.join(name).display().to_string();
            }

            crate::theme::field_label(ui, "Folder", None);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(editable, egui::Button::new("Choose…"))
                        .clicked()
                    {
                        self.choose_output_path();
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let short = folder
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| folder.display().to_string());
                        ui.add(egui::Label::new(short).truncate())
                            .on_hover_text(folder.display().to_string());
                    });
                });
            });

            // While recording, the name above is only the request: the
            // pipeline writes to the path that survived timestamping and
            // collision avoidance. Show that one whenever they differ.
            if let Some(actual) = self.active_recording_path.as_deref() {
                let actual_name = actual.file_name().unwrap_or_default().to_string_lossy();
                if actual_name != name || actual.parent() != Some(folder.as_path()) {
                    ui.small(format!("Writing to {actual_name}"))
                        .on_hover_text(format!(
                            "{}\nThe name above was already taken, or a timestamp is added.",
                            actual.display()
                        ));
                }
            }

            ui.add_enabled_ui(editable, |ui| {
                ui.checkbox(&mut self.always_timestamp, "Add timestamp to name");
                ui.checkbox(
                    &mut self.record_sensor_telemetry,
                    "Record sensor monitoring",
                );
                ui.checkbox(
                    &mut self.lock_settings_while_recording,
                    "Lock settings while recording",
                );
            });
            if self.record_sensor_telemetry {
                // The name of the recording is only certain once it runs.
                let about = ui.small(
                    "In a CSV file next to the recording: illumination every 0.7 s, temperature \
                     and dead time every 5 s.",
                );
                if let Some(csv) = self
                    .active_recording_path
                    .as_deref()
                    .and_then(sensor_telemetry_path)
                {
                    about.on_hover_text(csv.display().to_string());
                }
                if let Some(controller) = self.controller.as_ref() {
                    let telemetry = controller.sensor_telemetry();
                    if telemetry.output_path.is_some() {
                        ui.small(format!(
                            "{} readings written, {} dropped",
                            telemetry.samples_written, telemetry.samples_dropped
                        ));
                        if let Some(error) = telemetry.write_error {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                    }
                }
            }
        });
    }

    pub(super) fn apply_discovered_capabilities(
        &mut self,
        capabilities: CameraCapabilities,
        sync_when_idle: bool,
    ) {
        let previous_width = self.sensor_width;
        let previous_height = self.sensor_height;
        self.camera_capabilities = capabilities;
        if sync_when_idle && self.mode == AppMode::Idle {
            let next_width = self.camera_capabilities.geometry.width.max(1);
            let next_height = self.camera_capabilities.geometry.height.max(1);
            let roi_was_full = self.config.roi.x == 0
                && self.config.roi.y == 0
                && self.config.roi.width == previous_width
                && self.config.roi.height == previous_height;
            self.sensor_width = next_width;
            self.sensor_height = next_height;
            if roi_was_full {
                self.config.roi =
                    augur_core::config::RoiConfig::full_frame_for(next_width, next_height);
            } else {
                self.config.roi.x = self.config.roi.x.min(next_width.saturating_sub(1));
                self.config.roi.y = self.config.roi.y.min(next_height.saturating_sub(1));
                self.config.roi.width = self
                    .config
                    .roi
                    .width
                    .max(1)
                    .min(next_width.saturating_sub(self.config.roi.x).max(1));
                self.config.roi.height = self
                    .config
                    .roi
                    .height
                    .max(1)
                    .min(next_height.saturating_sub(self.config.roi.y).max(1));
            }
            if !self
                .camera_capabilities
                .parameters
                .digital_filters
                .supports_stc
            {
                self.config.digital_filter.stc_enabled = false;
            }
            if !self
                .camera_capabilities
                .parameters
                .digital_filters
                .supports_trail
            {
                self.config.digital_filter.trail_enabled = false;
            }
            if self.config.external_triggers.enabled
                && !self
                    .camera_capabilities
                    .trigger_channels
                    .iter()
                    .any(|ch| ch.channel == self.config.external_triggers.channel)
            {
                self.config.external_triggers.enabled = false;
            }
            self.config
                .pixel_mask
                .masked_pixels
                .retain(|&(x, y)| x < next_width && y < next_height);
            let declared = &self.camera_capabilities.extra_parameters;
            self.config
                .parameters
                .retain(|key, _| declared.iter().any(|spec| spec.key == *key));
            if !self.pixel_scale_calibrated {
                if let Some(pitch_nm) = self.camera_capabilities.default_pixel_pitch_nm {
                    self.nm_per_pixel = pitch_nm;
                }
            }
            self.sync_config_global_from_runtime();
        }
    }

    pub(super) fn probe_camera(&mut self) {
        self.probe_camera_driver(None, None);
    }

    pub(super) fn probe_camera_driver(&mut self, driver_id: Option<&str>, device_id: Option<&str>) {
        let result = match driver_id {
            Some(id) => self.camera_registry.open(id, device_id),
            None => self.camera_registry.open_first(),
        };
        match result {
            Ok(opened) => {
                let info = opened.device_info().clone();
                let capabilities = opened.capabilities().clone();
                let driver_id = opened.descriptor.driver_id.clone();
                let source_is_virtual = self
                    .camera_registry
                    .driver(&driver_id)
                    .is_some_and(|driver| driver.is_virtual());
                let decoded_recording =
                    matches!(&opened.stream, CameraStream::DecodedBatches { .. });
                self.camera_status = format!(
                    "Ready: {} {}",
                    info.model,
                    info.serial
                        .as_deref()
                        .map(|s| format!("(serial {s})"))
                        .unwrap_or_default()
                )
                .trim()
                .to_string();
                let settings_replaced =
                    self.adopt_config_for_camera(&driver_id, &info, &capabilities);
                self.camera_info = Some(info);
                self.active_driver_id = Some(driver_id);
                self.selected_device_id = device_id.map(str::to_owned);
                self.active_source_is_virtual = source_is_virtual;
                self.active_source_decoded_recording = decoded_recording;
                self.apply_discovered_capabilities(capabilities, true);
                self.last_error = None;
                if settings_replaced {
                    self.announce_replaced_settings();
                }
            }
            Err(e) => {
                let msg = camera_error_message("camera probe failed", &e);
                self.camera_status = msg.clone();
                self.camera_info = None;
                self.clear_active_source_provenance();
                self.last_error = Some(msg.clone());
                self.toast_queue.push(msg, crate::toast::ToastTone::Error);
            }
        }
    }

    fn announce_replaced_settings(&mut self) {
        let model = self
            .camera_info
            .as_ref()
            .map(|info| info.model.trim())
            .filter(|model| !model.is_empty())
            .unwrap_or("this camera")
            .to_owned();
        self.toast_queue.push(
            format!("Camera settings switched to those of {model}"),
            crate::toast::ToastTone::Info,
        );
    }

    /// Id and name of the installed simulations and other virtual sources.
    pub(super) fn virtual_sources(&self) -> Vec<(String, String)> {
        self.camera_registry
            .drivers()
            .iter()
            .filter(|driver| driver.is_virtual())
            .map(|driver| {
                (
                    driver.driver_id().to_owned(),
                    driver.display_name().to_owned(),
                )
            })
            .collect()
    }

    /// Switch to this source and show its preview, without a separate probe.
    pub(super) fn start_source_preview(&mut self, driver_id: &str) {
        if self.mode != AppMode::Idle {
            return;
        }
        if self.active_driver_id.as_deref() != Some(driver_id) {
            self.camera_info = None;
            self.clear_active_source_provenance();
            self.active_driver_id = Some(driver_id.to_owned());
        }
        self.start_preview();
        if self.mode == AppMode::Idle && self.camera_info.is_none() {
            // It did not open. Do not keep it as the choice of "Start Camera".
            self.clear_active_source_provenance();
        }
    }

    pub(super) fn start_preview(&mut self) {
        if self.mode != AppMode::Idle
            || self.replay_open_task.is_some()
            || self.camera_configuration_workflow_active()
        {
            return;
        }
        match self.start_pipeline_inner(true) {
            Ok(controller) => {
                self.sync_pipeline_requirements(&controller);
                // Coverage is a per-session statement about this stream's live series.
                self.live_analysis_windows_seen = 0;
                self.live_analysis_windows_dispatched = 0;
                self.controller = Some(controller);
                self.last_preview_process_at = None;
                self.mode = AppMode::Previewing;
                self.with_active_viewer_mut(ViewerState::clear_session_state);
                self.reset_analysis();
                self.config_dirty = false;
                self.acq_dirty = false;
                self.last_error = None;
                self.camera_status = "Previewing.".into();
            }
            // The empty viewer shows it in place of an image.
            Err(e) => self.last_error = Some(e),
        }
    }

    pub(super) fn start_recording(&mut self) {
        match self.begin_recording(None, BTreeMap::new(), None) {
            Ok(path) => {
                self.toast_queue.push(
                    format!(
                        "Recording to {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    crate::toast::ToastTone::Info,
                );
                if self.active_source_decoded_recording && self.config.external_triggers.enabled {
                    self.toast_queue.push(
                        "This recording will not contain the trigger edges. Its file format \
                         stores events only.",
                        crate::toast::ToastTone::Warn,
                    );
                }
            }
            // The empty viewer shows it in place of an image.
            Err(e) => self.last_error = Some(e),
        }
    }

    pub(super) fn begin_recording(
        &mut self,
        output_path: Option<PathBuf>,
        metadata: BTreeMap<String, String>,
        camera_configuration_owner: Option<&str>,
    ) -> Result<PathBuf, String> {
        if self.mode == AppMode::Recording || self.replay_open_task.is_some() {
            return Err("recording cannot start while Augur is busy".into());
        }
        if self.mode == AppMode::Replaying {
            return Err("recording cannot start during replay".into());
        }
        validate_camera_configuration_recording_start(
            &self.config,
            self.pending_camera_configuration.is_some(),
            self.camera_configuration_session.as_ref(),
            camera_configuration_owner,
        )?;
        if self.mode == AppMode::Previewing {
            self.last_error = None;
            self.stop_pipeline();
            if let Some(error) = &self.last_error {
                return Err(error.clone());
            }
        }
        let (controller, actual_path) =
            self.start_pipeline_inner_with_recording(false, output_path, metadata)?;
        let actual_path = actual_path.ok_or_else(|| {
            "recording pipeline did not return its resolved output path".to_owned()
        })?;
        // A plugin's recording has already been noted with its run ID.
        if camera_configuration_owner.is_none() {
            crate::diagnostics::note(format!("recording → {}", actual_path.display()));
        }
        self.sync_pipeline_requirements(&controller);
        // Coverage is a per-session statement about this stream's live series.
        self.live_analysis_windows_seen = 0;
        self.live_analysis_windows_dispatched = 0;
        self.controller = Some(controller);
        self.last_preview_process_at = None;
        self.mode = AppMode::Recording;
        self.active_recording_path = Some(actual_path.clone());
        self.sync_live_control_execution();
        self.with_active_viewer_mut(ViewerState::clear_session_state);
        self.reset_analysis();
        self.config_dirty = false;
        self.acq_dirty = false;
        self.last_error = None;
        if let Some(warning) = self.statistics.drive_warning(0.0) {
            self.toast_queue
                .push(warning, crate::toast::ToastTone::Warn);
        }
        self.camera_status = "Recording in progress.".into();
        Ok(actual_path)
    }

    pub(super) fn open_replay_file(&mut self) {
        if self.mode != AppMode::Idle || self.replay_open_task.is_some() {
            return;
        }

        let extensions = EventFormatRegistry::default_registry().supported_read_extensions();
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Replay Files", &extensions)
            .pick_file()
        else {
            return;
        };
        self.open_replay_path(path);
    }

    pub(super) fn open_replay_path(&mut self, path: PathBuf) {
        if self.mode != AppMode::Idle || self.replay_open_task.is_some() {
            return;
        }

        self.sync_config_global_from_runtime();

        let saved_live_state = SavedLiveState {
            config: self.config.clone(),
            mask_file: self.mask_file.clone(),
            active_driver_id: self.active_driver_id.clone(),
            selected_device_id: self.selected_device_id.clone(),
            active_source_is_virtual: self.active_source_is_virtual,
            active_source_decoded_recording: self.active_source_decoded_recording,
            camera_info: self.camera_info.clone(),
        };

        let replay_acq_time_ms = self.acq_time_ms;
        let raw_events = self.raw_events_required();
        let (tx, rx) = mpsc::channel();
        let path_for_thread = path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            let mut options = PipelineOptions::preview_only(1, 1);
            options.plugin_event_history = false;
            options.raw_events = raw_events;
            let result = EventFormatRegistry::default_registry()
                .open_replay_session(
                    &path_for_thread,
                    replay_acq_time_ms,
                    options,
                    Some(&worker_cancel),
                )
                .map_err(|err| format!("open replay file failed: {err}"));
            let _ = tx.send(result);
        });
        self.replay_open_task = Some(ReplayOpenTask {
            path: path.clone(),
            saved_live_state,
            rx,
            _cancel: ReplayOpenCancel(cancel),
        });
        self.replay_notice = Some("Opening replay...".into());
        self.last_error = None;
        self.camera_status = format!(
            "Opening {}…",
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        );
    }

    pub(super) fn finish_opened_replay(
        &mut self,
        path: PathBuf,
        saved_live_state: SavedLiveState,
        opened: OpenedReplaySession,
    ) {
        let OpenedReplaySession {
            controller,
            controls,
            info,
            device_info: replay_info,
            source,
        } = opened;
        let (display_config, display_mask_file, replay_notice) =
            self.load_replay_display_settings(&path, &info);

        self.set_replay_paused_internal(&controls, false);
        self.set_replay_speed_internal(&controls, 1.0);
        self.sync_pipeline_requirements(&controller);
        // Coverage is a per-session statement about this stream's live series.
        self.live_analysis_windows_seen = 0;
        self.live_analysis_windows_dispatched = 0;
        self.controller = Some(controller);
        self.last_preview_process_at = None;
        self.pending_preview_frame = None;
        self.texture = None;
        self.latest_frame = None;
        self.mode = AppMode::Replaying;
        self.sync_live_control_execution();
        self.with_active_viewer_mut(ViewerState::clear_session_state);
        self.clear_active_source_provenance();
        self.camera_info = Some(replay_info);
        self.config = display_config;
        let global = self.config.global.clone();
        self.apply_global_config(&global);
        if let Some(controller) = &self.controller {
            sync_acq_time_atomic(&controller.acq_time_us, self.acq_time_ms);
        }
        self.mask_file = display_mask_file;
        self.replay_notice = replay_notice;
        self.replay_path = Some(path.display().to_string());
        self.replay_controls = Some(controls);
        self.replay_file_info = Some(info);
        self.replay_source = Some(source);
        self.replay_paused = false;
        self.replay_finished = false;
        self.replay_pause_after_seek_frame = false;
        self.replay_pause_after_seek_target_timestamp_us = None;
        self.replay_pending_fraction = None;
        self.clear_replay_frame_history();
        self.replay_speed = 1.0;
        self.saved_live_state = Some(saved_live_state);
        self.reset_analysis();
        self.config_dirty = false;
        self.acq_dirty = false;
        self.last_error = None;
        let filename = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.camera_status = format!("Replaying {filename}.");
        if self.replay_notice.as_deref() == Some(UNFINISHED_RECORDING) {
            self.toast_queue
                .push(UNFINISHED_RECORDING, crate::toast::ToastTone::Warn);
        }
    }

    pub(super) fn poll_replay_open_task(&mut self) {
        let Some(task) = self.replay_open_task.take() else {
            return;
        };

        match task.rx.try_recv() {
            Ok(Ok(opened)) => {
                self.finish_opened_replay(task.path, task.saved_live_state, opened);
            }
            Ok(Err(err)) => {
                self.replay_notice = None;
                self.last_error = Some(err.clone());
                self.toast_queue.push(err, crate::toast::ToastTone::Error);
                self.camera_status =
                    "Camera idle. Current local settings will be used for the next recording."
                        .into();
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.replay_open_task = Some(task);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let msg = "replay open worker disconnected unexpectedly".to_owned();
                self.replay_notice = None;
                self.last_error = Some(msg.clone());
                self.toast_queue.push(msg, crate::toast::ToastTone::Error);
                self.camera_status =
                    "Camera idle. Current local settings will be used for the next recording."
                        .into();
            }
        }
    }

    pub(super) fn current_export_event_source(&self) -> Result<ExportEventSource, String> {
        self.replay_source
            .clone()
            .ok_or_else(|| "replay source is missing".to_owned())
    }

    pub(super) fn open_tiff_stack_export_dialog(&mut self) {
        let Some(path) = self.replay_path.as_ref().map(PathBuf::from) else {
            let msg = "replay path is missing".to_owned();
            self.last_error = Some(msg.clone());
            self.toast_queue.push(msg, crate::toast::ToastTone::Error);
            return;
        };
        let Some(info) = self.replay_file_info.as_ref() else {
            let msg = "replay file metadata is missing".to_owned();
            self.last_error = Some(msg.clone());
            self.toast_queue.push(msg, crate::toast::ToastTone::Error);
            return;
        };

        self.export_dialog
            .open_for_replay(&path, info, self.acq_time_ms, self.config.roi);
    }

    pub(super) fn start_tiff_stack_export(&mut self, mut params: TiffStackExportParams) {
        if self.export_task.is_some() {
            return;
        }

        let source = match self.current_export_event_source() {
            Ok(source) => source,
            Err(err) => {
                self.export_dialog.finish_error(err.clone());
                self.last_error = Some(err.clone());
                self.toast_queue.push(err, crate::toast::ToastTone::Error);
                return;
            }
        };

        params.output_path = ensure_extension(params.output_path, "tiff");
        let output_path = params.output_path.clone();
        let (tx, rx) = mpsc::channel();
        self.export_dialog.set_exporting(true);
        thread::spawn(move || {
            let result = export_tiff_stack(source, &params);
            let _ = tx.send(result);
        });
        self.export_task = Some(TiffStackExportTask { output_path, rx });
        self.last_error = None;
    }

    pub(super) fn poll_tiff_stack_export_task(&mut self) {
        let Some(task) = self.export_task.take() else {
            return;
        };

        match task.rx.try_recv() {
            Ok(Ok(frame_count)) => {
                self.export_dialog
                    .finish_success(frame_count, &task.output_path);
            }
            // The dialog stays open during an export and shows the result.
            Ok(Err(err)) => self.export_dialog.finish_error(err),
            Err(mpsc::TryRecvError::Empty) => {
                self.export_task = Some(task);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let message = "TIFF export task ended unexpectedly".to_owned();
                self.export_dialog.finish_error(message.clone());
                self.last_error = Some(message);
            }
        }
    }

    pub(super) fn load_replay_display_settings(
        &self,
        raw_path: &Path,
        info: &ReplayFileInfo,
    ) -> (CameraConfig, String, Option<String>) {
        let default_config = replay_pipeline_config(info, self.acq_time_ms);

        let Some(config_path) = replay_config_path(raw_path) else {
            return (
                default_config,
                String::new(),
                Some(
                    "The settings of this recording are not known. Default settings are shown."
                        .into(),
                ),
            );
        };

        if !config_path.is_file() {
            return (
                default_config,
                String::new(),
                Some(
                    "There is no settings file (.toml) next to this recording. Default settings are \
                     shown."
                        .into(),
                ),
            );
        }

        match CameraConfig::load_with_sensor(
            &config_path,
            info.width,
            info.height,
            info.metadata.pixel_pitch_nm,
        ) {
            Ok((config, _)) => {
                let mask_file = config
                    .pixel_mask
                    .mask_file
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                let notice = RecordingSidecar::load_from_path(&config_path)
                    .is_ok_and(|sidecar| sidecar.metadata.finished == Some(false))
                    .then(|| UNFINISHED_RECORDING.to_owned());
                (config, mask_file, notice)
            }
            Err(err) => (
                default_config,
                String::new(),
                Some(format!(
                    "The settings file {} could not be read. Default settings are shown. ({err})",
                    config_path.display()
                )),
            ),
        }
    }

    pub(super) fn start_pipeline_inner(
        &mut self,
        preview_only: bool,
    ) -> Result<PipelineController, String> {
        self.start_pipeline_inner_with_recording(preview_only, None, BTreeMap::new())
            .map(|(controller, _)| controller)
    }

    pub(super) fn start_pipeline_inner_with_recording(
        &mut self,
        preview_only: bool,
        explicit_output_path: Option<PathBuf>,
        recording_metadata: BTreeMap<String, String>,
    ) -> Result<(PipelineController, Option<PathBuf>), String> {
        self.sync_config_global_from_runtime();

        let previously_selected_driver_id = self.active_driver_id.clone();
        let opened = match self.active_driver_id.as_deref() {
            Some(id) => self
                .camera_registry
                .open(id, self.selected_device_id.as_deref()),
            None => self.camera_registry.open_first(),
        }
        .map_err(|e| camera_error_message("open camera failed", &e))?;
        let camera_info = opened.device_info().clone();
        let capabilities = opened.capabilities().clone();
        let driver_id = opened.descriptor.driver_id.clone();
        let opened_width = capabilities.geometry.width.max(1);
        let opened_height = capabilities.geometry.height.max(1);
        let decoded_recording = matches!(&opened.stream, CameraStream::DecodedBatches { .. });
        let source_is_virtual = self
            .camera_registry
            .driver(&driver_id)
            .is_some_and(|driver| driver.is_virtual());
        // `camera_info` is empty for a source that was selected but never opened.
        let driver_changed = self.camera_info.is_none()
            || previously_selected_driver_id.as_deref() != Some(driver_id.as_str());

        // A different model brings its own settings.
        let settings_replaced =
            self.adopt_config_for_camera(&driver_id, &camera_info, &capabilities);
        // Automatic fallback may open a different sensor than the configuration
        // was built for. Reconcile full-frame ROI and other capabilities only
        // for that transition; reopening the same driver must not overwrite
        // deliberate local edits.
        self.apply_discovered_capabilities(
            capabilities.clone(),
            driver_changed || settings_replaced,
        );
        if let Err(e) =
            capabilities.validate_config_with_geometry(&self.config, opened_width, opened_height)
        {
            return Err(format!("settings invalid for {}: {e}", camera_info.model));
        }
        self.camera_info = Some(camera_info.clone());
        if settings_replaced {
            self.announce_replaced_settings();
        }
        self.active_driver_id = Some(driver_id.clone());
        self.active_source_is_virtual = source_is_virtual;
        self.active_source_decoded_recording = decoded_recording;

        let (mut options, recording_path) = if preview_only {
            (
                PipelineOptions::preview_only(opened_width, opened_height),
                None,
            )
        } else {
            let output_path = match explicit_output_path {
                Some(path) => {
                    let output_path = normalize_recording_output_path(path, decoded_recording);
                    if fs::symlink_metadata(&output_path).is_ok() {
                        return Err(format!(
                            "recording target already exists: {}",
                            output_path.display()
                        ));
                    }
                    output_path
                }
                None => self.validated_output_path()?,
            };
            if let Some(parent) = output_path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    format!("failed creating output directory {}: {e}", parent.display())
                })?;
            }
            let mut opts = PipelineOptions::new(output_path.clone());
            opts.sensor_width = opened_width;
            opts.sensor_height = opened_height;
            opts.disk_writer_buffer_bytes = mib_to_bytes(self.disk_writer_buffer_mib);
            if self.record_sensor_telemetry {
                opts.sensor_telemetry = Some(SensorTelemetryOptions::default());
            }
            (opts, Some(output_path))
        };
        options.plugin_event_history = false;
        options.raw_events = self.raw_events_required();
        if !preview_only {
            let mut metadata = RecordingMetadata::from_context(&camera_info, &self.config)
                .with_driver_provenance(&driver_id, source_is_virtual)
                .with_annotations(RecordingAnnotations::default());
            metadata.extra.extend(recording_metadata);
            options.metadata = Some(metadata);
        }

        let controller = opened
            .spawn_pipeline(self.config.clone(), options)
            .map_err(|e| format!("pipeline start failed: {e}"))?;
        sync_acq_time_atomic(&controller.acq_time_us, self.acq_time_ms);
        Ok((controller, recording_path))
    }

    pub(super) fn set_replay_paused_internal(&self, controls: &ReplayControls, paused: bool) {
        controls.paused.store(paused, Ordering::Relaxed);
    }

    pub(super) fn set_replay_speed_internal(&self, controls: &ReplayControls, speed: f32) {
        let speed_bits = speed.to_bits();
        let previous = controls.speed_bits.swap(speed_bits, Ordering::Relaxed);
        if previous != speed_bits {
            controls.speed_epoch.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A jump reads ahead at full speed. Shortly after its target the reader
    /// slows down, so that playing on does not start with a burst.
    fn slow_reading_after(&self, controls: &ReplayControls, target_us: u64) {
        let margin_us = self.acq_time_ms.max(1).saturating_mul(2_000);
        controls
            .slow_from_us
            .store(target_us.saturating_add(margin_us), Ordering::Relaxed);
    }

    /// Play and pause. At the end, playing starts over.
    pub(super) fn toggle_replay(&mut self) {
        if self.replay_finished {
            self.reopen_replay_at_fraction(0.0, false);
        } else {
            self.set_replay_paused(!self.replay_paused);
            // Pausing dropped the plugins' results, and no further image comes
            // to replace them. Not in `set_replay_paused`: showing an analysis
            // run pauses too, and must keep the results of the run.
            if self.replay_paused {
                if let Some(frame) = self.latest_frame.clone() {
                    self.run_analysis(&frame);
                }
            }
        }
    }

    pub(super) fn set_replay_paused(&mut self, paused: bool) {
        // A stream that has been read to its end cannot continue from an
        // earlier moment.
        let used_up = self
            .controller
            .as_ref()
            .is_none_or(PipelineController::is_finished);
        if !paused && (used_up || self.replay_has_display_override()) {
            self.reopen_replay_at_fraction(self.current_replay_fraction(), false);
            return;
        }

        let Some(controls) = &self.replay_controls else {
            return;
        };
        self.set_replay_paused_internal(controls, paused);
        if let Some(controller) = &self.controller {
            if paused {
                controller.hold_preview();
            } else {
                controller.resume_preview();
            }
        }
        if !paused {
            controls.slow_from_us.store(u64::MAX, Ordering::Relaxed);
            // Resuming can interrupt a seek sprint; make sure playback runs at
            // the user's speed, not the sprint's unthrottled speed.
            self.set_replay_speed_internal(controls, self.replay_speed);
            // Time counts from here. The reader may have waited for the paused
            // preview and would catch up with a burst.
            controls.speed_epoch.fetch_add(1, Ordering::Relaxed);
        }
        self.replay_paused = paused;
        if !paused {
            self.replay_pause_after_seek_frame = false;
            self.replay_pause_after_seek_target_timestamp_us = None;
        } else {
            self.notify_live_discontinuity(PluginDiscontinuity::Seek);
        }
    }

    pub(super) fn preview_display_settings(&self) -> PreviewDisplaySettings {
        self.with_active_viewer(ViewerState::preview_display_settings)
    }

    pub(super) fn preview_histogram_request(&self) -> PreviewHistogramRequest {
        self.with_active_viewer(ViewerState::preview_histogram_request)
    }

    pub(super) fn apply_aux_window_changes(&mut self, ctx: &egui::Context, aux: ViewerAuxChanges) {
        if aux.contrast_changed || aux.histogram_visibility_changed {
            self.refresh_preview_if_needed(ctx, true);
        }
    }

    pub(super) fn render_preview_texture_payload(
        &mut self,
        ctx: &egui::Context,
        frame: &PreviewFrame,
    ) -> Result<PreviewDisplayTexture, String> {
        let (preview_mode, time_surface_tau_us) =
            self.with_active_viewer(|viewer| (viewer.preview_mode, viewer.time_surface_tau_us));
        let settings = self.preview_display_settings();
        self.preview_renderer.render(
            PreviewRenderRequest {
                ctx,
                frame,
                settings,
                mode: preview_mode,
                time_surface_tau_us,
            },
            &mut self.preview_perf,
        )
    }

    pub(super) fn render_preview_texture_from_frame(
        &mut self,
        ctx: &egui::Context,
        frame: &PreviewFrame,
    ) -> Result<(), String> {
        match self.render_preview_texture_payload(ctx, frame) {
            Ok(texture) => {
                self.texture = Some(texture);
                Ok(())
            }
            Err(err) if self.preview_renderer.is_wgpu() => {
                self.preview_renderer = PreviewRenderer::cpu_fallback();
                self.preview_renderer_notice = Some(format!(
                    "WGPU preview renderer failed at runtime and was replaced with the CPU fallback: {err}"
                ));
                let texture = self.render_preview_texture_payload(ctx, frame)?;
                self.texture = Some(texture);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn refresh_preview_texture_from_latest_frame(&mut self, ctx: &egui::Context) {
        let Some(frame) = self.latest_frame.clone() else {
            return;
        };
        if let Err(err) = self.render_preview_texture_from_frame(ctx, &frame) {
            let msg = format!("preview render failed: {err}");
            self.last_error = Some(msg.clone());
            self.toast_queue.push(msg, crate::toast::ToastTone::Error);
        }
    }

    pub(super) fn apply_preview_histogram(&mut self, histogram: Vec<u64>) {
        self.with_active_viewer_mut(|viewer| viewer.apply_histogram(histogram));
    }

    pub(super) fn apply_preview_auto_histogram(&mut self, histogram: &[u64]) {
        self.with_active_viewer_mut(|viewer| viewer.apply_auto_histogram(histogram));
    }

    pub(super) fn update_preview_histogram_from_frame(&mut self, frame: &PreviewFrame) {
        let request = self.preview_histogram_request();
        if request == PreviewHistogramRequest::None {
            return;
        }

        let histogram_started = Instant::now();
        let (preview_mode, time_surface_tau_us) =
            self.with_active_viewer(|viewer| (viewer.preview_mode, viewer.time_surface_tau_us));

        match request {
            PreviewHistogramRequest::None => unreachable!("handled by early return above"),
            PreviewHistogramRequest::AutoContrast => {
                if let Some(histogram) = cached_frame_histogram(frame, preview_mode) {
                    let histogram = histogram.to_vec();
                    self.apply_preview_auto_histogram(&histogram);
                    self.preview_perf
                        .record_histogram(histogram_started.elapsed());
                    return;
                }
                let (gpu_histogram, gpu_histogram_failed) = match self
                    .preview_renderer
                    .compute_histogram(frame, preview_mode, time_surface_tau_us, request)
                {
                    Ok(histogram) => (histogram, false),
                    Err(err) => {
                        self.preview_renderer_notice = Some(format!(
                            "WGPU histogram computation failed; using the CPU histogram fallback instead: {err}"
                        ));
                        (None, true)
                    }
                };
                if let Some(histogram) = gpu_histogram {
                    self.apply_preview_auto_histogram(&histogram);
                } else if gpu_histogram_failed
                    || !(preview_mode == PreviewMode::TimeSurface
                        && self.preview_renderer.is_wgpu()
                        && frame.raw_events_available())
                {
                    let display_max = self.with_active_viewer(|viewer| {
                        compute_auto_contrast_max(
                            frame,
                            preview_mode,
                            time_surface_tau_us,
                            viewer.contrast_settings.auto_percentile,
                        )
                    });
                    self.with_active_viewer_mut(|viewer| {
                        viewer.apply_auto_contrast_max(display_max);
                    });
                }
            }
            PreviewHistogramRequest::Full => {
                let histogram = match self.preview_renderer.compute_histogram(
                    frame,
                    preview_mode,
                    time_surface_tau_us,
                    request,
                ) {
                    Ok(Some(histogram)) => histogram,
                    Ok(None)
                        if preview_mode == PreviewMode::TimeSurface
                            && self.preview_renderer.is_wgpu()
                            && frame.raw_events_available() =>
                    {
                        return
                    }
                    Ok(None) => compute_frame_histogram(frame, preview_mode, time_surface_tau_us),
                    Err(err) => {
                        self.preview_renderer_notice = Some(format!(
                            "WGPU histogram computation failed; using the CPU histogram fallback instead: {err}"
                        ));
                        compute_frame_histogram(frame, preview_mode, time_surface_tau_us)
                    }
                };
                self.apply_preview_histogram(histogram);
            }
        }
        self.preview_perf
            .record_histogram(histogram_started.elapsed());
    }

    pub(super) fn refresh_preview_if_needed(
        &mut self,
        ctx: &egui::Context,
        settings_changed: bool,
    ) {
        if !settings_changed || !self.active_investigation_layout().shows_2d() {
            return;
        }
        let Some(frame) = self.latest_frame.clone() else {
            return;
        };
        self.update_preview_histogram_from_frame(&frame);
        if self.mode != AppMode::Idle {
            self.refresh_preview_texture_from_latest_frame(ctx);
        }
    }

    pub(super) fn set_replay_speed(&mut self, speed: f32) {
        let Some(controls) = &self.replay_controls else {
            return;
        };
        self.set_replay_speed_internal(controls, speed);
        self.replay_speed = speed;
    }

    pub(super) fn step_replay(&mut self, ctx: &egui::Context, frame_steps: i64) {
        if self.mode != AppMode::Replaying || frame_steps == 0 {
            return;
        }

        if let Some(target_cursor) = replay_history_step_target(
            self.replay_frame_history.len(),
            self.replay_history_cursor(),
            frame_steps,
        ) {
            if let Some(snapshot) = self.replay_frame_history.get(target_cursor).cloned() {
                self.apply_replay_frame_snapshot(ctx, snapshot, target_cursor);
                self.analyze_revisited_frame();
                return;
            }
        }

        let Some((first_timestamp_us, total_duration_us)) = self
            .replay_file_info
            .as_ref()
            .map(|info| (info.first_timestamp_us, info.total_duration_us))
        else {
            self.last_error = Some("replay file metadata is missing".into());
            return;
        };

        let target_time_us = replay_step_target_time_us(
            self.current_replay_time_us(),
            self.published_acq_time_ms().saturating_mul(1_000),
            frame_steps,
            total_duration_us,
        );
        let target_fraction = replay_fraction_from_time(target_time_us, total_duration_us);
        let controller_active = self.replay_controls.is_some()
            && self
                .controller
                .as_ref()
                .is_some_and(|ctrl| !ctrl.is_finished());

        if replay_step_uses_current_controller(
            frame_steps,
            self.replay_paused,
            self.replay_finished,
            controller_active,
        ) {
            self.step_replay_forward_from_current(
                first_timestamp_us.saturating_add(target_time_us),
                target_fraction,
            );
            return;
        }

        self.seek_replay(target_fraction);
    }

    /// An image from the frame history skips the pipeline, so the plugins would
    /// keep showing the results of the image before it. The results of an
    /// analysis run cover the whole recording and stay.
    pub(super) fn analyze_revisited_frame(&mut self) {
        if matches!(
            self.runtime_snapshot_source,
            Some(RuntimeSnapshotSource::Run(_))
        ) {
            return;
        }
        let Some(frame) = self.latest_frame.clone() else {
            return;
        };
        self.notify_live_discontinuity(PluginDiscontinuity::Seek);
        self.run_analysis(&frame);
    }

    pub(super) fn step_replay_forward_from_current(
        &mut self,
        target_timestamp_us: u64,
        target_fraction: f32,
    ) {
        let Some(controls) = self.replay_controls.clone() else {
            return;
        };

        if let Some(controller) = &self.controller {
            controller.jump_preview(PreviewJump {
                target_us: target_timestamp_us,
                then_wait: true,
            });
        }
        self.set_replay_paused_internal(&controls, false);
        // Sprint to the step target unthrottled; the user's speed is restored
        // when the target frame is displayed.
        self.set_replay_speed_internal(&controls, f32::INFINITY);
        self.slow_reading_after(&controls, target_timestamp_us);
        self.replay_paused = true;
        self.replay_finished = false;
        self.replay_pause_after_seek_frame = true;
        self.replay_pause_after_seek_target_timestamp_us = Some(target_timestamp_us);
        self.replay_pending_fraction = Some(target_fraction);
        self.last_error = None;
    }

    pub(super) fn seek_replay(&mut self, fraction: f32) {
        if self.mode != AppMode::Replaying {
            return;
        }

        let desired_paused = self.replay_paused || self.replay_finished;
        self.reopen_replay_at_fraction(fraction, desired_paused);
    }

    /// When replay is paused, seek the transport to the anchor timestamp of
    /// the selected row so the 2D/3D and plugin frames align with it.
    pub(super) fn maybe_auto_seek_to_row(&mut self, row_key: &StableRowKey) {
        if self.mode != AppMode::Replaying || !self.replay_paused {
            return;
        }
        let Some(info) = self.replay_file_info.clone() else {
            return;
        };
        let schema = {
            let Some(dataset) = self.host_view_registry.dataset(&row_key.dataset_id) else {
                return;
            };
            match &dataset.descriptor.kind {
                HostDatasetKind::TableV1(schema) => schema.clone(),
                _ => return,
            }
        };
        self.ensure_host_view_dataset_cached(&row_key.dataset_id);
        let fraction = (|| -> Option<f32> {
            let entry = self.host_view_dataset_cache.get(&row_key.dataset_id);
            let generation = entry.map(|entry| entry.effective_generation).unwrap_or(0);
            let table = cached_table(entry).ok().flatten()?;
            let row = (0..table.row_count()).find(|row| {
                row_key_for_row(&row_key.dataset_id, generation, &schema, table, *row) == *row_key
            })?;
            let anchor_us = schema.row_anchor_timestamp_us(table, row)?;
            let relative = anchor_us.saturating_sub(info.first_timestamp_us);
            Some(replay_fraction_from_time(relative, info.total_duration_us))
        })();
        if let Some(fraction) = fraction {
            self.seek_replay(fraction);
        }
    }

    pub(super) fn reopen_replay_at_fraction(&mut self, fraction: f32, desired_paused: bool) {
        let Some(source) = self.replay_source.clone() else {
            self.last_error = Some("replay source is missing".into());
            return;
        };
        let info = source.info().clone();
        self.clear_replay_frame_history();

        if let Some(controller) = self.controller.take() {
            self.reset_plugin_analysis_after_discontinuity(PluginDiscontinuity::Seek);
            if let Err(err) = controller.shutdown() {
                self.last_error = Some(format!("pipeline shutdown failed: {err}"));
            }
        }

        let fraction = fraction.clamp(0.0, 1.0);
        let target_time_us = replay_time_from_fraction(fraction, info.total_duration_us);
        let target_timestamp_us = info.first_timestamp_us.saturating_add(target_time_us);
        // When a paused scrub lands at T with the 3D view open, start decoding
        // one 3D time window earlier so the point cloud can show [T - window,
        // T] instead of a single acquisition frame. The reopened pipeline
        // sprints to T unthrottled and only the first frame reaching T is
        // displayed.
        let lookback_us = if desired_paused && self.active_investigation_layout().shows_3d() {
            self.with_active_viewer(|viewer| {
                (f64::from(viewer.workspace.point_cloud.time_window_ms) * 1_000.0).round() as u64
            })
        } else {
            0
        };
        let decode_time_us = target_time_us.saturating_sub(lookback_us);
        let decode_fraction = replay_fraction_from_time(decode_time_us, info.total_duration_us);
        let mut options = PipelineOptions::preview_only(info.width, info.height);
        options.plugin_event_history = false;
        options.raw_events = self.raw_events_required();
        options.preview_jump = Some(PreviewJump {
            target_us: target_timestamp_us,
            then_wait: desired_paused,
        });
        let reopen_result = source
            .reopen_at_fraction(decode_fraction, self.acq_time_ms, options)
            .map_err(|err| format!("seek pipeline start failed: {err}"));
        let (controller, controls) = match reopen_result {
            Ok(result) => result,
            Err(err) => {
                self.replay_finished = true;
                self.replay_paused = true;
                self.replay_pending_fraction = None;
                self.last_error = Some(err);
                if let Some(existing_controls) = &self.replay_controls {
                    existing_controls.paused.store(true, Ordering::Relaxed);
                }
                return;
            }
        };

        let pause_after_first_frame = desired_paused;
        self.set_replay_paused_internal(&controls, false);
        // Paused seeks sprint to the target unthrottled; the user's speed is
        // restored when the target frame is displayed.
        let seek_speed = if pause_after_first_frame {
            f32::INFINITY
        } else {
            self.replay_speed
        };
        self.set_replay_speed_internal(&controls, seek_speed);
        if desired_paused {
            self.slow_reading_after(&controls, target_timestamp_us);
        }
        self.sync_pipeline_requirements(&controller);
        // Coverage is a per-session statement about this stream's live series.
        self.live_analysis_windows_seen = 0;
        self.live_analysis_windows_dispatched = 0;
        self.controller = Some(controller);
        if let Some(controller) = &self.controller {
            sync_acq_time_atomic(&controller.acq_time_us, self.acq_time_ms);
        }
        self.last_preview_process_at = None;
        self.pending_preview_frame = None;
        self.replay_controls = Some(controls);
        self.replay_file_info = Some(info);
        self.replay_paused = desired_paused;
        self.replay_finished = false;
        self.replay_pause_after_seek_frame = pause_after_first_frame;
        self.replay_pause_after_seek_target_timestamp_us =
            pause_after_first_frame.then_some(target_timestamp_us);
        self.replay_pending_fraction = Some(fraction);
        self.last_error = None;
        self.with_active_viewer_mut(ViewerState::clear_session_state);
        self.camera_status = format!(
            "Replaying {}.",
            self.replay_path
                .as_deref()
                .map(Path::new)
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .or_else(|| self.replay_path.clone())
                .unwrap_or_else(|| "stream".to_owned())
        );
        self.preview_renderer.reset();
        self.investigation_scene_cache = None;
        reset_preview_render_cache();
    }

    pub(super) fn restart_replay(&mut self) {
        self.seek_replay(0.0);
    }

    pub(super) fn restore_saved_live_state(&mut self) {
        if let Some(saved) = self.saved_live_state.take() {
            self.config = saved.config;
            self.mask_file = saved.mask_file;
            self.active_driver_id = saved
                .active_driver_id
                .filter(|driver_id| self.camera_registry.driver(driver_id).is_some());
            if self.active_driver_id.is_some() {
                self.selected_device_id = saved.selected_device_id;
                self.active_source_is_virtual = saved.active_source_is_virtual;
                self.active_source_decoded_recording = saved.active_source_decoded_recording;
                self.camera_info = saved.camera_info;
            } else {
                self.clear_active_source_provenance();
                self.camera_info = None;
            }
            let global = self.config.global.clone();
            self.apply_global_config(&global);
        }
    }

    pub(super) fn clear_replay_state(&mut self) {
        self.replay_controls = None;
        self.replay_file_info = None;
        self.replay_source = None;
        self.replay_paused = false;
        self.replay_finished = false;
        self.replay_pause_after_seek_frame = false;
        self.replay_pause_after_seek_target_timestamp_us = None;
        self.replay_pending_fraction = None;
        self.clear_replay_frame_history();
        self.replay_speed = 1.0;
        self.replay_notice = None;
        self.replay_path = None;
        if self.export_task.is_none() {
            self.export_dialog = ExportDialog::default();
        }
        self.restore_saved_live_state();
    }

    pub(super) fn stop_pipeline(&mut self) {
        self.stop_pipeline_with_failure(None);
    }

    pub(super) fn stop_pipeline_with_failure(&mut self, pipeline_failure: Option<String>) {
        self.stop_pipeline_with_failure_and_natural_finish(pipeline_failure, false);
    }

    fn stop_pipeline_after_natural_finish(&mut self) {
        self.stop_pipeline_with_failure_and_natural_finish(None, true);
    }

    fn stop_pipeline_with_failure_and_natural_finish(
        &mut self,
        mut pipeline_failure: Option<String>,
        natural_finish: bool,
    ) {
        let was_replaying = self.mode == AppMode::Replaying;
        if let Some(pending) = self.pending_camera_configuration.take() {
            self.reject_plugin_host_command(
                pending.source_plugin_id,
                pending.request_id,
                "camera_configuration_interrupted",
                "the camera pipeline stopped before the configuration could be confirmed",
            );
        }
        let plugin_recording = self.plugin_recording_session.take();
        let recording_duration_us = self
            .controller
            .as_ref()
            .and_then(|controller| controller.stats_snapshot().recording_duration_us)
            .unwrap_or_default();
        let mut final_stats = PipelineStatsSnapshot::default();
        if let Some(controller) = self.controller.take() {
            let (stats, stopped) = controller.shutdown_with_report();
            final_stats = stats;
            if let Err(e) = stopped {
                let msg = format!("Stopping failed: {e}");
                crate::diagnostics::error(&msg);
                pipeline_failure.get_or_insert_with(|| msg.clone());
                self.last_error = Some(msg.clone());
                self.toast_queue.push(msg, crate::toast::ToastTone::Error);
            }
        }
        if was_replaying {
            self.clear_replay_state();
        }
        self.python_stream_name = None;
        self.pending_preview_frame = None;
        self.last_preview_process_at = None;
        if !natural_finish {
            self.texture = None;
            self.preview_renderer.reset();
            self.preview_perf.reset();
            self.latest_frame = None;
            self.clear_replay_frame_history();
            self.preview_renderer.reset();
            self.investigation_scene_cache = None;
            reset_preview_render_cache();
            self.with_active_viewer_mut(|viewer| {
                viewer.clear_session_state();
                viewer.line_profile_tool.clear();
                viewer.ruler_tool.clear();
                viewer.annotation_manager = Default::default();
            });
            self.reset_analysis();
        }
        // Natural EOF deliberately retains the final texture/frame, viewer
        // scene, analysis output and current epoch for the Idle draw.
        self.natural_eof_analysis = None;
        self.mode = AppMode::Idle;
        self.revalidate_idle_driver_selection();
        let finished_recording = self.active_recording_path.take();
        self.sync_live_control_execution();
        self.camera_status = match &finished_recording {
            // Name the file that was actually written — it is often not the
            // path in the output field.
            Some(path) => format!("Camera idle. Last recording written to {}.", path.display()),
            None => {
                "Camera idle. Current local settings will be used for the next recording.".into()
            }
        };
        if let Some(path) = finished_recording {
            if plugin_recording.is_none() {
                crate::diagnostics::note("no recording running");
            }
            self.statistics.confirm_on_drive(&path);
            let report = RecordingReport::new(path, final_stats, pipeline_failure.clone());
            self.toast_queue.push(
                report.summary(),
                match report.health() {
                    Health::Complete => crate::toast::ToastTone::Success,
                    Health::Notes => crate::toast::ToastTone::Warn,
                    Health::PossibleGaps | Health::Incomplete => crate::toast::ToastTone::Error,
                },
            );
            self.last_recording = Some(report);
        }
        if let Some(session) = plugin_recording {
            self.toast_queue.push(
                format!("Plugin recording '{}' is being finalized", session.run_id),
                crate::toast::ToastTone::Warn,
            );
            self.start_plugin_recording_finalize(
                session,
                recording_duration_us,
                pipeline_failure,
                natural_finish,
            );
        }
    }

    pub(super) fn start_plugin_recording_finalize(
        &mut self,
        session: PluginRecordingSession,
        duration_us: u64,
        pipeline_failure: Option<String>,
        natural_finish: bool,
    ) {
        let (tx, rx) = mpsc::channel();
        // Configuration owners need no intermediate preview. They can open
        // the next recording directly or request a confirmed configuration update.
        let auto_restart_preview = !natural_finish
            && should_resume_plugin_preview(
                session.stop_request_id.is_some(),
                pipeline_failure.is_some(),
                self.camera_configuration_workflow_active(),
            );
        let request_id = session.receipt_request_id();
        thread::spawn(move || {
            let outcome =
                recording_finalize_outcome(&session.raw_path, duration_us, pipeline_failure);
            let _ = tx.send(PluginRecordingFinalizeResult {
                source_plugin_id: session.source_plugin_id,
                reply: HostCommandReply {
                    request_id,
                    outcome,
                },
                auto_restart_preview,
            });
        });
        self.plugin_recording_finalize_task = Some(PluginRecordingFinalizeTask { rx });
    }

    pub(super) fn finish_replay(&mut self) {
        if let Some(controller) = self.controller.take() {
            if let Err(err) = controller.shutdown() {
                let msg = format!("pipeline shutdown failed: {err}");
                self.last_error = Some(msg.clone());
                self.toast_queue.push(msg, crate::toast::ToastTone::Error);
            }
        }

        if let (Some(controls), Some(info)) = (&self.replay_controls, &self.replay_file_info) {
            controls.paused.store(true, Ordering::Relaxed);
            controls
                .bytes_read
                .store(info.data_len(), Ordering::Relaxed);
        }

        self.replay_finished = true;
        self.replay_paused = true;
        self.replay_pause_after_seek_frame = false;
        self.replay_pause_after_seek_target_timestamp_us = None;
        self.replay_pending_fraction = None;
        if self.last_error.is_none() {
            self.camera_status = "Replay finished.".into();
        }
    }

    /// A problem that leaves the stream running: tell the user, and take a
    /// waiting plugin out of its uncertainty.
    fn handle_pipeline_warning(&mut self, warning: PipelineWarning) {
        if let PipelineWarning::SettingsRefused(reason) = &warning {
            if let Some(pending) = self.pending_camera_configuration.take() {
                self.refuse_pending_camera_configuration(
                    pending,
                    "camera_configuration_refused",
                    format!("the camera refused the configuration: {reason}"),
                );
                return;
            }
            // The panel shows values that the sensor does not have.
            self.config_dirty = true;
        }
        let message = warning.to_string();
        self.last_error = Some(message.clone());
        self.toast_queue
            .push(message, crate::toast::ToastTone::Error);
    }

    /// Whether a paused replay shows a moment before the end of the file.
    fn replay_shows_an_earlier_moment(&self) -> bool {
        self.replay_paused
            && !self.replay_pause_after_seek_frame
            && self
                .replay_file_info
                .as_ref()
                .zip(self.replay_displayed_time_us())
                .is_some_and(|(info, time_us)| time_us < info.total_duration_us)
    }

    pub(super) fn poll_pipeline_state(&mut self) {
        while let Some(warning) = self
            .controller
            .as_ref()
            .and_then(PipelineController::try_recv_warning)
        {
            self.handle_pipeline_warning(warning);
        }
        let maybe_error = self
            .controller
            .as_ref()
            .and_then(|ctrl| ctrl.try_recv_error());
        if let Some(err) = maybe_error {
            self.last_error = Some(err.clone());
            self.toast_queue.push(err, crate::toast::ToastTone::Error);
            self.stop_pipeline_with_failure(self.last_error.clone());
            return;
        }

        let replay_finished = self.mode == AppMode::Replaying
            && self
                .controller
                .as_ref()
                .is_some_and(PipelineController::is_finished);
        if replay_finished && self.replay_shows_an_earlier_moment() {
            // The file was read to its end, but the user looks at a moment
            // before it. The picture and the position stay there.
            return;
        }
        if replay_finished {
            self.last_error = None;
            self.finish_replay();
            return;
        }

        let live_source_finished = matches!(self.mode, AppMode::Previewing | AppMode::Recording)
            && self.python_stream_name.is_none()
            // A throttled final frame still owns analysis and display delivery.
            // Let update_preview_texture release it before tearing down the
            // session and finalizing the recording.
            && self.pending_preview_frame.is_none()
            && self
                .controller
                .as_ref()
                .is_some_and(PipelineController::is_finished);
        if live_source_finished {
            if matches!(
                self.natural_eof_analysis,
                Some(NaturalEofAnalysis::AwaitingResult(_))
            ) {
                self.camera_status = "Source finished. Applying final analysis…".into();
                return;
            }
            let finished_recording = self.active_recording_path.clone();
            self.stop_pipeline_after_natural_finish();
            if self.last_error.is_none() {
                self.camera_status = match finished_recording {
                    Some(path) => format!(
                        "Source finished. Recording finalized at {}.",
                        path.display()
                    ),
                    None => "Source finished. Camera idle.".into(),
                };
                self.toast_queue
                    .push("Source finished", crate::toast::ToastTone::Info);
            }
            return;
        }

        let python_finished = self.mode == AppMode::Previewing
            && self.python_stream_name.is_some()
            && self
                .controller
                .as_ref()
                .is_some_and(PipelineController::is_finished);
        if python_finished && self.last_error.is_none() {
            let name = self
                .python_stream_name
                .as_deref()
                .unwrap_or("Python event stream");
            self.camera_status = format!("{name} finished. Last frame remains visible.");
        }
    }

    pub(super) fn apply_runtime_changes(&mut self) {
        // Reconfiguring the sensor mid-recording is visible in the recorded
        // data (bias/ROI/filter changes take effect immediately), so ask for
        // an explicit confirmation instead of applying silently.
        if self.mode == AppMode::Recording && self.config_dirty && self.controller.is_some() {
            self.apply_settings_confirm_open = true;
            return;
        }
        self.apply_runtime_changes_now();
    }

    /// Advance the in-app updater once per frame: drain the background check,
    /// draw its window, and surface the outcome.
    pub(super) fn drive_updates(&mut self, ctx: &egui::Context) {
        let busy = self.update_blocker();
        let actions = [self.updates.poll(ctx), self.updates.window(ctx, busy)];

        for action in actions {
            match action {
                crate::updates::UpdateAction::None => {}
                crate::updates::UpdateAction::Toast(message, tone) => {
                    self.toast_queue.push(message, tone);
                }
                // The replacement is already installed and launched, or an
                // installer is waiting for this process to release its files.
                crate::updates::UpdateAction::Quit => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    /// Work that must finish before the binary underneath it may be replaced.
    ///
    /// The version of AugurRS that produced a dataset is written into its
    /// sidecar, so swapping binaries mid-acquisition would leave that record
    /// describing a build that never wrote the file.
    pub(super) fn update_blocker(&self) -> Option<&'static str> {
        if self.mode == AppMode::Recording {
            return Some("A recording");
        }
        if self.analysis_runs.any_running() {
            return Some("An analysis run");
        }
        if self.plugin_recording_finalize_task.is_some() {
            return Some("Recording finalization and receipt submission");
        }
        None
    }

    /// Closing the window ends a running recording, so it asks first. It also
    /// waits until the drive has the last recording. Asking again skips the
    /// wait, because a broken drive may never answer.
    pub(super) fn guard_close(&mut self, ctx: &egui::Context) {
        let requested = ctx.input(|input| input.viewport().close_requested());
        if requested && self.mode == AppMode::Recording {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_confirm_open = true;
        } else if requested && self.statistics.waits_for_drive() && !self.close_when_stored {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_when_stored = true;
            self.toast_queue.push(
                "AugurRS closes as soon as the drive has stored the recording.",
                crate::toast::ToastTone::Info,
            );
        }
        if self.close_when_stored && !self.statistics.waits_for_drive() {
            self.close_when_stored = false;
            // A message about a damaged recording must stay on the screen.
            if !self.last_recording.as_ref().is_some_and(|report| {
                report.error.is_some() || matches!(report.on_drive, OnDrive::Failed(_))
            }) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if !self.close_confirm_open {
            return;
        }
        if self.mode != AppMode::Recording {
            self.close_confirm_open = false;
            return;
        }
        let mut open = true;
        let mut close = false;
        let mut keep = false;
        crate::theme::window(ctx, "A recording is running")
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(380.0);
                ui.label("Closing AugurRS ends the recording. Everything up to now is saved.");
                ui.add_space(crate::theme::sp::SP_2);
                ui.horizontal(|ui| {
                    keep = ui
                        .add(crate::theme::primary_button("Keep recording"))
                        .clicked();
                    close = ui.button("Stop and close").clicked();
                });
            });
        if close {
            self.stop_pipeline();
            self.close_when_stored = true;
            ctx.request_repaint();
        }
        self.close_confirm_open &= open
            && !keep
            && !close
            && !crate::theme::closed_by_escape(ctx, "A recording is running");
    }

    pub(super) fn render_apply_settings_confirm(&mut self, ctx: &egui::Context) {
        if !self.apply_settings_confirm_open {
            return;
        }
        if self.mode != AppMode::Recording {
            // The recording ended while the dialog was open; nothing to guard.
            self.apply_settings_confirm_open = false;
            self.apply_runtime_changes_now();
            return;
        }
        let mut open = true;
        let mut apply = false;
        let mut cancel = false;
        crate::theme::window(ctx, "Apply settings while recording?")
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(
                    "A recording is running. Applying settings reconfigures the \
                     sensor immediately, so the change (and a brief sensor \
                     disturbance around it) becomes part of the recorded data.",
                );
                ui.small(
                    "The recording continues, and the change is noted in its description file \
                     with the time.",
                );
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add(crate::theme::primary_button("Apply to recording"))
                        .clicked()
                    {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if apply {
            self.apply_settings_confirm_open = false;
            self.apply_runtime_changes_now();
        } else if cancel
            || !open
            || crate::theme::closed_by_escape(ctx, "Apply settings while recording?")
        {
            self.apply_settings_confirm_open = false;
        }
    }

    pub(super) fn apply_runtime_changes_now(&mut self) {
        let _ = self.apply_runtime_changes_now_with_feedback(true);
    }

    pub(super) fn apply_runtime_changes_now_with_feedback(
        &mut self,
        report_success: bool,
    ) -> Result<Option<u64>, String> {
        self.sync_config_global_from_runtime();

        // Without a pipeline there is no camera to send anything to. Saying so
        // beats the silent no-op this used to be: the edits are kept and take
        // effect on the next preview or recording.
        let Some(ctrl) = &self.controller else {
            let msg = "No camera is running — the edited settings are kept and \
                       applied when you start Preview or Record."
                .to_owned();
            self.toast_queue.push(msg, crate::toast::ToastTone::Info);
            return Ok(None);
        };

        let mut configuration_generation = None;
        if self.config_dirty {
            if let Err(e) = self.camera_capabilities.validate_config_with_geometry(
                &self.config,
                self.sensor_width,
                self.sensor_height,
            ) {
                let msg = format!("settings invalid: {e}");
                self.last_error = Some(msg.clone());
                self.toast_queue
                    .push(msg.clone(), crate::toast::ToastTone::Error);
                return Err(msg);
            }
            let generation = ctrl
                .try_apply_settings(self.config.clone())
                .map_err(|error| {
                    let message = format!("failed sending runtime settings: {error}");
                    self.last_error = Some(message.clone());
                    self.toast_queue
                        .push(message.clone(), crate::toast::ToastTone::Error);
                    message
                })?;
            configuration_generation = Some(generation);
            self.config_dirty = false;
        }

        if self.acq_dirty {
            sync_acq_time_atomic(&ctrl.acq_time_us, self.acq_time_ms);
            self.acq_dirty = false;
        }

        self.last_error = None;
        if report_success {
            self.toast_queue.push(
                "Settings sent to the camera",
                crate::toast::ToastTone::Success,
            );
        }
        Ok(configuration_generation)
    }

    pub(super) fn update_preview_texture(&mut self, ctx: &egui::Context) {
        let Some(frame_rx) = self.controller.as_ref().map(|ctrl| ctrl.frame_rx.clone()) else {
            return;
        };

        // While a replay is paused, the images after the shown one stay in the
        // queue. The next step or playing on takes them.
        if self.mode == AppMode::Replaying
            && self.replay_paused
            && !self.replay_pause_after_seek_frame
            && self.latest_frame.is_some()
        {
            return;
        }

        let dequeue_started = Instant::now();
        let seek_target_us = (self.mode == AppMode::Replaying
            && self.replay_pause_after_seek_frame)
            .then_some(self.replay_pause_after_seek_target_timestamp_us)
            .flatten();
        let mut newest_frame = self.pending_preview_frame.take();
        let mut seek_target_frame: Option<PreviewFrame> = None;
        let mut drained_frame = false;
        // Images from before a plugin was on do not count as left out by it.
        let plugins_on = self.runtime_plugins_enabled();
        // An image that waited for its turn can already be the wanted one.
        if newest_frame.as_ref().is_some_and(|frame| {
            seek_target_us.is_some_and(|target_us| frame.window_end_us >= target_us)
        }) {
            seek_target_frame = newest_frame.take();
        }
        while seek_target_frame.is_none() {
            let Ok(frame) = frame_rx.try_recv() else {
                break;
            };
            drained_frame = true;
            if plugins_on {
                self.live_analysis_windows_seen = self.live_analysis_windows_seen.saturating_add(1);
            }
            // Trigger edges ride on individual preview frames, but frames are
            // dropped freely below (drain-to-newest, process throttle). Bank
            // every drained frame's edges so the next *processed* frame
            // carries the complete trigger history to the plugins.
            self.carried_external_triggers
                .extend_from_slice(&frame.external_triggers);
            self.with_active_viewer_mut(|viewer| viewer.workspace.point_cloud.push_frame(&frame));
            // A jump shows the first frame that reaches the target. Later
            // frames stay in the queue for the next step.
            if seek_target_us.is_some_and(|target_us| frame.window_end_us >= target_us) {
                seek_target_frame = Some(frame);
                continue;
            }
            newest_frame = Some(frame);
        }
        if seek_target_frame.is_some() {
            newest_frame = seek_target_frame;
        }
        // Bound the bank while frames are being dropped without processing
        // (e.g. paused replay): oldest edges go first.
        const MAX_CARRIED_TRIGGERS: usize = 65_536;
        if self.carried_external_triggers.len() > MAX_CARRIED_TRIGGERS {
            let excess = self.carried_external_triggers.len() - MAX_CARRIED_TRIGGERS;
            self.carried_external_triggers.drain(..excess);
        }

        let Some(mut frame) = newest_frame else {
            return;
        };
        let dispatch_live_analysis = self.should_dispatch_live_analysis();
        if drained_frame {
            self.preview_perf.record_dequeue(dequeue_started.elapsed());
        }

        let needs_texture = self.active_investigation_layout().shows_2d();
        let force_process = (needs_texture
            && (self.texture.is_none() || self.latest_frame.is_none()))
            || self.replay_pause_after_seek_frame;
        let process_interval = self.active_preview_process_interval();
        if !force_process {
            if let Some(wait) = self
                .last_preview_process_at
                .and_then(|at| process_interval.checked_sub(at.elapsed()))
                .filter(|wait| !wait.is_zero())
            {
                self.pending_preview_frame = Some(frame);
                ctx.request_repaint_after(wait);
                return;
            }
        }

        let waiting_for_seek_target = !replay_seek_target_reached(
            self.replay_pause_after_seek_target_timestamp_us,
            frame.window_end_us,
        );
        if self.mode == AppMode::Replaying
            && self.replay_pause_after_seek_frame
            && waiting_for_seek_target
        {
            ctx.request_repaint_after(process_interval);
            return;
        }

        if self.mode == AppMode::Replaying && self.replay_pause_after_seek_frame {
            if let Some(controls) = &self.replay_controls {
                self.set_replay_paused_internal(controls, true);
                // The seek sprint ran unthrottled; restore the user's speed.
                self.set_replay_speed_internal(controls, self.replay_speed);
            }
            self.replay_pause_after_seek_frame = false;
            self.replay_pause_after_seek_target_timestamp_us = None;
            self.replay_paused = true;
            // The sprint archived every decoded frame into the event ring,
            // even where the bounded preview channel dropped frame objects.
            // Rebuild the 3D history from the ring so the look-back window
            // behind the seek target is gap-free.
            if let Some(source) = self
                .controller
                .as_ref()
                .map(|ctrl| ctrl.event_source.clone())
            {
                let entries = source.retained_frame_entries();
                if !entries.is_empty() {
                    self.with_active_viewer_mut(|viewer| {
                        viewer
                            .workspace
                            .point_cloud
                            .rebuild_from_source_frames(&source, &entries);
                    });
                }
            }
        }
        if self.mode == AppMode::Replaying && self.replay_pending_fraction.is_some() {
            self.replay_pending_fraction = None;
        }

        // This frame is the one that actually reaches the plugins: hand it the
        // banked trigger edges from every dropped frame plus its own, sorted
        // and deduplicated (its own edges are already in the bank).
        if !self.carried_external_triggers.is_empty() {
            let mut triggers = std::mem::take(&mut self.carried_external_triggers);
            triggers.extend_from_slice(&frame.external_triggers);
            triggers.sort_unstable_by_key(|t| (t.timestamp_us, t.id, t.level));
            triggers.dedup();
            frame.external_triggers = triggers;
        }

        let final_live_analysis_frame = dispatch_live_analysis
            && matches!(self.mode, AppMode::Previewing | AppMode::Recording)
            && self.python_stream_name.is_none()
            && frame_rx.is_empty()
            && self
                .controller
                .as_ref()
                .is_some_and(PipelineController::is_stopped);
        if final_live_analysis_frame {
            // Give the final job its own epoch before dispatch. Older in-flight
            // results are then stale, and only this exact result can release
            // natural EOF finalization. No visible state is cleared here.
            let epoch = self.bump_analysis_epoch();
            self.natural_eof_analysis = Some(NaturalEofAnalysis::AwaitingResult(epoch));
        }

        let frame_total_started = Instant::now();
        let analysis_started = Instant::now();
        if dispatch_live_analysis {
            self.dispatch_live_analysis(&frame);
        } else {
            self.run_analysis(&frame);
        }
        // Dataset and render caches invalidate via provider generations (or
        // the refresh sequence for generation-less providers) — no blanket
        // per-frame staleness, so unchanged density/image views keep their
        // textures (ADR 008).
        self.preview_perf
            .record_analysis(analysis_started.elapsed());

        self.update_preview_histogram_from_frame(&frame);

        let mut line_profile_elapsed = None;
        self.with_active_viewer_mut(|viewer| {
            if viewer.needs_line_profile_refresh() {
                let line_profile_started = Instant::now();
                viewer.line_profile_tool.recompute(&frame);
                line_profile_elapsed = Some(line_profile_started.elapsed());
            }
        });
        if let Some(duration) = line_profile_elapsed {
            self.preview_perf.record_line_profile(duration);
        }

        if needs_texture {
            if let Err(err) = self.render_preview_texture_from_frame(ctx, &frame) {
                let msg = format!("preview render failed: {err}");
                self.last_error = Some(msg.clone());
                self.toast_queue.push(msg, crate::toast::ToastTone::Error);
            }
        }
        if self.mode == AppMode::Replaying {
            self.record_replay_frame_snapshot(&frame);
        }
        self.preview_perf
            .record_frame_input_age(frame.produced_at.elapsed());
        self.latest_frame = Some(frame);
        self.last_preview_process_at = Some(Instant::now());
        self.preview_perf
            .record_frame_total(frame_total_started.elapsed());
    }

    pub(super) fn settings_are_locked(&self) -> bool {
        self.mode == AppMode::Replaying
            || (self.mode == AppMode::Recording && self.lock_settings_while_recording)
            || self.camera_configuration_workflow_active()
    }

    pub(super) fn camera_configuration_workflow_active(&self) -> bool {
        self.pending_camera_configuration.is_some() || self.camera_configuration_session.is_some()
    }

    pub(super) fn block_plugin_lifecycle_change_if_needed(&mut self) -> bool {
        if !self.camera_configuration_workflow_active() {
            return false;
        }
        let message =
            "restore the active plugin camera configuration before changing loaded plugins"
                .to_owned();
        self.last_error = Some(message.clone());
        self.toast_queue
            .push(message, crate::toast::ToastTone::Warn);
        true
    }

    pub(super) fn current_replay_byte_fraction(&self) -> f32 {
        let Some(controls) = &self.replay_controls else {
            return 0.0;
        };
        let total_bytes = controls.file_size.saturating_sub(controls.data_offset);
        if total_bytes == 0 {
            return 1.0;
        }

        (controls.bytes_read.load(Ordering::Relaxed) as f32 / total_bytes as f32).clamp(0.0, 1.0)
    }

    pub(super) fn replay_displayed_time_us(&self) -> Option<u64> {
        let info = self.replay_file_info.as_ref()?;
        if let Some(frame) = &self.latest_frame {
            return Some(
                frame
                    .window_end_us
                    .saturating_sub(info.first_timestamp_us)
                    .min(info.total_duration_us),
            );
        }

        let current_timestamp_us = self
            .replay_controls
            .as_ref()
            .map(|controls| controls.current_timestamp_us.load(Ordering::Relaxed))
            .unwrap_or(0);
        (current_timestamp_us > 0).then_some(
            current_timestamp_us
                .saturating_sub(info.first_timestamp_us)
                .min(info.total_duration_us),
        )
    }

    pub(super) fn current_replay_fraction(&self) -> f32 {
        let Some(info) = &self.replay_file_info else {
            return 0.0;
        };
        if self.replay_finished {
            return 1.0;
        }
        if let Some(fraction) = self.replay_pending_fraction {
            return fraction.clamp(0.0, 1.0);
        }
        if let Some(time_us) = self.replay_displayed_time_us() {
            return replay_fraction_from_time(time_us, info.total_duration_us);
        }
        self.current_replay_byte_fraction()
    }

    pub(super) fn current_replay_time_us(&self) -> u64 {
        let Some(info) = &self.replay_file_info else {
            return 0;
        };
        replay_time_from_position_sources(
            self.replay_finished,
            self.replay_pending_fraction,
            self.latest_frame.as_ref().map(|frame| frame.window_end_us),
            self.replay_controls
                .as_ref()
                .map(|controls| controls.current_timestamp_us.load(Ordering::Relaxed))
                .unwrap_or(0),
            info.first_timestamp_us,
            info.total_duration_us,
            self.current_replay_byte_fraction(),
        )
    }

    pub(super) fn active_preview_process_interval(&self) -> Duration {
        process_interval_for_layout(
            self.active_investigation_layout(),
            self.effective_preview_interval_ms(),
            self.point_cloud_interval_ms,
        )
    }
}

/// Shown for a recording whose sidecar says that it was never closed.
const UNFINISHED_RECORDING: &str =
    "This recording was not closed properly. Everything that reached the drive is shown, but the \
     end may be missing.";

/// What to tell the user when a camera does not open. The session log gets the
/// answers of the drivers as well.
fn camera_error_message(action: &str, error: &CameraError) -> String {
    if let CameraError::NoCamera { tried } = error {
        crate::diagnostics::error(format!("no camera found: {tried}"));
        return error.to_string();
    }
    let message = format!("{action}: {error}");
    crate::diagnostics::error(&message);
    message
}

/// Whether a recording to `path` would touch files that are already there:
/// the recording itself, its description, or its sensor readings.
pub(super) fn recording_files_exist(path: &Path) -> bool {
    path.exists()
        || path.with_extension("toml").exists()
        || sensor_telemetry_path(path).is_some_and(|companion| companion.exists())
}
