use egui_wgpu::wgpu;

use crate::{investigation::StableRowKey, preview_renderer::PreviewDisplayTexture};

use super::scene::{Investigation3dScene, Investigation3dState};

const INSPECTION_3D_SHADER: &str = include_str!("shaders/inspection_3d.wgsl");

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct SceneUniforms {
    pub(super) view_proj: [[f32; 4]; 4],
    pub(super) viewport: [f32; 2],
    pub(super) point_scale: f32,
    pub(super) _pad0: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct PointInstanceRaw {
    pub(super) position: [f32; 3],
    // Unorm8x4 vertex attribute: normalized to vec4<f32> by the GPU. Keeps
    // the per-instance stride at 24 bytes instead of 36.
    pub(super) color: [u8; 4],
    pub(super) size: f32,
    pub(super) selected: f32,
}

pub(super) type RenderTextureResult = Result<Option<PreviewDisplayTexture>, String>;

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

    pub(super) fn render_texture(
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
    pub(super) render_state: egui_wgpu::RenderState,
    pub(super) pipeline: wgpu::RenderPipeline,
    pub(super) uniform_buffer: wgpu::Buffer,
    pub(super) bind_group: wgpu::BindGroup,
    pub(super) instance_buffer: Option<wgpu::Buffer>,
    pub(super) instance_capacity: usize,
    /// Reused CPU staging for instance data so per-frame uploads allocate
    /// nothing.
    pub(super) instance_scratch: Vec<PointInstanceRaw>,
    pub(super) instances_key: Option<(u64, Option<StableRowKey>)>,
    pub(super) rendered_key: Option<(u64, Option<StableRowKey>, Investigation3dState, [usize; 2])>,
    pub(super) instance_uploads: u64,
    pub(super) instance_upload_bytes: u64,
    pub(super) display_texture: Option<wgpu::Texture>,
    pub(super) display_view: Option<wgpu::TextureView>,
    pub(super) depth_texture: Option<wgpu::Texture>,
    pub(super) depth_view: Option<wgpu::TextureView>,
    pub(super) display_texture_id: Option<egui::TextureId>,
    pub(super) size: Option<[usize; 2]>,
}

impl WgpuInvestigation3dRenderer {
    pub(super) fn new(render_state: egui_wgpu::RenderState) -> Result<Self, String> {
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

    pub(super) fn device(&self) -> &wgpu::Device {
        &self.render_state.device
    }

    pub(super) fn queue(&self) -> &wgpu::Queue {
        &self.render_state.queue
    }

    pub(super) fn ensure_target(&mut self, size: [usize; 2]) {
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

    pub(super) fn ensure_instance_capacity(&mut self, instances: usize) {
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

    pub(super) fn render(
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
                        // Raw events have no key, so `None == None` must not
                        // count as a selection.
                        selected: if selected.is_some() && point.item_key.as_ref() == selected {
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
