use augur_core::{analysis::AnalysisSeverity, pipeline::PreviewFrame};
use egui_phosphor::regular as phosphor;

use crate::{
    colormap::Colormap,
    help,
    preview::{reset_preview_render_cache, PreviewMode},
    shortcuts::Shortcut,
    statistics::{self, Health},
};

use super::{
    draw_text_placeholder, shown_plugin_picture, AppMode, PluginPicture, PreviewTool,
    PreviewWorkspaceState, ViewerInput, ViewerOutput, ViewerReplayState, ViewerState,
    PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN, REPLAY_SPEED_OPTIONS,
};

pub(super) fn replay_transport_reserve(replay: ViewerReplayState) -> f32 {
    if replay.active {
        34.0
    } else {
        0.0
    }
}

/// Preview mode and what belongs to it: how the pixels are coloured.
fn draw_display_controls(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: &ViewerInput<'_>,
    output: &mut ViewerOutput,
) {
    let previous_preview_mode = state.preview_mode;
    let previous_plugin_picture = state.plugin_picture.clone();
    let mut plugin_picture = state.plugin_picture.take();
    egui::ComboBox::from_id_salt((input.viewer_id, "preview_mode"))
        .width(128.0)
        .height(360.0)
        .selected_text(match (&plugin_picture, state.preview_mode) {
            (Some(view_id), _) => input
                .plugin_pictures
                .choice(view_id)
                .map_or_else(|| "Plugin image".to_owned(), |choice| choice.title.clone()),
            (None, PreviewMode::Intensity(colormap)) => {
                format!("Intensity / {}", colormap.label())
            }
            (None, mode) => mode.label().to_owned(),
        })
        .show_ui(ui, |ui| {
            let mut host_mode = |ui: &mut egui::Ui, mode: PreviewMode, label: &str| {
                let selected = plugin_picture.is_none() && state.preview_mode == mode;
                if ui.selectable_label(selected, label).clicked() {
                    state.preview_mode = mode;
                    plugin_picture = None;
                }
            };
            for mode in [
                PreviewMode::RedBlue,
                PreviewMode::SignedCount,
                PreviewMode::TimeSurface,
            ] {
                host_mode(ui, mode, mode.label());
            }
            ui.separator();
            for colormap in Colormap::ALL {
                host_mode(
                    ui,
                    PreviewMode::Intensity(colormap),
                    &format!("Intensity / {}", colormap.label()),
                );
            }
            if !input.plugin_pictures.choices.is_empty() {
                ui.separator();
                ui.weak("From plugins");
            }
            for choice in &input.plugin_pictures.choices {
                let selected = plugin_picture.as_deref() == Some(choice.view_id.as_str());
                if ui
                    .selectable_label(selected, &choice.title)
                    .on_hover_text(format!("Image from the plugin {}", choice.plugin))
                    .clicked()
                {
                    plugin_picture = Some(choice.view_id.clone());
                }
            }
        })
        .response
        .on_hover_text("Preview mode: how events become pixel colours");
    state.plugin_picture = plugin_picture;
    if state.preview_mode != previous_preview_mode {
        output.preview_mode_changed = true;
        reset_preview_render_cache();
    }
    output.preview_mode_changed |= state.plugin_picture != previous_plugin_picture;

    if let Some(view_id) = state.plugin_picture.as_deref() {
        let problem = match input.frame {
            Some(frame) => input.plugin_pictures.picture_for(view_id, frame).err(),
            None => None,
        };
        if let Some(problem) = problem {
            ui.colored_label(ui.visuals().warn_fg_color, phosphor::WARNING)
                .on_hover_text(format!(
                    "{problem} Until then the preview shows the {} image.",
                    state.preview_mode.label()
                ));
        } else {
            // Contrast and decay act on the host's own image only.
            return;
        }
    }

    if state.preview_mode == PreviewMode::TimeSurface {
        let mut tau_ms = state.time_surface_tau_us as f64 / 1_000.0;
        let response = ui
            .add(
                egui::DragValue::new(&mut tau_ms)
                    .range(1.0..=1_000.0)
                    .speed(1.0)
                    .max_decimals(1)
                    .prefix("decay ")
                    .suffix(" ms"),
            )
            .on_hover_text("Time constant of the exponential decay. Drag or click to edit.");
        if response.changed() {
            state.time_surface_tau_us = (tau_ms * 1_000.0).round().max(1.0) as u64;
            output.time_surface_tau_changed = true;
        }
        if input
            .frame
            .is_some_and(|frame| !frame.raw_events_available())
        {
            ui.colored_label(ui.visuals().warn_fg_color, phosphor::WARNING)
                .on_hover_text(
                    "Time Surface needs raw preview events. The preview shows grayscale \
                     intensity until a frame with raw events arrives.",
                );
        }
    }

    let contrast = crate::theme::icon_toggle_button(
        ui,
        state.histogram_window.open,
        phosphor::CIRCLE_HALF,
        "Contrast",
    );
    state.histogram_window.anchor = Some(contrast.rect.left_bottom() + egui::vec2(0.0, 10.0));
    if contrast.clicked() {
        state.histogram_window.open = !state.histogram_window.open;
        output.histogram_visibility_changed = true;
    }
}

pub(super) fn draw_status_footer(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: &ViewerInput<'_>,
) {
    ui.push_id((input.viewer_id, "status_footer"), |ui| {
        let content = egui::ScrollArea::vertical()
            .max_height(super::STATUS_FOOTER_MAX_HEIGHT)
            .auto_shrink([true, true])
            .show(ui, |ui| {
                crate::theme::constrain_section_width(ui);
                draw_status_line(ui, input, shown_plugin_picture(state, input));
                if state.workspace.tool == PreviewTool::Ruler {
                    if let Some(measurement) = state.ruler_tool.measurement(input.pixel_scale) {
                        let reading = ui.small(measurement.label());
                        if !measurement.calibrated {
                            reading.on_hover_text(crate::viewer_tools::UNCALIBRATED_TOOLTIP);
                        }
                    }
                }
                let shown_above = std::mem::take(&mut state.canvas_shows_error);
                if let Some(err) = input.last_error.filter(|_| !shown_above) {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(ui.visuals().error_fg_color, err);
                        help::remedy_link(ui, err);
                    });
                }
                draw_messages(ui, input);
            });
        let needed = content.content_size.y.clamp(
            super::STATUS_FOOTER_MIN_HEIGHT,
            super::STATUS_FOOTER_MAX_HEIGHT,
        );
        if (needed - state.status_footer_height).abs() > 0.5 {
            state.status_footer_height = needed;
            ui.ctx().request_repaint();
        }
    });
}

/// Everything the user has to know or can act on right now.
fn draw_messages(ui: &mut egui::Ui, input: &ViewerInput<'_>) {
    if input.mode == AppMode::Recording {
        for warning in input
            .pipeline_stats
            .iter()
            .flat_map(|stats| stats.recording_warnings())
        {
            ui.colored_label(ui.visuals().error_fg_color, warning);
        }
    }
    let live = !matches!(input.mode, AppMode::Idle | AppMode::Replaying);
    if live && (input.config_dirty || input.acq_dirty) {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "Settings were changed but not sent to the camera yet. Click Apply Settings.",
        );
    }
    for warning in input.analysis_warnings {
        ui.colored_label(
            analysis_warning_color(warning.severity, ui.visuals()),
            format!("{}: {}", warning.source, warning.message),
        );
    }
    if let Some(notice) = input.analysis_notice {
        ui.weak(notice);
    }
    if input.replay_open_task_active {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                input
                    .replay_notice
                    .unwrap_or("Opening the recording\u{2026}"),
            );
        });
    }
}

/// The line below the image: the state of a recording and the numbers one
/// follows while working. The Statistics window has the rest.
fn draw_status_line(
    ui: &mut egui::Ui,
    input: &ViewerInput<'_>,
    plugin_picture: Option<&PluginPicture>,
) {
    let button_width = crate::theme::button_width(ui, "Statistics");
    let line_width = (ui.available_width() - button_width - crate::theme::sp::SP_3).max(80.0);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(line_width, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(line_width);
                ui.horizontal_wrapped(|ui| draw_status_values(ui, input, plugin_picture));
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            if ui
                .button("Statistics")
                .on_hover_text("Recording, camera and preview in detail")
                .clicked()
            {
                statistics::open(ui.ctx());
            }
        });
    });
}

fn draw_status_values(
    ui: &mut egui::Ui,
    input: &ViewerInput<'_>,
    plugin_picture: Option<&PluginPicture>,
) {
    let palette = crate::theme::palette_for_visuals(ui.visuals());
    ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
    let mut first = true;
    let mut value = |ui: &mut egui::Ui, text: String, color: egui::Color32, tip: &str| {
        if !std::mem::take(&mut first) {
            ui.label(egui::RichText::new("\u{00B7}").color(palette.fg_4));
        }
        // One label per value, so a line never breaks between number and unit.
        ui.add(
            egui::Label::new(egui::RichText::new(text).size(12.0).color(color))
                .wrap_mode(egui::TextWrapMode::Extend),
        )
        .on_hover_text(tip);
    };

    if let Some(picture) = plugin_picture {
        if let Some(choice) = input.plugin_pictures.choice(&picture.view_id) {
            value(
                ui,
                format!("Image from {}", choice.plugin),
                palette.fg_1,
                &format!(
                    "{}. {}. The numbers beside it count the events of the preview itself.",
                    choice.title,
                    crate::host_views::rgb_image_note(picture.time_span_us)
                ),
            );
        }
        if let Some(note) = input
            .frame
            .and_then(|frame| picture.lag_note(frame.window_end_us))
        {
            value(
                ui,
                note,
                ui.visuals().warn_fg_color,
                "The plugin's image shows a different moment than the marks, the ruler and the event counts.",
            );
        }
    }

    let live_stats = input
        .pipeline_stats
        .filter(|_| input.mode != AppMode::Replaying);
    if let Some(stats) = live_stats {
        if input.mode == AppMode::Recording {
            statistics::health_label(ui, Health::of(stats), 12.0);
            value(
                ui,
                statistics::duration_text(stats.elapsed_s),
                palette.fg_1,
                "Time since the start of the recording",
            );
            value(
                ui,
                statistics::bytes_text(stats.bytes_total),
                palette.fg_1,
                "Recorded so far",
            );
        }
        value(
            ui,
            format!(
                "{} events/s",
                statistics::count_text((stats.mev_per_s * 1e6) as u64)
            ),
            palette.fg_1,
            "Events per second that the camera sends",
        );
    }
    if let Some(split) = preview_polarity_split(input.frame) {
        value(
            ui,
            format!("{} events in the image", statistics::grouped(split.total)),
            palette.fg_1,
            "Events during one acquisition time",
        );
        let [on, off] = [
            crate::theme::POLARITY_ON_RGB,
            crate::theme::POLARITY_OFF_RGB,
        ]
        .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b));
        value(
            ui,
            format!("ON {:.0} %", split.on_pct),
            on,
            "Share of events where the pixel became brighter",
        );
        value(
            ui,
            format!("OFF {:.0} %", split.off_pct),
            off,
            "Share of events where the pixel became darker",
        );
    }
    // Sensor conditions belong next to the throughput numbers: a bias setting
    // only means something against the light level and die temperature it was
    // chosen under.
    for reading in sensor_footer_readings(input.sensor_monitoring) {
        value(
            ui,
            reading,
            palette.fg_2,
            "Measured on the sensor itself. Full readout in Camera Settings \u{2192} Sensor Readout.",
        );
    }
    if first {
        if let Some(report) = input.last_recording.filter(|_| input.mode == AppMode::Idle) {
            let tone = report.health().tone();
            ui.label(egui::RichText::new("\u{25CF}").color(tone.color(&palette)));
            ui.label(egui::RichText::new(report.summary()).size(12.0))
                .on_hover_text(report.path.display().to_string());
        }
    }
}

/// Illumination and die temperature for the diagnostics row, dropped entirely
/// once the readback goes stale — a frozen light level next to live throughput
/// numbers would read as current when it is not.
pub(super) fn sensor_footer_readings(
    sensor: Option<&augur_core::pipeline::SensorMonitoringSnapshot>,
) -> Vec<String> {
    let Some(snapshot) = sensor.filter(|snapshot| {
        snapshot.age_s <= crate::settings::MONITORING_STALE_AFTER_S && snapshot.error.is_none()
    }) else {
        return Vec::new();
    };
    let mut readings = Vec::new();
    if let Some(lux) = snapshot.values.illumination_lux {
        readings.push(crate::settings::format_measurement(lux, "lux"));
    }
    if let Some(temperature_c) = snapshot.values.temperature_c {
        readings.push(format!("{temperature_c:.1} °C"));
    }
    readings
}

/// ON / OFF event-count percentage split for a preview frame. Mirrors the
/// design's coloured `ON 54.3%` / `OFF 45.7%` chips.
pub(super) struct PolaritySplit {
    pub(super) on_pct: f64,
    pub(super) off_pct: f64,
    pub(super) total: u64,
}

pub(super) fn preview_polarity_split(frame: Option<&PreviewFrame>) -> Option<PolaritySplit> {
    let frame = frame?;
    let total = frame.on_count + frame.off_count;
    if total == 0 {
        return None;
    }
    Some(PolaritySplit {
        on_pct: frame.on_count as f64 * 100.0 / total as f64,
        off_pct: frame.off_count as f64 * 100.0 / total as f64,
        total,
    })
}

pub(super) fn draw_preview_toolbar(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    popup_active: bool,
    input: &ViewerInput<'_>,
) -> ViewerOutput {
    let selected_annotation = state.annotation_manager.selected_id();

    let mut output = ViewerOutput::default();
    let toolbar_height = ui.spacing().interact_size.y + ui.spacing().item_spacing.y + 8.0;
    let (toolbar_rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), toolbar_height),
        egui::Sense::hover(),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(toolbar_rect), |ui| {
        egui::ScrollArea::horizontal()
            .id_salt((input.viewer_id, "preview_toolbar_scroll"))
            .auto_shrink([false, false])
            .max_height(toolbar_height)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                let workspace = &mut state.workspace;
                let line_profile_tool = &mut state.line_profile_tool;
                let ruler_tool = &mut state.ruler_tool;

                // Group 1 — selection & annotation tools
                if crate::theme::icon_toggle_button(
                    ui,
                    workspace.tool == PreviewTool::None,
                    phosphor::CURSOR,
                    "Pointer",
                )
                .clicked()
                {
                    workspace.clear_selection();
                    line_profile_tool.clear();
                    ruler_tool.clear();
                    state.annotation_manager.cancel_drawing();
                }

                let roi_tooltip = if input.settings_locked && input.mode == AppMode::Replaying {
                    "A recording has no hardware ROI to change. Use the rectangle annotation tool instead."
                } else if input.settings_locked {
                    "The hardware ROI is locked during this recording, see \"Lock settings while recording\"."
                } else {
                    "Select hardware ROI"
                };
                let roi_response = crate::theme::icon_toggle_button(
                    ui,
                    workspace.tool == PreviewTool::SelectRoi,
                    phosphor::SELECTION,
                    roi_tooltip,
                );
                let roi_response = if input.settings_locked {
                    roi_response.on_hover_text(roi_tooltip)
                } else {
                    roi_response
                };
                if roi_response.clicked() {
                    if workspace.tool == PreviewTool::SelectRoi {
                        workspace.clear_selection();
                    } else {
                        workspace.tool = PreviewTool::SelectRoi;
                        workspace.selection_anchor = None;
                        workspace.pending_roi = None;
                        workspace.annotation_drag = None;
                    }
                }

                if preview_tool_button(
                    ui,
                    workspace,
                    PreviewTool::LineProfile,
                    phosphor::LINE_SEGMENT,
                    "Line profile",
                ) {
                    line_profile_tool.clear();
                }
                if preview_tool_button(
                    ui,
                    workspace,
                    PreviewTool::Ruler,
                    phosphor::RULER,
                    "Measure distance",
                ) {
                    ruler_tool.clear();
                }
                preview_tool_button(
                    ui,
                    workspace,
                    PreviewTool::AnnotateRect,
                    phosphor::RECTANGLE,
                    "Rectangle annotation",
                );
                preview_tool_button(
                    ui,
                    workspace,
                    PreviewTool::AnnotateEllipse,
                    phosphor::CIRCLE,
                    "Ellipse annotation",
                );

                crate::theme::toolbar_separator(ui);

                // Group 2 — zoom & crop
                if crate::theme::icon_toggle_button(
                    ui,
                    false,
                    phosphor::MAGNIFYING_GLASS_MINUS,
                    "Zoom out",
                )
                .clicked()
                {
                    workspace.zoom = (workspace.zoom / 1.25).clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX);
                    if (workspace.zoom - PREVIEW_ZOOM_MIN).abs() < f32::EPSILON {
                        workspace.pan = egui::Vec2::ZERO;
                    }
                }
                if crate::theme::icon_toggle_button(
                    ui,
                    false,
                    phosphor::MAGNIFYING_GLASS_PLUS,
                    "Zoom in",
                )
                .clicked()
                {
                    workspace.zoom = (workspace.zoom * 1.25).clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX);
                }
                if crate::theme::icon_toggle_button(
                    ui,
                    false,
                    phosphor::FRAME_CORNERS,
                    "Fit to window",
                )
                .clicked()
                {
                    workspace.reset_zoom();
                }
                if crate::theme::icon_toggle_button(
                    ui,
                    workspace.crop_active(),
                    phosphor::CROP,
                    "Crop to ROI",
                )
                .clicked()
                {
                    workspace.toggle_crop_target(selected_annotation);
                }

                crate::theme::toolbar_separator(ui);

                // Group 3 — how the pixels are shown
                draw_display_controls(ui, state, input, &mut output);

                crate::theme::toolbar_separator(ui);
                if crate::theme::icon_toggle_button(
                    ui,
                    popup_active,
                    phosphor::ARROW_SQUARE_OUT,
                    input.popup_button_tooltip,
                )
                .clicked()
                {
                    output.popup_toggled = true;
                }

                });
            });
    });

    output
}

pub(super) fn preview_tool_button(
    ui: &mut egui::Ui,
    workspace: &mut PreviewWorkspaceState,
    tool: PreviewTool,
    icon: &str,
    tooltip: &str,
) -> bool {
    if crate::theme::icon_toggle_button(ui, workspace.tool == tool, icon, tooltip).clicked() {
        if workspace.tool == tool {
            workspace.tool = PreviewTool::None;
            return true;
        } else {
            workspace.tool = tool;
            workspace.selection_anchor = None;
            workspace.pending_roi = None;
        }
    }
    false
}

pub(super) fn toolbar_icon(symbol: &str) -> egui::RichText {
    egui::RichText::new(symbol).size(18.0)
}

/// The idle canvas: one click from here to a running preview.
pub(super) fn draw_empty_preview_placeholder(
    ui: &mut egui::Ui,
    max_image_height: f32,
    input: &ViewerInput<'_>,
) -> ViewerOutput {
    let mut output = ViewerOutput::default();
    if input.mode != AppMode::Idle {
        let events_arrive = input
            .pipeline_stats
            .is_some_and(|stats| stats.events_total > 0);
        draw_text_placeholder(
            ui,
            max_image_height,
            empty_preview_message(input.mode, events_arrive),
        );
        return output;
    }

    let palette = crate::theme::palette_for_visuals(ui.visuals());
    let source = input.camera_info.map(|info| info.model.as_str());
    let available = egui::vec2(ui.available_width(), max_image_height);
    ui.allocate_ui_with_layout(
        available,
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.set_min_height(available.y);
            ui.add_space((available.y - 120.0).max(24.0) * 0.5);
            ui.heading(match source {
                Some(source) => format!("{source} is ready"),
                None => "Nothing is running yet".to_owned(),
            });
            ui.add_space(6.0);
            match (input.last_error, input.last_recording) {
                (Some(error), _) => {
                    let label = ui.colored_label(ui.visuals().error_fg_color, error);
                    help::remedy_link(ui, error);
                    label
                }
                (None, Some(report)) => ui
                    .colored_label(palette.fg_2, format!("Saved {}", report.file_name()))
                    .on_hover_text(report.path.display().to_string()),
                (None, None) => ui.colored_label(
                    palette.fg_2,
                    if input.virtual_sources.is_empty() {
                        "Start the camera, or open an existing recording."
                    } else {
                        "Start the camera or a simulation, or open an existing recording."
                    },
                ),
            };
            ui.add_space(14.0);

            const RECORD: &str = "Record";
            const SIMULATION: &str = "Start Simulation";
            const REPLAY_LAST: &str = "Replay";
            const REPLAY: &str = "Open Recording…";
            let start = if source.is_some() {
                "Start Preview"
            } else {
                "Start Camera"
            };
            // `horizontal_centered` centres vertically, not horizontally, which
            // left this row hanging at the far left under a centred heading.
            // Measure the row and allocate it at that width instead.
            let mut labels = vec![start];
            if source.is_some() {
                labels.push(RECORD);
            }
            if !input.virtual_sources.is_empty() {
                labels.push(SIMULATION);
            }
            let mut file_labels = Vec::new();
            if input.last_recording.is_some() {
                file_labels.push(REPLAY_LAST);
            }
            file_labels.push(REPLAY);

            let start_buttons = |ui: &mut egui::Ui, output: &mut ViewerOutput| {
                if ui.add(crate::theme::primary_button(start)).clicked() {
                    output.start_preview = true;
                }
                if source.is_some() && ui.button(RECORD).clicked() {
                    output.start_recording = true;
                }
                match input.virtual_sources {
                    [] => {}
                    [(driver_id, name)] => {
                        if ui.button(SIMULATION).on_hover_text(name).clicked() {
                            output.start_source = Some(driver_id.clone());
                        }
                    }
                    several => {
                        ui.menu_button(SIMULATION, |ui| {
                            for (driver_id, name) in several {
                                if ui.button(name).clicked() {
                                    output.start_source = Some(driver_id.clone());
                                    ui.close();
                                }
                            }
                        });
                    }
                }
            };
            let file_buttons = |ui: &mut egui::Ui, output: &mut ViewerOutput| {
                if input.last_recording.is_some()
                    && ui
                        .button(REPLAY_LAST)
                        .on_hover_text("Replay the recording you just made")
                        .clicked()
                {
                    output.replay_last = true;
                }
                if ui.button(REPLAY).clicked() {
                    output.open_replay = true;
                }
            };

            // One row when it fits, otherwise the recordings go below: a button
            // cut off at the pane edge cannot be read.
            let all: Vec<&str> = labels.iter().chain(&file_labels).copied().collect();
            let row_width = crate::theme::button_row_width(ui, &all);
            if row_width <= ui.available_width() {
                crate::theme::centered_row(ui, row_width, |ui| {
                    start_buttons(ui, &mut output);
                    file_buttons(ui, &mut output);
                });
            } else {
                let start_width = crate::theme::button_row_width(ui, &labels);
                crate::theme::centered_row(ui, start_width, |ui| {
                    start_buttons(ui, &mut output);
                });
                let file_width = crate::theme::button_row_width(ui, &file_labels);
                crate::theme::centered_row(ui, file_width, |ui| {
                    file_buttons(ui, &mut output);
                });
            }
        },
    );
    output
}

pub(super) fn preview_heading(mode: AppMode) -> &'static str {
    match mode {
        AppMode::Idle => "Preview",
        AppMode::Previewing => "Live Preview",
        AppMode::Recording => "Recording",
        AppMode::Replaying => "Replay",
    }
}

pub(super) fn empty_preview_message(mode: AppMode, events_arrive: bool) -> &'static str {
    match mode {
        _ if events_arrive => "Collecting events for the first image.",
        AppMode::Replaying => "Waiting for the first frame of the recording.",
        _ => "Waiting for the first frame.",
    }
}

pub(super) fn analysis_warning_color(
    severity: AnalysisSeverity,
    visuals: &egui::Visuals,
) -> egui::Color32 {
    match severity {
        AnalysisSeverity::Info => crate::theme::palette_for_visuals(visuals).status_info,
        AnalysisSeverity::Warning => visuals.warn_fg_color,
        AnalysisSeverity::Error => visuals.error_fg_color,
    }
}

pub(crate) fn draw_replay_transport(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    replay: ViewerReplayState,
    viewer_id: &str,
    output: &mut ViewerOutput,
) {
    if !replay.active {
        return;
    }

    let has_duration = replay.duration_us > 0;
    let time_text = if has_duration {
        format!(
            "{} / {}",
            format_replay_time(replay.time_us),
            format_replay_time(replay.duration_us)
        )
    } else {
        String::new()
    };

    let mut new_speed: Option<f32> = None;

    ui.horizontal(|ui| {
        let transport_button_size =
            egui::vec2(ui.spacing().interact_size.y, ui.spacing().interact_size.y);
        // At the end, play starts over.
        let stopped = replay.paused || replay.finished;
        let play_pause = if stopped {
            phosphor::PLAY
        } else {
            phosphor::PAUSE
        };
        if ui
            .add(
                egui::Button::new(toolbar_icon(phosphor::ARROW_CLOCKWISE))
                    .min_size(transport_button_size),
            )
            .on_hover_text("Restart replay")
            .clicked()
        {
            output.replay_restart = true;
        }

        if ui
            .add(
                egui::Button::new(toolbar_icon(phosphor::CARET_LEFT))
                    .min_size(transport_button_size),
            )
            .on_hover_text(Shortcut::StepBack.hint(ui.ctx(), "Step back one frame"))
            .clicked()
        {
            step_replay(replay, -1, output);
        }

        if ui
            .add(egui::Button::new(toolbar_icon(play_pause)).min_size(transport_button_size))
            .on_hover_text(Shortcut::PlayPause.hint(
                ui.ctx(),
                if stopped {
                    "Play replay"
                } else {
                    "Pause replay"
                },
            ))
            .clicked()
        {
            output.replay_toggle_pause = true;
        }

        if ui
            .add_enabled(
                !replay.finished,
                egui::Button::new(toolbar_icon(phosphor::CARET_RIGHT))
                    .min_size(transport_button_size),
            )
            .on_hover_text(Shortcut::StepForward.hint(ui.ctx(), "Step forward one frame"))
            .clicked()
        {
            step_replay(replay, 1, output);
        }

        if ui
            .add(egui::Button::new(toolbar_icon(phosphor::STOP)).min_size(transport_button_size))
            .on_hover_text("Close replay")
            .clicked()
        {
            output.replay_stop = true;
        }

        crate::theme::toolbar_separator(ui);

        let selected_label = replay_speed_label(replay.speed);
        egui::ComboBox::from_id_salt((viewer_id, "replay_speed_combo"))
            .selected_text(selected_label)
            .show_ui(ui, |ui| {
                for (speed, label) in REPLAY_SPEED_OPTIONS {
                    if ui
                        .selectable_label(replay_speed_matches(replay.speed, speed), label)
                        .clicked()
                    {
                        new_speed = Some(speed);
                    }
                }
            });

        if has_duration {
            crate::theme::toolbar_separator(ui);

            // The thumb reaches past the end of its track.
            const THUMB_CLEARANCE: f32 = 6.0;
            let time_width = ui
                .ctx()
                .fonts_mut(|f| {
                    f.layout_no_wrap(
                        time_text.clone(),
                        egui::FontId::default(),
                        ui.visuals().text_color(),
                    )
                })
                .size()
                .x
                + ui.spacing().item_spacing.x * 2.0
                + THUMB_CLEARANCE;

            let mut timeline_fraction = state.replay_seek_drag.unwrap_or(replay.fraction);
            let slider_width = (ui.available_width() - time_width).max(80.0);
            let track_height: f32 = 14.0;
            let (track_rect, response) = ui.allocate_exact_size(
                egui::vec2(slider_width, track_height),
                egui::Sense::click_and_drag(),
            );
            if let Some(pos) = response.interact_pointer_pos() {
                if response.dragged() || response.clicked() {
                    let f = ((pos.x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0);
                    timeline_fraction = f;
                    state.replay_seek_drag = Some(f);
                }
            }
            if response.drag_stopped() || response.clicked() {
                state.replay_seek_drag = None;
                output.replay_seek_to = Some(timeline_fraction);
            }
            // Custom track: 4 px ink-filled bar with circular thumb on top.
            let palette = crate::theme::palette_for_visuals(ui.visuals());
            let bar_height = 4.0;
            let bar_y = track_rect.center().y - bar_height * 0.5;
            let bar_rect = egui::Rect::from_min_size(
                egui::pos2(track_rect.left(), bar_y),
                egui::vec2(track_rect.width(), bar_height),
            );
            ui.painter().rect_filled(bar_rect, 2.0, palette.bg_3);
            let fill_rect = egui::Rect::from_min_size(
                bar_rect.min,
                egui::vec2(bar_rect.width() * timeline_fraction, bar_height),
            );
            ui.painter().rect_filled(fill_rect, 2.0, palette.ink);
            let thumb_x = bar_rect.left() + bar_rect.width() * timeline_fraction;
            let thumb_radius = 6.0;
            ui.painter().circle_filled(
                egui::pos2(thumb_x, track_rect.center().y),
                thumb_radius,
                palette.bg_1,
            );
            ui.painter().circle_stroke(
                egui::pos2(thumb_x, track_rect.center().y),
                thumb_radius,
                egui::Stroke::new(2.0, palette.ink),
            );

            ui.add_space(THUMB_CLEARANCE);
            ui.label(&time_text);
        }
    });

    if let Some(speed) = new_speed {
        output.replay_set_speed = Some(speed);
    }
}

/// Single images only make sense in a paused replay.
fn step_replay(replay: ViewerReplayState, frames: i64, output: &mut ViewerOutput) {
    if !replay.paused {
        output.replay_toggle_pause = true;
    }
    output.replay_step_frames = Some(frames);
}

pub(super) fn handle_replay_shortcuts(
    ctx: &egui::Context,
    replay: ViewerReplayState,
    output: &mut ViewerOutput,
) {
    if !replay.active {
        return;
    }

    let frame_steps =
        Shortcut::StepForward.press_count(ctx) as i64 - Shortcut::StepBack.press_count(ctx) as i64;
    let toggle_pause = Shortcut::PlayPause.pressed(ctx);

    if frame_steps != 0 {
        step_replay(replay, frame_steps, output);
        return;
    }

    if toggle_pause {
        output.replay_toggle_pause = true;
    }
}
pub(super) fn replay_speed_label(speed: f32) -> &'static str {
    for &(s, label) in &REPLAY_SPEED_OPTIONS {
        if replay_speed_matches(speed, s) {
            return label;
        }
    }
    "1x"
}

pub(crate) fn replay_speed_matches(current: f32, candidate: f32) -> bool {
    if current.is_infinite() || candidate.is_infinite() {
        current.is_infinite() && candidate.is_infinite()
    } else {
        (current - candidate).abs() < f32::EPSILON
    }
}

/// Milliseconds, because a step can be as short as one of them.
pub(super) fn format_replay_time(duration_us: u64) -> String {
    let total_ms = duration_us / 1_000;
    let minutes = total_ms / 60_000;
    let seconds = (total_ms % 60_000) / 1_000;
    let millis = total_ms % 1_000;
    format!("{minutes:02}:{seconds:02}.{millis:03}")
}
