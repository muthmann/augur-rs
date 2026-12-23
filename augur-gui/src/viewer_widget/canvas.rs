use augur_core::{
    analysis::Overlay,
    config::{CameraConfig, RoiConfig},
    pipeline::PreviewFrame,
};

use crate::{
    investigation::{Investigation2dPoint, StableRowKey},
    preview_renderer::PreviewDisplayTexture,
    viewer_tools::{
        AnnotationManager, AnnotationShape, AnnotationShapeKind, PixelScale, ScaleBarSettings,
    },
};

use super::{
    overlays::{
        paint_analysis_overlays, paint_annotation_shape, paint_annotations,
        paint_investigation_points, paint_outlined_text, paint_scale_bar,
        paint_sensor_line_with_shadow, paint_sensor_rect,
    },
    AnnotationDragState, PreviewCropTarget, PreviewTool, PreviewWorkspaceState, ViewerOutput,
    ViewerState, PREVIEW_CANVAS_MIN_HEIGHT, PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN,
};

#[derive(Default)]
pub(super) struct PreviewCanvasResult {
    pub(super) roi_committed: bool,
    pub(super) new_roi: Option<RoiConfig>,
}

#[derive(Debug, Clone)]
pub(super) struct OverlayPickCandidate {
    pub(super) sensor_position: egui::Pos2,
    pub(super) item_key: Option<StableRowKey>,
}

pub(super) struct PreviewCanvasOptions<'a> {
    pub(super) scale_bar_settings: ScaleBarSettings,
    pub(super) pixel_scale: PixelScale,
    pub(super) settings_locked: bool,
    pub(super) auto_focus_roi: bool,
    pub(super) investigation_points: &'a [Investigation2dPoint],
    pub(super) selected_row: Option<&'a StableRowKey>,
    pub(super) max_height: f32,
    /// Decay value under the pointer, in the time-surface mode.
    pub(super) time_surface_value: Option<u8>,
}

pub(super) fn draw_preview_canvas(
    ui: &mut egui::Ui,
    texture: &PreviewDisplayTexture,
    frame: &PreviewFrame,
    overlays: &[Overlay],
    config: &CameraConfig,
    state: &mut ViewerState,
    options: PreviewCanvasOptions<'_>,
) -> ViewerOutput {
    let workspace = &mut state.workspace;
    let line_profile_tool = &mut state.line_profile_tool;
    let ruler_tool = &mut state.ruler_tool;
    let annotation_manager = &mut state.annotation_manager;
    let PreviewCanvasOptions {
        scale_bar_settings,
        pixel_scale,
        settings_locked,
        auto_focus_roi,
        investigation_points,
        selected_row,
        max_height,
        time_surface_value,
    } = options;

    let viewport = build_preview_viewport_with_options(
        frame,
        config,
        annotation_manager,
        workspace,
        auto_focus_roi,
    );
    let available_height = ui.available_height().min(ui.clip_rect().height());
    let canvas_w = ui.available_width().min(ui.clip_rect().width()).max(1.0);
    let canvas_h = max_height
        .min(available_height.max(PREVIEW_CANVAS_MIN_HEIGHT))
        .max(1.0);
    // Size the canvas to the image's natural aspect ratio — no black letterbox bars.
    let display_size = viewport.display_size(egui::vec2(canvas_w, canvas_h));
    let canvas_size = egui::vec2(
        display_size.x.max(1.0),
        display_size.y.max(PREVIEW_CANVAS_MIN_HEIGHT),
    );
    // Centre the image in the space the caller reserved. Pinned to the top it
    // left one large gap below, most visibly next to the 3D view.
    let area = egui::vec2(canvas_w, canvas_h.max(canvas_size.y));
    let (_, area_rect) = ui.allocate_space(area);
    let canvas_rect = egui::Align2::CENTER_CENTER.align_size_within_rect(canvas_size, area_rect);
    line_profile_tool.anchor = canvas_rect.left_bottom() + egui::vec2(0.0, 8.0);
    let response = ui.interact(
        canvas_rect,
        ui.id().with("preview_canvas"),
        egui::Sense::click_and_drag(),
    );
    let image_rect = canvas_rect;
    ui.painter()
        .rect_filled(canvas_rect, 4.0, crate::theme::CANVAS_BG);
    texture.paint_at(ui, image_rect, viewport.uv_rect(frame));

    workspace.hover_sensor = response
        .hover_pos()
        .and_then(|pos| viewport.screen_to_sensor(image_rect, pos));
    let pointer_sensor = response
        .interact_pointer_pos()
        .and_then(|pos| viewport.screen_to_sensor(image_rect, pos));
    let hovered_overlay = workspace
        .hover_sensor
        .and_then(|sensor| pick_overlay_candidate(overlays, sensor));
    let hovered_overlay_row = hovered_overlay
        .as_ref()
        .and_then(|candidate| overlay_candidate_row(candidate, investigation_points));
    let hovered_investigation = workspace
        .hover_sensor
        .and_then(|sensor| pick_investigation_point(investigation_points, sensor));
    let hovered_row = hovered_overlay_row
        .clone()
        .or_else(|| hovered_investigation.map(|point| point.item_key.clone()));

    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        match workspace.tool {
            PreviewTool::SelectRoi => {
                workspace.selection_anchor = None;
                workspace.pending_roi = None;
            }
            PreviewTool::LineProfile => line_profile_tool.clear(),
            PreviewTool::Ruler => ruler_tool.clear(),
            PreviewTool::AnnotateRect | PreviewTool::AnnotateEllipse => {
                annotation_manager.cancel_drawing();
            }
            PreviewTool::None => {}
        }
        workspace.tool = PreviewTool::None;
    }

    let mut result = PreviewCanvasResult::default();
    if workspace.tool == PreviewTool::SelectRoi && !settings_locked {
        if response.drag_started() {
            if let Some(pointer_pos) = response
                .interact_pointer_pos()
                .and_then(|pos| viewport.screen_to_sensor(image_rect, pos))
            {
                let anchor = egui::pos2(pointer_pos.0 as f32, pointer_pos.1 as f32);
                workspace.selection_anchor = Some(anchor);
                workspace.pending_roi = Some(sensor_rect_from_points(anchor, anchor, frame));
            }
        }

        if response.dragged() {
            if let (Some(anchor), Some(pointer_pos)) = (
                workspace.selection_anchor,
                response
                    .interact_pointer_pos()
                    .and_then(|pos| viewport.screen_to_sensor(image_rect, pos)),
            ) {
                workspace.pending_roi = Some(sensor_rect_from_points(
                    anchor,
                    egui::pos2(pointer_pos.0 as f32, pointer_pos.1 as f32),
                    frame,
                ));
            }
        }

        if response.drag_stopped() {
            if let Some(pending_roi) = workspace.pending_roi.take() {
                if let Some(roi) = sensor_rect_to_roi_config(pending_roi, frame) {
                    result.new_roi = Some(roi);
                    result.roi_committed = true;
                    if workspace.crop_target == PreviewCropTarget::HardwareRoi {
                        workspace.reset_zoom();
                    }
                }
            }
            workspace.selection_anchor = None;
        }
    } else if workspace.tool == PreviewTool::LineProfile {
        if response.drag_started() {
            if let Some(pointer_pos) = pointer_sensor {
                line_profile_tool.start = Some(pointer_pos);
                line_profile_tool.end = Some(pointer_pos);
                line_profile_tool.recompute(frame);
            }
        }
        if response.dragged() {
            if let Some(start) = line_profile_tool.start {
                if let Some(pointer_pos) = pointer_sensor {
                    line_profile_tool.set_line(start, pointer_pos, frame);
                }
            }
        }
        if response.drag_stopped() {
            if let (Some(start), Some(end)) = (
                line_profile_tool.start,
                pointer_sensor.or(line_profile_tool.end),
            ) {
                line_profile_tool.set_line(start, end, frame);
                line_profile_tool.open_window();
            }
        }
    } else if workspace.tool == PreviewTool::Ruler {
        if response.drag_started() {
            if let Some(pointer_pos) = pointer_sensor {
                ruler_tool.start = Some(pointer_pos);
                ruler_tool.end = Some(pointer_pos);
            }
        }
        if response.dragged() {
            if let Some(start) = ruler_tool.start {
                if let Some(pointer_pos) = pointer_sensor {
                    ruler_tool.set_line(start, pointer_pos);
                }
            }
        }
        if response.drag_stopped() {
            if let (Some(start), Some(pointer_pos)) = (ruler_tool.start, pointer_sensor) {
                ruler_tool.set_line(start, pointer_pos);
            }
        }
    } else if matches!(
        workspace.tool,
        PreviewTool::AnnotateRect | PreviewTool::AnnotateEllipse
    ) {
        let kind = if workspace.tool == PreviewTool::AnnotateRect {
            AnnotationShapeKind::Rectangle
        } else {
            AnnotationShapeKind::Ellipse
        };
        if response.drag_started() {
            if let Some(pointer_pos) = pointer_sensor {
                annotation_manager.start_drawing(kind, pointer_pos);
            }
        }
        if response.dragged() {
            if let Some(pointer_pos) = pointer_sensor {
                annotation_manager.update_drawing(pointer_pos);
            }
        }
        if response.drag_stopped() {
            annotation_manager.finish_drawing();
        }
    } else {
        if response.drag_started() {
            if let Some(pointer_pos) = pointer_sensor {
                if let Some(annotation_id) = annotation_manager.annotation_id_at(pointer_pos) {
                    annotation_manager.select(annotation_id);
                    workspace.annotation_drag = Some(AnnotationDragState {
                        id: annotation_id,
                        last_sensor: pointer_pos,
                    });
                } else {
                    annotation_manager.clear_selection();
                    workspace.annotation_drag = None;
                }
            }
        }
        if response.dragged() {
            if let (Some(drag), Some(pointer_pos)) = (workspace.annotation_drag, pointer_sensor) {
                let dx = i32::from(pointer_pos.0) - i32::from(drag.last_sensor.0);
                let dy = i32::from(pointer_pos.1) - i32::from(drag.last_sensor.1);
                if annotation_manager.translate_annotation(
                    drag.id,
                    dx,
                    dy,
                    frame.width,
                    frame.height,
                ) {
                    workspace.annotation_drag = Some(AnnotationDragState {
                        id: drag.id,
                        last_sensor: pointer_pos,
                    });
                }
            } else if workspace.zoom > PREVIEW_ZOOM_MIN {
                let delta = ui.ctx().input(|input| input.pointer.delta());
                workspace.pan += egui::vec2(
                    -delta.x * viewport.visible_sensor_rect.width() / image_rect.width().max(1.0),
                    -delta.y * viewport.visible_sensor_rect.height() / image_rect.height().max(1.0),
                );
            }
        }
        if response.drag_stopped() {
            workspace.annotation_drag = None;
        }
        if response.clicked() {
            if let Some(pointer_pos) = pointer_sensor {
                if !annotation_manager.select_at(pointer_pos) {
                    annotation_manager.clear_selection();
                    if let Some(point) = pick_investigation_point(investigation_points, pointer_pos)
                    {
                        let output = ViewerOutput {
                            roi_committed: result.roi_committed,
                            new_roi: result.new_roi,
                            investigation_select_row: Some(point.item_key.clone()),
                            investigation_hover_row: hovered_investigation
                                .map(|point| point.item_key.clone()),
                            ..Default::default()
                        };
                        return output;
                    }
                    if let Some(candidate) = pick_overlay_candidate(overlays, pointer_pos) {
                        if let Some(item_key) =
                            overlay_candidate_row(&candidate, investigation_points)
                        {
                            let output = ViewerOutput {
                                roi_committed: result.roi_committed,
                                new_roi: result.new_roi,
                                investigation_select_row: Some(item_key),
                                investigation_hover_row: hovered_row,
                                ..Default::default()
                            };
                            return output;
                        }
                    }
                }
            } else {
                annotation_manager.clear_selection();
            }
        }
    }

    let painter = ui
        .painter()
        .with_clip_rect(image_rect.intersect(ui.clip_rect()));
    paint_analysis_overlays(&painter, image_rect, viewport, overlays);
    paint_investigation_points(
        &painter,
        image_rect,
        viewport,
        investigation_points,
        selected_row,
        hovered_row.as_ref(),
    );
    if let Some(current_roi) = viewport.roi_rect {
        if !workspace.crop_active() {
            paint_sensor_rect(
                &painter,
                image_rect,
                viewport,
                current_roi,
                egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(255, 196, 64)),
            );
        }
    }
    if let Some(pending_roi) = workspace.pending_roi {
        paint_sensor_rect(
            &painter,
            image_rect,
            viewport,
            pending_roi,
            egui::Stroke::new(2.0_f32, egui::Color32::WHITE),
        );
    }
    if let (Some(start), Some(end)) = (line_profile_tool.start, line_profile_tool.end) {
        paint_sensor_line_with_shadow(
            &painter,
            image_rect,
            viewport,
            start,
            end,
            egui::Color32::YELLOW,
            2.0,
        );
    }
    if let (Some(start), Some(end), Some(measurement)) = (
        ruler_tool.start,
        ruler_tool.end,
        ruler_tool.measurement(pixel_scale),
    ) {
        paint_sensor_line_with_shadow(
            &painter,
            image_rect,
            viewport,
            start,
            end,
            egui::Color32::from_rgb(64, 220, 255),
            2.0,
        );
        let midpoint = viewport.sensor_to_screen(
            image_rect,
            egui::pos2(measurement.midpoint.0, measurement.midpoint.1),
        );
        paint_outlined_text(
            &painter,
            midpoint,
            egui::Align2::CENTER_BOTTOM,
            &measurement.label(),
            egui::FontId::proportional(13.0),
            egui::Color32::WHITE,
        );
    }
    paint_annotations(&painter, image_rect, viewport, annotation_manager);
    if let Some(shape) = annotation_manager.pending_shape() {
        paint_annotation_shape(
            &painter,
            image_rect,
            viewport,
            &shape,
            egui::Color32::WHITE,
            false,
        );
    }
    if scale_bar_settings.show {
        paint_scale_bar(
            &painter,
            image_rect,
            viewport,
            &scale_bar_settings,
            pixel_scale,
        );
    }

    // Glass-morphism preview readout overlay anchored to the canvas
    // (bottom-left). Shows the current hover x/y and the per-pixel ON/OFF
    // counts when available — matches the design's `.preview-readout` box.
    if let Some((sx, sy)) = workspace.hover_sensor {
        let width = usize::from(frame.width.max(1));
        let idx = usize::from(sy) * width + usize::from(sx);
        let total = frame.pixels.get(idx).copied();
        let on = frame.pixels_on.get(idx).copied();
        let off = frame.pixels_off.get(idx).copied();
        let mut parts = vec![format!("x {sx} \u{00B7} y {sy}")];
        if let (Some(on), Some(off)) = (on, off) {
            parts.push(format!("ON {on}"));
            parts.push(format!("OFF {off}"));
        }
        if let Some(total) = total {
            parts.push(format!("total {total}"));
        }
        if let Some(value) = time_surface_value {
            parts.push(format!("decay {value}"));
        }
        let text = parts.join("   ");
        let pad = egui::vec2(8.0, 4.0);
        let font = egui::FontId::monospace(11.0);
        let galley = ui.ctx().fonts_mut(|f| {
            f.layout_no_wrap(
                text,
                font.clone(),
                egui::Color32::from_rgb(0xe9, 0xeb, 0xef),
            )
        });
        let box_size = egui::vec2(galley.size().x + pad.x * 2.0, galley.size().y + pad.y * 2.0);
        let box_rect = egui::Rect::from_min_size(
            egui::pos2(
                image_rect.left() + 8.0,
                image_rect.bottom() - box_size.y - 8.0,
            ),
            box_size,
        );
        let painter = ui.painter_at(image_rect.intersect(ui.clip_rect()));
        painter.rect_filled(box_rect, 4.0, egui::Color32::from_black_alpha(180));
        painter.galley(
            egui::pos2(box_rect.left() + pad.x, box_rect.top() + pad.y),
            galley,
            egui::Color32::from_rgb(0xe9, 0xeb, 0xef),
        );
    }

    ViewerOutput {
        roi_committed: result.roi_committed,
        new_roi: result.new_roi,
        investigation_hover_row: hovered_row,
        ..Default::default()
    }
}

pub(super) fn pick_overlay_candidate(
    overlays: &[Overlay],
    sensor: (u16, u16),
) -> Option<OverlayPickCandidate> {
    let sensor = egui::pos2(f32::from(sensor.0), f32::from(sensor.1));
    let mut best_keyed: Option<(OverlayPickCandidate, f32)> = None;
    let mut best_unkeyed: Option<(OverlayPickCandidate, f32)> = None;

    let update_best = |best: &mut Option<(OverlayPickCandidate, f32)>,
                       sensor_position: egui::Pos2,
                       distance: f32,
                       item_key: Option<StableRowKey>| {
        match best {
            Some((_, best_distance)) if distance >= *best_distance => {}
            _ => {
                *best = Some((
                    OverlayPickCandidate {
                        sensor_position,
                        item_key,
                    },
                    distance,
                ));
            }
        }
    };

    for overlay in overlays {
        match overlay {
            Overlay::HighlightPixels { pixels, .. } => {
                for pixel in pixels {
                    let sensor_position =
                        egui::pos2(f32::from(pixel.x) + 0.5, f32::from(pixel.y) + 0.5);
                    let distance = sensor_position.distance(sensor);
                    if distance <= 1.1 {
                        update_best(&mut best_unkeyed, sensor_position, distance, None);
                    }
                }
            }
            Overlay::CrosshairMarkers {
                markers, arm_len, ..
            } => {
                let max_distance = f32::from((*arm_len).max(6)) + 2.0;
                for marker in markers {
                    let sensor_position = egui::pos2(marker.x, marker.y);
                    let distance = sensor_position.distance(sensor);
                    if distance <= max_distance {
                        update_best(&mut best_unkeyed, sensor_position, distance, None);
                    }
                }
            }
            Overlay::MarkerOverlay {
                markers,
                dataset_id,
                ..
            } => {
                for marker in markers {
                    let sensor_position = egui::pos2(marker.x, marker.y);
                    let max_distance = marker.size.max(5.0);
                    let distance = sensor_position.distance(sensor);
                    if distance > max_distance {
                        continue;
                    }
                    let has_key = marker.source_row.is_some()
                        || (marker.stable_id.is_some() && dataset_id.is_some());
                    let best = if has_key {
                        &mut best_keyed
                    } else {
                        &mut best_unkeyed
                    };
                    match best {
                        Some((_, best_distance)) if distance >= *best_distance => {}
                        _ => {
                            let item_key = marker
                                .source_row
                                .as_ref()
                                .map(|(dataset, row)| {
                                    StableRowKey::new(dataset.clone(), row.clone())
                                })
                                .or_else(|| {
                                    marker.stable_id.as_ref().and_then(|stable_id| {
                                        dataset_id.as_ref().map(|dataset_id| {
                                            StableRowKey::new(dataset_id.clone(), stable_id.clone())
                                        })
                                    })
                                });
                            *best = Some((
                                OverlayPickCandidate {
                                    sensor_position,
                                    item_key,
                                },
                                distance,
                            ));
                        }
                    }
                }
            }
        }
    }

    best_keyed.or(best_unkeyed).map(|(candidate, _)| candidate)
}

pub(super) fn overlay_candidate_row(
    candidate: &OverlayPickCandidate,
    investigation_points: &[Investigation2dPoint],
) -> Option<StableRowKey> {
    candidate.item_key.clone().or_else(|| {
        pick_investigation_point(
            investigation_points,
            (
                candidate.sensor_position.x.round() as u16,
                candidate.sensor_position.y.round() as u16,
            ),
        )
        .map(|point| point.item_key.clone())
    })
}

pub(super) fn pick_investigation_point(
    points: &[Investigation2dPoint],
    sensor: (u16, u16),
) -> Option<&Investigation2dPoint> {
    let sensor = egui::pos2(f32::from(sensor.0), f32::from(sensor.1));
    let mut best: Option<(&Investigation2dPoint, f32)> = None;
    for point in points {
        let point_pos = egui::pos2(point.position[0] as f32, point.position[1] as f32);
        let distance = point_pos.distance(sensor);
        if distance > 8.0 {
            continue;
        }
        match best {
            Some((_, best_distance)) if distance >= best_distance => {}
            _ => best = Some((point, distance)),
        }
    }
    best.map(|(point, _)| point)
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PreviewViewport {
    pub(super) base_sensor_rect: egui::Rect,
    pub(super) visible_sensor_rect: egui::Rect,
    pub(super) roi_rect: Option<egui::Rect>,
}

impl PreviewViewport {
    pub(super) fn display_size(self, available_size: egui::Vec2) -> egui::Vec2 {
        let sensor_size = self.visible_sensor_rect.size().max(egui::vec2(1.0, 1.0));
        let scale = (available_size.x / sensor_size.x)
            .min(available_size.y / sensor_size.y)
            .max(1e-6);
        sensor_size * scale
    }

    pub(super) fn uv_rect(self, frame: &PreviewFrame) -> egui::Rect {
        let frame_rect = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(frame.width.max(1) as f32, frame.height.max(1) as f32),
        );
        egui::Rect::from_min_max(
            egui::pos2(
                (self.visible_sensor_rect.min.x - frame_rect.min.x) / frame_rect.width(),
                (self.visible_sensor_rect.min.y - frame_rect.min.y) / frame_rect.height(),
            ),
            egui::pos2(
                (self.visible_sensor_rect.max.x - frame_rect.min.x) / frame_rect.width(),
                (self.visible_sensor_rect.max.y - frame_rect.min.y) / frame_rect.height(),
            ),
        )
    }

    pub(super) fn sensor_to_screen(
        self,
        image_rect: egui::Rect,
        sensor_pos: egui::Pos2,
    ) -> egui::Pos2 {
        let rel_x = (sensor_pos.x - self.visible_sensor_rect.min.x)
            / self.visible_sensor_rect.width().max(1.0);
        let rel_y = (sensor_pos.y - self.visible_sensor_rect.min.y)
            / self.visible_sensor_rect.height().max(1.0);
        egui::pos2(
            image_rect.left() + rel_x * image_rect.width(),
            image_rect.top() + rel_y * image_rect.height(),
        )
    }

    pub(super) fn screen_to_sensor(
        self,
        image_rect: egui::Rect,
        screen_pos: egui::Pos2,
    ) -> Option<(u16, u16)> {
        if !image_rect.contains(screen_pos) {
            return None;
        }
        let rel_x = ((screen_pos.x - image_rect.left()) / image_rect.width()).clamp(0.0, 1.0);
        let rel_y = ((screen_pos.y - image_rect.top()) / image_rect.height()).clamp(0.0, 1.0);
        let sensor_x = (self.visible_sensor_rect.min.x + rel_x * self.visible_sensor_rect.width())
            .floor()
            .max(self.base_sensor_rect.min.x)
            .min(self.base_sensor_rect.max.x - 1.0) as u16;
        let sensor_y = (self.visible_sensor_rect.min.y + rel_y * self.visible_sensor_rect.height())
            .floor()
            .max(self.base_sensor_rect.min.y)
            .min(self.base_sensor_rect.max.y - 1.0) as u16;
        Some((sensor_x, sensor_y))
    }
}

#[cfg(test)]
pub(super) fn build_preview_viewport(
    frame: &PreviewFrame,
    config: &CameraConfig,
    annotation_manager: &AnnotationManager,
    workspace: &mut PreviewWorkspaceState,
) -> PreviewViewport {
    build_preview_viewport_with_options(frame, config, annotation_manager, workspace, false)
}

pub(super) fn build_preview_viewport_with_options(
    frame: &PreviewFrame,
    config: &CameraConfig,
    annotation_manager: &AnnotationManager,
    workspace: &mut PreviewWorkspaceState,
    auto_focus_roi: bool,
) -> PreviewViewport {
    workspace.zoom = workspace.zoom.clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX);

    let full_sensor_rect = egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(frame.width as f32, frame.height as f32),
    );
    let roi_rect = roi_sensor_rect(config, frame);
    let base_sensor_rect = crop_target_sensor_rect(config, frame, annotation_manager, workspace)
        .or_else(|| {
            auto_focus_roi.then_some(roi_rect).flatten().filter(|roi| {
                roi.width() < full_sensor_rect.width() * 0.95
                    || roi.height() < full_sensor_rect.height() * 0.95
            })
        })
        .or_else(|| {
            auto_focus_roi
                .then(|| active_frame_sensor_rect(frame))
                .flatten()
                .filter(|rect| {
                    rect.width() < full_sensor_rect.width() * 0.92
                        || rect.height() < full_sensor_rect.height() * 0.92
                })
        })
        .unwrap_or(full_sensor_rect);

    let visible_size = egui::vec2(
        (base_sensor_rect.width() / workspace.zoom).max(1.0),
        (base_sensor_rect.height() / workspace.zoom).max(1.0),
    );
    let max_pan = egui::vec2(
        ((base_sensor_rect.width() - visible_size.x) * 0.5).max(0.0),
        ((base_sensor_rect.height() - visible_size.y) * 0.5).max(0.0),
    );
    workspace.pan.x = workspace.pan.x.clamp(-max_pan.x, max_pan.x);
    workspace.pan.y = workspace.pan.y.clamp(-max_pan.y, max_pan.y);

    let center = base_sensor_rect.center() + workspace.pan;
    let min = egui::pos2(
        (center.x - visible_size.x * 0.5).clamp(
            base_sensor_rect.min.x,
            base_sensor_rect.max.x - visible_size.x,
        ),
        (center.y - visible_size.y * 0.5).clamp(
            base_sensor_rect.min.y,
            base_sensor_rect.max.y - visible_size.y,
        ),
    );

    PreviewViewport {
        base_sensor_rect,
        visible_sensor_rect: egui::Rect::from_min_size(min, visible_size),
        roi_rect,
    }
}

pub(super) fn crop_target_sensor_rect(
    config: &CameraConfig,
    frame: &PreviewFrame,
    annotation_manager: &AnnotationManager,
    workspace: &mut PreviewWorkspaceState,
) -> Option<egui::Rect> {
    match workspace.crop_target {
        PreviewCropTarget::None => None,
        PreviewCropTarget::HardwareRoi => roi_sensor_rect(config, frame),
        PreviewCropTarget::Annotation(id) => {
            let Some(annotation) = annotation_manager.annotation(id) else {
                workspace.crop_target = PreviewCropTarget::None;
                return None;
            };
            sensor_rect_from_annotation_shape(&annotation.shape, frame)
        }
    }
}

pub(super) fn roi_sensor_rect(config: &CameraConfig, frame: &PreviewFrame) -> Option<egui::Rect> {
    if frame.width == 0 || frame.height == 0 {
        return None;
    }

    let min_x = config.roi.x.min(frame.width.saturating_sub(1)) as f32;
    let min_y = config.roi.y.min(frame.height.saturating_sub(1)) as f32;
    let max_x =
        (u32::from(config.roi.x) + u32::from(config.roi.width)).min(u32::from(frame.width)) as f32;
    let max_y = (u32::from(config.roi.y) + u32::from(config.roi.height))
        .min(u32::from(frame.height)) as f32;
    if max_x <= min_x || max_y <= min_y {
        return None;
    }

    Some(egui::Rect::from_min_max(
        egui::pos2(min_x, min_y),
        egui::pos2(max_x, max_y),
    ))
}

pub(super) fn active_frame_sensor_rect(frame: &PreviewFrame) -> Option<egui::Rect> {
    const MIN_ACTIVE_PIXELS_FOR_AUTOFIT: usize = 64;
    const ACTIVE_BOUNDS_PADDING_FRACTION: f32 = 0.08;
    const ACTIVE_BOUNDS_MIN_PADDING: f32 = 12.0;

    let width = usize::from(frame.width);
    let height = usize::from(frame.height);
    let pixel_count = width.checked_mul(height)?;
    if width == 0 || height == 0 || frame.pixels.len() < pixel_count {
        return None;
    }

    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut active = 0usize;

    for (idx, &value) in frame.pixels.iter().take(pixel_count).enumerate() {
        if value == 0 {
            continue;
        }
        let x = idx % width;
        let y = idx / width;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
        active += 1;
    }

    if active < MIN_ACTIVE_PIXELS_FOR_AUTOFIT {
        return None;
    }

    let raw_width = (max_x.saturating_sub(min_x) + 1) as f32;
    let raw_height = (max_y.saturating_sub(min_y) + 1) as f32;
    let pad_x = (raw_width * ACTIVE_BOUNDS_PADDING_FRACTION).max(ACTIVE_BOUNDS_MIN_PADDING);
    let pad_y = (raw_height * ACTIVE_BOUNDS_PADDING_FRACTION).max(ACTIVE_BOUNDS_MIN_PADDING);

    Some(egui::Rect::from_min_max(
        egui::pos2(
            (min_x as f32 - pad_x).max(0.0),
            (min_y as f32 - pad_y).max(0.0),
        ),
        egui::pos2(
            ((max_x + 1) as f32 + pad_x).min(frame.width as f32),
            ((max_y + 1) as f32 + pad_y).min(frame.height as f32),
        ),
    ))
}

pub(super) fn sensor_rect_from_annotation_shape(
    shape: &AnnotationShape,
    frame: &PreviewFrame,
) -> Option<egui::Rect> {
    if frame.width == 0 || frame.height == 0 {
        return None;
    }

    let bounds = shape.bounds_rect();
    let min_x = f32::from(bounds.min.0.min(frame.width.saturating_sub(1)));
    let min_y = f32::from(bounds.min.1.min(frame.height.saturating_sub(1)));
    let max_x = f32::from(
        bounds
            .max
            .0
            .min(frame.width.saturating_sub(1))
            .saturating_add(1),
    );
    let max_y = f32::from(
        bounds
            .max
            .1
            .min(frame.height.saturating_sub(1))
            .saturating_add(1),
    );
    if max_x <= min_x || max_y <= min_y {
        return None;
    }

    Some(egui::Rect::from_min_max(
        egui::pos2(min_x, min_y),
        egui::pos2(max_x, max_y),
    ))
}

pub(super) fn sensor_rect_from_points(
    start: egui::Pos2,
    end: egui::Pos2,
    frame: &PreviewFrame,
) -> egui::Rect {
    let max_x = frame.width.max(1) as f32;
    let max_y = frame.height.max(1) as f32;
    let min_x = start.x.min(end.x).floor().clamp(0.0, max_x - 1.0);
    let min_y = start.y.min(end.y).floor().clamp(0.0, max_y - 1.0);
    let max_x_rect = start.x.max(end.x).ceil().clamp(min_x + 1.0, max_x);
    let max_y_rect = start.y.max(end.y).ceil().clamp(min_y + 1.0, max_y);
    egui::Rect::from_min_max(egui::pos2(min_x, min_y), egui::pos2(max_x_rect, max_y_rect))
}

pub(super) fn sensor_rect_to_roi_config(
    sensor_rect: egui::Rect,
    frame: &PreviewFrame,
) -> Option<RoiConfig> {
    if frame.width == 0 || frame.height == 0 {
        return None;
    }

    let min_x = sensor_rect
        .min
        .x
        .floor()
        .clamp(0.0, frame.width as f32 - 1.0) as u16;
    let min_y = sensor_rect
        .min
        .y
        .floor()
        .clamp(0.0, frame.height as f32 - 1.0) as u16;
    let max_x = sensor_rect
        .max
        .x
        .ceil()
        .clamp(min_x as f32 + 1.0, frame.width as f32) as u16;
    let max_y = sensor_rect
        .max
        .y
        .ceil()
        .clamp(min_y as f32 + 1.0, frame.height as f32) as u16;

    Some(RoiConfig {
        x: min_x,
        y: min_y,
        width: max_x.saturating_sub(min_x).max(1),
        height: max_y.saturating_sub(min_y).max(1),
    })
}
