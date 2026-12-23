use std::{
    sync::{mpsc, Mutex},
    time::Instant,
};

use augur_core::pipeline::PREVIEW_HISTOGRAM_BINS;
use egui_wgpu::wgpu;

use crate::{
    preview::{
        compute_frame_histogram, query_time_surface_value, with_prepared_preview_frame,
        PreviewMode, TIME_SURFACE_BINS,
    },
    preview_perf::PreviewPerfStats,
    viewer_widget::PreviewHistogramRequest,
};

use super::{
    uniforms::{
        create_dummy_texture, create_lut_texture, storage_buffer_entry, storage_uniform_entry,
        CountAccumulationKey, CountPreviewUniforms, CountUploadSelector, DispatchGrid,
        HistogramReadback, HistogramTag, PreviewUniforms, TimeSurfaceAccumulateUniforms,
        TimeSurfaceAccumulationKey, TimeSurfaceHistogramUniforms, TimeSurfaceHoverCache,
        TimeSurfaceRenderUniforms,
    },
    uses_gpu_count_accumulation, PreviewDisplayTexture, PreviewRenderRequest, COUNT_COMPUTE_SHADER,
    COUNT_RENDER_SHADER, PREVIEW_SHADER, TIME_SURFACE_COMPUTE_SHADER,
    TIME_SURFACE_HISTOGRAM_SHADER, TIME_SURFACE_RENDER_SHADER,
};

pub struct WgpuPreviewRenderer {
    pub(super) render_state: egui_wgpu::RenderState,
    pub(super) pipeline: wgpu::RenderPipeline,
    pub(super) bind_group_layout: wgpu::BindGroupLayout,
    pub(super) uniform_buffer: wgpu::Buffer,
    pub(super) count_compute_pipeline: wgpu::ComputePipeline,
    pub(super) count_compute_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) count_render_pipeline: wgpu::RenderPipeline,
    pub(super) count_render_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) count_uniform_buffer: wgpu::Buffer,
    pub(super) time_surface_compute_pipeline: wgpu::ComputePipeline,
    pub(super) time_surface_histogram_pipeline: wgpu::ComputePipeline,
    pub(super) time_surface_render_pipeline: wgpu::RenderPipeline,
    pub(super) time_surface_compute_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) time_surface_histogram_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) time_surface_render_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) time_surface_accumulate_uniform_buffer: wgpu::Buffer,
    pub(super) time_surface_histogram_uniform_buffer: wgpu::Buffer,
    pub(super) time_surface_render_uniform_buffer: wgpu::Buffer,
    pub(super) count_compute_bind_group: Option<wgpu::BindGroup>,
    pub(super) count_render_bind_group: Option<wgpu::BindGroup>,
    pub(super) count_event_buffer: Option<wgpu::Buffer>,
    pub(super) count_event_capacity: usize,
    pub(super) count_total_buffer: Option<wgpu::Buffer>,
    pub(super) count_on_buffer: Option<wgpu::Buffer>,
    pub(super) count_off_buffer: Option<wgpu::Buffer>,
    pub(super) count_histogram_buffer: wgpu::Buffer,
    pub(super) count_packed_events: Vec<u32>,
    pub(super) count_accumulation_key: Option<CountAccumulationKey>,
    pub(super) time_surface_compute_bind_group: Option<wgpu::BindGroup>,
    pub(super) time_surface_histogram_bind_group: Option<wgpu::BindGroup>,
    pub(super) time_surface_render_bind_group: Option<wgpu::BindGroup>,
    pub(super) time_surface_event_buffer: Option<wgpu::Buffer>,
    pub(super) time_surface_event_capacity: usize,
    pub(super) time_surface_tick_buffer: Option<wgpu::Buffer>,
    pub(super) time_surface_histogram_buffer: wgpu::Buffer,
    pub(super) histogram_readbacks: Vec<HistogramReadback>,
    pub(super) histogram_session: u64,
    pub(super) histogram_context: Option<(PreviewMode, u64, PreviewHistogramRequest)>,
    pub(super) histogram_last_requested: Option<HistogramTag>,
    pub(super) histogram_last_completed: Option<(HistogramTag, Vec<u64>)>,
    pub(super) histogram_repaint: egui::Context,
    pub(super) histogram_poller: mpsc::SyncSender<()>,
    pub(super) gpu_timer: Mutex<Option<crate::gpu_timing::GpuPassTimer>>,
    pub(super) gpu_timing_enabled: bool,
    pub(super) count_upload_selector: CountUploadSelector,
    pub(super) time_surface_packed_events: Vec<u32>,
    pub(super) time_surface_accumulation_key: Option<TimeSurfaceAccumulationKey>,
    pub(super) time_surface_hover_cache: Option<TimeSurfaceHoverCache>,
    pub(super) _lut_texture: wgpu::Texture,
    pub(super) lut_view: wgpu::TextureView,
    pub(super) _dummy_intensity_texture: wgpu::Texture,
    pub(super) dummy_intensity_view: wgpu::TextureView,
    pub(super) _dummy_polarity_texture: wgpu::Texture,
    pub(super) dummy_polarity_view: wgpu::TextureView,
    pub(super) _dummy_timesurface_texture: wgpu::Texture,
    pub(super) dummy_timesurface_view: wgpu::TextureView,
    pub(super) bind_group: Option<wgpu::BindGroup>,
    pub(super) intensity_texture: Option<wgpu::Texture>,
    pub(super) intensity_view: Option<wgpu::TextureView>,
    pub(super) polarity_texture: Option<wgpu::Texture>,
    pub(super) polarity_view: Option<wgpu::TextureView>,
    pub(super) timesurface_texture: Option<wgpu::Texture>,
    pub(super) timesurface_view: Option<wgpu::TextureView>,
    pub(super) display_texture: Option<wgpu::Texture>,
    pub(super) display_view: Option<wgpu::TextureView>,
    pub(super) display_texture_id: Option<egui::TextureId>,
    pub(super) size: Option<[usize; 2]>,
    pub(super) polarity_payload: Vec<[u16; 2]>,
}

impl WgpuPreviewRenderer {
    pub(super) fn device(&self) -> &wgpu::Device {
        &self.render_state.device
    }

    pub(super) fn queue(&self) -> &wgpu::Queue {
        &self.render_state.queue
    }

    /// How to lay out a one-invocation-per-item compute dispatch on *this*
    /// adapter. Asked of the device rather than assumed: exceeding the limit is
    /// a validation panic, not a recoverable error, so the number has to be the
    /// real one.
    pub(super) fn dispatch_grid(&self, items: u32) -> DispatchGrid {
        DispatchGrid::for_items(
            items,
            self.device().limits().max_compute_workgroups_per_dimension,
        )
    }

    pub(super) fn display_texture_result(
        &self,
        size: [usize; 2],
    ) -> Result<PreviewDisplayTexture, String> {
        self.display_texture_id
            .map(|id| PreviewDisplayTexture::Native { id, size })
            .ok_or_else(|| "missing preview texture id".to_owned())
    }

    pub(super) fn encode_and_submit_render_pass(
        &self,
        label: &str,
        pipeline: &wgpu::RenderPipeline,
        bind_group: &wgpu::BindGroup,
    ) -> Result<(), String> {
        let mut timer = self.gpu_timer.lock().unwrap();
        let slot = self
            .gpu_timing_enabled
            .then(|| timer.as_ref().and_then(|timer| timer.available_slot()))
            .flatten();
        let mut encoder = self
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                multiview_mask: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: self
                        .display_view
                        .as_ref()
                        .ok_or_else(|| "missing preview display view".to_owned())?,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: slot
                    .and_then(|index| timer.as_ref().map(|timer| timer.writes(index))),
                occlusion_query_set: None,
            });
            render_pass.set_pipeline(pipeline);
            render_pass.set_bind_group(0, bind_group, &[]);
            render_pass.draw(0..3, 0..1);
        }
        if let (Some(index), Some(timer)) = (slot, timer.as_ref()) {
            timer.resolve(&mut encoder, index);
        }
        self.queue().submit(Some(encoder.finish()));
        if let (Some(index), Some(timer)) = (slot, timer.as_mut()) {
            timer.map(index, self.histogram_repaint.clone());
            let _ = self.histogram_poller.try_send(());
        }
        Ok(())
    }

    pub(super) fn new(
        render_state: egui_wgpu::RenderState,
        repaint: egui::Context,
    ) -> Result<Self, String> {
        let device = render_state.device.clone();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("augur_preview_shader"),
            source: wgpu::ShaderSource::Wgsl(PREVIEW_SHADER.into()),
        });
        let count_compute_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("augur_count_compute_shader"),
            source: wgpu::ShaderSource::Wgsl(COUNT_COMPUTE_SHADER.into()),
        });
        let count_render_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("augur_count_render_shader"),
            source: wgpu::ShaderSource::Wgsl(COUNT_RENDER_SHADER.into()),
        });
        let time_surface_compute_shader =
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("augur_time_surface_compute_shader"),
                source: wgpu::ShaderSource::Wgsl(TIME_SURFACE_COMPUTE_SHADER.into()),
            });
        let time_surface_histogram_shader =
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("augur_time_surface_histogram_shader"),
                source: wgpu::ShaderSource::Wgsl(TIME_SURFACE_HISTOGRAM_SHADER.into()),
            });
        let time_surface_render_shader =
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("augur_time_surface_render_shader"),
                source: wgpu::ShaderSource::Wgsl(TIME_SURFACE_RENDER_SHADER.into()),
            });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("augur_preview_bind_group_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        let count_compute_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("augur_count_compute_bind_group_layout"),
                entries: &[
                    storage_uniform_entry(0, wgpu::ShaderStages::COMPUTE),
                    storage_buffer_entry(1, wgpu::ShaderStages::COMPUTE, true),
                    storage_buffer_entry(2, wgpu::ShaderStages::COMPUTE, false),
                    storage_buffer_entry(3, wgpu::ShaderStages::COMPUTE, false),
                    storage_buffer_entry(4, wgpu::ShaderStages::COMPUTE, false),
                    storage_buffer_entry(5, wgpu::ShaderStages::COMPUTE, false),
                ],
            });
        let count_render_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("augur_count_render_bind_group_layout"),
                entries: &[
                    storage_uniform_entry(0, wgpu::ShaderStages::FRAGMENT),
                    storage_buffer_entry(1, wgpu::ShaderStages::FRAGMENT, true),
                    storage_buffer_entry(2, wgpu::ShaderStages::FRAGMENT, true),
                    storage_buffer_entry(3, wgpu::ShaderStages::FRAGMENT, true),
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                        },
                        count: None,
                    },
                ],
            });
        let time_surface_compute_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("augur_time_surface_compute_bind_group_layout"),
                entries: &[
                    storage_uniform_entry(0, wgpu::ShaderStages::COMPUTE),
                    storage_buffer_entry(1, wgpu::ShaderStages::COMPUTE, true),
                    storage_buffer_entry(2, wgpu::ShaderStages::COMPUTE, false),
                ],
            });
        let time_surface_histogram_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("augur_time_surface_histogram_bind_group_layout"),
                entries: &[
                    storage_uniform_entry(0, wgpu::ShaderStages::COMPUTE),
                    storage_buffer_entry(1, wgpu::ShaderStages::COMPUTE, true),
                    storage_buffer_entry(2, wgpu::ShaderStages::COMPUTE, false),
                ],
            });
        let time_surface_render_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("augur_time_surface_render_bind_group_layout"),
                entries: &[
                    storage_uniform_entry(0, wgpu::ShaderStages::FRAGMENT),
                    storage_buffer_entry(1, wgpu::ShaderStages::FRAGMENT, true),
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                        },
                        count: None,
                    },
                ],
            });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("augur_preview_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let count_compute_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("augur_count_compute_pipeline_layout"),
                bind_group_layouts: &[Some(&count_compute_bind_group_layout)],
                immediate_size: 0,
            });
        let count_render_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("augur_count_render_pipeline_layout"),
                bind_group_layouts: &[Some(&count_render_bind_group_layout)],
                immediate_size: 0,
            });
        let time_surface_compute_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("augur_time_surface_compute_pipeline_layout"),
                bind_group_layouts: &[Some(&time_surface_compute_bind_group_layout)],
                immediate_size: 0,
            });
        let time_surface_histogram_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("augur_time_surface_histogram_pipeline_layout"),
                bind_group_layouts: &[Some(&time_surface_histogram_bind_group_layout)],
                immediate_size: 0,
            });
        let time_surface_render_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("augur_time_surface_render_pipeline_layout"),
                bind_group_layouts: &[Some(&time_surface_render_bind_group_layout)],
                immediate_size: 0,
            });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("augur_preview_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let count_compute_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("augur_count_accumulate_pipeline"),
                layout: Some(&count_compute_pipeline_layout),
                module: &count_compute_shader,
                entry_point: Some("cs_accumulate"),
                compilation_options: Default::default(),
                cache: None,
            });
        let count_render_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("augur_count_preview_pipeline"),
                layout: Some(&count_render_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &count_render_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &count_render_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8UnormSrgb,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
        let time_surface_compute_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("augur_time_surface_accumulate_pipeline"),
                layout: Some(&time_surface_compute_pipeline_layout),
                module: &time_surface_compute_shader,
                entry_point: Some("cs_accumulate"),
                compilation_options: Default::default(),
                cache: None,
            });
        let time_surface_histogram_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("augur_time_surface_histogram_pipeline"),
                layout: Some(&time_surface_histogram_pipeline_layout),
                module: &time_surface_histogram_shader,
                entry_point: Some("cs_histogram"),
                compilation_options: Default::default(),
                cache: None,
            });
        let time_surface_render_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("augur_time_surface_render_pipeline"),
                layout: Some(&time_surface_render_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &time_surface_render_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &time_surface_render_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8UnormSrgb,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_preview_uniforms"),
            size: std::mem::size_of::<PreviewUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let count_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_count_preview_uniforms"),
            size: std::mem::size_of::<CountPreviewUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let time_surface_accumulate_uniform_buffer =
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("augur_time_surface_accumulate_uniforms"),
                size: std::mem::size_of::<TimeSurfaceAccumulateUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        let time_surface_histogram_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_time_surface_histogram_uniforms"),
            size: std::mem::size_of::<TimeSurfaceHistogramUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let time_surface_render_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_time_surface_render_uniforms"),
            size: std::mem::size_of::<TimeSurfaceRenderUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let lut_texture = create_lut_texture(&device, &render_state.queue);
        let lut_view = lut_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_intensity_texture = create_dummy_texture(&device, wgpu::TextureFormat::R16Uint);
        let dummy_intensity_view =
            dummy_intensity_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_polarity_texture = create_dummy_texture(&device, wgpu::TextureFormat::Rg16Uint);
        let dummy_polarity_view =
            dummy_polarity_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_timesurface_texture = create_dummy_texture(&device, wgpu::TextureFormat::R32Uint);
        let dummy_timesurface_view =
            dummy_timesurface_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let count_histogram_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_count_histogram"),
            size: (PREVIEW_HISTOGRAM_BINS * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let time_surface_histogram_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("augur_time_surface_histogram"),
            size: (TIME_SURFACE_BINS * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let histogram_readbacks = (0..3)
            .map(|_| HistogramReadback {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("augur_histogram_readback"),
                    size: (TIME_SURFACE_BINS * std::mem::size_of::<u32>()) as u64,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                pending: None,
            })
            .collect();
        let (histogram_poller, poll_rx) = mpsc::sync_channel(1);
        let poll_device = device.clone();
        std::thread::Builder::new()
            .name("preview-readback".to_owned())
            .spawn(move || {
                while poll_rx.recv().is_ok() {
                    // Waiting is confined to this worker. The GUI only tries ready slots.
                    let _ = poll_device.poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    });
                }
            })
            .map_err(|err| format!("histogram completion worker: {err}"))?;

        let gpu_timer = Mutex::new(crate::gpu_timing::GpuPassTimer::new(
            &device,
            &render_state.queue,
        ));
        Ok(Self {
            render_state,
            pipeline,
            bind_group_layout,
            uniform_buffer,
            count_compute_pipeline,
            count_compute_bind_group_layout,
            count_render_pipeline,
            count_render_bind_group_layout,
            count_uniform_buffer,
            time_surface_compute_pipeline,
            time_surface_histogram_pipeline,
            time_surface_render_pipeline,
            time_surface_compute_bind_group_layout,
            time_surface_histogram_bind_group_layout,
            time_surface_render_bind_group_layout,
            time_surface_accumulate_uniform_buffer,
            time_surface_histogram_uniform_buffer,
            time_surface_render_uniform_buffer,
            count_compute_bind_group: None,
            count_render_bind_group: None,
            count_event_buffer: None,
            count_event_capacity: 0,
            count_total_buffer: None,
            count_on_buffer: None,
            count_off_buffer: None,
            count_histogram_buffer,
            count_packed_events: Vec::new(),
            count_accumulation_key: None,
            time_surface_compute_bind_group: None,
            time_surface_histogram_bind_group: None,
            time_surface_render_bind_group: None,
            time_surface_event_buffer: None,
            time_surface_event_capacity: 0,
            time_surface_tick_buffer: None,
            time_surface_histogram_buffer,
            histogram_readbacks,
            histogram_session: 0,
            histogram_context: None,
            histogram_last_requested: None,
            histogram_last_completed: None,
            histogram_repaint: repaint,
            histogram_poller,
            gpu_timer,
            gpu_timing_enabled: false,
            count_upload_selector: CountUploadSelector::default(),
            time_surface_packed_events: Vec::new(),
            time_surface_accumulation_key: None,
            time_surface_hover_cache: None,
            _lut_texture: lut_texture,
            lut_view,
            _dummy_intensity_texture: dummy_intensity_texture,
            dummy_intensity_view,
            _dummy_polarity_texture: dummy_polarity_texture,
            dummy_polarity_view,
            _dummy_timesurface_texture: dummy_timesurface_texture,
            dummy_timesurface_view,
            bind_group: None,
            intensity_texture: None,
            intensity_view: None,
            polarity_texture: None,
            polarity_view: None,
            timesurface_texture: None,
            timesurface_view: None,
            display_texture: None,
            display_view: None,
            display_texture_id: None,
            size: None,
            polarity_payload: Vec::new(),
        })
    }

    pub(super) fn render(
        &mut self,
        request: PreviewRenderRequest<'_>,
        perf: &mut PreviewPerfStats,
    ) -> Result<PreviewDisplayTexture, String> {
        let PreviewRenderRequest {
            frame,
            settings,
            mode,
            time_surface_tau_us,
            ..
        } = request;
        if uses_gpu_count_accumulation(mode) && frame.raw_events_available() {
            let pixel_count = usize::from(frame.width) * usize::from(frame.height);
            let event_bytes = frame.event_count().unwrap_or(0).saturating_mul(4);
            let plane_bytes =
                pixel_count.saturating_mul(if matches!(mode, PreviewMode::Intensity(_)) {
                    2
                } else {
                    4
                });
            let events = frame.height <= 32768
                && frame
                    .event_count()
                    .is_some_and(|count| count <= u32::MAX as usize)
                && self.count_upload_selector.choose(event_bytes, plane_bytes);
            let started = Instant::now();
            let result = if events {
                self.render_count_accumulated(frame, settings, mode, perf)
            } else {
                with_prepared_preview_frame(frame, mode, time_surface_tau_us, |prepared| {
                    let payload = self.pack_payload(prepared);
                    self.render_packed_payload(payload, settings, mode, time_surface_tau_us, perf)
                })
            };
            self.count_upload_selector.record(
                events,
                if events { event_bytes } else { plane_bytes },
                started.elapsed(),
            );
            return result;
        }

        if matches!(mode, PreviewMode::TimeSurface) {
            if frame.raw_events_available() {
                return self.render_time_surface_accumulated(
                    frame,
                    settings,
                    time_surface_tau_us,
                    perf,
                );
            }

            return Err(
                "time-surface GPU preview requires raw preview events; switching to CPU fallback"
                    .to_owned(),
            );
        }

        with_prepared_preview_frame(frame, mode, time_surface_tau_us, |prepared| {
            let payload = self.pack_payload(prepared);
            self.render_packed_payload(payload, settings, mode, time_surface_tau_us, perf)
        })
    }

    pub(super) fn compute_histogram(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        mode: PreviewMode,
        time_surface_tau_us: u64,
        histogram_request: PreviewHistogramRequest,
    ) -> Result<Option<Vec<u64>>, String> {
        let context = (mode, time_surface_tau_us, histogram_request);
        if self.histogram_context != Some(context) {
            self.histogram_context = Some(context);
            self.histogram_session = self.histogram_session.wrapping_add(1);
            self.histogram_last_completed = None;
            self.histogram_last_requested = None;
        }
        self.collect_histograms(HistogramTag {
            session: self.histogram_session,
            width: frame.width,
            height: frame.height,
            start_us: frame.window_start_us,
            end_us: frame.window_end_us,
            tau_us: time_surface_tau_us,
            request: histogram_request,
        })?;
        if histogram_request == PreviewHistogramRequest::None {
            return Ok(None);
        }
        // Count planes already carry the filtered, bounded, saturating values.
        if uses_gpu_count_accumulation(mode) {
            return Ok(Some(compute_frame_histogram(
                frame,
                mode,
                time_surface_tau_us,
            )));
        }
        if frame.raw_events_available() {
            return self.compute_time_surface_histogram(
                frame,
                time_surface_tau_us,
                histogram_request,
            );
        }
        Ok(None)
    }

    pub(super) fn query_time_surface_value(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        time_surface_tau_us: u64,
        index: usize,
    ) -> Option<u8> {
        // Use the CPU fallback for hover queries to avoid stalling the GPU
        // pipeline with a single-pixel readback.
        query_time_surface_value(frame, time_surface_tau_us, index)
    }

    pub(super) fn reset(&mut self) {
        self.histogram_session = self.histogram_session.wrapping_add(1);
        self.histogram_last_requested = None;
        self.histogram_last_completed = None;
        self.histogram_context = None;
        self.count_upload_selector = CountUploadSelector::default();
        // Pending slots remain owned until their callback completes; session tags reject them.
        self.free_display_texture();
        self.bind_group = None;
        self.count_compute_bind_group = None;
        self.count_render_bind_group = None;
        self.time_surface_compute_bind_group = None;
        self.time_surface_histogram_bind_group = None;
        self.time_surface_render_bind_group = None;
        self.count_event_buffer = None;
        self.count_event_capacity = 0;
        self.count_total_buffer = None;
        self.count_on_buffer = None;
        self.count_off_buffer = None;
        self.count_packed_events.clear();
        self.count_accumulation_key = None;
        self.time_surface_event_buffer = None;
        self.time_surface_event_capacity = 0;
        self.time_surface_tick_buffer = None;
        self.time_surface_packed_events.clear();
        self.time_surface_accumulation_key = None;
        self.time_surface_hover_cache = None;
        self.intensity_texture = None;
        self.intensity_view = None;
        self.polarity_texture = None;
        self.polarity_view = None;
        self.timesurface_texture = None;
        self.timesurface_view = None;
        self.display_texture = None;
        self.display_view = None;
        self.size = None;
        self.polarity_payload.clear();
    }

    pub(super) fn free_display_texture(&mut self) {
        let Some(id) = self.display_texture_id.take() else {
            return;
        };
        self.render_state.renderer.write().free_texture(&id);
    }
}

impl Drop for WgpuPreviewRenderer {
    fn drop(&mut self) {
        self.free_display_texture();
    }
}
