use glam::{Mat4, Vec2, Vec3, Vec4};

use crate::investigation::StableRowKey;

use super::{CAMERA_DISTANCE_MAX, CAMERA_DISTANCE_MIN, DEFAULT_POINT_SCALE};

#[derive(Debug, Clone)]
pub struct Investigation3dPoint {
    pub position: [f32; 3],
    pub color: [u8; 4],
    pub size: f32,
    pub item_key: Option<StableRowKey>,
    /// Shared: layers with thousands of points reuse one allocation instead
    /// of cloning a `String` per point per frame.
    pub label: std::sync::Arc<str>,
}

#[derive(Debug, Clone)]
pub struct Investigation3dLayer {
    pub id: String,
    pub title: String,
    pub visible: bool,
    pub points: Vec<Investigation3dPoint>,
}

#[derive(Debug, Clone)]
pub struct Investigation3dFocusVolume {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub label: String,
    pub color: [u8; 4],
}

#[derive(Debug, Clone, Default)]
pub struct Investigation3dScene {
    pub revision: u64,
    pub layers: Vec<Investigation3dLayer>,
    pub focus_volume: Option<Investigation3dFocusVolume>,
}

impl Investigation3dScene {
    pub fn new(
        layers: Vec<Investigation3dLayer>,
        focus_volume: Option<Investigation3dFocusVolume>,
    ) -> Self {
        static NEXT_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            revision: NEXT_REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            layers,
            focus_volume,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.layers
            .iter()
            .filter(|layer| layer.visible)
            .all(|layer| layer.points.is_empty())
    }

    pub fn visible_point_count(&self) -> usize {
        self.layers
            .iter()
            .filter(|layer| layer.visible)
            .map(|layer| layer.points.len())
            .sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisPreset {
    Xy,
    Xt,
    Yt,
    Isometric,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Investigation3dState {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: [f32; 3],
    pub point_scale: f32,
    /// The preset the view shows, or `None` once the user has turned it.
    pub preset: Option<AxisPreset>,
    /// What the view was last fitted to on its own: the frame size, and
    /// whether the event history was already full. See [`Self::auto_fit`].
    pub auto_fitted: Option<([u16; 2], bool)>,
    /// Width over height of the canvas.
    pub aspect: f32,
}

impl Default for Investigation3dState {
    fn default() -> Self {
        Self {
            yaw: 0.65,
            pitch: 0.52,
            distance: 12.0,
            target: [0.0, 0.0, 0.0],
            point_scale: DEFAULT_POINT_SCALE,
            preset: Some(AxisPreset::Isometric),
            auto_fitted: None,
            aspect: 1.0,
        }
    }
}

impl Investigation3dState {
    /// Look straight at one plane. World axes: `x` right, `y` up, and time along
    /// `z` with the newest events at the front.
    pub fn set_axis_preset(&mut self, preset: AxisPreset) {
        use std::f32::consts::{FRAC_PI_2, PI};
        self.preset = Some(preset);
        (self.yaw, self.pitch) = match preset {
            // From the front, the same picture as the 2D preview.
            AxisPreset::Xy => (FRAC_PI_2, 0.0),
            // From below, so `x` runs right and time runs up.
            AxisPreset::Xt => (FRAC_PI_2, -FRAC_PI_2 + 0.001),
            // From the left, so time runs right and `y` runs up.
            AxisPreset::Yt => (PI, 0.0),
            AxisPreset::Isometric => (0.65, 0.52),
        };
    }

    pub fn reset_camera(&mut self) {
        // Without `auto_fitted`, so the next frame fits the data again.
        *self = Self {
            point_scale: self.point_scale,
            aspect: self.aspect,
            ..Self::default()
        };
    }

    /// Fit once to the first events of a source and once more when its history
    /// is full, because the cloud grows until then. After that the view belongs
    /// to the user until a source with another frame size starts.
    pub fn auto_fit(
        &mut self,
        scene: &Investigation3dScene,
        frame_size: [u16; 2],
        history_full: bool,
    ) {
        let fitted = matches!(
            self.auto_fitted,
            Some((size, full)) if size == frame_size && (full || !history_full)
        );
        if !fitted && !scene.is_empty() {
            self.fit_to_scene(scene);
            self.auto_fitted = Some((frame_size, history_full));
        }
    }

    pub fn focus_on(&mut self, target: [f32; 3]) {
        self.target = target;
        self.distance = self.distance.clamp(4.0, 24.0);
    }

    /// Auto-fit the camera to encompass all points in the scene.
    pub fn fit_to_scene(&mut self, scene: &Investigation3dScene) {
        let mut min = [f32::MAX; 3];
        let mut max = [f32::MIN; 3];
        let mut count = 0usize;

        for layer in scene.layers.iter().filter(|l| l.visible) {
            for point in &layer.points {
                for (axis, &value) in point.position.iter().enumerate() {
                    min[axis] = min[axis].min(value);
                    max[axis] = max[axis].max(value);
                }
                count += 1;
            }
        }

        if count == 0 {
            return;
        }

        let center = [
            (min[0] + max[0]) * 0.5,
            (min[1] + max[1]) * 0.5,
            (min[2] + max[2]) * 0.5,
        ];
        let extent = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
        let max_extent = extent[0].max(extent[1]).max(extent[2]).max(1.0);
        let half_extent = (max_extent * 0.5).max(1.0);
        let fov_y = 45.0_f32.to_radians();

        self.target = center;
        self.distance = (half_extent / ((fov_y * 0.5).tan() * self.aspect.clamp(0.2, 1.0)) * 1.15)
            .clamp(CAMERA_DISTANCE_MIN, CAMERA_DISTANCE_MAX);
    }

    pub(super) fn target_vec3(&self) -> Vec3 {
        Vec3::from_array(self.target)
    }

    pub(super) fn eye(&self) -> Vec3 {
        let target = self.target_vec3();
        let forward = Vec3::new(
            self.yaw.cos() * self.pitch.cos(),
            self.pitch.sin(),
            self.yaw.sin() * self.pitch.cos(),
        );
        target + forward.normalize_or_zero() * self.distance
    }

    pub(super) fn view_matrix(&self) -> Mat4 {
        Mat4::look_at_rh(self.eye(), self.target_vec3(), Vec3::Y)
    }

    pub(super) fn projection_matrix(&self, size: egui::Vec2) -> Mat4 {
        let aspect = (size.x / size.y.max(1.0)).max(0.001);
        Mat4::perspective_rh_gl(45.0_f32.to_radians(), aspect, 0.05, 4096.0)
    }

    pub(super) fn view_projection(&self, size: egui::Vec2) -> Mat4 {
        self.projection_matrix(size) * self.view_matrix()
    }

    pub(super) fn camera_basis(&self) -> (Vec3, Vec3, Vec3) {
        let eye = self.eye();
        let target = self.target_vec3();
        let forward = (target - eye).normalize_or_zero();
        let right = forward.cross(Vec3::Y).normalize_or_zero();
        let up = right.cross(forward).normalize_or_zero();
        (forward, right, up)
    }

    pub(super) fn apply_drag(&mut self, delta: Vec2, pan: bool) {
        if pan {
            let (_, right, up) = self.camera_basis();
            let scale = self.distance * 0.0025;
            let target = self.target_vec3() + (-delta.x * scale) * right + (delta.y * scale) * up;
            self.target = target.to_array();
            return;
        }

        if delta != Vec2::ZERO {
            self.preset = None;
        }
        self.yaw -= delta.x * 0.01;
        self.pitch = (self.pitch + delta.y * 0.01).clamp(-1.52, 1.52);
    }

    pub(super) fn apply_zoom(&mut self, scroll_delta: f32) {
        if scroll_delta.abs() <= f32::EPSILON {
            return;
        }
        self.distance = (self.distance * (1.0 - scroll_delta * 0.0015))
            .clamp(CAMERA_DISTANCE_MIN, CAMERA_DISTANCE_MAX);
    }
}

pub(super) fn scene_focus_target(
    scene: &Investigation3dScene,
    key: &StableRowKey,
) -> Option<[f32; 3]> {
    scene
        .layers
        .iter()
        .filter(|layer| layer.visible)
        .flat_map(|layer| layer.points.iter())
        .find(|point| point.item_key.as_ref() == Some(key))
        .map(|point| point.position)
}

pub(super) fn paint_focus_volume(
    ui: &egui::Ui,
    rect: egui::Rect,
    state: &Investigation3dState,
    focus_volume: &Investigation3dFocusVolume,
) {
    let corners = focus_volume_corners(focus_volume);
    let view_proj = state.view_projection(rect.size());
    let projected: Vec<_> = corners
        .iter()
        .map(|corner| project_point(rect, view_proj, Vec3::from_array(*corner)))
        .collect();
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    let color = egui::Color32::from_rgba_unmultiplied(
        focus_volume.color[0],
        focus_volume.color[1],
        focus_volume.color[2],
        focus_volume.color[3],
    );
    let stroke = egui::Stroke::new(1.5, color);

    for &(from, to) in &[
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ] {
        let (Some(a), Some(b)) = (projected[from], projected[to]) else {
            continue;
        };
        painter.line_segment([a, b], stroke);
    }
}

pub(super) fn focus_volume_corners(focus_volume: &Investigation3dFocusVolume) -> [[f32; 3]; 8] {
    let [min_x, min_y, min_z] = focus_volume.min;
    let [max_x, max_y, max_z] = focus_volume.max;
    [
        [min_x, min_y, min_z],
        [max_x, min_y, min_z],
        [max_x, max_y, min_z],
        [min_x, max_y, min_z],
        [min_x, min_y, max_z],
        [max_x, min_y, max_z],
        [max_x, max_y, max_z],
        [min_x, max_y, max_z],
    ]
}

pub(super) fn pick_point<'a>(
    rect: egui::Rect,
    pointer: egui::Pos2,
    state: &Investigation3dState,
    scene: &'a Investigation3dScene,
) -> Option<&'a Investigation3dPoint> {
    let size = rect.size();
    let view_proj = state.view_projection(size);
    let pointer_ndc = {
        let rel_x = (pointer.x - rect.left()) / rect.width();
        let rel_y = (pointer.y - rect.top()) / rect.height();
        Vec2::new(rel_x * 2.0 - 1.0, 1.0 - rel_y * 2.0)
    };
    let mut best: Option<(&Investigation3dPoint, f32, f32)> = None;
    for point in scene
        .layers
        .iter()
        .filter(|layer| layer.visible)
        .flat_map(|layer| layer.points.iter())
    {
        let clip: Vec4 = view_proj * Vec3::from_array(point.position).extend(1.0);
        if clip.w.abs() <= 1e-5 {
            continue;
        }
        let ndc = clip.truncate() / clip.w;
        if ndc.z < -1.2 || ndc.z > 1.2 {
            continue;
        }
        // Fast NDC-space cull before computing screen distance.
        let ndc_dx = ndc.x - pointer_ndc.x;
        let ndc_dy = ndc.y - pointer_ndc.y;
        let ndc_dist = (ndc_dx * ndc_dx + ndc_dy * ndc_dy).sqrt();
        let radius_ndc = point.size.max(0.75) * state.point_scale / clip.w.abs().max(0.0001);
        let radius_screen = radius_ndc.max(3.0);
        // Convert the NDC distance to an approximate screen distance using
        // the smaller of the two viewport dimensions to be conservative.
        let viewport_scale = rect.width().min(rect.height()) * 0.5;
        let approx_screen_dist = ndc_dist * viewport_scale;
        if approx_screen_dist > radius_screen + 6.0 {
            continue;
        }
        let screen = egui::pos2(
            rect.left() + (ndc.x + 1.0) * 0.5 * rect.width(),
            rect.top() + (1.0 - (ndc.y + 1.0) * 0.5) * rect.height(),
        );
        let distance = screen.distance(pointer);
        if distance > radius_screen + 6.0 {
            continue;
        }

        let depth = ndc.z;
        match best {
            Some((_, best_distance, best_depth))
                if distance > best_distance && depth >= best_depth =>
            {
                continue;
            }
            _ => best = Some((point, distance, depth)),
        }
    }
    best.map(|(point, _, _)| point)
}

pub(super) fn project_point(
    rect: egui::Rect,
    view_proj: Mat4,
    position: Vec3,
) -> Option<egui::Pos2> {
    let clip: Vec4 = view_proj * position.extend(1.0);
    if clip.w.abs() <= 1e-5 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    if ndc.z < -1.2 || ndc.z > 1.2 {
        return None;
    }

    Some(egui::pos2(
        rect.left() + (ndc.x + 1.0) * 0.5 * rect.width(),
        rect.top() + (1.0 - (ndc.y + 1.0) * 0.5) * rect.height(),
    ))
}
