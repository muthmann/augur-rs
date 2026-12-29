use std::sync::Arc;

use augur_core::pipeline::{CdEvent, PipelineController, PreviewFrame};
use augur_plugin_api::{
    HostActionScope, HostDatasetKind, HostViewKind, MarkerShape as HostMarkerShape,
};

use crate::{
    help::{self, Topic},
    host_views::{HostViewProviderKey, ResolvedHostAction},
    inspection_3d::{
        Investigation3dFocusVolume, Investigation3dLayer, Investigation3dPoint,
        Investigation3dScene,
    },
    investigation::{
        coordinate_2d_for_row, coordinate_3d_for_row, dataset_layer_id, filtered_row_indices,
        retain_rows_in_frame_span, row_key_for_row, AnalysisRoi, Investigation2dPoint,
        InvestigationLayerStyle, InvestigationLayout, InvestigationState,
    },
    shortcuts::Shortcut,
    viewer_widget::{AppMode, ViewerOutput},
};

use super::{host_view_dock::*, *};

pub(super) struct RawEventSceneInput<'a> {
    pub(super) raw_events: &'a [CdEvent],
    pub(super) effective_time_window_ms: f32,
    pub(super) active_roi: Option<AnalysisRoi>,
    pub(super) on_style: Option<InvestigationLayerStyle>,
    pub(super) off_style: Option<InvestigationLayerStyle>,
    pub(super) investigation: &'a InvestigationState,
    pub(super) sensor_width: u16,
    pub(super) sensor_height: u16,
}

pub(super) fn raw_event_depth_scale(sensor_height: u16, time_window_ms: f32) -> f32 {
    f32::from(sensor_height.max(1)) / time_window_ms.max(1.0)
}

pub(super) fn sensor_y_to_world(sensor_height: u16, sensor_y: f64) -> f32 {
    (f64::from(sensor_height.saturating_sub(1)) - sensor_y).max(0.0) as f32
}

pub(super) fn raw_event_point_position(
    event: CdEvent,
    latest_timestamp: u64,
    sensor_height: u16,
    effective_time_window_ms: f32,
) -> [f32; 3] {
    let age_ms = latest_timestamp.saturating_sub(event.timestamp) as f32 / 1_000.0;
    [
        f32::from(event.x),
        sensor_y_to_world(sensor_height, f64::from(event.y)),
        -age_ms * raw_event_depth_scale(sensor_height, effective_time_window_ms),
    ]
}

pub(super) fn roi_is_effectively_full_frame(
    roi: &AnalysisRoi,
    sensor_width: u16,
    sensor_height: u16,
) -> bool {
    roi.x_min <= 0.0
        && roi.y_min <= 0.0
        && roi.x_max >= f64::from(sensor_width.saturating_sub(1))
        && roi.y_max >= f64::from(sensor_height.saturating_sub(1))
}

pub(super) fn raw_event_focus_volume(
    roi: &AnalysisRoi,
    earliest_timestamp: u64,
    latest_timestamp: u64,
    sensor_height: u16,
    effective_time_window_ms: f32,
) -> Investigation3dFocusVolume {
    let z_min = -(latest_timestamp.saturating_sub(earliest_timestamp) as f32) / 1_000.0
        * raw_event_depth_scale(sensor_height, effective_time_window_ms);
    Investigation3dFocusVolume {
        min: [
            roi.x_min as f32,
            sensor_y_to_world(sensor_height, roi.y_max),
            z_min,
        ],
        max: [
            roi.x_max as f32,
            sensor_y_to_world(sensor_height, roi.y_min),
            0.0,
        ],
        label: format!(
            "x {:.0}..{:.0}, y {:.0}..{:.0}",
            roi.x_min, roi.x_max, roi.y_min, roi.y_max
        ),
        color: [255, 221, 116, 220],
    }
}

pub(super) fn sync_popup_investigation_payload(
    data: &mut PopupSharedData,
    investigation_points_2d: &[Investigation2dPoint],
    investigation_scene_3d: &Arc<Investigation3dScene>,
    latest_frame: Option<PreviewFrame>,
) {
    data.investigation_points_2d = investigation_points_2d.to_vec();
    data.investigation_scene_3d = investigation_scene_3d.clone();
    data.frame = latest_frame;
}

pub(super) fn host_marker_shape_label(shape: HostMarkerShape) -> &'static str {
    match shape {
        HostMarkerShape::Circle => "Circle",
        HostMarkerShape::FilledCircle => "Filled circle",
        HostMarkerShape::Square => "Square",
        HostMarkerShape::Box => "Box",
        HostMarkerShape::Diamond => "Diamond",
        HostMarkerShape::Cross => "Cross",
        HostMarkerShape::Point => "Point",
        HostMarkerShape::Ellipse => "Ellipse",
    }
}

pub(super) fn show_investigation_split(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    split_ratio: &mut f32,
    max_left_width: Option<f32>,
) -> (egui::Rect, egui::Rect) {
    // `available_rect_before_wrap` can extend beyond the current clip rect in panel-heavy
    // layouts, which made the split panes reserve/paint space underneath the right inspector.
    // Clamp the split geometry to the visible clip region so the central workspace cannot
    // overlap side panels.
    let full_rect = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    let result =
        show_investigation_split_in_rect(ui, id_source, split_ratio, full_rect, max_left_width);
    ui.allocate_rect(full_rect, egui::Sense::hover());
    result
}

struct Notice {
    severity: augur_core::analysis::AnalysisSeverity,
    glyph: &'static str,
    color: egui::Color32,
    text: String,
}

pub(super) fn show_investigation_split_in_rect(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    split_ratio: &mut f32,
    full_rect: egui::Rect,
    max_left_width: Option<f32>,
) -> (egui::Rect, egui::Rect) {
    if full_rect.width() <= 0.0 || full_rect.height() <= 0.0 {
        return (egui::Rect::NOTHING, egui::Rect::NOTHING);
    }

    let handle_width = 12.0;
    let usable_width = (full_rect.width() - handle_width).max(1.0);
    let bounds = InvestigationSplitBounds::new(usable_width, max_left_width);
    let (min_pane_width, max_left) = (bounds.min_pane_width, bounds.max_left);
    let (min_ratio, max_ratio) = (bounds.min_ratio, bounds.max_ratio);
    // `split_ratio` is persisted layout state; a non-finite value from an older or hand-edited
    // session would propagate NaN into every rect below instead of failing loudly.
    if !split_ratio.is_finite() {
        *split_ratio = 0.5;
    }
    let mut left_width =
        (usable_width * (*split_ratio).clamp(min_ratio, max_ratio)).clamp(min_pane_width, max_left);
    let handle_rect = egui::Rect::from_min_size(
        egui::pos2(full_rect.left() + left_width, full_rect.top()),
        egui::vec2(handle_width, full_rect.height()),
    );
    let response = ui.interact(
        handle_rect,
        ui.id().with(id_source),
        egui::Sense::click_and_drag(),
    );
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if response.dragged() {
        left_width = (left_width + ui.ctx().input(|input| input.pointer.delta().x))
            .clamp(min_pane_width, max_left);
        *split_ratio = (left_width / usable_width).clamp(min_ratio, max_ratio);
        ui.ctx().request_repaint();
    }

    let pane_inset = 4.0;
    let left_rect = egui::Rect::from_min_max(
        full_rect.min,
        egui::pos2(handle_rect.left() - pane_inset, full_rect.bottom()),
    );
    let right_rect = egui::Rect::from_min_max(
        egui::pos2(handle_rect.right() + pane_inset, full_rect.top()),
        full_rect.max,
    );
    let painter = ui.painter();
    painter.rect_filled(handle_rect, 4.0, ui.visuals().faint_bg_color);
    painter.line_segment(
        [
            egui::pos2(handle_rect.center().x, handle_rect.top() + 12.0),
            egui::pos2(handle_rect.center().x, handle_rect.bottom() - 12.0),
        ],
        egui::Stroke::new(
            if response.hovered() || response.dragged() {
                2.0
            } else {
                1.0
            },
            ui.visuals().widgets.noninteractive.bg_stroke.color,
        ),
    );
    (left_rect, right_rect)
}

pub(super) fn show_investigation_pane<R>(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    rect: egui::Rect,
    parent_clip: egui::Rect,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let pane_clip = rect.intersect(parent_clip);
    ui.push_id(id_source, |ui| {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.set_clip_rect(pane_clip);
            ui.set_min_width(pane_clip.width().max(0.0));
            ui.set_min_height(pane_clip.height().max(0.0));
            ui.set_max_width(pane_clip.width().max(0.0));
            ui.set_max_height(pane_clip.height().max(0.0));
            ui.set_width(pane_clip.width().max(0.0));
            ui.set_height(pane_clip.height().max(0.0));
            add_contents(ui)
        })
        .inner
    })
    .inner
}

/// Pane-width limits for the 2D/3D investigation split.
///
/// Kept as a pure value so the ordering invariant it exists to hold —
/// `min_pane_width <= max_left` — is testable without a live `egui::Ui`. Violating it made
/// `f32::clamp` panic whenever a tall, narrow ROI capped the 2D pane below the minimum width.
#[derive(Debug, Clone, Copy)]
pub(super) struct InvestigationSplitBounds {
    pub(super) min_pane_width: f32,
    pub(super) max_left: f32,
    pub(super) min_ratio: f32,
    pub(super) max_ratio: f32,
}

impl InvestigationSplitBounds {
    pub(super) fn new(usable_width: f32, max_left_width: Option<f32>) -> Self {
        let usable_width = if usable_width.is_finite() {
            usable_width.max(1.0)
        } else {
            1.0
        };
        let min_pane_width = 280.0f32.min(((usable_width - 40.0).max(40.0)) * 0.5);
        let (min_ratio, max_ratio) = investigation_split_ratio_bounds(usable_width, min_pane_width);
        // The cap keeps the left pane from growing past the 2D image's natural display width, but
        // a tall, narrow ROI puts that width below `min_pane_width`. Floor the cap there: keeping
        // the pane usable beats honouring the cap, and an inverted clamp range panics. The final
        // `.max()` also absorbs a NaN cap (a NaN ROI aspect), since `f32::max` returns the
        // non-NaN operand.
        let max_left = (usable_width - min_pane_width)
            .min(max_left_width.unwrap_or(f32::MAX))
            .max(min_pane_width);
        Self {
            min_pane_width,
            max_left,
            min_ratio,
            max_ratio,
        }
    }
}

pub(super) fn investigation_split_ratio_bounds(
    usable_width: f32,
    min_pane_width: f32,
) -> (f32, f32) {
    if usable_width <= 0.0 {
        return (0.5, 0.5);
    }

    let min_ratio = (min_pane_width / usable_width).clamp(0.0, 0.5);
    (min_ratio, 1.0 - min_ratio)
}

pub(super) fn scene_point_for_selection(
    scene: &Investigation3dScene,
    selected: &crate::investigation::StableRowKey,
) -> Option<[f32; 3]> {
    scene
        .layers
        .iter()
        .flat_map(|layer| layer.points.iter())
        .find(|point| point.item_key.as_ref() == Some(selected))
        .map(|point| point.position)
}

impl CameraApp {
    pub(super) fn sync_active_analysis_roi(&mut self) {
        let fallback_roi = AnalysisRoi::from_sensor_roi(self.config.roi);
        self.with_active_viewer_mut(|viewer| {
            if !viewer.investigation.link_roi_between_2d_and_3d {
                viewer.investigation.active_analysis_roi = None;
                return;
            }

            viewer.investigation.active_analysis_roi =
                viewer.annotation_manager.selected_annotation().map_or_else(
                    || Some(fallback_roi.clone()),
                    |annotation| {
                        let bounds = annotation.shape.bounds_rect();
                        Some(AnalysisRoi {
                            x_min: f64::from(bounds.min.0),
                            x_max: f64::from(bounds.max.0),
                            y_min: f64::from(bounds.min.1),
                            y_max: f64::from(bounds.max.1),
                        })
                    },
                );
        });
    }

    pub(super) fn render_investigation_actions(&mut self, ui: &mut egui::Ui) {
        let actions: Vec<ResolvedHostAction> = self.host_view_registry.actions().cloned().collect();
        if actions.is_empty() {
            return;
        }
        crate::theme::collapse(ui, "ws_actions", "Actions", false, None, |ui| {
            ui.small("Plugin-, dataset-, row-, and group-scoped actions published by plugins.");
            for action in actions {
                let HostViewProviderKey::Runtime(plugin_index) = action.provider;
                let id = &action.descriptor.id;
                let title = &action.descriptor.title;
                let scope = &action.descriptor.scope;
                let param_schema = &action.descriptor.param_schema;
                let payload = self.resolve_action_scope_payload(scope);
                let enabled = payload.is_some();
                let hover = match scope {
                    HostActionScope::Plugin => {
                        format!("Plugin action on {}.", action.provider_name)
                    }
                    HostActionScope::Dataset { dataset_id } => {
                        format!("Dataset-wide action on {dataset_id}.")
                    }
                    HostActionScope::Row { dataset_id } => {
                        format!("Select exactly one row on {dataset_id} to enable.")
                    }
                    HostActionScope::Group {
                        dataset_id,
                        group_column,
                    } => format!(
                        "Select rows on {dataset_id} sharing the same {group_column} value.",
                    ),
                };
                ui.horizontal(|ui| {
                    let response = ui.add_enabled(enabled, egui::Button::new(title));
                    let response = response.on_hover_text(&hover);
                    if response.clicked() {
                        if let Some(payload) = payload {
                            if let Some(schema) = param_schema.clone() {
                                self.open_action_modal(
                                    plugin_index,
                                    id,
                                    title,
                                    payload,
                                    Some(schema),
                                );
                            } else {
                                self.invoke_plugin_action(
                                    plugin_index,
                                    id.clone(),
                                    payload,
                                    serde_json::Value::Null,
                                );
                            }
                        }
                    }
                });
            }
        });
    }

    pub(super) fn render_annotations_section(&mut self, ui: &mut egui::Ui) {
        let (annotations, selected_id) = self.with_active_viewer(|viewer| {
            let mgr = &viewer.annotation_manager;
            (mgr.annotations().to_vec(), mgr.selected_id())
        });
        if annotations.is_empty() {
            return;
        }
        let count_text = format!("{}", annotations.len());
        crate::theme::collapse(
            ui,
            "ws_annotations",
            "Annotations",
            true,
            Some(&count_text),
            |ui| {
                let mut clicked_annotation = None;
                let mut delete_annotation = None;
                for (index, annotation) in annotations.iter().enumerate() {
                    let selected = selected_id == Some(annotation.id);
                    let p = crate::theme::palette_for_visuals(ui.visuals());
                    let background = ui.painter().add(egui::Shape::Noop);
                    let row_response = ui
                        .push_id(("annotation_row", annotation.id), |ui| {
                            let row_rect = ui
                                .allocate_ui_with_layout(
                                    egui::vec2(ui.available_width(), 22.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                                        ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
                                        ui.label(
                                            egui::RichText::new(format!("#{}", index + 1))
                                                .monospace()
                                                .size(11.0)
                                                .color(p.fg_3),
                                        );
                                        let (rect, _) = ui.allocate_exact_size(
                                            egui::vec2(9.0, 9.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            rect,
                                            crate::theme::radius::R_1,
                                            annotation.color,
                                        );
                                        let (kind, geom) = match &annotation.shape {
                                            crate::viewer_tools::AnnotationShape::Rectangle {
                                                min,
                                                max,
                                            } => (
                                                "rect",
                                                format!("{}×{}", max.0 - min.0, max.1 - min.1),
                                            ),
                                            crate::viewer_tools::AnnotationShape::Ellipse {
                                                center: _,
                                                radius_x,
                                                radius_y,
                                            } => (
                                                "ellipse",
                                                format!("{}×{}", radius_x * 2, radius_y * 2),
                                            ),
                                        };
                                        ui.label(
                                            egui::RichText::new(kind)
                                                .monospace()
                                                .size(11.0)
                                                .color(p.fg_1),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if crate::theme::icon_button(
                                                    ui,
                                                    egui_phosphor::regular::X,
                                                    "Delete annotation",
                                                )
                                                .clicked()
                                                {
                                                    delete_annotation = Some(annotation.id);
                                                }
                                                ui.label(
                                                    egui::RichText::new(geom)
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(p.fg_2),
                                                );
                                            },
                                        );
                                    },
                                )
                                .response
                                .rect;
                            ui.interact(
                                row_rect,
                                ui.id().with("annotation_row_click"),
                                egui::Sense::click(),
                            )
                        })
                        .inner;
                    if selected {
                        ui.painter().set(
                            background,
                            egui::Shape::rect_filled(
                                row_response.rect,
                                crate::theme::radius::R_1,
                                p.accent_weak,
                            ),
                        );
                    }
                    if row_response.clicked() {
                        clicked_annotation = Some(annotation.id);
                    }
                }
                if let Some(id) = clicked_annotation {
                    self.with_active_viewer_mut(|viewer| {
                        viewer.annotation_manager.select(id);
                    });
                }
                if let Some(id) = delete_annotation {
                    self.with_active_viewer_mut(|viewer| {
                        viewer.annotation_manager.select(id);
                        if let Some(aid) = viewer.annotation_manager.delete_selected() {
                            viewer.workspace.clear_crop_target_if_annotation(aid);
                        }
                    });
                }
            },
        );
    }

    /// Says where the plugin results on screen come from. Nothing is shown
    /// while there are no results: an empty badge only raised questions.
    fn render_results_source(&mut self, ui: &mut egui::Ui) {
        let (chip_text, tone, hover) = match self.runtime_snapshot_source {
            Some(RuntimeSnapshotSource::Run(id)) => {
                let run = self.analysis_runs.run(id);
                let name = run
                    .map(|run| run.name.clone())
                    .unwrap_or_else(|| "analysis run".to_owned());
                let detail = run
                    .map(|run| format!(" \u{2014} {}, {}", run.range_label, run.window_label))
                    .unwrap_or_default();
                (
                    name.clone(),
                    crate::theme::Tone::Success,
                    format!("Complete results of the analysis \u{201C}{name}\u{201D}{detail}."),
                )
            }
            // The worker also runs for the built-in hot-pixel detection.
            Some(RuntimeSnapshotSource::Worker) if self.enabled_plugin_names().is_empty() => return,
            Some(RuntimeSnapshotSource::Worker) => (
                "Live preview \u{2248}".to_owned(),
                crate::theme::Tone::Info,
                "Approximate live plugin output \u{2014} result cadence can lag under load. \
                 Run an analysis for exact results."
                    .to_owned(),
            ),
            None => return,
        };
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Results from")
                    .size(11.0)
                    .color(crate::theme::palette_for_visuals(ui.visuals()).fg_2),
            );
            crate::theme::chip(ui, &shorten(&chip_text, 24), tone);
        })
        .response
        .on_hover_text(hover);
        ui.separator();
    }

    /// The selected table row or 3D point. Only there while something is
    /// selected.
    fn render_selection(&mut self, ui: &mut egui::Ui) {
        let Some((row_id, layer)) = self.with_active_viewer(|viewer| {
            let selected = viewer.investigation.primary_selection()?;
            let layer = viewer
                .investigation
                .layer_styles
                .iter()
                .find(|(id, _)| selected.dataset_id.contains(id.as_str()))
                .map(|(_, style)| style.title.clone())
                .unwrap_or_else(|| selected.dataset_id.clone());
            Some((selected.row_id.to_string(), layer))
        }) else {
            return;
        };
        crate::theme::inspector_row(ui, "Selected", &format!("row #{row_id} \u{00B7} {layer}"));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
            shortcut_hint(ui, "F", "focus 3D");
            shortcut_hint(ui, "Esc", "clear");
        });
        ui.separator();
    }

    pub(super) fn render_investigation_inspector(&mut self, ui: &mut egui::Ui) {
        self.render_results_source(ui);
        self.render_selection(ui);

        let drawable = self.drawable_layer_ids();
        // A layer gets its style with the first events.
        let (focused_layers, layer_ids) = self.with_active_viewer(|viewer| {
            let investigation = &viewer.investigation;
            (
                investigation.focused_layers.clone(),
                drawable
                    .into_iter()
                    .filter(|id| investigation.layer_styles.contains_key(id))
                    .collect::<Vec<_>>(),
            )
        });

        // Raw events and analysis layers share one ordered list; the counter
        // on the right of the header shows visible/total.
        let visible_total = self.with_active_viewer(|viewer| {
            layer_ids
                .iter()
                .filter(|id| {
                    viewer
                        .investigation
                        .layer_styles
                        .get(*id)
                        .is_some_and(|s| viewer.investigation.layer_visible(id, s.visible))
                })
                .count()
        });
        let layer_count_chip = format!("{visible_total}/{}", layer_ids.len());
        crate::theme::collapse_with(
            ui,
            "ws_layers",
            "Layers",
            true,
            |ui| {
                help::button(ui, Topic::LAYERS);
                crate::theme::collapse_count(ui, &layer_count_chip);
            },
            |ui| {
                if layer_ids.is_empty() {
                    ui.small("Layers appear with the first events.");
                } else {
                    self.render_investigation_layer_cards(ui, &layer_ids);
                }
                if !focused_layers.is_empty() {
                    ui.add_space(crate::theme::sp::SP_1);
                    let isolated: Vec<_> = focused_layers.iter().map(String::as_str).collect();
                    ui.small(format!("Isolated: {}", isolated.join(", ")));
                }
            },
        );

        self.render_annotations_section(ui);
        self.render_investigation_actions(ui);
    }

    /// Problems and notes, most severe first.
    fn notices(&self, visuals: &egui::Visuals) -> Vec<Notice> {
        use augur_core::analysis::AnalysisSeverity;
        use egui_phosphor::regular as ph;

        let palette = crate::theme::palette_for_visuals(visuals);
        let error = |glyph, text: &str| Notice {
            severity: AnalysisSeverity::Error,
            glyph,
            color: palette.status_error,
            text: text.to_owned(),
        };
        let mut notices = Vec::new();
        // The last error of the camera or a file is in the footer of the viewer.
        // A plugin that failed to load is a broken capability, not a Plugin
        // Manager detail, so an ABI mismatch must not stay one window away.
        for text in &self.plugin_load_failures() {
            notices.push(error(ph::PLUG, text));
        }
        for warning in &self.analysis_output.warnings {
            let (glyph, color) = match warning.severity {
                AnalysisSeverity::Info => (ph::INFO, palette.status_info),
                AnalysisSeverity::Warning => (ph::WARNING, palette.status_warn),
                AnalysisSeverity::Error => (ph::WARNING_OCTAGON, palette.status_error),
            };
            notices.push(Notice {
                severity: warning.severity,
                glyph,
                color,
                text: format!("{} \u{00B7} {}", warning.source, warning.message),
            });
        }
        for text in &self.host_view_resolution_warnings {
            notices.push(Notice {
                severity: AnalysisSeverity::Warning,
                glyph: ph::WARNING,
                color: palette.status_warn,
                text: text.clone(),
            });
        }
        if let Some(text) = &self.analysis_notice {
            notices.push(Notice {
                severity: AnalysisSeverity::Info,
                glyph: ph::INFO,
                color: palette.fg_2,
                text: text.clone(),
            });
        }
        notices.sort_by_key(|notice| match notice.severity {
            AnalysisSeverity::Error => 0,
            AnalysisSeverity::Warning => 1,
            AnalysisSeverity::Info => 2,
        });
        notices
    }

    /// One line at the bottom of the analysis panel, only while there is
    /// something to say. A click lists all notices.
    pub(super) fn render_notices_footer(&mut self, ui: &mut egui::Ui) {
        let notices = self.notices(ui.visuals());
        let Some(worst) = notices.first() else {
            return;
        };
        egui::Panel::bottom("analysis_notices")
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.separator();
                let summary = match notices.len() {
                    _ if self.notices_open => "Notices".to_owned(),
                    1 => worst.text.clone(),
                    count => format!("{count} notices"),
                };
                let caret = if self.notices_open {
                    egui_phosphor::regular::CARET_DOWN
                } else {
                    egui_phosphor::regular::CARET_UP
                };
                let row = ui
                    .horizontal(|ui| {
                        ui.colored_label(worst.color, worst.glyph);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.weak(caret);
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(egui::RichText::new(summary).size(11.0))
                                            .selectable(false)
                                            .truncate(),
                                    );
                                },
                            );
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                row.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Notices")
                });
                if row.clicked() {
                    self.notices_open = !self.notices_open;
                }
                if self.notices_open {
                    egui::ScrollArea::vertical()
                        .id_salt("analysis_notices_scroll")
                        .max_height(180.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for notice in &notices {
                                notice_row(ui, notice.glyph, notice.color, &notice.text);
                                help::remedy_link(ui, &notice.text);
                            }
                        });
                }
                ui.add_space(crate::theme::sp::SP_1);
            });
    }

    /// The layers that the 2D and 3D views can draw, sorted by id: the raw
    /// events, tables with 2D coordinates, and tables with a 3D scatter view.
    /// Images, curves, and plain tables have views of their own, so an eye or
    /// a color here would do nothing for them.
    pub(super) fn drawable_layer_ids(&self) -> BTreeSet<String> {
        let scatter_datasets: BTreeSet<&str> = self
            .host_view_registry
            .views()
            .filter(|view| {
                matches!(
                    view.descriptor.kind,
                    HostViewKind::Scatter3dFromTable { .. }
                )
            })
            .map(|view| view.descriptor.dataset_id.as_str())
            .collect();
        let mut ids: BTreeSet<String> = [RAW_EVENTS_ON_LAYER_ID, RAW_EVENTS_OFF_LAYER_ID]
            .map(str::to_owned)
            .into();
        for dataset in self.host_view_registry.datasets() {
            let descriptor = &dataset.descriptor;
            let HostDatasetKind::TableV1(schema) = &descriptor.kind else {
                continue;
            };
            if schema.coordinate_space_2d.is_some()
                || scatter_datasets.contains(descriptor.id.as_str())
            {
                ids.insert(dataset_layer_id(descriptor, Some(schema)));
            }
        }
        ids
    }

    pub(super) fn render_investigation_layer_cards(
        &mut self,
        ui: &mut egui::Ui,
        layer_ids: &[String],
    ) {
        for layer_id in layer_ids {
            let (mut style, mut visible) = self.with_active_viewer(|viewer| {
                let style = viewer
                    .investigation
                    .layer_styles
                    .get(layer_id)
                    .cloned()
                    .expect("layer id came from layer_styles");
                let visible = viewer.investigation.layer_visible(layer_id, style.visible);
                (style, visible)
            });
            let mut changed = false;

            // Compact one-line row matching the design: eye toggle + 10×10
            // swatch + layer title + right-aligned count. The whole row is
            // a fixed-width strip so the right-aligned count anchors right
            // without the parent SidePanel growing to fit content.
            // A click opens or closes the colour / shape / size / isolate
            // editor below the row; a right-click offers the same as a menu.
            let layer_response = crate::theme::layer_row(
                ui,
                ("layer_row", layer_id),
                visible,
                style.color,
                &style.title,
                "",
            );
            if let Some(new_visible) = layer_response.visible_changed {
                visible = new_visible;
                changed = true;
            }
            let row_response = layer_response.row;
            let detail_key = ui.id().with(("layer_expand", layer_id));
            if row_response.clicked() {
                ui.memory_mut(|mem| {
                    let open = mem.data.get_temp_mut_or_default::<bool>(detail_key);
                    *open = !*open;
                });
            }
            row_response.context_menu(|ui| {
                if ui.button("Layer style…").clicked() {
                    ui.memory_mut(|mem| {
                        mem.data.insert_temp(detail_key, true);
                    });
                    ui.close();
                }
                if ui.button("Isolate").clicked() {
                    self.with_active_viewer_mut(|viewer| {
                        viewer.investigation.isolate_layer(layer_id);
                    });
                    ui.close();
                }
            });

            let detail_open =
                ui.memory(|mem| mem.data.get_temp::<bool>(detail_key).unwrap_or(false));
            if detail_open {
                ui.indent(egui::Id::new(("layer_detail", layer_id)), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
                        ui.label("Color");
                        changed |= ui
                            .push_id(("layer_color", layer_id), |ui| {
                                ui.color_edit_button_srgba_unmultiplied(&mut style.color)
                                    .changed()
                            })
                            .inner;

                        let is_raw_event_layer = matches!(
                            layer_id.as_str(),
                            RAW_EVENTS_ON_LAYER_ID | RAW_EVENTS_OFF_LAYER_ID
                        );
                        ui.label("Shape");
                        if is_raw_event_layer {
                            ui.weak("3D sprites");
                        } else {
                            egui::ComboBox::from_id_salt(("investigation_layer_shape", layer_id))
                                .selected_text(host_marker_shape_label(style.marker_shape))
                                .show_ui(ui, |ui| {
                                    for shape in [
                                        HostMarkerShape::Circle,
                                        HostMarkerShape::FilledCircle,
                                        HostMarkerShape::Square,
                                        HostMarkerShape::Box,
                                        HostMarkerShape::Diamond,
                                        HostMarkerShape::Cross,
                                        HostMarkerShape::Point,
                                        HostMarkerShape::Ellipse,
                                    ] {
                                        changed |= ui
                                            .selectable_value(
                                                &mut style.marker_shape,
                                                shape,
                                                host_marker_shape_label(shape),
                                            )
                                            .changed();
                                    }
                                });
                        }

                        ui.label("Size");
                        changed |= ui
                            .push_id(("layer_size", layer_id), |ui| {
                                ui.add(
                                    egui::Slider::new(&mut style.size, 1.0..=12.0).show_value(true),
                                )
                                .changed()
                            })
                            .inner;

                        if ui
                            .small_button("Only")
                            .on_hover_text(
                                "Hide all other layers so this one is easier to inspect.",
                            )
                            .clicked()
                        {
                            self.with_active_viewer_mut(|viewer| {
                                viewer.investigation.isolate_layer(layer_id);
                            });
                        }
                    });
                });
            }

            if changed {
                self.with_active_viewer_mut(|viewer| {
                    if let Some(entry) = viewer.investigation.layer_styles.get_mut(layer_id) {
                        *entry = style.clone();
                    }
                    viewer
                        .investigation
                        .set_layer_visible(layer_id.clone(), visible);
                    if visible {
                        viewer.investigation.focused_layers.remove(layer_id);
                    }
                });
            }
        }
    }

    pub(super) fn open_popup_viewer(&mut self) {
        if self.popup_open {
            return;
        }
        let mut data = self.popup_shared.lock().unwrap();
        data.viewer = std::mem::take(&mut self.viewer);
        data.investigation_renderer = std::mem::take(&mut self.investigation_renderer);
        data.close_requested = false;
        data.output = None;
        self.popup_open = true;
    }

    pub(super) fn close_popup_viewer(&mut self) {
        if !self.popup_open {
            return;
        }
        let mut data = self.popup_shared.lock().unwrap();
        self.viewer = std::mem::take(&mut data.viewer);
        self.investigation_renderer = std::mem::take(&mut data.investigation_renderer);
        data.close_requested = false;
        data.output = None;
        self.popup_open = false;
    }

    pub(super) fn sync_popup_shared(
        &mut self,
        settings_locked: bool,
        external_streaming: bool,
        external_streaming_label: &str,
        investigation_points_2d: &[Investigation2dPoint],
        investigation_scene_3d: &Arc<Investigation3dScene>,
    ) {
        if !self.popup_open {
            return;
        }

        let pipeline_stats = self
            .controller
            .as_ref()
            .map(PipelineController::stats_snapshot);
        let latest_frame_for_hover = self.latest_frame.clone();
        let (popup_preview_mode, popup_tau_us, popup_hover_sensor) = {
            let data = self.popup_shared.lock().unwrap();
            (
                data.viewer.preview_mode,
                data.viewer.time_surface_tau_us,
                data.viewer.workspace.hover_sensor,
            )
        };
        let popup_time_surface_hover_value = self.preview_time_surface_hover_value(
            popup_preview_mode,
            popup_hover_sensor,
            popup_tau_us,
            latest_frame_for_hover.as_ref(),
        );
        let mut data = self.popup_shared.lock().unwrap();
        sync_popup_investigation_payload(
            &mut data,
            investigation_points_2d,
            investigation_scene_3d,
            self.latest_frame.clone(),
        );
        data.texture = self.texture.clone();
        data.plugin_pictures = self.plugin_pictures.clone();
        data.time_surface_hover_value = popup_time_surface_hover_value;
        data.overlays = self.analysis_output.overlays.clone();
        data.camera_info = self.camera_info.clone();
        data.virtual_sources = self.virtual_sources();
        data.last_recording = self.last_recording.clone();
        data.pixel_scale = self.pixel_scale();
        data.config = self.config.clone();
        data.mode = self.mode;
        data.settings_locked = settings_locked;
        data.pipeline_stats = pipeline_stats;
        data.replay = self.viewer_replay_state();
        // The analysis panel lists them when it is open.
        if self.analysis_panel_open {
            data.analysis_warnings.clear();
            data.analysis_notice = None;
        } else {
            data.analysis_warnings = self.analysis_output.warnings.clone();
            data.analysis_notice = self.analysis_notice.clone();
        }
        data.config_dirty = self.config_dirty;
        data.acq_dirty = self.acq_dirty;
        data.replay_open_task_active = self.replay_open_task.is_some();
        data.replay_notice = self.replay_notice.clone();
        data.last_error = self.last_error.clone();
        data.external_streaming = external_streaming;
        data.external_streaming_label = external_streaming_label.to_owned();
        data.preview_interval_ms = self.effective_preview_interval_ms();
        data.point_cloud_interval_ms = self.point_cloud_interval_ms;
    }

    pub(super) fn handle_viewer_output(
        &mut self,
        ctx: &egui::Context,
        output: ViewerOutput,
        from_popup: bool,
    ) {
        let needs_preview_refresh = output.needs_preview_refresh();
        let investigation_select_row = output.investigation_select_row.clone();
        let investigation_hover_row = output.investigation_hover_row.clone();

        if output.popup_toggled {
            if from_popup || self.popup_open {
                self.close_popup_viewer();
            } else {
                self.open_popup_viewer();
            }
        }

        if !self.settings_are_locked() {
            if let Some(new_roi) = output.new_roi {
                self.config.roi = new_roi;
                if self.mode != AppMode::Replaying {
                    self.config_dirty = true;
                }
            }
        }

        if output.replay_last {
            if let Some(report) = self.last_recording.clone() {
                self.open_replay_path(report.path);
            }
        }
        if let Some(driver_id) = output.start_source {
            self.start_source_preview(&driver_id);
        }
        if output.open_replay {
            self.open_replay_file();
        }
        if output.start_preview {
            self.start_preview();
        }
        if output.start_recording {
            self.start_recording();
        }
        if output.replay_toggle_pause {
            self.toggle_replay();
        }
        if output.replay_restart {
            self.restart_replay();
        }
        if output.replay_stop {
            self.stop_pipeline();
        }
        if let Some(frame_steps) = output.replay_step_frames {
            self.step_replay(ctx, frame_steps);
        }
        if let Some(fraction) = output.replay_seek_to {
            self.seek_replay(fraction);
        }
        if let Some(speed) = output.replay_set_speed {
            self.set_replay_speed(speed);
        }
        if let Some(selected) = investigation_select_row {
            self.with_active_viewer_mut(|viewer| {
                viewer.investigation.set_single_selection(selected.clone());
            });
            self.maybe_auto_seek_to_row(&selected);
        }
        if let Some(hovered) = investigation_hover_row {
            self.with_active_viewer_mut(|viewer| {
                viewer.investigation.hovered_row = Some(hovered);
            });
        } else {
            self.with_active_viewer_mut(|viewer| {
                viewer.investigation.hovered_row = None;
            });
        }

        if needs_preview_refresh {
            self.refresh_preview_if_needed(ctx, true);
        }
    }

    pub(super) fn sync_investigation_layers(&mut self) {
        let datasets: Vec<_> = self.host_view_registry.datasets().cloned().collect();
        self.with_active_viewer_mut(|viewer| {
            viewer.investigation.seed_layer(
                RAW_EVENTS_ON_LAYER_ID,
                crate::investigation::InvestigationLayerStyle {
                    title: "Raw Events ON".into(),
                    visible: true,
                    color: RAW_EVENTS_ON_COLOR,
                    marker_shape: HostMarkerShape::Point,
                    size: 2.0,
                },
            );
            viewer.investigation.seed_layer(
                RAW_EVENTS_OFF_LAYER_ID,
                crate::investigation::InvestigationLayerStyle {
                    title: "Raw Events OFF".into(),
                    visible: true,
                    color: RAW_EVENTS_OFF_COLOR,
                    marker_shape: HostMarkerShape::Point,
                    size: 2.0,
                },
            );
            for dataset in &datasets {
                let schema = match &dataset.descriptor.kind {
                    HostDatasetKind::TableV1(schema) => Some(schema),
                    HostDatasetKind::Image2dV1
                    | HostDatasetKind::Series1dV1
                    | HostDatasetKind::RgbImage2dV1 => None,
                };
                viewer
                    .investigation
                    .sync_dataset_layer(&dataset.descriptor, schema);
            }
        });
    }

    pub(super) fn build_investigation_points_2d(&mut self) -> Vec<Investigation2dPoint> {
        self.sync_active_analysis_roi();
        self.sync_investigation_layers();

        let (layer_styles, layer_visibility, active_analysis_roi, table_views) = self
            .with_active_viewer(|viewer| {
                let inv = &viewer.investigation;
                (
                    inv.layer_styles.clone(),
                    inv.layer_visibility.clone(),
                    inv.active_analysis_roi.clone(),
                    inv.table_views.clone(),
                )
            });
        let investigation = InvestigationState {
            layout: InvestigationLayout::default(),
            split_ratio: 0.0,
            active_analysis_roi,
            selected_rows: Default::default(),
            hovered_row: None,
            focused_layers: Default::default(),
            link_roi_between_2d_and_3d: true,
            camera_focus_target: None,
            table_views,
            layer_visibility,
            layer_styles,
        };
        let frame_window = self
            .latest_frame
            .as_ref()
            .map(|frame| (frame.window_start_us, frame.window_end_us));
        let datasets: Vec<_> = self.host_view_registry.datasets().cloned().collect();
        let mut points = Vec::new();

        for dataset in datasets {
            let HostDatasetKind::TableV1(schema) = &dataset.descriptor.kind else {
                continue;
            };
            if schema.coordinate_space_2d.is_none() {
                continue;
            }

            let layer_id = dataset_layer_id(&dataset.descriptor, Some(schema));
            let Some(style) = investigation.layer_styles.get(&layer_id) else {
                continue;
            };
            if !investigation.layer_visible(&layer_id, style.visible) {
                continue;
            }

            self.ensure_host_view_dataset_cached(&dataset.descriptor.id);
            let cache_entry = self.host_view_dataset_cache.get(&dataset.descriptor.id);
            let generation = cache_entry
                .map(|entry| entry.effective_generation)
                .unwrap_or(0);
            let Ok(Some(table)) = cached_table(cache_entry) else {
                continue;
            };

            let rows = filtered_row_indices(&investigation, &dataset.descriptor.id, schema, table);
            let rows = match frame_window {
                Some(window) => retain_rows_in_frame_span(rows, schema, table, window),
                None => rows,
            };
            for row in rows {
                let Some([x, y]) = coordinate_2d_for_row(schema, table, row) else {
                    continue;
                };
                points.push(Investigation2dPoint {
                    position: [x, y],
                    color: style.color,
                    marker_shape: style.marker_shape,
                    size: style.size,
                    item_key: row_key_for_row(
                        &dataset.descriptor.id,
                        generation,
                        schema,
                        table,
                        row,
                    ),
                    label: style.title.clone(),
                    layer_id: layer_id.clone(),
                });
            }
        }

        points
    }

    pub(super) fn build_investigation_scene_3d(&mut self) -> Arc<Investigation3dScene> {
        self.sync_active_analysis_roi();
        self.sync_investigation_layers();

        // The scene is only consumed by 3D viewports. Skip the whole build
        // (selection resolution, dataset scans, raw-event layer construction)
        // when no 3D pane can be shown this frame.
        if !self.active_investigation_layout().shows_3d() && !self.popup_open {
            return Arc::default();
        }
        let views: Vec<_> = self.host_view_registry.views().cloned().collect();
        let dataset_ids: Vec<_> = self
            .host_view_registry
            .datasets()
            .map(|dataset| dataset.descriptor.id.clone())
            .collect();
        for dataset_id in &dataset_ids {
            self.ensure_host_view_dataset_cached(dataset_id);
        }
        let datasets = self
            .host_view_registry
            .datasets()
            .map(|dataset| {
                let generation = self
                    .host_view_dataset_cache
                    .get(&dataset.descriptor.id)
                    .map_or(0, |entry| entry.effective_generation);
                (dataset.clone(), generation)
            })
            .collect();
        let key = self.with_active_viewer(|viewer| {
            let mut investigation = viewer.investigation.clone();
            investigation.hovered_row = None;
            investigation.camera_focus_target = None;
            investigation.split_ratio = 0.0;
            InvestigationSceneCacheKey {
                investigation,
                raw_history: viewer.workspace.point_cloud.scene_revision(),
                frame: self.latest_frame.as_ref().map(|frame| {
                    (
                        frame.width,
                        frame.height,
                        frame.window_start_us,
                        frame.window_end_us,
                    )
                }),
                sensor: (self.sensor_width, self.sensor_height),
                views: views.clone(),
                datasets,
            }
        });
        if let Some((previous, scene)) = &self.investigation_scene_cache {
            if previous == &key {
                return Arc::clone(scene);
            }
        }

        let (layer_styles, layer_visibility, active_analysis_roi, table_views) = self
            .with_active_viewer(|viewer| {
                let inv = &viewer.investigation;
                (
                    inv.layer_styles.clone(),
                    inv.layer_visibility.clone(),
                    inv.active_analysis_roi.clone(),
                    inv.table_views.clone(),
                )
            });
        let investigation = InvestigationState {
            layout: InvestigationLayout::default(),
            split_ratio: 0.0,
            active_analysis_roi,
            selected_rows: Default::default(),
            hovered_row: None,
            focused_layers: Default::default(),
            link_roi_between_2d_and_3d: true,
            camera_focus_target: None,
            table_views,
            layer_visibility,
            layer_styles,
        };
        let frame_window = self
            .latest_frame
            .as_ref()
            .map(|frame| (frame.window_start_us, frame.window_end_us));
        let mut layers = Vec::new();
        let mut focus_volume = None;

        for view in views {
            let HostViewKind::Scatter3dFromTable {
                x_column,
                y_column,
                z_column,
            } = &view.descriptor.kind
            else {
                continue;
            };

            let Some(dataset) = self
                .host_view_registry
                .dataset(&view.descriptor.dataset_id)
                .cloned()
            else {
                continue;
            };
            let HostDatasetKind::TableV1(schema) = &dataset.descriptor.kind else {
                continue;
            };

            self.ensure_host_view_dataset_cached(&view.descriptor.dataset_id);
            let cache_entry = self
                .host_view_dataset_cache
                .get(&view.descriptor.dataset_id);
            let generation = cache_entry
                .map(|entry| entry.effective_generation)
                .unwrap_or(0);
            let Ok(Some(table)) = cached_table(cache_entry) else {
                continue;
            };

            let layer_id = dataset_layer_id(&dataset.descriptor, Some(schema));
            let Some(style) = investigation.layer_styles.get(&layer_id) else {
                continue;
            };
            if !investigation.layer_visible(&layer_id, style.visible) {
                continue;
            }

            let mut points = Vec::new();
            let point_label: std::sync::Arc<str> = view.descriptor.title.as_str().into();
            let rows =
                filtered_row_indices(&investigation, &view.descriptor.dataset_id, schema, table);
            let rows = match frame_window {
                Some(window) => retain_rows_in_frame_span(rows, schema, table, window),
                None => rows,
            };
            for row in rows {
                let Some([x, y, z]) = coordinate_3d_for_row(
                    schema,
                    table,
                    row,
                    Some((x_column.as_str(), y_column.as_str(), z_column.as_str())),
                ) else {
                    continue;
                };
                points.push(Investigation3dPoint {
                    position: [x as f32, y as f32, z as f32],
                    color: style.color,
                    size: style.size,
                    item_key: Some(row_key_for_row(
                        &view.descriptor.dataset_id,
                        generation,
                        schema,
                        table,
                        row,
                    )),
                    label: std::sync::Arc::clone(&point_label),
                });
            }

            layers.push(Investigation3dLayer {
                id: layer_id,
                title: view.descriptor.title,
                visible: true,
                points,
            });
        }

        let raw_layer_ids = [RAW_EVENTS_ON_LAYER_ID, RAW_EVENTS_OFF_LAYER_ID];
        let raw_layers_visible = raw_layer_ids
            .iter()
            .any(|layer_id| investigation.layer_visible(layer_id, true));
        if raw_layers_visible {
            let raw_history_anchor_end_us =
                self.latest_frame.as_ref().map(|frame| frame.window_end_us);
            let (raw_events, effective_time_window_ms, active_roi, on_style, off_style) = self
                .with_active_viewer(|viewer| {
                    let raw_summary = raw_history_anchor_end_us.map_or_else(
                        || viewer.workspace.point_cloud.visible_summary(),
                        |anchor_end_us| {
                            viewer
                                .workspace
                                .point_cloud
                                .visible_summary_at(anchor_end_us)
                        },
                    );
                    (
                        raw_summary.events,
                        raw_summary.effective_time_window_ms,
                        viewer.investigation.active_analysis_roi.clone(),
                        viewer
                            .investigation
                            .layer_styles
                            .get(RAW_EVENTS_ON_LAYER_ID)
                            .cloned(),
                        viewer
                            .investigation
                            .layer_styles
                            .get(RAW_EVENTS_OFF_LAYER_ID)
                            .cloned(),
                    )
                });
            let sensor_height = self
                .latest_frame
                .as_ref()
                .map(|frame| frame.height)
                .unwrap_or(self.sensor_height);
            let sensor_width = self
                .latest_frame
                .as_ref()
                .map(|frame| frame.width)
                .unwrap_or(self.sensor_width);
            let (mut raw_layers, raw_focus_volume) =
                Self::build_raw_event_scene_layers(RawEventSceneInput {
                    raw_events: &raw_events,
                    effective_time_window_ms,
                    active_roi,
                    on_style,
                    off_style,
                    investigation: &investigation,
                    sensor_width,
                    sensor_height,
                });
            layers.append(&mut raw_layers);
            focus_volume = raw_focus_volume;
        }

        let scene = Arc::new(Investigation3dScene::new(layers, focus_volume));
        self.investigation_scene_cache = Some((key, Arc::clone(&scene)));
        scene
    }

    pub(super) fn build_raw_event_scene_layers(
        input: RawEventSceneInput<'_>,
    ) -> (
        Vec<Investigation3dLayer>,
        Option<Investigation3dFocusVolume>,
    ) {
        let RawEventSceneInput {
            raw_events,
            effective_time_window_ms,
            active_roi,
            on_style,
            off_style,
            investigation,
            sensor_width,
            sensor_height,
        } = input;
        let focus_roi = active_roi
            .filter(|roi| !roi_is_effectively_full_frame(roi, sensor_width, sensor_height));
        let earliest_timestamp = raw_events.first().map(|event| event.timestamp).unwrap_or(0);
        let latest_timestamp = raw_events.last().map(|event| event.timestamp).unwrap_or(0);
        let focus_volume = focus_roi.as_ref().map(|roi| {
            raw_event_focus_volume(
                roi,
                earliest_timestamp,
                latest_timestamp,
                sensor_height,
                effective_time_window_ms,
            )
        });

        let mut layers = Vec::new();
        for (layer_id, polarity, style) in [
            (RAW_EVENTS_ON_LAYER_ID, true, on_style),
            (RAW_EVENTS_OFF_LAYER_ID, false, off_style),
        ] {
            let Some(style) = style else {
                continue;
            };
            if !investigation.layer_visible(layer_id, style.visible) {
                continue;
            }

            let point_label: std::sync::Arc<str> = style.title.as_str().into();
            let mut points = Vec::with_capacity(raw_events.len());
            for event in raw_events.iter() {
                if event.polarity != polarity {
                    continue;
                }
                let inside_focus = focus_roi
                    .as_ref()
                    .is_none_or(|roi| roi.contains(f64::from(event.x), f64::from(event.y)));
                let emphasised = inside_focus;
                let mut color = style.color;
                color[3] = if emphasised {
                    style.color[3]
                } else {
                    style.color[3].min(36)
                };
                points.push(Investigation3dPoint {
                    position: raw_event_point_position(
                        *event,
                        latest_timestamp,
                        sensor_height,
                        effective_time_window_ms,
                    ),
                    color,
                    size: if emphasised {
                        style.size.max(1.5) * 1.05
                    } else {
                        style.size.max(1.0) * 0.85
                    },
                    item_key: None,
                    label: std::sync::Arc::clone(&point_label),
                });
            }

            layers.push(Investigation3dLayer {
                id: layer_id.into(),
                title: style.title,
                visible: true,
                points,
            });
        }

        (layers, focus_volume)
    }

    pub(super) fn handle_investigation_shortcuts(
        &mut self,
        ctx: &egui::Context,
        scene: &Investigation3dScene,
    ) {
        let layout_1 = Shortcut::Layout2d.pressed(ctx);
        let layout_2 = Shortcut::LayoutSplit.pressed(ctx);
        let layout_3 = Shortcut::Layout3d.pressed(ctx);
        let toggle_link = Shortcut::LinkRoi.pressed(ctx);
        let focus_selection = Shortcut::FocusSelection.pressed(ctx);
        if self.with_active_viewer_mut(|viewer| viewer.handle_edit_shortcuts(ctx)) {
            ctx.request_repaint();
        }

        if layout_1 {
            self.set_active_investigation_layout(ctx, InvestigationLayout::Preview2dOnly);
            ctx.request_repaint();
        }
        if layout_2 {
            self.set_active_investigation_layout(ctx, InvestigationLayout::Split2d3d);
            ctx.request_repaint();
        }
        if layout_3 {
            self.set_active_investigation_layout(ctx, InvestigationLayout::Inspection3dOnly);
            ctx.request_repaint();
        }
        if toggle_link {
            self.with_active_viewer_mut(|viewer| {
                viewer.investigation.link_roi_between_2d_and_3d =
                    !viewer.investigation.link_roi_between_2d_and_3d;
            });
            self.sync_active_analysis_roi();
            ctx.request_repaint();
        }
        if focus_selection {
            let selected =
                self.with_active_viewer(|viewer| viewer.investigation.primary_selection().cloned());
            if let Some(selected) = selected {
                if let Some(target) = scene_point_for_selection(scene, &selected) {
                    self.with_active_viewer_mut(|viewer| {
                        viewer.investigation.camera_focus_target = Some(target);
                        viewer.investigation_3d.focus_on(target);
                    });
                    ctx.request_repaint();
                }
            }
        }
    }
}

/// `text` with an ellipsis when it is longer than `max` characters.
fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}\u{2026}", text[..end].trim_end()),
        None => text.to_owned(),
    }
}
