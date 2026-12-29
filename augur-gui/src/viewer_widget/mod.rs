use augur_core::{
    analysis::{AnalysisWarning, Overlay},
    camera::DeviceInfo,
    config::{CameraConfig, RoiConfig},
    pipeline::{PipelineStatsSnapshot, PreviewFrame, SensorMonitoringSnapshot},
};

use crate::{
    app::PANEL_ROUNDING,
    inspection_3d::Investigation3dState,
    investigation::{Investigation2dPoint, InvestigationState, StableRowKey},
    point_cloud::PointCloudState,
    preview::{PreviewDisplaySettings, PreviewMode},
    preview_renderer::PreviewDisplayTexture,
    shortcuts::Shortcut,
    viewer_tools::{
        AnnotationManager, ContrastMode, ContrastSettings, HistogramWindow, LineProfileTool,
        PixelScale, RulerTool, ScaleBarSettings,
    },
};

mod canvas;
mod chrome;
mod overlays;
mod plugin_picture;
#[cfg(test)]
mod tests;

pub(crate) use chrome::{draw_replay_transport, replay_speed_matches};
pub(crate) use plugin_picture::{PluginPicture, PluginPictureChoice, PluginPictures};

use canvas::{draw_preview_canvas, PreviewCanvasOptions};
use chrome::{
    draw_empty_preview_placeholder, draw_preview_toolbar, draw_status_footer,
    handle_replay_shortcuts, preview_heading, replay_transport_reserve,
};

pub(crate) const REPLAY_SPEED_OPTIONS: [(f32, &str); 6] = [
    (0.25, "0.25x"),
    (0.5, "0.5x"),
    (1.0, "1x"),
    (2.0, "2x"),
    (4.0, "4x"),
    (f32::INFINITY, "Max"),
];
pub(super) const PREVIEW_ZOOM_MIN: f32 = 1.0;
pub(crate) const PREVIEW_ZOOM_MAX: f32 = 16.0;
pub(super) const PREVIEW_CANVAS_MIN_HEIGHT: f32 = 180.0;
pub(crate) const DEFAULT_TIME_SURFACE_TAU_US: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewTool {
    None,
    SelectRoi,
    LineProfile,
    Ruler,
    AnnotateRect,
    AnnotateEllipse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppMode {
    Idle,
    Previewing,
    Recording,
    Replaying,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewCropTarget {
    None,
    HardwareRoi,
    Annotation(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AnnotationDragState {
    pub(super) id: usize,
    pub(super) last_sensor: (u16, u16),
}

#[derive(Debug, Clone)]
pub(crate) struct PreviewWorkspaceState {
    pub(crate) tool: PreviewTool,
    pub(crate) zoom: f32,
    pub(crate) pan: egui::Vec2,
    pub(crate) crop_target: PreviewCropTarget,
    pub(crate) hover_sensor: Option<(u16, u16)>,
    pub(super) selection_anchor: Option<egui::Pos2>,
    pub(super) pending_roi: Option<egui::Rect>,
    pub(super) annotation_drag: Option<AnnotationDragState>,
    pub(crate) point_cloud: PointCloudState,
}

impl Default for PreviewWorkspaceState {
    fn default() -> Self {
        Self {
            tool: PreviewTool::None,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            crop_target: PreviewCropTarget::None,
            hover_sensor: None,
            selection_anchor: None,
            pending_roi: None,
            annotation_drag: None,
            point_cloud: PointCloudState::default(),
        }
    }
}

impl PreviewWorkspaceState {
    pub(crate) fn clear_selection(&mut self) {
        self.selection_anchor = None;
        self.pending_roi = None;
        self.annotation_drag = None;
        self.tool = PreviewTool::None;
    }

    pub(crate) fn clear_session_state(&mut self) {
        self.hover_sensor = None;
        self.selection_anchor = None;
        self.pending_roi = None;
        self.annotation_drag = None;
        self.point_cloud.clear();
    }

    pub(crate) fn reset_zoom(&mut self) {
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
    }

    pub(crate) fn crop_active(&self) -> bool {
        self.crop_target != PreviewCropTarget::None
    }

    pub(crate) fn toggle_crop_target(&mut self, selected_annotation: Option<usize>) {
        self.crop_target = if self.crop_active() {
            PreviewCropTarget::None
        } else if let Some(id) = selected_annotation {
            PreviewCropTarget::Annotation(id)
        } else {
            PreviewCropTarget::HardwareRoi
        };
    }

    pub(crate) fn clear_crop_target_if_annotation(&mut self, id: usize) {
        if self.crop_target == PreviewCropTarget::Annotation(id) {
            self.crop_target = PreviewCropTarget::None;
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct ViewerOutput {
    pub(crate) roi_committed: bool,
    pub(crate) new_roi: Option<RoiConfig>,
    pub(crate) preview_mode_changed: bool,
    pub(crate) contrast_changed: bool,
    pub(crate) histogram_visibility_changed: bool,
    pub(crate) time_surface_tau_changed: bool,
    pub(crate) popup_toggled: bool,
    pub(crate) return_from_external: bool,
    /// Open the recording that was just made.
    pub(crate) replay_last: bool,
    /// Open this driver and start its preview.
    pub(crate) start_source: Option<String>,
    pub(crate) open_replay: bool,
    pub(crate) start_preview: bool,
    pub(crate) start_recording: bool,
    pub(crate) replay_toggle_pause: bool,
    pub(crate) replay_restart: bool,
    pub(crate) replay_stop: bool,
    pub(crate) replay_step_frames: Option<i64>,
    pub(crate) replay_seek_to: Option<f32>,
    pub(crate) replay_set_speed: Option<f32>,
    pub(crate) investigation_select_row: Option<StableRowKey>,
    pub(crate) investigation_hover_row: Option<StableRowKey>,
}

impl ViewerOutput {
    pub(crate) fn needs_preview_refresh(&self) -> bool {
        self.preview_mode_changed
            || self.contrast_changed
            || self.histogram_visibility_changed
            || self.time_surface_tau_changed
    }

    pub(crate) fn requests_root_update(&self) -> bool {
        self.popup_toggled
            || self.return_from_external
            || self.start_source.is_some()
            || self.replay_last
            || self.open_replay
            || self.start_preview
            || self.start_recording
            || self.replay_toggle_pause
            || self.replay_restart
            || self.replay_stop
            || self.replay_step_frames.is_some()
            || self.replay_seek_to.is_some()
            || self.replay_set_speed.is_some()
            || self.investigation_select_row.is_some()
            || self.investigation_hover_row.is_some()
            || self.new_roi.is_some()
            || self.needs_preview_refresh()
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.roi_committed |= other.roi_committed;
        if other.new_roi.is_some() {
            self.new_roi = other.new_roi;
        }
        self.preview_mode_changed |= other.preview_mode_changed;
        self.contrast_changed |= other.contrast_changed;
        self.histogram_visibility_changed |= other.histogram_visibility_changed;
        self.time_surface_tau_changed |= other.time_surface_tau_changed;
        self.popup_toggled |= other.popup_toggled;
        self.return_from_external |= other.return_from_external;
        self.replay_last |= other.replay_last;
        self.start_source = other.start_source.or(self.start_source.take());
        self.open_replay |= other.open_replay;
        self.start_preview |= other.start_preview;
        self.start_recording |= other.start_recording;
        self.replay_toggle_pause |= other.replay_toggle_pause;
        self.replay_restart |= other.replay_restart;
        self.replay_stop |= other.replay_stop;
        if other.replay_step_frames.is_some() {
            self.replay_step_frames = other.replay_step_frames;
        }
        if other.replay_seek_to.is_some() {
            self.replay_seek_to = other.replay_seek_to;
        }
        if other.replay_set_speed.is_some() {
            self.replay_set_speed = other.replay_set_speed;
        }
        if other.investigation_select_row.is_some() {
            self.investigation_select_row = other.investigation_select_row;
        }
        if other.investigation_hover_row.is_some() {
            self.investigation_hover_row = other.investigation_hover_row;
        }
    }
}

/// The status line on its own.
const STATUS_FOOTER_MIN_HEIGHT: f32 = 28.0;
/// More than this scrolls.
const STATUS_FOOTER_MAX_HEIGHT: f32 = 220.0;

#[derive(Debug)]
pub(crate) struct ViewerState {
    pub(crate) investigation: InvestigationState,
    pub(crate) investigation_3d: Investigation3dState,
    pub(crate) workspace: PreviewWorkspaceState,
    pub(crate) preview_mode: PreviewMode,
    /// View id of the plugin picture shown in place of the host's image.
    pub(crate) plugin_picture: Option<String>,
    pub(crate) time_surface_tau_us: u64,
    pub(crate) contrast_settings: ContrastSettings,
    pub(crate) histogram_window: HistogramWindow,
    pub(crate) line_profile_tool: LineProfileTool,
    pub(crate) ruler_tool: RulerTool,
    pub(crate) scale_bar_settings: ScaleBarSettings,
    pub(crate) annotation_manager: AnnotationManager,
    pub(super) replay_seek_drag: Option<f32>,
    /// Height the status rows needed last frame, so that opened diagnostics
    /// shrink the image instead of being cut off below it.
    pub(super) status_footer_height: f32,
    /// The canvas shows the last error in place of an image.
    pub(super) canvas_shows_error: bool,
}

impl Default for ViewerState {
    fn default() -> Self {
        Self {
            investigation: InvestigationState::default(),
            investigation_3d: Investigation3dState::default(),
            workspace: PreviewWorkspaceState::default(),
            preview_mode: PreviewMode::default(),
            plugin_picture: None,
            time_surface_tau_us: DEFAULT_TIME_SURFACE_TAU_US,
            contrast_settings: ContrastSettings::default(),
            histogram_window: HistogramWindow::default(),
            line_profile_tool: LineProfileTool::default(),
            ruler_tool: RulerTool::default(),
            scale_bar_settings: ScaleBarSettings::default(),
            annotation_manager: AnnotationManager::default(),
            replay_seek_drag: None,
            status_footer_height: STATUS_FOOTER_MIN_HEIGHT,
            canvas_shows_error: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewHistogramRequest {
    None,
    AutoContrast,
    Full,
}

impl ViewerState {
    pub(crate) fn clear_session_state(&mut self) {
        self.workspace.clear_session_state();
        self.replay_seek_drag = None;
    }

    /// Keys that change the viewer itself, the same in the main window and in
    /// the separate preview window. Returns whether something changed.
    pub(crate) fn handle_edit_shortcuts(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        if Shortcut::Cancel.pressed(ctx) {
            // One press leaves the tool, the next one clears the selection.
            if !self.cancel_active_tool() {
                self.investigation.clear_selection();
                self.investigation.hovered_row = None;
            }
            changed = true;
        }
        if Shortcut::DeleteAnnotation.pressed(ctx) {
            if let Some(annotation_id) = self.annotation_manager.delete_selected() {
                self.workspace
                    .clear_crop_target_if_annotation(annotation_id);
                changed = true;
            }
        }
        changed
    }

    /// Returns to the pointer and drops what the tool had drawn so far. False
    /// when no tool was active.
    fn cancel_active_tool(&mut self) -> bool {
        match self.workspace.tool {
            PreviewTool::None => return false,
            PreviewTool::SelectRoi => {
                self.workspace.selection_anchor = None;
                self.workspace.pending_roi = None;
            }
            PreviewTool::LineProfile => self.line_profile_tool.clear(),
            PreviewTool::Ruler => self.ruler_tool.clear(),
            PreviewTool::AnnotateRect | PreviewTool::AnnotateEllipse => {
                self.annotation_manager.cancel_drawing();
            }
        }
        self.workspace.tool = PreviewTool::None;
        true
    }

    pub(crate) fn preview_display_settings(&self) -> PreviewDisplaySettings {
        PreviewDisplaySettings {
            display_min: self.contrast_settings.display_min,
            display_max: self.contrast_settings.display_max,
            gamma: self.contrast_settings.gamma,
        }
    }

    pub(crate) fn apply_histogram(&mut self, histogram: Vec<u64>) {
        self.apply_auto_histogram(histogram.as_slice());
        self.histogram_window.set_histogram(histogram);
    }

    pub(crate) fn apply_auto_histogram(&mut self, histogram: &[u64]) {
        if self.contrast_settings.mode == ContrastMode::Auto {
            self.contrast_settings.update_auto_range(histogram);
        }
        self.clamp_histogram_range(histogram.len());
    }

    pub(crate) fn apply_auto_contrast_max(&mut self, display_max: u16) {
        if self.contrast_settings.mode == ContrastMode::Auto {
            self.contrast_settings.display_min = 0;
            self.contrast_settings.display_max = display_max.max(1);
        }
    }

    pub(super) fn clamp_histogram_range(&mut self, histogram_len: usize) {
        let histogram_max = histogram_len.saturating_sub(1).min(u16::MAX as usize) as u16;
        let clamped_min = self
            .contrast_settings
            .display_min
            .min(histogram_max.saturating_sub(1));
        let clamped_max = self
            .contrast_settings
            .display_max
            .clamp(clamped_min.saturating_add(1), histogram_max.max(1));
        self.contrast_settings.display_min = clamped_min;
        self.contrast_settings.display_max = clamped_max;
    }

    pub(crate) fn show_aux_windows(
        &mut self,
        ctx: &egui::Context,
        pixel_scale: PixelScale,
    ) -> ViewerAuxChanges {
        let previous_contrast = self.contrast_settings.clone();
        let histogram_was_open = self.histogram_window.open;
        self.histogram_window
            .show(ctx, &mut self.contrast_settings, self.preview_mode);
        let contrast_changed = self.contrast_settings != previous_contrast;
        self.line_profile_tool.show_window(ctx, pixel_scale);
        ViewerAuxChanges {
            contrast_changed,
            histogram_visibility_changed: self.histogram_window.open != histogram_was_open,
        }
    }

    pub(crate) fn preview_histogram_request(&self) -> PreviewHistogramRequest {
        if self.histogram_window.open {
            PreviewHistogramRequest::Full
        } else if self.contrast_settings.mode == ContrastMode::Auto {
            PreviewHistogramRequest::AutoContrast
        } else {
            PreviewHistogramRequest::None
        }
    }

    pub(crate) fn needs_line_profile_refresh(&self) -> bool {
        self.line_profile_tool.has_line()
            && (self.line_profile_tool.window_open
                || self.workspace.tool == PreviewTool::LineProfile)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ViewerAuxChanges {
    pub(crate) contrast_changed: bool,
    pub(crate) histogram_visibility_changed: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ViewerReplayState {
    pub(crate) active: bool,
    pub(crate) paused: bool,
    pub(crate) finished: bool,
    pub(crate) stepping: bool,
    pub(crate) speed: f32,
    pub(crate) fraction: f32,
    pub(crate) duration_us: u64,
    pub(crate) time_us: u64,
}

pub(crate) struct ViewerInput<'a> {
    pub(crate) texture: Option<&'a PreviewDisplayTexture>,
    pub(crate) plugin_pictures: &'a PluginPictures,
    pub(crate) frame: Option<&'a PreviewFrame>,
    pub(crate) time_surface_hover_value: Option<u8>,
    pub(crate) overlays: &'a [Overlay],
    pub(crate) camera_info: Option<&'a DeviceInfo>,
    /// Driver id and name of the installed simulations and other virtual sources.
    pub(crate) virtual_sources: &'a [(String, String)],
    pub(crate) last_recording: Option<&'a crate::statistics::RecordingReport>,
    pub(crate) pixel_scale: PixelScale,
    pub(crate) config: &'a CameraConfig,
    pub(crate) investigation_points_2d: &'a [Investigation2dPoint],
    pub(crate) selected_row: Option<&'a StableRowKey>,
    pub(crate) mode: AppMode,
    pub(crate) settings_locked: bool,
    pub(crate) pipeline_stats: Option<&'a PipelineStatsSnapshot>,
    pub(crate) sensor_monitoring: Option<&'a SensorMonitoringSnapshot>,
    pub(crate) replay: ViewerReplayState,
    pub(crate) analysis_warnings: &'a [AnalysisWarning],
    pub(crate) analysis_notice: Option<&'a str>,
    pub(crate) config_dirty: bool,
    pub(crate) acq_dirty: bool,
    pub(crate) replay_open_task_active: bool,
    pub(crate) replay_notice: Option<&'a str>,
    pub(crate) last_error: Option<&'a str>,
    pub(crate) external_streaming: bool,
    pub(crate) external_streaming_label: &'a str,
    pub(crate) popup_active: bool,
    pub(crate) popup_button_tooltip: &'a str,
    pub(crate) viewer_id: &'a str,
}

/// The plugin picture the viewer shows right now, when the user chose one and
/// it can be shown.
pub(super) fn shown_plugin_picture<'a>(
    state: &ViewerState,
    input: &ViewerInput<'a>,
) -> Option<&'a PluginPicture> {
    input
        .plugin_pictures
        .picture_for(state.plugin_picture.as_deref()?, input.frame?)
        .ok()
}

pub(crate) fn draw_viewer(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: ViewerInput<'_>,
) -> ViewerOutput {
    let mut output = ViewerOutput::default();
    output.merge(draw_viewer_top_chrome(ctx, ui, state, &input));

    let max_image_height = (ui.available_height()
        - viewer_bottom_chrome_reserve(state, input.replay))
    .max(PREVIEW_CANVAS_MIN_HEIGHT);
    output.merge(draw_viewer_canvas(ui, state, &input, max_image_height));
    output.merge(draw_viewer_bottom_chrome(ui, state, &input));

    output
}

pub(crate) fn draw_viewer_top_chrome(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: &ViewerInput<'_>,
) -> ViewerOutput {
    let mut output = ViewerOutput::default();
    if input.mode == AppMode::Replaying {
        handle_replay_shortcuts(ctx, input.replay, &mut output);
    }

    // In the main window the application draws the head itself, because it also
    // holds the capture controls.
    if input.popup_active {
        crate::theme::panel_header(ui, |ui| {
            draw_viewer_title(ui, input.mode, input.camera_info, &input.config.roi);
        });
    }
    output.merge(draw_preview_toolbar(ui, state, input.popup_active, input));

    output
}

/// What the viewer shows and where it comes from, for a panel header.
pub(crate) fn draw_viewer_title(
    ui: &mut egui::Ui,
    mode: AppMode,
    camera_info: Option<&DeviceInfo>,
    roi: &RoiConfig,
) {
    let palette = crate::theme::palette_for_visuals(ui.visuals());
    crate::theme::panel_title(ui, preview_heading(mode));
    if let Some(info) = camera_info {
        let mut parts = vec![
            info.model.clone(),
            format!("{} \u{00D7} {}", roi.width, roi.height),
        ];
        if let Some(firmware) = &info.firmware {
            parts.push(format!("firmware {firmware}"));
        }
        ui.add(
            egui::Label::new(
                egui::RichText::new(parts.join("  \u{00B7}  "))
                    .size(11.0)
                    .color(palette.fg_2),
            )
            .truncate(),
        );
    }
}

pub(crate) fn viewer_bottom_chrome_reserve(state: &ViewerState, replay: ViewerReplayState) -> f32 {
    state.status_footer_height + 6.0 + replay_transport_reserve(replay)
}

pub(crate) fn draw_viewer_canvas(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: &ViewerInput<'_>,
    max_image_height: f32,
) -> ViewerOutput {
    let mut output = ViewerOutput::default();
    if input.external_streaming {
        draw_text_placeholder(ui, max_image_height, input.external_streaming_label);
        ui.add_space(8.0);
        if ui.button("Return to augur").clicked() {
            output.return_from_external = true;
        }
    } else if let (Some(texture), Some(frame)) = (input.texture, input.frame) {
        let scale_bar_settings = state.scale_bar_settings.clone();
        let plugin_texture = shown_plugin_picture(state, input)
            .map(|picture| PreviewDisplayTexture::Managed(picture.texture.clone()));
        let time_surface =
            state.preview_mode == PreviewMode::TimeSurface && plugin_texture.is_none();
        output.merge(draw_preview_canvas(
            ui,
            plugin_texture.as_ref().unwrap_or(texture),
            frame,
            input.overlays,
            input.config,
            state,
            PreviewCanvasOptions {
                scale_bar_settings,
                pixel_scale: input.pixel_scale,
                settings_locked: input.settings_locked,
                // Outside the ROI of a recording there is nothing to see.
                auto_focus_roi: input.mode == AppMode::Replaying,
                investigation_points: input.investigation_points_2d,
                selected_row: input.selected_row,
                max_height: max_image_height,
                time_surface_value: input.time_surface_hover_value.filter(|_| time_surface),
            },
        ));
    } else {
        state.workspace.hover_sensor = None;
        state.canvas_shows_error = input.mode == AppMode::Idle && input.last_error.is_some();
        output.merge(draw_empty_preview_placeholder(ui, max_image_height, input));
    }
    output
}

pub(crate) fn draw_viewer_bottom_chrome(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: &ViewerInput<'_>,
) -> ViewerOutput {
    let mut output = ViewerOutput::default();
    draw_replay_transport(ui, state, input.replay, input.viewer_id, &mut output);
    ui.add_space(2.0);
    draw_status_footer(ui, state, input);
    output
}

pub(crate) fn draw_text_placeholder(ui: &mut egui::Ui, max_image_height: f32, message: &str) {
    let placeholder_height = max_image_height;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(
            ui.available_width().min(ui.clip_rect().width()).max(1.0),
            placeholder_height,
        ),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, PANEL_ROUNDING, ui.visuals().extreme_bg_color);
    painter.rect_stroke(
        rect,
        PANEL_ROUNDING,
        egui::Stroke::new(1.0_f32, ui.visuals().widgets.noninteractive.bg_stroke.color),
        egui::StrokeKind::Middle,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        message,
        egui::FontId::proportional(16.0),
        ui.visuals().weak_text_color(),
    );
}
