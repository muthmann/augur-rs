use crate::help::{self, Topic};
use augur_core::{
    camera::{CameraCapabilities, CameraParameterKind, CameraParameterSpec, CameraParameterValue},
    config::{CameraConfig, RoiConfig},
    pipeline::{PipelineStatsSnapshot, SensorMonitoringSnapshot},
};

/// Beyond this age a monitoring reading is called out as stale rather than
/// shown as if it were current. The control thread refreshes every 500 ms, so
/// anything past this means polling has stalled.
pub(crate) const MONITORING_STALE_AFTER_S: f64 = 2.0;

const BIAS_CODE_TOOLTIP: &str = "Absolute 8-bit bias code programmed on the sensor, next to this unit's factory-trimmed default (the code for offset 0). When the sensor publishes no conversion from this bias to a physical unit, the DAC code is the absolute value the sensor works with.";

const DEAD_TIME_TOOLTIP: &str = "Refractory period measured by the sensor's own dead-time monitor — the absolute value this refr offset produces, i.e. the minimum time between two events from one pixel. Read live from the camera, not computed from the slider.";

/// A settings section whose header stays live even when its controls do not.
///
/// Replay and locked recordings present these values as a read-only reference,
/// and a reference nobody can expand is not a reference. Only the body is
/// greyed out, so every section still opens and its values stay legible.
fn section<R>(
    ui: &mut egui::Ui,
    label: &str,
    topic: Topic,
    default_open: bool,
    count: Option<&str>,
    read_only: bool,
    body: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    crate::theme::collapse_with(
        ui,
        topic,
        label,
        default_open,
        |ui| {
            help::button(ui, topic);
            if let Some(count) = count {
                crate::theme::collapse_count(ui, count);
            }
        },
        |ui| ui.add_enabled_ui(!read_only, body).inner,
    )
}

// A UI aggregator that threads scattered app state into one settings panel;
// grouping the arguments would only move the plumbing elsewhere.
#[allow(clippy::too_many_arguments)]
pub fn draw_settings(
    ui: &mut egui::Ui,
    cfg: &mut CameraConfig,
    capabilities: &CameraCapabilities,
    mask_x: &mut u16,
    mask_y: &mut u16,
    mask_file: &mut String,
    sensor_width: u16,
    sensor_height: u16,
    pipeline_stats: Option<PipelineStatsSnapshot>,
    recording_stores_triggers: bool,
    sensor_monitoring: Option<&SensorMonitoringSnapshot>,
    read_only: bool,
) -> bool {
    let mut changed = false;
    let mut drew_section = false;

    // Absolute values sit next to the offsets that produced them, so a reading
    // that has stopped refreshing must not keep sitting there as if it were
    // current. The Sensor Readout section below explains why it went missing.
    let fresh_monitoring =
        sensor_monitoring.filter(|snapshot| snapshot.age_s <= MONITORING_STALE_AFTER_S);
    let bias_codes = fresh_monitoring.and_then(|snapshot| snapshot.values.biases.as_ref());

    if !capabilities.parameters.biases.is_empty() {
        drew_section = true;
        let bias_total = capabilities.parameters.biases.len();
        let bias_count = format!("{bias_total} / {bias_total}");
        section(
            ui,
            "Biases",
            Topic::BIASES,
            false,
            Some(&bias_count),
            read_only,
            |ui| {
                if !capabilities.parameters.biases_summary.is_empty() {
                    ui.weak(&capabilities.parameters.biases_summary);
                }
                if capabilities.monitoring.bias_codes && bias_codes.is_none() {
                    ui.small(match sensor_monitoring {
                        None => {
                            "Absolute codes and the measured dead time appear while the camera runs."
                        }
                        Some(_) => {
                            "Sensor readback stalled — absolute values hidden until it recovers."
                        }
                    });
                }

                for spec in &capabilities.parameters.biases {
                    crate::theme::field_label(ui, &spec.label, None);
                    let value = cfg.biases.get_mut_or_insert(&spec.key, spec.default_offset);
                    changed |= ui
                        .add(egui::Slider::new(value, spec.min..=spec.max))
                        .on_hover_text(&spec.description)
                        .changed();
                    if let Some((code, factory_default)) =
                        bias_codes.and_then(|readback| readback.code_by_key(&spec.key))
                    {
                        bias_code_readout(ui, code, factory_default);
                    }
                    if spec.monitored_quantity.as_deref() == Some("pixel_dead_time_us") {
                        if let Some(dead_time_us) =
                            fresh_monitoring.and_then(|snapshot| snapshot.values.pixel_dead_time_us)
                        {
                            readout_line(
                                ui,
                                format!("dead time  {}", format_measurement(dead_time_us, "µs")),
                            )
                            .on_hover_text(DEAD_TIME_TOOLTIP);
                        }
                    }
                }
            },
        );
    }

    if !capabilities.extra_parameters.is_empty() {
        if drew_section {
            ui.separator();
        }
        drew_section = true;
        section(
            ui,
            "Camera Settings",
            Topic::CAMERA_PARAMETERS,
            true,
            None,
            read_only,
            |ui| {
                for spec in &capabilities.extra_parameters {
                    changed |= camera_parameter(ui, cfg, spec);
                }
            },
        );
    }

    if capabilities.monitoring.any_supported() || sensor_monitoring.is_some() {
        if drew_section {
            ui.separator();
        }
        drew_section = true;
        // Always present and open by default when monitoring is supported.
        // Illumination and die temperature are the conditions a bias setting
        // only makes sense against, so they must be readable at a glance rather
        // than behind a collapsed section that appears and disappears with the
        // camera.
        section(
            ui,
            "Sensor Readout",
            Topic::SENSOR_READOUT,
            true,
            None,
            read_only,
            |ui| match sensor_monitoring {
                Some(snapshot) => draw_sensor_readout(ui, snapshot),
                None => {
                    ui.small(
                        "Illumination, sensor temperature, and dead time appear while the camera runs.",
                    );
                }
            },
        );
    }

    if capabilities.supports_roi {
        if drew_section {
            ui.separator();
        }
        drew_section = true;
        section(ui, "ROI", Topic::ROI, false, None, read_only, |ui| {
            ui.weak("Hardware Region of Interest. Only pixels inside this rectangle are active. Inactive pixels consume no power and produce no events.");
            crate::theme::field_label(ui, "Rect", Some("px"));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut cfg.roi.x)
                            .prefix("x ")
                            .range(0..=sensor_width.saturating_sub(1)),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut cfg.roi.y)
                            .prefix("y ")
                            .range(0..=sensor_height.saturating_sub(1)),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut cfg.roi.width)
                            .prefix("w ")
                            .range(1..=sensor_width.max(1)),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut cfg.roi.height)
                            .prefix("h ")
                            .range(1..=sensor_height.max(1)),
                    )
                    .changed();
            });
            // A narrow or off-screen ROI is easy to drag into and hard to type back out of, so the
            // way back to the whole sensor is one click. Disabled once it would be a no-op, so the
            // button doubles as an indicator of whether the sensor is fully active.
            let full_frame = full_frame_roi(sensor_width, sensor_height);
            let is_full_frame = roi_is_full_frame(cfg.roi, sensor_width, sensor_height);
            ui.add_space(crate::theme::sp::SP_2);
            if ui
                .add_enabled(!is_full_frame, egui::Button::new("Reset to full frame"))
                .on_hover_text(format!(
                    "Reactivate every pixel: x 0, y 0, w {}, h {}.",
                    full_frame.width, full_frame.height
                ))
                .on_disabled_hover_text("The ROI already covers the whole sensor.")
                .clicked()
            {
                cfg.roi = full_frame;
                changed = true;
            }
        });
    }

    if capabilities.pixel_mask.supported {
        if drew_section {
            ui.separator();
        }
        drew_section = true;
        let mask_title = if capabilities.pixel_mask.label.is_empty() {
            "Pixel Mask"
        } else {
            capabilities.pixel_mask.label.as_str()
        };
        let mask_count = match capabilities.pixel_mask.max_slots {
            Some(max_slots) => format!("{} / {max_slots}", cfg.pixel_mask.masked_pixels.len()),
            None => cfg.pixel_mask.masked_pixels.len().to_string(),
        };
        section(
            ui,
            mask_title,
            Topic::PIXEL_MASK,
            false,
            Some(&mask_count),
            read_only,
            |ui| {
                if !capabilities.pixel_mask.description.is_empty() {
                    ui.weak(&capabilities.pixel_mask.description);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
                    ui.add(
                        egui::DragValue::new(mask_x)
                            .prefix("x ")
                            .range(0..=sensor_width.saturating_sub(1)),
                    );
                    ui.add(
                        egui::DragValue::new(mask_y)
                            .prefix("y ")
                            .range(0..=sensor_height.saturating_sub(1)),
                    );
                    let can_add = capabilities
                        .pixel_mask
                        .max_slots
                        .is_none_or(|max| cfg.pixel_mask.masked_pixels.len() < max);
                    if ui
                        .add_enabled(can_add, egui::Button::new("Add pixel"))
                        .clicked()
                    {
                        let p = (*mask_x, *mask_y);
                        if !cfg.pixel_mask.masked_pixels.contains(&p) {
                            cfg.pixel_mask.masked_pixels.push(p);
                            changed = true;
                        }
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
                    ui.label("Mask file");
                    ui.add(
                        egui::TextEdit::singleline(mask_file)
                            .desired_width((ui.available_width() - 80.0).max(60.0)),
                    );
                    if ui.button("Browse\u{2026}").clicked() {
                        if let Some(path) = rfd::FileDialog::new().pick_file() {
                            *mask_file = path.display().to_string();
                        }
                    }
                });
                let same_file = cfg
                    .pixel_mask
                    .mask_file
                    .as_deref()
                    .map(|path| path.to_string_lossy())
                    .unwrap_or_default()
                    == mask_file.trim();
                let removes_file = mask_file.trim().is_empty() && !same_file;
                let use_file = ui
                    .add_enabled(
                        !same_file,
                        egui::Button::new(if removes_file {
                            "Stop using the mask file"
                        } else {
                            "Use mask file"
                        }),
                    )
                    .on_disabled_hover_text(if mask_file.trim().is_empty() {
                        "Choose a file first."
                    } else {
                        "This file is in use."
                    });
                if use_file.clicked() {
                    cfg.pixel_mask.mask_file = if mask_file.trim().is_empty() {
                        None
                    } else {
                        Some(mask_file.trim().into())
                    };
                    changed = true;
                }

                egui::ScrollArea::vertical()
                    .max_height(140.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let mut remove_idx = None;
                        for (idx, (x, y)) in
                            cfg.pixel_mask.masked_pixels.iter().copied().enumerate()
                        {
                            ui.horizontal(|ui| {
                                ui.monospace(format!("#{idx:02}  ({x}, {y})"));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Remove").clicked() {
                                            remove_idx = Some(idx);
                                        }
                                    },
                                );
                            });
                        }
                        if let Some(idx) = remove_idx {
                            cfg.pixel_mask.masked_pixels.remove(idx);
                            changed = true;
                        }
                    });

                if cfg.pixel_mask.masked_pixels.is_empty() {
                    ui.small("No masked pixels configured.");
                }

                if ui
                    .add_enabled(
                        !cfg.pixel_mask.masked_pixels.is_empty(),
                        egui::Button::new("Clear masked pixels"),
                    )
                    .clicked()
                {
                    cfg.pixel_mask.masked_pixels.clear();
                    changed = true;
                }
            },
        );
    }

    if !capabilities.trigger_channels.is_empty()
        || pipeline_stats.is_some_and(|s| s.triggers_total > 0)
    {
        if drew_section {
            ui.separator();
        }
        drew_section = true;
        section(
            ui,
            "External Triggers",
            Topic::TRIGGERS,
            false,
            None,
            read_only,
            |ui| {
                // Offering a change the camera is going to refuse only leads to
                // an error on Apply Settings.
                let fixed =
                    pipeline_stats.is_some() && !capabilities.triggers_changeable_while_streaming;
                if fixed && !read_only && !capabilities.trigger_channels.is_empty() {
                    ui.small("Stop the camera to change the trigger input.");
                }
                ui.add_enabled_ui(!fixed, |ui| {
                    match capabilities.trigger_channels.as_slice() {
                        [] => {
                            ui.weak(
                                "Hardware trigger configuration is not exposed by this source.",
                            );
                        }
                        [single] => {
                            cfg.external_triggers.channel = single.channel;
                            if !single.description.is_empty() {
                                ui.weak(&single.description);
                            }
                            changed |= ui
                                .checkbox(&mut cfg.external_triggers.enabled, &single.label)
                                .on_hover_text(&single.description)
                                .changed();
                        }
                        channels => {
                            let selected = channels
                                .iter()
                                .find(|c| c.channel == cfg.external_triggers.channel)
                                .unwrap_or(&channels[0]);
                            egui::ComboBox::from_id_salt("trigger_channel_select")
                                .selected_text(&selected.label)
                                .show_ui(ui, |ui| {
                                    for ch in channels {
                                        changed |= ui
                                            .selectable_value(
                                                &mut cfg.external_triggers.channel,
                                                ch.channel,
                                                &ch.label,
                                            )
                                            .changed();
                                    }
                                });
                            let active = channels
                                .iter()
                                .find(|c| c.channel == cfg.external_triggers.channel)
                                .unwrap_or(&channels[0]);
                            changed |= ui
                                .checkbox(
                                    &mut cfg.external_triggers.enabled,
                                    "Enable external trigger",
                                )
                                .on_hover_text(&active.description)
                                .changed();
                        }
                    }
                });

                if !recording_stores_triggers && !capabilities.trigger_channels.is_empty() {
                    ui.small(
                        egui::RichText::new(
                            "Recordings of this camera do not contain trigger edges. \
                             The file format stores events only.",
                        )
                        .color(ui.visuals().warn_fg_color),
                    );
                }

                // Live decode-level edge counter. Counts every decoded edge (rising
                // and falling) before frame windowing and the rising-only filter
                // plugins apply, so a stuck-at-zero count points upstream (wiring,
                // trigger levels, enable-while-streaming) rather than at the plugin.
                if let Some(stats) = pipeline_stats {
                    ui.separator();
                    if stats.triggers_total == 0 {
                        ui.small("No trigger edges decoded yet.");
                    } else {
                        let last = match stats.last_trigger_age_s {
                            Some(age) if age < 1.0 => "last <1 s ago".to_string(),
                            Some(age) => format!("last {age:.1} s ago"),
                            None => "last —".to_string(),
                        };
                        ui.small(format!("Edges decoded: {} · {last}", stats.triggers_total));
                        if stats.triggers_dropped > 0 {
                            ui.small(
                                egui::RichText::new(format!(
                                    "{} pending edges dropped",
                                    stats.triggers_dropped
                                ))
                                .color(ui.visuals().warn_fg_color),
                            )
                            .on_hover_text(
                                "Trigger edges are attached to preview frames, which only close on CD \
                                 events. With too few CD events to close a window the pending buffer \
                                 filled and the oldest edges were discarded. Recorded RAW data and \
                                 analysis runs are unaffected.",
                            );
                        }
                    }
                }
            },
        );
    }

    let filters = &capabilities.parameters.digital_filters;
    if filters.any_supported() {
        if drew_section {
            ui.separator();
        }
        drew_section = true;
        section(
            ui,
            "Digital Filters",
            Topic::FILTERS,
            false,
            None,
            read_only,
            |ui| {
                if !filters.summary.is_empty() {
                    ui.weak(&filters.summary);
                }
                if filters.supports_stc {
                    if ui
                        .checkbox(&mut cfg.digital_filter.stc_enabled, "STC enabled")
                        .on_hover_text("Spatio-Temporal Contrast filter. Suppresses isolated noise events by requiring a confirming second event within the threshold window. Keeps the second event of a burst.")
                        .changed()
                    {
                        changed = true;
                        if filters.stc_and_trail_mutually_exclusive
                            && cfg.digital_filter.stc_enabled
                        {
                            cfg.digital_filter.trail_enabled = false;
                        }
                    }
                    if filters.stc_threshold_max_us > 0 {
                        let min_us = filters.stc_threshold_min_us.max(1);
                        let max_us = filters.stc_threshold_max_us.max(min_us);
                        crate::theme::field_label(ui, "STC threshold", Some("µs"));
                        changed |= ui
                            .add(egui::Slider::new(
                                &mut cfg.digital_filter.stc_threshold_us,
                                min_us..=max_us,
                            ))
                            .on_hover_text("Maximum time window (in microseconds) within which successive same-polarity events are considered part of a burst. Lower = stricter filtering.")
                            .changed();
                    }
                }
                if filters.supports_trail
                    && ui
                        .checkbox(&mut cfg.digital_filter.trail_enabled, "Trail enabled")
                        .on_hover_text("Trail filter. Keeps only the first event after a polarity transition and suppresses redundant trailing events of the same polarity within the threshold window.")
                        .changed()
                {
                    changed = true;
                    if filters.stc_and_trail_mutually_exclusive && cfg.digital_filter.trail_enabled {
                        cfg.digital_filter.stc_enabled = false;
                    }
                }
            },
        );
    }

    if !drew_section {
        ui.weak("No configurable hardware parameters reported by this source.");
    }

    changed
}

/// Control for one camera-specific setting. Returns whether the user changed it.
fn camera_parameter(ui: &mut egui::Ui, cfg: &mut CameraConfig, spec: &CameraParameterSpec) -> bool {
    let value = cfg
        .parameters
        .entry(spec.key.clone())
        .or_insert_with(|| spec.default_value());
    // A file written for another camera may hold a value of the wrong type.
    if std::mem::discriminant(value) != std::mem::discriminant(&spec.default_value()) {
        *value = spec.default_value();
    }
    match (&spec.kind, value) {
        (CameraParameterKind::Switch { .. }, CameraParameterValue::Switch(value)) => ui
            .checkbox(value, &spec.label)
            .on_hover_text(&spec.description)
            .changed(),
        (
            CameraParameterKind::Integer { min, max, unit, .. },
            CameraParameterValue::Integer(value),
        ) => {
            crate::theme::field_label(ui, &spec.label, unit.as_deref());
            // Exposure times and rates span several orders of magnitude.
            let logarithmic = *min >= 0 && *max / (*min).max(1) >= 1_000;
            ui.add(egui::Slider::new(value, *min..=*max).logarithmic(logarithmic))
                .on_hover_text(&spec.description)
                .changed()
        }
        (CameraParameterKind::Choice { options, .. }, CameraParameterValue::Choice(value)) => {
            crate::theme::field_label(ui, &spec.label, None);
            let selected = options
                .iter()
                .find(|option| option.value == *value)
                .map_or(value.as_str(), |option| option.label.as_str())
                .to_owned();
            let mut changed = false;
            egui::ComboBox::from_id_salt(("camera_parameter", &spec.key))
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for option in options {
                        changed |= ui
                            .selectable_value(value, option.value.clone(), &option.label)
                            .changed();
                    }
                })
                .response
                .on_hover_text(&spec.description);
            changed
        }
        _ => false,
    }
}

/// Two-column sensor row: label left, measured value right-aligned. Hovering
/// anywhere on the row explains what the sensor actually measured.
fn readout_row(ui: &mut egui::Ui, label: &str, value: &str) -> egui::Response {
    crate::theme::inspector_row(ui, label, value)
}

/// Muted monospace line used for the absolute readouts under a slider.
fn readout_line(ui: &mut egui::Ui, text: impl Into<String>) -> egui::Response {
    let palette = crate::theme::palette_for_visuals(ui.visuals());
    ui.label(
        egui::RichText::new(text.into())
            .monospace()
            .size(11.0)
            .color(palette.fg_3),
    )
}

/// The absolute bias code programmed on the sensor plus this unit's factory
/// default, drawn under the slider holding the relative offset.
fn bias_code_readout(ui: &mut egui::Ui, code: u8, factory_default: u8) {
    readout_line(ui, format!("abs {code}  ·  factory {factory_default}"))
        .on_hover_text(BIAS_CODE_TOOLTIP);
}

/// Sensor-measured quantities that are not settings themselves but describe the
/// conditions a bias setting was chosen under.
fn draw_sensor_readout(ui: &mut egui::Ui, snapshot: &SensorMonitoringSnapshot) {
    let values = &snapshot.values;
    let mut any_reading = false;

    // Two-column rows rather than space-padded monospace: the values line up
    // on the right edge whatever their width, and stay aligned if a label or
    // a unit ever changes length.
    if let Some(dead_time_us) = values.pixel_dead_time_us {
        readout_row(ui, "Dead time", &format_measurement(dead_time_us, "µs"))
            .on_hover_text(DEAD_TIME_TOOLTIP);
        any_reading = true;
    }
    if let Some(lux) = values.illumination_lux {
        readout_row(ui, "Illumination", &format_measurement(lux, "lux"))
            .on_hover_text("Scene illumination integrated by the sensor's LIFO block. Worth recording next to a bias setting, since the usable bias range depends on the light level.");
        any_reading = true;
    }
    if let Some(temperature_c) = values.temperature_c {
        readout_row(ui, "Sensor temperature", &format!("{temperature_c:.1} °C"))
            .on_hover_text("Sensor die temperature from the on-chip ADC. Analog bias behaviour drifts with temperature, so this belongs in the log of a bias sweep.");
        any_reading = true;
    }
    if !any_reading {
        ui.small("No readings. A camera provides them while it runs.");
    }

    if any_reading && snapshot.age_s > MONITORING_STALE_AFTER_S {
        ui.small(
            egui::RichText::new(format!("last update {:.0} s ago", snapshot.age_s))
                .color(ui.visuals().warn_fg_color),
        )
        .on_hover_text(
            "Readings normally refresh twice per second. A growing age means the camera control \
             thread is no longer completing the readback.",
        );
    }
    if let Some(error) = &snapshot.error {
        ui.small(egui::RichText::new(error).color(ui.visuals().warn_fg_color))
            .on_hover_text(
                "The most recent readback failed. Any values above are the last successful reading.",
            );
    }
}

/// The ROI covering every pixel of the sensor actually in front of us.
fn full_frame_roi(sensor_width: u16, sensor_height: u16) -> RoiConfig {
    RoiConfig::full_frame_for(sensor_width, sensor_height)
}

fn roi_is_full_frame(roi: RoiConfig, sensor_width: u16, sensor_height: u16) -> bool {
    let full = full_frame_roi(sensor_width, sensor_height);
    roi.x == full.x && roi.y == full.y && roi.width == full.width && roi.height == full.height
}

/// Three significant digits, so a value that jitters in its last decimal does
/// not make the panel look unstable.
pub(crate) fn format_measurement(value: f32, unit: &str) -> String {
    if value >= 100.0 {
        format!("{value:.0} {unit}")
    } else if value >= 10.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.2} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel_text(
        capabilities: &CameraCapabilities,
        cfg: &mut CameraConfig,
        recording_stores_triggers: bool,
    ) -> String {
        fn collect(shape: &egui::Shape, out: &mut String) {
            match shape {
                egui::Shape::Text(text) => {
                    out.push_str(text.galley.text());
                    out.push('\n');
                }
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, out)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        let mut text = String::new();
        // Sections fade in, so the first frames may not show their content.
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 2_000.0),
                )),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                draw_settings(
                    ui,
                    cfg,
                    capabilities,
                    &mut 0,
                    &mut 0,
                    &mut String::new(),
                    64,
                    48,
                    None,
                    recording_stores_triggers,
                    None,
                    false,
                );
            });
            text.clear();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut text);
            }
        }
        text
    }

    #[test]
    fn camera_specific_settings_are_drawn_from_their_declaration() {
        use augur_core::camera::{CameraParameterOption, SensorGeometry};

        let spec = |key: &str, label: &str, kind| CameraParameterSpec {
            key: key.into(),
            label: label.into(),
            description: String::new(),
            kind,
        };
        let capabilities = CameraCapabilities {
            extra_parameters: vec![
                spec(
                    "exposure_us",
                    "Exposure",
                    CameraParameterKind::Integer {
                        min: 1,
                        max: 1_000_000,
                        default: 4_000,
                        unit: Some("µs".into()),
                    },
                ),
                spec(
                    "low_power",
                    "Low power",
                    CameraParameterKind::Switch { default: true },
                ),
                spec(
                    "readout",
                    "Readout",
                    CameraParameterKind::Choice {
                        options: vec![CameraParameterOption {
                            value: "fast".into(),
                            label: "Fast mode".into(),
                        }],
                        default: "fast".into(),
                    },
                ),
            ],
            ..CameraCapabilities::generic_unknown(SensorGeometry::new(64, 48))
        };
        let mut cfg = CameraConfig::default();
        // Wrong type, as in a file written for another camera.
        cfg.parameters
            .insert("low_power".into(), CameraParameterValue::Integer(3));

        let text = panel_text(&capabilities, &mut cfg, true);
        for expected in ["Camera Settings", "Exposure", "Low power", "Fast mode"] {
            assert!(text.contains(expected), "'{expected}' missing in:\n{text}");
        }
        for spec in &capabilities.extra_parameters {
            assert_eq!(cfg.parameters.get(&spec.key), Some(&spec.default_value()));
        }

        let text = panel_text(
            &CameraCapabilities::generic_unknown(SensorGeometry::new(64, 48)),
            &mut cfg,
            true,
        );
        assert!(!text.contains("Camera Settings"), "{text}");
    }

    #[test]
    fn measurement_precision_shrinks_with_magnitude() {
        assert_eq!(format_measurement(6.3456, "µs"), "6.35 µs");
        assert_eq!(format_measurement(42.4242, "µs"), "42.4 µs");
        assert_eq!(format_measurement(1234.7, "lux"), "1235 lux");
    }

    #[test]
    fn measurement_keeps_two_decimals_below_ten() {
        assert_eq!(format_measurement(0.0, "lux"), "0.00 lux");
        assert_eq!(format_measurement(9.999, "µs"), "10.00 µs");
    }

    #[test]
    fn full_frame_reset_follows_the_reported_sensor_size() {
        let roi = full_frame_roi(640, 480);

        assert_eq!((roi.x, roi.y, roi.width, roi.height), (0, 0, 640, 480));
        roi.validate(640, 480).expect("reset ROI must be valid");
    }

    #[test]
    fn full_frame_reset_never_produces_a_zero_sized_roi() {
        let roi = full_frame_roi(0, 0);

        assert_eq!((roi.width, roi.height), (1, 1));
        roi.validate(1, 1).expect("reset ROI must be valid");
    }

    #[test]
    fn full_frame_detection_distinguishes_a_cropped_roi() {
        assert!(roi_is_full_frame(full_frame_roi(1280, 720), 1280, 720));
        assert!(!roi_is_full_frame(
            RoiConfig {
                x: 0,
                y: 0,
                width: 36,
                height: 720,
            },
            1280,
            720
        ));
        assert!(!roi_is_full_frame(
            RoiConfig {
                x: 8,
                y: 0,
                width: 1280,
                height: 720,
            },
            1280,
            720
        ));
    }

    #[test]
    fn bias_readback_lookup_maps_known_and_unknown_keys() {
        use augur_core::camera::{BiasCodes, BiasReadback};

        let readback = BiasReadback {
            current: BiasCodes {
                diff_on: 101,
                diff_off: 102,
                fo: 103,
                hpf: 104,
                refr: 105,
            },
            factory_default: BiasCodes {
                diff_on: 91,
                diff_off: 92,
                fo: 93,
                hpf: 94,
                refr: 95,
            },
            ..Default::default()
        };

        assert_eq!(readback.code_by_key("diff_on"), Some((101, 91)));
        assert_eq!(readback.code_by_key("diff_off"), Some((102, 92)));
        assert_eq!(readback.code_by_key("fo"), Some((103, 93)));
        assert_eq!(readback.code_by_key("hpf"), Some((104, 94)));
        assert_eq!(readback.code_by_key("refr"), Some((105, 95)));
        assert_eq!(readback.code_by_key("custom_bias"), None);
    }
}
