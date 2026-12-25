use augur_core::analysis::{MarkerShape, Overlay};

use crate::{
    investigation::{Investigation2dPoint, StableRowKey},
    viewer_tools::{
        compute_scale_bar, AnnotationManager, AnnotationShape, PixelScale, ScaleBarPosition,
        ScaleBarSettings,
    },
};

use super::canvas::PreviewViewport;

pub(super) fn paint_investigation_points(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    points: &[Investigation2dPoint],
    selected_row: Option<&StableRowKey>,
    hovered_row: Option<&StableRowKey>,
) {
    for point in points {
        let screen = viewport.sensor_to_screen(
            image_rect,
            egui::pos2(point.position[0] as f32, point.position[1] as f32),
        );
        let is_selected = selected_row == Some(&point.item_key);
        let is_hovered = hovered_row == Some(&point.item_key);
        let radius = (point.size.max(2.0)
            + if is_selected {
                2.0
            } else if is_hovered {
                1.2
            } else {
                0.0
            })
        .max(2.0);
        let color = egui::Color32::from_rgba_unmultiplied(
            point.color[0],
            point.color[1],
            point.color[2],
            point.color[3],
        );
        paint_marker_shape(
            painter,
            screen,
            marker_shape_from_host(point.marker_shape),
            radius,
            color,
            Some(egui::Stroke::new(
                if is_selected { 2.0 } else { 1.0 },
                if is_selected {
                    egui::Color32::WHITE
                } else {
                    egui::Color32::from_black_alpha(160)
                },
            )),
        );
    }
}

pub(super) fn marker_shape_from_host(shape: augur_plugin_api::MarkerShape) -> MarkerShape {
    match shape {
        augur_plugin_api::MarkerShape::Circle => MarkerShape::Circle,
        augur_plugin_api::MarkerShape::FilledCircle => MarkerShape::FilledCircle,
        augur_plugin_api::MarkerShape::Square => MarkerShape::Square,
        augur_plugin_api::MarkerShape::Box => MarkerShape::Box,
        augur_plugin_api::MarkerShape::Diamond => MarkerShape::Diamond,
        augur_plugin_api::MarkerShape::Cross => MarkerShape::Cross,
        augur_plugin_api::MarkerShape::Point => MarkerShape::Point,
        augur_plugin_api::MarkerShape::Ellipse => MarkerShape::Ellipse,
    }
}

pub(super) fn paint_marker_shape(
    painter: &egui::Painter,
    center: egui::Pos2,
    shape: MarkerShape,
    size: f32,
    fill: egui::Color32,
    stroke: Option<egui::Stroke>,
) {
    let stroke =
        stroke.unwrap_or_else(|| egui::Stroke::new(1.0, egui::Color32::from_black_alpha(160)));
    match shape {
        MarkerShape::Point => {
            painter.circle_filled(center, size.max(1.5), fill);
        }
        MarkerShape::Cross => {
            let arm = size.max(3.0);
            painter.line_segment(
                [
                    egui::pos2(center.x - arm, center.y),
                    egui::pos2(center.x + arm, center.y),
                ],
                egui::Stroke::new(stroke.width + 1.0, egui::Color32::from_black_alpha(120)),
            );
            painter.line_segment(
                [
                    egui::pos2(center.x, center.y - arm),
                    egui::pos2(center.x, center.y + arm),
                ],
                egui::Stroke::new(stroke.width + 1.0, egui::Color32::from_black_alpha(120)),
            );
            painter.line_segment(
                [
                    egui::pos2(center.x - arm, center.y),
                    egui::pos2(center.x + arm, center.y),
                ],
                egui::Stroke::new(stroke.width.max(1.5), fill),
            );
            painter.line_segment(
                [
                    egui::pos2(center.x, center.y - arm),
                    egui::pos2(center.x, center.y + arm),
                ],
                egui::Stroke::new(stroke.width.max(1.5), fill),
            );
        }
        MarkerShape::Box => {
            let rect = egui::Rect::from_center_size(center, egui::vec2(size * 2.0, size * 2.0));
            painter.rect_filled(rect, 1.0, fill);
            painter.rect_stroke(rect, 1.0, stroke, egui::StrokeKind::Middle);
        }
        MarkerShape::Ellipse => {
            let radii = egui::vec2(size * 1.2, size);
            let points: [egui::Pos2; 25] = std::array::from_fn(|step| {
                let angle = std::f32::consts::TAU * step as f32 / 24.0;
                egui::pos2(
                    center.x + radii.x * angle.cos(),
                    center.y + radii.y * angle.sin(),
                )
            });
            painter.add(egui::Shape::convex_polygon(Vec::from(points), fill, stroke));
        }
        MarkerShape::Diamond => {
            let points = vec![
                egui::pos2(center.x, center.y - size),
                egui::pos2(center.x + size, center.y),
                egui::pos2(center.x, center.y + size),
                egui::pos2(center.x - size, center.y),
            ];
            painter.add(egui::Shape::convex_polygon(points, fill, stroke));
        }
        MarkerShape::Circle => {
            painter.circle_stroke(
                center,
                size.max(2.0),
                egui::Stroke::new(stroke.width.max(1.5), fill),
            );
        }
        MarkerShape::FilledCircle => {
            painter.circle_filled(center, size.max(2.0), fill);
            painter.circle_stroke(center, size.max(2.0), stroke);
        }
        MarkerShape::Square => {
            let rect = egui::Rect::from_center_size(center, egui::vec2(size * 2.0, size * 2.0));
            painter.rect_stroke(
                rect,
                1.0,
                egui::Stroke::new(stroke.width.max(1.5), fill),
                egui::StrokeKind::Middle,
            );
        }
    }
}

pub(super) fn paint_sensor_rect(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    sensor_rect: egui::Rect,
    stroke: egui::Stroke,
) {
    let screen_rect = egui::Rect::from_min_max(
        viewport.sensor_to_screen(image_rect, sensor_rect.min),
        viewport.sensor_to_screen(image_rect, sensor_rect.max),
    );
    painter.rect_stroke(screen_rect, 0.0, stroke, egui::StrokeKind::Middle);
}

pub(super) fn paint_analysis_overlays(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    overlays: &[Overlay],
) {
    for overlay in overlays {
        match overlay {
            Overlay::HighlightPixels { pixels, color } => {
                let fill =
                    egui::Color32::from_rgba_unmultiplied(color[0], color[1], color[2], color[3]);
                for pixel in pixels {
                    let min = viewport.sensor_to_screen(
                        image_rect,
                        egui::pos2(f32::from(pixel.x), f32::from(pixel.y)),
                    );
                    let max = viewport.sensor_to_screen(
                        image_rect,
                        egui::pos2(
                            f32::from(pixel.x.saturating_add(1)),
                            f32::from(pixel.y.saturating_add(1)),
                        ),
                    );
                    painter.rect_filled(egui::Rect::from_min_max(min, max), 0.0, fill);
                }
            }
            Overlay::CrosshairMarkers {
                markers,
                color,
                arm_len,
            } => {
                let overlay_color =
                    egui::Color32::from_rgba_unmultiplied(color[0], color[1], color[2], color[3]);
                let shadow = egui::Color32::from_rgba_premultiplied(0, 0, 0, color[3].min(180));
                for marker in markers {
                    let center =
                        viewport.sensor_to_screen(image_rect, egui::pos2(marker.x, marker.y));
                    let arm_x = image_rect.width()
                        * (f32::from(*arm_len) / viewport.visible_sensor_rect.width().max(1.0));
                    let arm_y = image_rect.height()
                        * (f32::from(*arm_len) / viewport.visible_sensor_rect.height().max(1.0));
                    let horizontal = [
                        egui::pos2(center.x - arm_x, center.y),
                        egui::pos2(center.x + arm_x, center.y),
                    ];
                    let vertical = [
                        egui::pos2(center.x, center.y - arm_y),
                        egui::pos2(center.x, center.y + arm_y),
                    ];
                    painter.line_segment(horizontal, egui::Stroke::new(3.0_f32, shadow));
                    painter.line_segment(vertical, egui::Stroke::new(3.0_f32, shadow));
                    painter.line_segment(horizontal, egui::Stroke::new(1.5_f32, overlay_color));
                    painter.line_segment(vertical, egui::Stroke::new(1.5_f32, overlay_color));
                }
            }
            Overlay::MarkerOverlay { markers, .. } => {
                for marker in markers {
                    let overlay_color = egui::Color32::from_rgba_unmultiplied(
                        marker.color[0],
                        marker.color[1],
                        marker.color[2],
                        marker.color[3],
                    );
                    let screen =
                        viewport.sensor_to_screen(image_rect, egui::pos2(marker.x, marker.y));
                    paint_marker_shape(
                        painter,
                        screen,
                        marker.shape,
                        marker.size.max(2.0),
                        overlay_color,
                        Some(egui::Stroke::new(1.0, egui::Color32::from_black_alpha(140))),
                    );
                }
            }
        }
    }
}

pub(super) fn paint_sensor_line(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    start: (u16, u16),
    end: (u16, u16),
    stroke: egui::Stroke,
) {
    painter.line_segment(
        [
            viewport.sensor_to_screen(
                image_rect,
                egui::pos2(f32::from(start.0), f32::from(start.1)),
            ),
            viewport.sensor_to_screen(image_rect, egui::pos2(f32::from(end.0), f32::from(end.1))),
        ],
        stroke,
    );
}

pub(super) fn paint_sensor_line_with_shadow(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    start: (u16, u16),
    end: (u16, u16),
    color: egui::Color32,
    width: f32,
) {
    paint_sensor_line(
        painter,
        image_rect,
        viewport,
        start,
        end,
        egui::Stroke::new(
            width + 2.0,
            egui::Color32::from_rgba_premultiplied(0, 0, 0, 160),
        ),
    );
    paint_sensor_line(
        painter,
        image_rect,
        viewport,
        start,
        end,
        egui::Stroke::new(width, color),
    );
}

/// A text above `pos` that stays readable on any image and inside `bounds`.
pub(super) fn paint_label(
    painter: &egui::Painter,
    bounds: egui::Rect,
    pos: egui::Pos2,
    text: &str,
) {
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(13.0),
        egui::Color32::WHITE,
    );
    let size = galley.size() + egui::vec2(12.0, 6.0);
    let plate = egui::Align2::CENTER_BOTTOM.anchor_size(pos - egui::vec2(0.0, 8.0), size);
    let shift = (bounds.min - plate.min).max(egui::Vec2::ZERO)
        - (plate.max - bounds.max).max(egui::Vec2::ZERO);
    let plate = plate.translate(shift);
    painter.rect_filled(plate, 4.0, egui::Color32::from_black_alpha(200));
    painter.galley(
        plate.min + egui::vec2(6.0, 3.0),
        galley,
        egui::Color32::WHITE,
    );
}

fn paint_outlined_text(
    painter: &egui::Painter,
    pos: egui::Pos2,
    anchor: egui::Align2,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
) {
    let outline = egui::Color32::from_rgba_premultiplied(0, 0, 0, 200);
    for offset in [
        egui::vec2(-1.0, -1.0),
        egui::vec2(1.0, -1.0),
        egui::vec2(-1.0, 1.0),
        egui::vec2(1.0, 1.0),
    ] {
        painter.text(pos + offset, anchor, text, font.clone(), outline);
    }
    painter.text(pos, anchor, text, font, color);
}

pub(super) fn paint_annotations(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    annotation_manager: &AnnotationManager,
) {
    for annotation in annotation_manager.annotations() {
        let selected = annotation_manager.selected_id() == Some(annotation.id);
        paint_annotation_shape(
            painter,
            image_rect,
            viewport,
            &annotation.shape,
            annotation.color,
            selected,
        );
    }
}

pub(super) fn paint_annotation_shape(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    shape: &AnnotationShape,
    color: egui::Color32,
    selected: bool,
) {
    let stroke = egui::Stroke::new(if selected { 2.5_f32 } else { 1.5_f32 }, color);
    match shape {
        AnnotationShape::Rectangle { min, max } => {
            let rect = egui::Rect::from_min_max(
                viewport
                    .sensor_to_screen(image_rect, egui::pos2(f32::from(min.0), f32::from(min.1))),
                viewport
                    .sensor_to_screen(image_rect, egui::pos2(f32::from(max.0), f32::from(max.1))),
            );
            painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Middle);
        }
        AnnotationShape::Ellipse {
            center,
            radius_x,
            radius_y,
        } => {
            let screen_center = viewport.sensor_to_screen(
                image_rect,
                egui::pos2(f32::from(center.0), f32::from(center.1)),
            );
            let radius_screen = viewport.sensor_to_screen(
                image_rect,
                egui::pos2(
                    f32::from(center.0.saturating_add(*radius_x)),
                    f32::from(center.1.saturating_add(*radius_y)),
                ),
            );
            let radii = egui::vec2(
                (radius_screen.x - screen_center.x).abs(),
                (radius_screen.y - screen_center.y).abs(),
            );
            let points: Vec<egui::Pos2> = (0..=48)
                .map(|step| {
                    let angle = std::f32::consts::TAU * step as f32 / 48.0;
                    egui::pos2(
                        screen_center.x + radii.x * angle.cos(),
                        screen_center.y + radii.y * angle.sin(),
                    )
                })
                .collect();
            painter.add(egui::Shape::line(points, stroke));
        }
    }
}

pub(super) fn paint_scale_bar(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    viewport: PreviewViewport,
    settings: &ScaleBarSettings,
    pixel_scale: PixelScale,
) {
    let pixels_per_sensor_pixel =
        image_rect.width() / viewport.visible_sensor_rect.width().max(1.0);
    let Some(spec) = compute_scale_bar(pixel_scale.nm_per_pixel, pixels_per_sensor_pixel) else {
        return;
    };

    let margin = 18.0;
    let bar_height = 6.0;
    let y = match settings.position {
        ScaleBarPosition::TopLeft | ScaleBarPosition::TopRight => image_rect.top() + margin,
        ScaleBarPosition::BottomLeft | ScaleBarPosition::BottomRight => {
            image_rect.bottom() - margin
        }
    };
    let x = match settings.position {
        ScaleBarPosition::TopLeft | ScaleBarPosition::BottomLeft => image_rect.left() + margin,
        ScaleBarPosition::TopRight | ScaleBarPosition::BottomRight => {
            image_rect.right() - margin - spec.screen_width
        }
    };
    let rect =
        egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(spec.screen_width, bar_height));
    painter.rect_filled(rect, 1.5, settings.color);
    paint_outlined_text(
        painter,
        egui::pos2(rect.center().x, rect.top() - 4.0),
        egui::Align2::CENTER_BOTTOM,
        // The bar states its own provenance: an unconfirmed scale is the
        // sensor pitch, which is the sample-plane scale only without optics.
        &format!("{}{}", spec.label, pixel_scale.suffix()),
        egui::FontId::proportional(13.0),
        settings.color,
    );
}
