mod overlay;
#[cfg(test)]
#[path = "tests.rs"]
mod performance_tests;
mod renderer;
mod scene;

pub(crate) use renderer::Investigation3dRenderer;
pub use scene::{
    Investigation3dFocusVolume, Investigation3dLayer, Investigation3dPoint, Investigation3dScene,
    Investigation3dState,
};

use glam::Vec2;

use crate::{investigation::StableRowKey, point_cloud::PointCloudState};

use overlay::{draw_3d_canvas_overlay, draw_3d_status_footer, RawHistoryFooterStatus};
use scene::{paint_focus_volume, pick_point, scene_focus_target};

pub(super) const CAMERA_DISTANCE_MIN: f32 = 0.25;
pub(super) const CAMERA_DISTANCE_MAX: f32 = 10_000.0;
pub(super) const DEFAULT_POINT_SCALE: f32 = 8.0;

#[derive(Debug, Clone, Default)]
pub struct Investigation3dOutput {
    pub selected: Option<StableRowKey>,
    pub hovered: Option<StableRowKey>,
    pub focus_target: Option<[f32; 3]>,
}

pub struct Investigation3dViewInput<'a> {
    pub viewer_id: &'a str,
    pub scene: &'a Investigation3dScene,
    pub selected: Option<&'a StableRowKey>,
    pub raw_history: Option<&'a mut PointCloudState>,
    pub raw_history_anchor_end_us: Option<u64>,
    pub max_height: f32,
}

/// Height reserved for the status footer drawn below the 3D canvas.
/// Callers that control the outer layout (e.g. the replay transport) must
/// subtract this from their own height budget before passing `max_height`.
pub const INVESTIGATION_3D_FOOTER_HEIGHT: f32 = 28.0;
/// The part of it that is spacing around the text row.
const FOOTER_SPACING: f32 = 10.0;

pub fn draw_investigation_3d(
    ui: &mut egui::Ui,
    renderer: &mut Investigation3dRenderer,
    state: &mut Investigation3dState,
    input: Investigation3dViewInput<'_>,
) -> Investigation3dOutput {
    let Investigation3dViewInput {
        viewer_id,
        scene,
        selected,
        mut raw_history,
        raw_history_anchor_end_us,
        max_height,
    } = input;
    let footer_height = INVESTIGATION_3D_FOOTER_HEIGHT;
    // `max_height` is the cap for the canvas alone (caller subtracts footer + transport).
    let canvas_height = (ui.available_height().min(ui.clip_rect().height()) - footer_height)
        .max(100.0)
        .min(max_height);
    let output = draw_investigation_3d_canvas(
        ui,
        renderer,
        state,
        Investigation3dViewInput {
            viewer_id,
            scene,
            selected,
            raw_history: raw_history.as_deref_mut(),
            raw_history_anchor_end_us,
            max_height: canvas_height,
        },
    );

    let raw_history_status = raw_history
        .as_deref()
        .map(|history| RawHistoryFooterStatus::from_state(history, raw_history_anchor_end_us));

    ui.add_space(2.0);
    draw_3d_status_footer(
        ui,
        output.response_id,
        scene,
        raw_history_status,
        footer_height - FOOTER_SPACING,
    );

    output.output
}

pub(crate) struct Investigation3dCanvasOutput {
    pub(crate) output: Investigation3dOutput,
    pub(super) response_id: egui::Id,
}

pub(crate) fn draw_investigation_3d_canvas(
    ui: &mut egui::Ui,
    renderer: &mut Investigation3dRenderer,
    state: &mut Investigation3dState,
    input: Investigation3dViewInput<'_>,
) -> Investigation3dCanvasOutput {
    let Investigation3dViewInput {
        viewer_id: _,
        scene,
        selected,
        raw_history,
        raw_history_anchor_end_us,
        max_height,
    } = input;
    let mut raw_history = raw_history;
    if let Some(history) = raw_history.as_deref_mut() {
        history.sanitize_controls();
    }
    let mut output = Investigation3dOutput::default();
    let scene_empty = scene.is_empty();
    let selected_focus_target = selected.and_then(|key| scene_focus_target(scene, key));
    let available_w = ui.available_width().min(ui.clip_rect().width()).max(1.0);
    let desired = egui::vec2(available_w, max_height.max(100.0));
    let (rect, response) = ui.allocate_exact_size(
        desired,
        egui::Sense::click_and_drag().union(egui::Sense::hover()),
    );
    let response_id = response.id;
    state.aspect = rect.width() / rect.height().max(1.0);
    response.clone().on_hover_text(
        "Drag to orbit. Shift-drag or right-drag to pan. Scroll to zoom. Double-click to fit the visible cloud.",
    );

    if response.double_clicked() && !scene_empty {
        state.fit_to_scene(scene);
    }
    if response.dragged() {
        let delta = ui.ctx().input(|input| input.pointer.delta());
        let pan = ui.ctx().input(|input| {
            input.modifiers.shift
                || input.pointer.button_down(egui::PointerButton::Secondary)
                || input.pointer.button_down(egui::PointerButton::Middle)
        });
        state.apply_drag(Vec2::new(delta.x, delta.y), pan);
    }
    if response.hovered() {
        let scroll_y = ui.ctx().input(|input| input.smooth_scroll_delta.y);
        state.apply_zoom(scroll_y);
    }

    let paint_texture = renderer
        .render_texture(
            scene,
            state,
            [
                rect.width().round().max(1.0) as usize,
                rect.height().round().max(1.0) as usize,
            ],
            selected,
        )
        .ok()
        .flatten();

    // Clamp the paint rect to the UI clip rect to prevent bleeding into side panels.
    let paint_rect = rect.intersect(ui.clip_rect());

    match paint_texture {
        Some(texture) => {
            texture.paint_at(
                ui,
                paint_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            );
            if let Some(focus_volume) = &scene.focus_volume {
                paint_focus_volume(ui, paint_rect, state, focus_volume);
            }
            let hovered = response
                .hover_pos()
                .and_then(|pos| pick_point(rect, pos, state, scene));
            output.hovered = hovered.and_then(|point| point.item_key.clone());
            if let Some(point) = hovered {
                ui.painter_at(paint_rect).text(
                    paint_rect.left_bottom() + egui::vec2(10.0, -32.0),
                    egui::Align2::LEFT_TOP,
                    &*point.label,
                    egui::FontId::proportional(13.0),
                    egui::Color32::WHITE,
                );
            }
            if response.clicked() {
                if let Some(point) = response
                    .interact_pointer_pos()
                    .and_then(|pos| pick_point(rect, pos, state, scene))
                {
                    output.selected = point.item_key.clone();
                    output.focus_target = Some(point.position);
                }
            }
        }
        None => {
            let painter = ui.painter_at(paint_rect);
            painter.rect_filled(paint_rect, 6.0, ui.visuals().extreme_bg_color);
            let message = if renderer.is_wgpu() {
                if scene_empty {
                    "No 3D data yet.\nLoad a replay or start streaming to see raw events.\nPlugins with 3D scatter views will also appear here."
                } else {
                    "3D inspection could not prepare a render target.\nTry resizing the window or restarting the application."
                }
            } else {
                "3D inspection requires the WGPU renderer.\nRestart with AUGUR_RENDERER=wgpu or AUGUR_RENDERER=auto."
            };
            painter.text(
                paint_rect.center(),
                egui::Align2::CENTER_CENTER,
                message,
                egui::FontId::proportional(14.0),
                ui.visuals().weak_text_color(),
            );
        }
    }

    draw_3d_canvas_overlay(
        ui,
        rect,
        state,
        scene,
        scene_empty,
        selected_focus_target,
        raw_history.as_deref_mut(),
        raw_history_anchor_end_us,
        &mut output,
    );

    if let Some(history) = raw_history {
        history.sanitize_controls();
    }

    Investigation3dCanvasOutput {
        output,
        response_id,
    }
}
