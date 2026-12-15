use egui_wgpu::wgpu;
use glam::{Mat4, Vec2, Vec3, Vec4};

use crate::{
    investigation::StableRowKey, point_cloud::PointCloudState,
    preview_renderer::PreviewDisplayTexture,
};

const CAMERA_DISTANCE_MIN: f32 = 0.25;
const CAMERA_DISTANCE_MAX: f32 = 10_000.0;
const DEFAULT_POINT_SCALE: f32 = 8.0;

const INSPECTION_3D_SHADER: &str = r#"
struct SceneUniforms {
    view_proj: mat4x4<f32>,
    viewport: vec2<f32>,
    point_scale: f32,
    _pad0: f32,
};

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) size: f32,
    @location(3) selected: f32,
};

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) selected: f32,
};

@group(0) @binding(0)
var<uniform> uniforms: SceneUniforms;

fn quad_corner(vertex_index: u32) -> vec2<f32> {
    switch vertex_index {
        case 0u {
            return vec2<f32>(-1.0, -1.0);
        }
        case 1u {
            return vec2<f32>(1.0, -1.0);
        }
        case 2u {
            return vec2<f32>(1.0, 1.0);
        }
        case 3u {
            return vec2<f32>(-1.0, -1.0);
        }
        case 4u {
            return vec2<f32>(1.0, 1.0);
        }
        default {
            return vec2<f32>(-1.0, 1.0);
        }
    }
}

@vertex
fn vs_main(vertex: VertexInput, @builtin(vertex_index) vertex_index: u32) -> VsOut {
    let clip = uniforms.view_proj * vec4<f32>(vertex.position, 1.0);
    let corner = quad_corner(vertex_index);
    let clip_w = max(clip.w, 0.0001);
    let radius_px = max(1.5, vertex.size * uniforms.point_scale / clip_w);
    let offset_ndc = corner * radius_px * vec2<f32>(
        2.0 / max(uniforms.viewport.x, 1.0),
        2.0 / max(uniforms.viewport.y, 1.0)
    );

    var out: VsOut;
    out.position = vec4<f32>(clip.xy + offset_ndc * clip.w, clip.z, clip.w);
    out.local = corner;
    out.color = vertex.color;
    out.selected = vertex.selected;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let r = length(in.local);
    if r > 1.05 {
        discard;
    }

    let disc = smoothstep(1.0, 0.55, r);
    let glow = (1.0 - smoothstep(0.55, 1.05, r)) * (0.12 + in.selected * 0.55);
    let highlight = mix(in.color.rgb, vec3<f32>(1.0, 0.96, 0.78), in.selected * 0.8);
    let rgb = highlight * (0.55 + 0.45 * disc) + glow * 0.35;
    let alpha = in.color.a * max(disc, glow);
    return vec4<f32>(rgb, alpha);
}
"#;

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SceneUniforms {
    view_proj: [[f32; 4]; 4],
    viewport: [f32; 2],
    point_scale: f32,
    _pad0: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PointInstanceRaw {
    position: [f32; 3],
    // Unorm8x4 vertex attribute: normalized to vec4<f32> by the GPU. Keeps
    // the per-instance stride at 24 bytes instead of 36.
    color: [u8; 4],
    size: f32,
    selected: f32,
}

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
    Xz,
    Yz,
    Isometric,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Investigation3dState {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: [f32; 3],
    pub point_scale: f32,
    pub preset: AxisPreset,
    /// Set to true after the first auto-fit. Prevents repeated auto-fits.
    pub auto_fitted: bool,
}

impl Default for Investigation3dState {
    fn default() -> Self {
        Self {
            yaw: 0.65,
            pitch: 0.52,
            distance: 12.0,
            target: [0.0, 0.0, 0.0],
            point_scale: DEFAULT_POINT_SCALE,
            preset: AxisPreset::Isometric,
            auto_fitted: false,
        }
    }
}

impl Investigation3dState {
    pub fn set_axis_preset(&mut self, preset: AxisPreset) {
        self.preset = preset;
        match preset {
            AxisPreset::Xy => {
                self.yaw = 0.0;
                self.pitch = 0.0;
            }
            AxisPreset::Xz => {
                self.yaw = 0.0;
                self.pitch = -std::f32::consts::FRAC_PI_2 + 0.001;
            }
            AxisPreset::Yz => {
                self.yaw = std::f32::consts::FRAC_PI_2;
                self.pitch = 0.0;
            }
            AxisPreset::Isometric => {
                self.yaw = 0.65;
                self.pitch = 0.52;
            }
        }
    }

    pub fn reset_camera(&mut self) {
        let auto_fitted = self.auto_fitted;
        *self = Self::default();
        self.auto_fitted = auto_fitted;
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
        self.distance = (half_extent / (fov_y * 0.5).tan() * 1.15)
            .clamp(CAMERA_DISTANCE_MIN, CAMERA_DISTANCE_MAX);
    }

    fn target_vec3(&self) -> Vec3 {
        Vec3::from_array(self.target)
    }

    fn eye(&self) -> Vec3 {
        let target = self.target_vec3();
        let forward = Vec3::new(
            self.yaw.cos() * self.pitch.cos(),
            self.pitch.sin(),
            self.yaw.sin() * self.pitch.cos(),
        );
        target + forward.normalize_or_zero() * self.distance
    }

    fn view_matrix(&self) -> Mat4 {
        Mat4::look_at_rh(self.eye(), self.target_vec3(), Vec3::Y)
    }

    fn projection_matrix(&self, size: egui::Vec2) -> Mat4 {
        let aspect = (size.x / size.y.max(1.0)).max(0.001);
        Mat4::perspective_rh_gl(45.0_f32.to_radians(), aspect, 0.05, 4096.0)
    }

    fn view_projection(&self, size: egui::Vec2) -> Mat4 {
        self.projection_matrix(size) * self.view_matrix()
    }

    fn camera_basis(&self) -> (Vec3, Vec3, Vec3) {
        let eye = self.eye();
        let target = self.target_vec3();
        let forward = (target - eye).normalize_or_zero();
        let right = forward.cross(Vec3::Y).normalize_or_zero();
        let up = right.cross(forward).normalize_or_zero();
        (forward, right, up)
    }

    fn apply_drag(&mut self, delta: Vec2, pan: bool) {
        if pan {
            let (_, right, up) = self.camera_basis();
            let scale = self.distance * 0.0025;
            let target = self.target_vec3() + (-delta.x * scale) * right + (delta.y * scale) * up;
            self.target = target.to_array();
            return;
        }

        self.yaw -= delta.x * 0.01;
        self.pitch = (self.pitch + delta.y * 0.01).clamp(-1.52, 1.52);
    }

    fn apply_zoom(&mut self, scroll_delta: f32) {
        if scroll_delta.abs() <= f32::EPSILON {
            return;
        }
        self.distance = (self.distance * (1.0 - scroll_delta * 0.0015))
            .clamp(CAMERA_DISTANCE_MIN, CAMERA_DISTANCE_MAX);
    }
}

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

type RenderTextureResult = Result<Option<PreviewDisplayTexture>, String>;

#[derive(Debug, Clone, Copy)]
struct RawHistoryFooterStatus {
    requested_ms: f32,
    retained_ms: Option<f32>,
    sample_count: usize,
    point_limit: usize,
}

impl RawHistoryFooterStatus {
    fn from_state(raw_history: &PointCloudState, anchor_end_us: Option<u64>) -> Self {
        let summary = anchor_end_us.map_or_else(
            || raw_history.visible_summary(),
            |anchor_end_us| raw_history.visible_summary_at(anchor_end_us),
        );
        Self {
            requested_ms: raw_history.time_window_ms,
            retained_ms: summary.retained_time_span_ms,
            sample_count: summary.sampled_count,
            point_limit: raw_history.point_limit,
        }
    }
}

#[derive(Default)]
pub(crate) enum Investigation3dRenderer {
    #[default]
    Disabled,
    Wgpu(Box<WgpuInvestigation3dRenderer>),
}

impl Investigation3dRenderer {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        match cc.wgpu_render_state.clone() {
            Some(render_state) => {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    WgpuInvestigation3dRenderer::new(render_state)
                })) {
                    Ok(Ok(renderer)) => Self::Wgpu(Box::new(renderer)),
                    Ok(Err(err)) => {
                        eprintln!("investigation 3D renderer disabled: {err}");
                        Self::Disabled
                    }
                    Err(_) => {
                        eprintln!(
                            "investigation 3D renderer disabled: WGPU initialization panicked"
                        );
                        Self::Disabled
                    }
                }
            }
            None => Self::Disabled,
        }
    }

    pub fn is_wgpu(&self) -> bool {
        matches!(self, Self::Wgpu(_))
    }

    fn render_texture(
        &mut self,
        scene: &Investigation3dScene,
        state: &Investigation3dState,
        size: [usize; 2],
        selected: Option<&StableRowKey>,
    ) -> RenderTextureResult {
        match self {
            Self::Disabled => Ok(None),
            Self::Wgpu(renderer) => renderer.render(scene, state, size, selected),
        }
    }
}

pub(crate) struct WgpuInvestigation3dRenderer {
    render_state: egui_wgpu::RenderState,
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    instance_buffer: Option<wgpu::Buffer>,
    instance_capacity: usize,
    /// Reused CPU staging for instance data so per-frame uploads allocate
    /// nothing.
    instance_scratch: Vec<PointInstanceRaw>,
    instances_key: Option<(u64, Option<StableRowKey>)>,
    rendered_key: Option<(u64, Option<StableRowKey>, Investigation3dState, [usize; 2])>,
    instance_uploads: u64,
    instance_upload_bytes: u64,
    display_texture: Option<wgpu::Texture>,
    display_view: Option<wgpu::TextureView>,
    depth_texture: Option<wgpu::Texture>,
    depth_view: Option<wgpu::TextureView>,
    display_texture_id: Option<egui::TextureId>,
    size: Option<[usize; 2]>,
}

impl WgpuInvestigation3dRenderer {
    fn new(render_state: egui_wgpu::RenderState) -> Result<Self, String> {
        let device = &render_state.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("augur_investigation_3d_shader"),
            source: wgpu::ShaderSource::Wgsl(INSPECTION_3D_SHADER.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("augur_investigation_3d_bind_group_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(
                        std::mem::size_of::<SceneUniforms>() as u64,
                    ),
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("augur_investigation_3d_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_investigation_3d_uniforms"),
            size: std::mem::size_of::<SceneUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("augur_investigation_3d_bind_group"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("augur_investigation_3d_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<PointInstanceRaw>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Unorm8x4,
                            offset: std::mem::size_of::<[f32; 3]>() as u64,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32,
                            offset: (std::mem::size_of::<[f32; 3]>()
                                + std::mem::size_of::<[u8; 4]>())
                                as u64,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32,
                            offset: (std::mem::size_of::<[f32; 3]>()
                                + std::mem::size_of::<[u8; 4]>()
                                + std::mem::size_of::<f32>())
                                as u64,
                            shader_location: 3,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                // Points are alpha-blended discs. Writing depth made a nearby
                // faint (de-emphasised) point occlude a bright point behind it
                // that happened to be drawn later, punching see-through holes
                // in the cloud. Blended point sprites render without depth
                // writes.
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        Ok(Self {
            render_state,
            pipeline,
            uniform_buffer,
            bind_group,
            instance_buffer: None,
            instance_capacity: 0,
            instance_scratch: Vec::new(),
            instances_key: None,
            rendered_key: None,
            instance_uploads: 0,
            instance_upload_bytes: 0,
            display_texture: None,
            display_view: None,
            depth_texture: None,
            depth_view: None,
            display_texture_id: None,
            size: None,
        })
    }

    fn device(&self) -> &wgpu::Device {
        &self.render_state.device
    }

    fn queue(&self) -> &wgpu::Queue {
        &self.render_state.queue
    }

    fn ensure_target(&mut self, size: [usize; 2]) {
        if self.size == Some(size) {
            return;
        }

        let device = self.device();
        let display_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("augur_investigation_3d_display"),
            size: wgpu::Extent3d {
                width: size[0].max(1) as u32,
                height: size[1].max(1) as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[wgpu::TextureFormat::Rgba8UnormSrgb],
        });
        let display_view = display_texture.create_view(&wgpu::TextureViewDescriptor::default());

        let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("augur_investigation_3d_depth"),
            size: wgpu::Extent3d {
                width: size[0].max(1) as u32,
                height: size[1].max(1) as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

        let mut renderer = self.render_state.renderer.write();
        let display_texture_id = if let Some(existing) = self.display_texture_id {
            renderer.update_egui_texture_from_wgpu_texture(
                device,
                &display_view,
                wgpu::FilterMode::Linear,
                existing,
            );
            existing
        } else {
            renderer.register_native_texture(device, &display_view, wgpu::FilterMode::Linear)
        };
        drop(renderer);

        self.display_texture = Some(display_texture);
        self.display_view = Some(display_view);
        self.depth_texture = Some(depth_texture);
        self.depth_view = Some(depth_view);
        self.display_texture_id = Some(display_texture_id);
        self.size = Some(size);
    }

    fn ensure_instance_capacity(&mut self, instances: usize) {
        if instances <= self.instance_capacity {
            return;
        }
        let capacity = instances.next_power_of_two().max(256);
        self.instance_capacity = capacity;
        self.instance_buffer = Some(self.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_investigation_3d_instances"),
            size: (capacity * std::mem::size_of::<PointInstanceRaw>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
    }

    fn render(
        &mut self,
        scene: &Investigation3dScene,
        state: &Investigation3dState,
        size: [usize; 2],
        selected: Option<&StableRowKey>,
    ) -> RenderTextureResult {
        let render_key = (scene.revision, selected.cloned(), state.clone(), size);
        if self.rendered_key.as_ref() == Some(&render_key) {
            return Ok(self
                .display_texture_id
                .map(|id| PreviewDisplayTexture::Native { id, size }));
        }
        self.ensure_target(size);
        let instances_key = (scene.revision, selected.cloned());
        let instances_changed = self.instances_key.as_ref() != Some(&instances_key);
        if instances_changed {
            self.instance_scratch.clear();
            for layer in scene.layers.iter().filter(|layer| layer.visible) {
                debug_assert!(
                    !layer.id.is_empty(),
                    "investigation layers should have stable ids"
                );
                self.instance_scratch
                    .extend(layer.points.iter().map(|point| PointInstanceRaw {
                        position: point.position,
                        color: point.color,
                        size: point.size.max(0.75),
                        selected: if point.item_key.as_ref() == selected {
                            1.0
                        } else {
                            0.0
                        },
                    }));
            }
            self.ensure_instance_capacity(self.instance_scratch.len().max(1));
            self.instances_key = Some(instances_key);
        }
        let instance_count = self.instance_scratch.len();

        let view_proj = state.view_projection(egui::vec2(size[0] as f32, size[1] as f32));
        let uniforms = SceneUniforms {
            view_proj: view_proj.to_cols_array_2d(),
            viewport: [size[0] as f32, size[1] as f32],
            point_scale: state.point_scale,
            _pad0: 0.0,
        };
        self.queue()
            .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));

        if instances_changed && instance_count > 0 {
            if let Some(instance_buffer) = &self.instance_buffer {
                self.queue().write_buffer(
                    instance_buffer,
                    0,
                    bytemuck::cast_slice(self.instance_scratch.as_slice()),
                );
            }
        }

        if instances_changed {
            self.instance_uploads += u64::from(instance_count > 0);
            self.instance_upload_bytes +=
                (instance_count * std::mem::size_of::<PointInstanceRaw>()) as u64;
        }
        let Some(display_view) = &self.display_view else {
            return Ok(None);
        };
        let Some(depth_view) = &self.depth_view else {
            return Ok(None);
        };

        let mut encoder = self
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("augur_investigation_3d_encoder"),
            });
        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("augur_investigation_3d_render_pass"),
                multiview_mask: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: display_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.045,
                            g: 0.055,
                            b: 0.065,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            render_pass.set_pipeline(&self.pipeline);
            render_pass.set_bind_group(0, &self.bind_group, &[]);
            if instance_count > 0 {
                if let Some(instance_buffer) = &self.instance_buffer {
                    render_pass.set_vertex_buffer(0, instance_buffer.slice(..));
                    render_pass.draw(0..6, 0..instance_count as u32);
                }
            }
        }
        self.queue().submit(Some(encoder.finish()));
        self.rendered_key = Some(render_key);

        let Some(texture_id) = self.display_texture_id else {
            return Ok(None);
        };
        Ok(Some(PreviewDisplayTexture::Native {
            id: texture_id,
            size,
        }))
    }
}

/// Height reserved for the status footer drawn below the 3D canvas.
/// Callers that control the outer layout (e.g. the replay transport) must
/// subtract this from their own height budget before passing `max_height`.
pub const INVESTIGATION_3D_FOOTER_HEIGHT: f32 = 96.0;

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
        footer_height,
    );

    output.output
}

pub(crate) struct Investigation3dCanvasOutput {
    pub(crate) output: Investigation3dOutput,
    response_id: egui::Id,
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

#[allow(clippy::too_many_arguments)]
fn draw_3d_canvas_overlay(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    state: &mut Investigation3dState,
    scene: &Investigation3dScene,
    scene_empty: bool,
    selected_focus_target: Option<[f32; 3]>,
    raw_history: Option<&mut PointCloudState>,
    raw_history_anchor_end_us: Option<u64>,
    output: &mut Investigation3dOutput,
) {
    let paint_rect = rect.intersect(ui.clip_rect());

    // Centre the controls tray and size it to content.  The width of the content is unknown on
    // the first frame so we read the measurement saved last frame; the first render falls back
    // to full-canvas width (old behaviour) and subsequent frames are correctly centred.
    let tray_width_id = ui.id().with("overlay_tray_w");
    let natural_tray_w: f32 = ui
        .memory(|mem| mem.data.get_temp::<f32>(tray_width_id))
        .unwrap_or(0.0);
    let max_tray_w = (paint_rect.width() - 16.0).max(0.0);
    let tray_w = if natural_tray_w > 0.0 {
        natural_tray_w.min(max_tray_w)
    } else {
        max_tray_w
    };
    // A canvas too narrow for the controls (the Split layout, typically) used
    // to scroll them out of sight and clip a reading mid-token. Give the tray
    // a second row instead, so everything stays on screen.
    let wrapped = natural_tray_w > max_tray_w;
    let tray_h = if wrapped { 64.0 } else { 38.0 };
    let tray_left = paint_rect.left() + ((paint_rect.width() - tray_w) * 0.5).max(0.0);
    let tray_rect = egui::Rect::from_min_size(
        egui::pos2(tray_left, paint_rect.top() + 8.0),
        egui::vec2(tray_w, tray_h),
    );
    let painter = ui.painter_at(paint_rect);
    painter.rect_filled(
        tray_rect,
        5.0,
        egui::Color32::from_rgba_premultiplied(10, 14, 18, 205),
    );
    painter.rect_stroke(
        tray_rect,
        5.0,
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(50)),
        egui::StrokeKind::Middle,
    );

    let content_rect = tray_rect.shrink2(egui::vec2(6.0, 4.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
        // The overlay styling and the control row are shared between the
        // scrolling single-row tray and the wrapped two-row tray, so both
        // are bound once and consumed by exactly one branch below.
        let style_overlay = |ui: &mut egui::Ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.visuals_mut().override_text_color = Some(egui::Color32::WHITE);
            ui.visuals_mut().widgets.inactive.fg_stroke.color = egui::Color32::WHITE;
            ui.visuals_mut().widgets.hovered.fg_stroke.color = egui::Color32::WHITE;
            ui.visuals_mut().widgets.active.fg_stroke.color = egui::Color32::WHITE;
            // Make slider tracks and checkbox borders legible on the dark overlay.
            ui.visuals_mut().widgets.inactive.bg_fill = egui::Color32::from_white_alpha(40);
            ui.visuals_mut().widgets.inactive.bg_stroke =
                egui::Stroke::new(1.0, egui::Color32::from_white_alpha(80));
            ui.visuals_mut().widgets.hovered.bg_fill = egui::Color32::from_white_alpha(65);
            ui.visuals_mut().widgets.hovered.bg_stroke =
                egui::Stroke::new(1.0, egui::Color32::from_white_alpha(120));
            ui.visuals_mut().widgets.active.bg_fill = egui::Color32::from_white_alpha(90);
            ui.visuals_mut().widgets.active.bg_stroke =
                egui::Stroke::new(1.0, egui::Color32::WHITE);
            ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_1;
            ui.spacing_mut().slider_width = 56.0;
        };
        let controls = |ui: &mut egui::Ui| {
            let presets = [
                AxisPreset::Isometric,
                AxisPreset::Xy,
                AxisPreset::Xz,
                AxisPreset::Yz,
            ];
            let labels = ["ISO", "XY", "XT", "YT"];
            let selected = presets.iter().position(|p| *p == state.preset).unwrap_or(0);
            for (i, label) in labels.iter().enumerate() {
                let is_selected = i == selected;
                let fill = if is_selected {
                    egui::Color32::from_white_alpha(42)
                } else {
                    egui::Color32::from_white_alpha(12)
                };
                let stroke = egui::Stroke::new(
                    1.0,
                    if is_selected {
                        egui::Color32::from_white_alpha(120)
                    } else {
                        egui::Color32::from_white_alpha(45)
                    },
                );
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(*label)
                                .monospace()
                                .size(11.0)
                                .color(egui::Color32::WHITE),
                        )
                        .fill(fill)
                        .stroke(stroke)
                        .min_size(egui::vec2(27.0, 22.0)),
                    )
                    .clicked()
                {
                    state.set_axis_preset(presets[i]);
                }
            }
            crate::theme::toolbar_separator(ui);
            ui.label("Pt");
            ui.add_sized(
                egui::vec2(50.0, 18.0),
                egui::Slider::new(&mut state.point_scale, 2.0..=24.0)
                    .logarithmic(true)
                    .show_value(false),
            )
            .on_hover_text("Rendered point size.");
            if let Some(history) = raw_history {
                ui.label("Hist");
                ui.add_sized(
                    egui::vec2(58.0, 18.0),
                    egui::Slider::new(&mut history.time_window_ms, 5.0..=5_000.0)
                        .logarithmic(true)
                        .show_value(false),
                )
                .on_hover_text("Raw-event history span shown in 3D.");
                let status = RawHistoryFooterStatus::from_state(history, raw_history_anchor_end_us);
                ui.monospace(format!(
                    "{:.0} ms",
                    status.retained_ms.unwrap_or(status.requested_ms)
                ));
                ui.label("Max pts");
                ui.scope(|ui| {
                    ui.visuals_mut().extreme_bg_color =
                        egui::Color32::from_rgba_premultiplied(10, 14, 18, 210);
                    ui.visuals_mut().widgets.inactive.bg_fill = egui::Color32::from_white_alpha(18);
                    ui.visuals_mut().widgets.hovered.bg_fill = egui::Color32::from_white_alpha(34);
                    ui.visuals_mut().widgets.active.bg_fill = egui::Color32::from_white_alpha(46);
                    ui.add_sized(
                        egui::vec2(68.0, 18.0),
                        egui::DragValue::new(&mut history.point_limit)
                            .range(1_000..=100_000)
                            .speed(1_000.0),
                    )
                    .on_hover_text("Maximum raw-event points sampled into the 3D view.");
                });
            }
            crate::theme::toolbar_separator(ui);
            // Use explicit fills so these buttons are legible on the dark
            // overlay tray regardless of the host theme.
            let btn_fill = egui::Color32::from_white_alpha(22);
            let btn_stroke = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(70));
            let btn_text = |label: &str| {
                egui::RichText::new(label)
                    .size(11.0)
                    .color(egui::Color32::WHITE)
            };
            if ui
                .add(
                    egui::Button::new(btn_text("Reset"))
                        .fill(btn_fill)
                        .stroke(btn_stroke)
                        .min_size(egui::vec2(0.0, 22.0)),
                )
                .on_hover_text("Reset orbit camera and view controls.")
                .clicked()
            {
                state.reset_camera();
            }
            if ui
                .add_enabled(
                    !scene_empty,
                    egui::Button::new(btn_text("Fit"))
                        .fill(btn_fill)
                        .stroke(btn_stroke)
                        .min_size(egui::vec2(0.0, 22.0)),
                )
                .on_hover_text("Frame all visible 3D data.")
                .clicked()
            {
                state.fit_to_scene(scene);
            }
            if ui
                .add_enabled(
                    selected_focus_target.is_some(),
                    egui::Button::new(btn_text("Focus"))
                        .fill(btn_fill)
                        .stroke(btn_stroke)
                        .min_size(egui::vec2(0.0, 22.0)),
                )
                .on_hover_text("Center the selected point in 3D.")
                .clicked()
            {
                output.focus_target = selected_focus_target;
            }
        };
        let content_w = if wrapped {
            // No horizontal scroll area here: it would hand the row an
            // unbounded width and the wrapping layout would never wrap.
            ui.scope(|ui| {
                style_overlay(ui);
                crate::theme::wrap_row(ui, controls);
                ui.min_rect().width()
            })
            .inner
        } else {
            egui::ScrollArea::horizontal()
                .id_salt("investigation_3d_canvas_overlay")
                .auto_shrink([false, false])
                .max_height(30.0)
                .show(ui, |ui| {
                    ui.scope(|ui| {
                        style_overlay(ui);
                        ui.horizontal(controls);
                    });
                    ui.min_rect().width() // natural content width
                })
                .inner
        };
        // Save the *natural* content width for the next frame — unclamped, so
        // it stays a usable "does this fit?" signal. Clamping it to the canvas
        // (as this used to) made a too-wide tray look exactly like one that
        // fits. The wrapped branch measures a wrapped row, which is not the
        // natural width, so it leaves the stored value alone; the row unwraps
        // and re-measures as soon as the canvas is wide enough again.
        if !wrapped {
            ui.memory_mut(|mem| mem.data.insert_temp(tray_width_id, content_w + 12.0));
        }
    });

    let help_rect = egui::Rect::from_min_size(
        rect.left_bottom() + egui::vec2(10.0, -28.0),
        egui::vec2((rect.width() - 20.0).max(160.0), 20.0),
    );
    ui.painter_at(rect).text(
        help_rect.left_top(),
        egui::Align2::LEFT_TOP,
        "orbit \u{00B7} pan \u{00B7} zoom \u{00B7} F focus \u{00B7} double-click reset",
        egui::FontId::proportional(11.0),
        egui::Color32::from_white_alpha(190),
    );
}

fn draw_3d_status_footer(
    ui: &mut egui::Ui,
    response_id: egui::Id,
    scene: &Investigation3dScene,
    raw_history_status: Option<RawHistoryFooterStatus>,
    max_height: f32,
) {
    let visible_layers: Vec<_> = scene
        .layers
        .iter()
        .filter(|layer| layer.visible)
        .map(|layer| layer.title.as_str())
        .collect();
    let focus_label = scene
        .focus_volume
        .as_ref()
        .map(|focus| focus.label.as_str());

    ui.push_id(response_id.with("footer"), |ui| {
        egui::ScrollArea::vertical()
            .max_height(max_height)
            .auto_shrink([true, true])
            .show(ui, |ui| {
                crate::theme::constrain_section_width(ui);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let mut first = true;
                    draw_inline_separator(ui, &mut first);
                    ui.small(format!("Layers: {}", visible_layers.len()));
                    draw_inline_separator(ui, &mut first);
                    ui.small(format!("Points: {}", scene.visible_point_count()));

                    if let Some(status) = raw_history_status {
                        draw_inline_separator(ui, &mut first);
                        ui.small(format!(
                            "History: {:.1}/{:.0} ms",
                            status.retained_ms.unwrap_or(0.0),
                            status.requested_ms
                        ));
                    }

                    if let Some(label) = focus_label {
                        draw_inline_separator(ui, &mut first);
                        ui.small(format!("Focus: {label}"));
                    }
                });

                egui::CollapsingHeader::new("View details")
                    .id_salt("investigation_3d_view_details")
                    .default_open(false)
                    .show(ui, |ui| {
                        crate::theme::constrain_section_width(ui);
                        ui.small(format!(
                            "Layers: {}{}",
                            visible_layers.len(),
                            if visible_layers.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", visible_layers.join(", "))
                            }
                        ));
                        if let Some(status) = raw_history_status {
                            let retained_label = status.retained_ms.unwrap_or(0.0);
                            let suffix = if status.sample_count > 0
                                && retained_label + f32::EPSILON < status.requested_ms
                            {
                                " from the current buffer"
                            } else {
                                ""
                            };
                            ui.small(format!(
                                "History: requested {:.0} ms, retained {:.1} ms{}, sample {} / {} points.",
                                status.requested_ms,
                                retained_label,
                                suffix,
                                status.sample_count,
                                status.point_limit
                            ));
                        }
                        if let Some(label) = focus_label {
                            ui.small(format!("Focus volume: {label}"));
                        }
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "Orientation: sensor X points right, sensor Y points up to match the 2D preview, and older events extend deeper into the cloud.",
                                )
                                .small(),
                            )
                            .wrap(),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "Controls: drag to orbit, Shift/right-drag to pan, scroll to zoom, double-click to fit.",
                                )
                                .small(),
                            )
                            .wrap(),
                        );
                    });
            });
    });
}

fn draw_inline_separator(ui: &mut egui::Ui, first: &mut bool) {
    if !*first {
        ui.label(egui::RichText::new("\u{2022}").weak().size(10.0));
    }
    *first = false;
}

fn scene_focus_target(scene: &Investigation3dScene, key: &StableRowKey) -> Option<[f32; 3]> {
    scene
        .layers
        .iter()
        .filter(|layer| layer.visible)
        .flat_map(|layer| layer.points.iter())
        .find(|point| point.item_key.as_ref() == Some(key))
        .map(|point| point.position)
}

fn paint_focus_volume(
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

fn focus_volume_corners(focus_volume: &Investigation3dFocusVolume) -> [[f32; 3]; 8] {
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

fn pick_point<'a>(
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

fn project_point(rect: egui::Rect, view_proj: Mat4, position: Vec3) -> Option<egui::Pos2> {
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

#[cfg(test)]
mod performance_tests {
    use super::*;

    fn fixture(count: usize) -> Investigation3dScene {
        Investigation3dScene::new(
            vec![Investigation3dLayer {
                id: "test.points".to_owned(),
                title: "Points".to_owned(),
                visible: true,
                points: (0..count)
                    .map(|index| Investigation3dPoint {
                        position: [
                            (index % 100) as f32 / 100.0,
                            ((index / 100) % 100) as f32 / 100.0,
                            (index / 10_000) as f32 / 10.0,
                        ],
                        color: [100, 180, 220, 200],
                        size: 1.0,
                        item_key: Some(StableRowKey::new("points", index.to_string())),
                        label: "point".into(),
                    })
                    .collect(),
            }],
            None,
        )
    }

    #[test]
    fn gpu_instances_survive_idle_orbit_resize_and_popup_but_change_for_data_and_selection() {
        let Some(render_state) = crate::preview_renderer::test_render_state() else {
            eprintln!("no GPU adapter; skipped");
            return;
        };
        let mut popup = WgpuInvestigation3dRenderer::new(render_state.clone()).unwrap();
        let mut renderer = WgpuInvestigation3dRenderer::new(render_state).unwrap();
        for count in [12_000, 100_000] {
            let mut scene = fixture(count);
            let mut camera = Investigation3dState::default();
            camera.fit_to_scene(&scene);
            let initial_uploads = renderer.instance_uploads;
            renderer.render(&scene, &camera, [128, 128], None).unwrap();
            assert_eq!(renderer.instance_uploads, initial_uploads + 1);
            let render_key = renderer.rendered_key.clone();
            renderer.render(&scene, &camera, [128, 128], None).unwrap();
            assert_eq!(renderer.rendered_key, render_key);
            assert_eq!(renderer.instance_uploads, initial_uploads + 1);
            camera.yaw += 0.1;
            renderer.render(&scene, &camera, [128, 128], None).unwrap();
            assert_ne!(renderer.rendered_key, render_key);
            renderer.render(&scene, &camera, [160, 128], None).unwrap();
            assert_eq!(renderer.instance_uploads, initial_uploads + 1);
            let selected = StableRowKey::new("points", "0");
            renderer
                .render(&scene, &camera, [160, 128], Some(&selected))
                .unwrap();
            assert_eq!(renderer.instance_uploads, initial_uploads + 2);
            assert_eq!(renderer.instance_scratch[0].selected, 1.0);
            scene.layers[0].points[0].color = [255, 0, 0, 255];
            scene = Investigation3dScene::new(scene.layers, scene.focus_volume);
            renderer
                .render(&scene, &camera, [160, 128], Some(&selected))
                .unwrap();
            assert_eq!(renderer.instance_uploads, initial_uploads + 3);
            assert_eq!(renderer.instance_scratch[0].color, [255, 0, 0, 255]);
            popup.render(&scene, &camera, [128, 128], None).unwrap();
            let popup_uploads = popup.instance_uploads;
            popup.render(&scene, &camera, [128, 128], None).unwrap();
            assert_eq!(popup.instance_uploads, popup_uploads);
            renderer
                .device()
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                })
                .unwrap();
        }
    }

    #[test]
    #[ignore = "release CPU+GPU comparison; run explicitly with --release --ignored --nocapture"]
    fn retained_3d_performance_comparison() {
        let Some(render_state) = crate::preview_renderer::test_render_state() else {
            eprintln!("no GPU adapter; skipped");
            return;
        };
        let mut renderer = WgpuInvestigation3dRenderer::new(render_state).unwrap();
        for count in [12_000, 100_000] {
            let scene = fixture(count);
            let mut camera = Investigation3dState::default();
            camera.fit_to_scene(&scene);
            for force_upload in [true, false] {
                let initial_bytes = renderer.instance_upload_bytes;
                let mut elapsed = Vec::new();
                for iteration in 0..18 {
                    camera.yaw += 0.01;
                    if force_upload {
                        renderer.instances_key = None;
                        renderer.rendered_key = None;
                    }
                    let started = std::time::Instant::now();
                    renderer.render(&scene, &camera, [640, 480], None).unwrap();
                    renderer
                        .device()
                        .poll(wgpu::PollType::Wait {
                            submission_index: None,
                            timeout: None,
                        })
                        .unwrap();
                    if iteration >= 3 {
                        elapsed.push(started.elapsed().as_secs_f64() * 1000.0);
                    }
                }
                elapsed.sort_by(f64::total_cmp);
                eprintln!("3D points={count} force_upload={force_upload} median_ms={:.6} p95_ms={:.6} uploaded_bytes={}",elapsed[elapsed.len()/2],elapsed[elapsed.len()-1],renderer.instance_upload_bytes-initial_bytes);
            }
            let started = std::time::Instant::now();
            let initial_bytes = renderer.instance_upload_bytes;
            for _ in 0..100 {
                renderer.render(&scene, &camera, [640, 480], None).unwrap();
            }
            eprintln!(
                "3D idle points={count} mean_us={:.6} uploaded_bytes={}",
                started.elapsed().as_secs_f64() * 10000.0,
                renderer.instance_upload_bytes - initial_bytes
            );
        }
    }
}
