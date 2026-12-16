use augur_core::{analysis::AnalysisSeverity, pipeline::PreviewFrame};
use egui_phosphor::regular as phosphor;

use crate::{
    colormap::Colormap,
    preview::{reset_preview_render_cache, PreviewMode},
    viewer_tools::ScaleBarPosition,
};

use super::{
    draw_text_placeholder, AppMode, PreviewTool, PreviewWorkspaceState, ViewerInput, ViewerOutput,
    ViewerReplayState, ViewerState, PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN, REPLAY_SPEED_OPTIONS,
};

pub(super) fn replay_transport_reserve(replay: ViewerReplayState) -> f32 {
    if replay.active {
        34.0
    } else {
        0.0
    }
}

pub(super) fn draw_display_strip(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: &ViewerInput<'_>,
    output: &mut ViewerOutput,
    _max_height: f32,
) {
    ui.push_id((input.viewer_id, "display_strip"), |ui| {
        let palette = crate::theme::palette_for_visuals(ui.visuals());
        let frame = egui::Frame::NONE
            .fill(palette.bg_1)
            .inner_margin(egui::Margin::symmetric(10, 4))
            .stroke(egui::Stroke::new(1.0, palette.line));
        frame.show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                    // Group 1 — preview mode
                    ui.label(egui::RichText::new("Mode").size(11.0).strong());
                    let previous_preview_mode = state.preview_mode;
                    egui::ComboBox::from_id_salt((input.viewer_id, "preview_mode"))
                        .width(140.0)
                        .selected_text(match state.preview_mode {
                            PreviewMode::Intensity(colormap) => {
                                format!("Intensity / {}", colormap.label())
                            }
                            mode => mode.label().to_owned(),
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut state.preview_mode,
                                PreviewMode::RedBlue,
                                PreviewMode::RedBlue.label(),
                            );
                            ui.selectable_value(
                                &mut state.preview_mode,
                                PreviewMode::SignedCount,
                                PreviewMode::SignedCount.label(),
                            );
                            ui.selectable_value(
                                &mut state.preview_mode,
                                PreviewMode::TimeSurface,
                                PreviewMode::TimeSurface.label(),
                            );
                            ui.separator();
                            for colormap in Colormap::ALL {
                                ui.selectable_value(
                                    &mut state.preview_mode,
                                    PreviewMode::Intensity(colormap),
                                    format!("Intensity / {}", colormap.label()),
                                );
                            }
                        });
                    output.preview_mode_changed |=
                        state.preview_mode != previous_preview_mode;
                    if output.preview_mode_changed {
                        reset_preview_render_cache();
                    }

                    crate::theme::toolbar_separator(ui);

                    // Group 2 — scale bar
                    ui.checkbox(&mut state.scale_bar_settings.show, "Scale bar");
                    if state.scale_bar_settings.show {
                        egui::ComboBox::from_id_salt((
                            input.viewer_id,
                            "scale_bar_position",
                        ))
                        .width(100.0)
                        .selected_text(match state.scale_bar_settings.position {
                            ScaleBarPosition::TopLeft => "Top left",
                            ScaleBarPosition::TopRight => "Top right",
                            ScaleBarPosition::BottomLeft => "Bottom left",
                            ScaleBarPosition::BottomRight => "Bottom right",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut state.scale_bar_settings.position,
                                ScaleBarPosition::TopLeft,
                                "Top left",
                            );
                            ui.selectable_value(
                                &mut state.scale_bar_settings.position,
                                ScaleBarPosition::TopRight,
                                "Top right",
                            );
                            ui.selectable_value(
                                &mut state.scale_bar_settings.position,
                                ScaleBarPosition::BottomLeft,
                                "Bottom left",
                            );
                            ui.selectable_value(
                                &mut state.scale_bar_settings.position,
                                ScaleBarPosition::BottomRight,
                                "Bottom right",
                            );
                        });
                    }

                            crate::theme::toolbar_separator(ui);
                            let mut tau_ms = state.time_surface_tau_us as f64 / 1_000.0;
                            ui.label(
                                egui::RichText::new("Decay \u{03C4} [ms]")
                                    .size(11.0)
                                    .strong(),
                            );
                            let response = ui.add(
                                egui::Slider::new(&mut tau_ms, 1.0..=1_000.0)
                                    .logarithmic(true)
                                    .show_value(true),
                            );
                            if response.changed() {
                                state.time_surface_tau_us =
                                    (tau_ms * 1_000.0).round().max(1.0) as u64;
                                output.time_surface_tau_changed = true;
                            }
                            if matches!(state.preview_mode, PreviewMode::TimeSurface)
                                && input
                                    .frame
                                    .is_some_and(|frame| !frame.raw_events_available())
                            {
                                ui.small(
                                    "Time Surface needs raw preview events. Augur will fall back to grayscale intensity until a raw-event frame is available.",
                                );
                            }

                            crate::theme::toolbar_separator(ui);
                            let ann_count = state.annotation_manager.annotations().len();
                            ui.label(
                                egui::RichText::new(format!(
                                    "Annotations: {} shape{}",
                                    ann_count,
                                    if ann_count == 1 { "" } else { "s" }
                                ))
                                .monospace()
                                .size(11.0)
                                .color(palette.fg_2),
                            );
                    });
                });
        });
    });
}

pub(super) fn draw_status_footer(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    input: &ViewerInput<'_>,
    output: &mut ViewerOutput,
    max_height: f32,
) {
    let emphasize_details = input.config_dirty
        || input.acq_dirty
        || !input.analysis_warnings.is_empty()
        || input.replay_open_task_active
        || input.last_error.is_some();

    ui.push_id((input.viewer_id, "status_footer"), |ui| {
        egui::ScrollArea::vertical()
            .max_height(max_height)
            .auto_shrink([true, true])
            .show(ui, |ui| {
                crate::theme::constrain_section_width(ui);
                // Single `·`-separated diagnostics line under the transport,
                // matching the design's
                // `24.8 Mev/s · 9.1 MB/s · 00:01:23 elapsed · ON 54.3% OFF 45.7% · 1,192,227 ev/frame · Diagnostics ▾`.
                // Hover readout / ruler measurement chip live on the same row
                // when the user is interacting with the canvas.
                draw_unified_diagnostics_row(
                    ui,
                    input.pipeline_stats,
                    preview_polarity_split(input.frame).as_ref(),
                    input.sensor_monitoring,
                );
                if let Some(hover_summary) = preview_hover_status_text(state, input) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(
                            egui::RichText::new(hover_summary)
                                .monospace()
                                .size(11.0)
                                .color(crate::theme::palette_for_visuals(ui.visuals()).fg_2),
                        );
                    });
                }
                if state.workspace.tool == PreviewTool::Ruler {
                    if let Some(measurement) = state.ruler_tool.measurement(input.pixel_scale) {
                        let reading = ui.small(measurement.label());
                        if !measurement.calibrated {
                            reading.on_hover_text(crate::viewer_tools::UNCALIBRATED_TOOLTIP);
                        }
                    }
                }

                egui::CollapsingHeader::new("Diagnostics")
                    .id_salt((input.viewer_id, "pipeline_details"))
                    .default_open(emphasize_details)
                    .show(ui, |ui| {
                        crate::theme::constrain_section_width(ui);
                        let mut rendered_anything = false;

                        if let Some(stats) = input.pipeline_stats {
                            rendered_anything = true;
                            ui.label(format!(
                                "{:.2} Mev/s  |  {:.2} MB/s  |  {:02}:{:02}:{:02} elapsed",
                                stats.mev_per_s,
                                stats.mb_per_s,
                                (stats.elapsed_s as u64) / 3600,
                                (stats.elapsed_s as u64 % 3600) / 60,
                                stats.elapsed_s as u64 % 60
                            ));
                            ui.small(format!(
                                "Preview drops: {} packets / {} frames  |  Preview queues HW: {} / {}  |  Disk queue HW: {}  |  Disk wait/write: {:.1} / {:.1} ms",
                                stats.preview_packet_drops,
                                stats.preview_frame_drops,
                                stats.preview_packet_queue_high_water,
                                stats.preview_frame_queue_high_water,
                                stats.disk_queue_high_water,
                                stats.disk_send_wait_us as f64 / 1_000.0,
                                stats.disk_write_us as f64 / 1_000.0,
                            ));
                            ui.small(format!(
                                "Writer call p95/p99: {:.3} / {:.3} ms ({} recent calls)",
                                stats.disk_write_p95_us as f64 / 1_000.0,
                                stats.disk_write_p99_us as f64 / 1_000.0,
                                stats.disk_write_timing_samples,
                            )).on_hover_text("Buffered write and flush call durations. These are host-side timings, not physical device I/O latency.");
                            ui.small(format!(
                                "Preview thread avg [ms]: decode {:.3}  |  accumulate {:.3}  |  frame send {:.3}",
                                stats.preview_decode_avg_ms(),
                                stats.preview_accumulate_avg_ms(),
                                stats.preview_frame_send_avg_ms(),
                            ));
                            // Recording integrity: preview drops are expected
                            // and harmless, but a sustained recording stall can
                            // overflow the camera FIFO.
                            if stats.recording_may_have_gaps() {
                                ui.colored_label(
                                    ui.visuals().error_fg_color,
                                    format!(
                                        "Recording path stalled {}\u{00D7} (longest {:.1} ms, total {:.1} ms) \u{2014} the recording may have event gaps.",
                                        stats.raw_pool_starvation_events,
                                        stats.raw_pool_starvation_max_us as f64 / 1_000.0,
                                        stats.raw_pool_starvation_us as f64 / 1_000.0,
                                    ),
                                );
                            } else {
                                ui.small("Recording path: no host buffer starvation observed.");
                            }
                        }

                        if let Some(frame_summary) = preview_frame_status_summary(input.frame) {
                            rendered_anything = true;
                            ui.small(frame_summary);
                        }

                        if input.mode != AppMode::Idle && input.mode != AppMode::Replaying {
                            rendered_anything = true;
                            if input.config_dirty || input.acq_dirty {
                                ui.colored_label(
                                    ui.visuals().warn_fg_color,
                                    "There are unapplied runtime changes.",
                                );
                            } else {
                                ui.label("Runtime settings on the camera are up to date.");
                            }
                        }

                        if !input.analysis_warnings.is_empty() {
                            rendered_anything = true;
                            ui.separator();
                            for warning in input.analysis_warnings {
                                ui.colored_label(
                                    analysis_warning_color(warning.severity, ui.visuals()),
                                    format!("{}: {}", warning.source, warning.message),
                                );
                            }

                            if !input.detected_hotpixels.is_empty() {
                                let can_copy = !input.settings_locked;
                                if ui
                                    .add_enabled(
                                        can_copy,
                                        egui::Button::new("Mask detected hotpixels"),
                                    )
                                    .clicked()
                                {
                                    output.mask_hotpixels_clicked = true;
                                }
                                if !can_copy {
                                    ui.label(
                                        "Unlock runtime settings to copy detections into the DEM mask.",
                                    );
                                }
                            }
                        }

                        if let Some(notice) = input.analysis_notice {
                            rendered_anything = true;
                            ui.label(notice);
                        }

                        if input.replay_open_task_active {
                            rendered_anything = true;
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(input.replay_notice.unwrap_or("Opening replay..."));
                            });
                        }

                        if let Some(err) = input.last_error {
                            rendered_anything = true;
                            ui.separator();
                            ui.colored_label(ui.visuals().error_fg_color, err);
                        }

                        // Named here because the startup message announcing it
                        // goes to a stderr that a double-clicked build does not
                        // have. A crash log nobody can find is not a crash log.
                        if let Some(log) = crate::diagnostics::log_path() {
                            rendered_anything = true;
                            ui.separator();
                            let log = log.display().to_string();
                            ui.horizontal(|ui| {
                                ui.small("Session log:");
                                if ui.small_button("Copy path").clicked() {
                                    ui.ctx().copy_text(log.clone());
                                }
                            });
                            ui.small(log);
                        }

                        if !rendered_anything {
                            ui.small("No additional diagnostics.");
                        }
                    });
            });
    });
}

/// Single-row, `·`-separated diagnostics line that runs beneath the
/// transport scrubber. Matches the design's
/// `24.8 Mev/s · 9.1 MB/s · 00:01:23 elapsed · ON 54.3% OFF 45.7% · 1,192,227 ev/frame · Diagnostics ▾`.
/// The trailing `Diagnostics ▾` chevron is provided by the
/// `CollapsingHeader` rendered just below this row.
pub(super) fn draw_unified_diagnostics_row(
    ui: &mut egui::Ui,
    stats: Option<&augur_core::pipeline::PipelineStatsSnapshot>,
    polarity: Option<&PolaritySplit>,
    sensor: Option<&augur_core::pipeline::SensorMonitoringSnapshot>,
) {
    let palette = crate::theme::palette_for_visuals(ui.visuals());
    let bullet = || {
        egui::RichText::new("\u{00B7}")
            .size(11.0)
            .color(palette.fg_4)
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let mut wrote_left = false;
        if let Some(stats) = stats {
            let elapsed = stats.elapsed_s as u64;
            let elapsed_str = format!(
                "{:02}:{:02}:{:02}",
                elapsed / 3600,
                (elapsed % 3600) / 60,
                elapsed % 60
            );
            ui.label(
                egui::RichText::new(format!("\u{25A1} {:.2} Mev/s", stats.mev_per_s))
                    .monospace()
                    .size(11.0)
                    .color(palette.fg_1),
            );
            ui.label(bullet());
            ui.label(
                egui::RichText::new(format!("\u{2191} {:.2} MB/s", stats.mb_per_s))
                    .monospace()
                    .size(11.0)
                    .color(palette.fg_1),
            );
            ui.label(bullet());
            ui.label(
                egui::RichText::new(format!("\u{25EF} {elapsed_str} elapsed"))
                    .monospace()
                    .size(11.0)
                    .color(palette.fg_1),
            );
            wrote_left = true;
        }
        if let Some(split) = polarity {
            if wrote_left {
                ui.label(bullet());
            }
            let on_color = egui::Color32::from_rgb(
                crate::theme::POLARITY_ON_RGB[0],
                crate::theme::POLARITY_ON_RGB[1],
                crate::theme::POLARITY_ON_RGB[2],
            );
            let off_color = egui::Color32::from_rgb(
                crate::theme::POLARITY_OFF_RGB[0],
                crate::theme::POLARITY_OFF_RGB[1],
                crate::theme::POLARITY_OFF_RGB[2],
            );
            ui.label(
                egui::RichText::new(format!("ON {:.1}%", split.on_pct))
                    .monospace()
                    .size(11.0)
                    .color(on_color),
            );
            ui.label(
                egui::RichText::new(format!("OFF {:.1}%", split.off_pct))
                    .monospace()
                    .size(11.0)
                    .color(off_color),
            );
            ui.label(bullet());
            ui.label(
                egui::RichText::new(format_thousands(split.total))
                    .monospace()
                    .size(11.0)
                    .color(palette.fg_1),
            );
            ui.label(
                egui::RichText::new("ev/frame")
                    .size(11.0)
                    .color(palette.fg_3),
            );
            wrote_left = true;
        } else if !wrote_left {
            ui.label(
                egui::RichText::new("No live pipeline.")
                    .size(11.0)
                    .color(palette.fg_3),
            );
            wrote_left = true;
        }
        // Sensor conditions belong next to the throughput numbers: a bias
        // setting only means something against the light level and die
        // temperature it was chosen under, and this is the one place both are
        // readable without opening the settings sidebar.
        for reading in sensor_footer_readings(sensor) {
            if wrote_left {
                ui.label(bullet());
            }
            ui.label(
                egui::RichText::new(reading)
                    .monospace()
                    .size(11.0)
                    .color(palette.fg_2),
            )
            .on_hover_text(
                "Measured on the sensor itself. Full readout in Camera Settings → Sensor Readout.",
            );
            wrote_left = true;
        }
    });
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

/// Format a `u64` with `,` thousands separators — e.g. `1192227 → 1,192,227`.
/// Matches the design's `1,192,227 ev/frame` rendering.
pub(super) fn format_thousands(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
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

pub(super) fn preview_frame_status_summary(frame: Option<&PreviewFrame>) -> Option<String> {
    let split = preview_polarity_split(frame)?;
    Some(format!(
        "ON {:.1}% / OFF {:.1}% ({} ev this frame)",
        split.on_pct, split.off_pct, split.total
    ))
}

pub(super) fn preview_hover_status_text(
    state: &ViewerState,
    input: &ViewerInput<'_>,
) -> Option<String> {
    let (x, y) = state.workspace.hover_sensor?;
    let frame = input.frame?;
    let width = usize::from(frame.width.max(1));
    let idx = usize::from(y) * width + usize::from(x);
    if idx >= frame.pixels.len() {
        return None;
    }

    Some(match state.preview_mode {
        PreviewMode::TimeSurface => {
            let value = input
                .time_surface_hover_value
                .map(|value| value.to_string())
                .unwrap_or_else(|| "n/a".to_owned());
            format!("x {x}, y {y} | Value: {value} Total: {}", frame.pixels[idx])
        }
        _ => format!(
            "x {x}, y {y} | ON: {} OFF: {} Total: {}",
            frame.pixels_on[idx], frame.pixels_off[idx], frame.pixels[idx]
        ),
    })
}

pub(super) fn draw_preview_toolbar(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    popup_active: bool,
    input: &ViewerInput<'_>,
) -> ViewerOutput {
    let selected_annotation = state.annotation_manager.selected_id();
    let workspace = &mut state.workspace;
    let line_profile_tool = &mut state.line_profile_tool;
    let ruler_tool = &mut state.ruler_tool;
    let histogram_open = &mut state.histogram_window.open;

    let mut output = ViewerOutput::default();
    let palette = crate::theme::palette_for_visuals(ui.visuals());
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

                let roi_tooltip = if input.settings_locked {
                    "Hardware ROI editing is disabled during replay. Use the rectangle annotation tool instead."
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

                // Group 3 — histogram & popout
                if crate::theme::icon_toggle_button(
                    ui,
                    *histogram_open,
                    phosphor::CHART_BAR,
                    "Histogram & Brightness/Contrast",
                )
                .clicked()
                {
                    *histogram_open = !*histogram_open;
                    output.histogram_visibility_changed = true;
                }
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
    ui.painter_at(toolbar_rect).text(
        toolbar_rect.right_center() - egui::vec2(crate::theme::sp::SP_3, 0.0),
        egui::Align2::RIGHT_CENTER,
        "Hover for pixel values  \u{00B7}  Esc clears tool",
        egui::FontId::proportional(10.0),
        palette.fg_3,
    );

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

pub(super) fn draw_empty_preview_placeholder(
    ui: &mut egui::Ui,
    max_image_height: f32,
    mode: AppMode,
    camera_detected: bool,
) -> ViewerOutput {
    let mut output = ViewerOutput::default();
    if mode != AppMode::Idle {
        draw_text_placeholder(
            ui,
            max_image_height,
            empty_preview_message(mode, camera_detected),
        );
        return output;
    }

    let available = egui::vec2(ui.available_width(), max_image_height);
    ui.allocate_ui_with_layout(
        available,
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.add_space((available.y - 150.0).max(24.0) * 0.5);
            ui.heading(if camera_detected {
                "Camera detected"
            } else {
                "No camera detected"
            });
            ui.add_space(6.0);
            ui.label(if camera_detected {
                "Start a live preview or begin recording."
            } else {
                "Probe the camera here, or open an existing recording."
            });
            ui.add_space(14.0);
            // `horizontal_centered` centres vertically, not horizontally, which
            // left this row hanging at the far left under a centred heading.
            // Measure the row and allocate it at that width instead.
            let labels: &[&str] = if camera_detected {
                &["Start Preview", "Record", "Open Replay…"]
            } else {
                &["Probe Camera", "Open Replay…"]
            };
            let row_width = crate::theme::button_row_width(ui, labels);
            crate::theme::centered_row(ui, row_width, |ui| {
                if camera_detected {
                    if ui
                        .add(crate::theme::primary_button("Start Preview"))
                        .clicked()
                    {
                        output.start_preview = true;
                    }
                    if ui.button("Record").clicked() {
                        output.start_recording = true;
                    }
                } else if ui
                    .add(crate::theme::primary_button("Probe Camera"))
                    .clicked()
                {
                    output.probe_camera = true;
                }
                if ui.button("Open Replay…").clicked() {
                    output.open_replay = true;
                }
            });
        },
    );
    output
}

pub(super) fn preview_heading(mode: AppMode) -> &'static str {
    match mode {
        AppMode::Replaying => "Replay",
        _ => "Live Preview",
    }
}

pub(super) fn empty_preview_message(mode: AppMode, camera_detected: bool) -> &'static str {
    match mode {
        AppMode::Idle if camera_detected => {
            "Camera detected. Start Preview or Record, or open a replay file."
        }
        AppMode::Idle => "No camera detected. Probe the camera, or open a replay file.",
        AppMode::Replaying => {
            "No replay frame yet. Use the timeline or wait for playback to decode the next frame."
        }
        _ => "No preview yet. Probe the camera, then click Preview or Record.",
    }
}

pub(super) fn analysis_warning_color(
    severity: AnalysisSeverity,
    visuals: &egui::Visuals,
) -> egui::Color32 {
    match severity {
        AnalysisSeverity::Info => egui::Color32::from_rgb(30, 100, 220),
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
        let play_pause = if replay.paused {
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
            .add_enabled(
                replay.paused,
                egui::Button::new(toolbar_icon(phosphor::CARET_LEFT))
                    .min_size(transport_button_size),
            )
            .on_hover_text("Step back one frame (\u{2190})")
            .clicked()
        {
            output.replay_step_frames = Some(-1);
        }

        if ui
            .add_enabled(
                !replay.finished,
                egui::Button::new(toolbar_icon(play_pause)).min_size(transport_button_size),
            )
            .on_hover_text(if replay.paused {
                "Play replay (Space)"
            } else {
                "Pause replay (Space)"
            })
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
            .on_hover_text("Step forward one frame (\u{2192})")
            .clicked()
        {
            output.replay_step_frames = Some(1);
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

        // Pre-compute so we can reserve its width in the scrubber calculation below.
        let mb_text = format!(
            "{:.1} / {:.1} MB",
            replay.bytes_read as f64 / (1024.0 * 1024.0),
            replay.data_len as f64 / (1024.0 * 1024.0)
        );

        if has_duration {
            crate::theme::toolbar_separator(ui);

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
                + ui.spacing().item_spacing.x * 2.0;

            let mb_width = {
                let small_font = egui::TextStyle::Small.resolve(ui.style());
                ui.ctx()
                    .fonts_mut(|f| {
                        f.layout_no_wrap(mb_text.clone(), small_font, egui::Color32::WHITE)
                    })
                    .size()
                    .x
            } + ui.spacing().item_spacing.x * 3.0
                + 1.0; // separator gap + padding

            let mut timeline_fraction = state.replay_seek_drag.unwrap_or(replay.fraction);
            let slider_width = (ui.available_width() - time_width - mb_width).max(80.0);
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

            ui.label(&time_text);
        }

        ui.separator();
        ui.small(&mb_text);
    });

    if let Some(speed) = new_speed {
        output.replay_set_speed = Some(speed);
    }
}

pub(super) fn handle_replay_shortcuts(
    ctx: &egui::Context,
    replay: ViewerReplayState,
    output: &mut ViewerOutput,
) {
    if !replay.active || ctx.egui_wants_keyboard_input() {
        return;
    }

    let (frame_steps, toggle_pause) = ctx.input_mut(|input| {
        let forward_steps =
            input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) as i64;
        let backward_steps =
            input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) as i64;
        let toggle_pause = input.consume_key(egui::Modifiers::NONE, egui::Key::Space);
        (forward_steps - backward_steps, toggle_pause)
    });

    if frame_steps != 0 {
        if !replay.paused {
            output.replay_toggle_pause = true;
        }
        output.replay_step_frames = Some(frame_steps);
        return;
    }

    if toggle_pause && !replay.finished {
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

pub(super) fn format_replay_time(duration_us: u64) -> String {
    let total_tenths = ((duration_us as f64) / 100_000.0).round() as u64;
    let minutes = total_tenths / 600;
    let seconds = (total_tenths % 600) / 10;
    let tenths = total_tenths % 10;
    format!("{minutes:02}:{seconds:02}.{tenths}")
}
