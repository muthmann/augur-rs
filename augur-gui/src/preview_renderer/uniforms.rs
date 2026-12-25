use std::sync::mpsc;

use bytemuck::{Pod, Zeroable};
use egui_wgpu::wgpu;

use crate::{
    colormap::Colormap,
    preview::{
        encode_time_surface_tick, PreviewDisplaySettings, PreviewMode, TIME_SURFACE_BINS,
        TIME_SURFACE_TICK_US,
    },
    viewer_widget::PreviewHistogramRequest,
};

use super::{
    COUNT_WORKGROUP_SIZE, MODE_INTENSITY, MODE_RED_BLUE, MODE_SIGNED_COUNT, MODE_TIME_SURFACE,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct IntensityR16<'a> {
    pub(super) size: [usize; 2],
    pub(super) values: &'a [u16],
}

#[derive(Debug, Clone, Copy)]
pub(super) enum PackedPreviewPayload<'a> {
    Intensity(IntensityR16<'a>),
    Polarity { size: [usize; 2] },
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct PreviewUniforms {
    pub(super) mode: u32,
    pub(super) colormap_row: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) display_min: f32,
    pub(super) inverse_range: f32,
    pub(super) gamma: f32,
    pub(super) time_surface_tau_us: f32,
    pub(super) time_surface_frame_end_tick: u32,
    pub(super) time_surface_tick_us: u32,
    pub(super) _pad0: u32,
    pub(super) _pad1: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct CountPreviewUniforms {
    pub(super) mode: u32,
    pub(super) colormap_row: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) display_min: f32,
    pub(super) inverse_range: f32,
    pub(super) gamma: f32,
    pub(super) event_count: u32,
    /// Invocations per grid row, so the shader can linearize a 2D dispatch.
    /// Padded to 48 bytes: a uniform-address-space struct is 16-byte aligned,
    /// and the WGSL declarations must match this layout field for field.
    pub(super) dispatch_width: u32,
    pub(super) _pad0: u32,
    pub(super) _pad1: u32,
    pub(super) _pad2: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct TimeSurfaceAccumulateUniforms {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) event_count: u32,
    /// Was padding, now carries the 2D grid's row length. Same 16 bytes.
    pub(super) dispatch_width: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct TimeSurfaceRenderUniforms {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) colormap_row: u32,
    pub(super) _pad0: u32,
    pub(super) display_min: f32,
    pub(super) inverse_range: f32,
    pub(super) gamma: f32,
    pub(super) time_surface_tau_us: f32,
    pub(super) frame_end_tick: u32,
    pub(super) tick_period_us: u32,
    pub(super) _pad1: u32,
    pub(super) _pad2: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct TimeSurfaceHistogramUniforms {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) histogram_bin_count: u32,
    pub(super) sample_stride: u32,
    pub(super) frame_end_tick: u32,
    pub(super) tick_period_us: u32,
    pub(super) dispatch_width: u32,
    pub(super) _pad1: u32,
    pub(super) time_surface_tau_us: f32,
    pub(super) _pad2: u32,
    pub(super) _pad3: u32,
    pub(super) _pad4: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CountAccumulationKey {
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) window_start_us: u64,
    pub(super) window_end_us: u64,
    pub(super) event_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TimeSurfaceAccumulationKey {
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) frame_end_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TimeSurfaceHoverCache {
    pub(super) frame_end_us: u64,
    pub(super) tau_us: u64,
    pub(super) index: usize,
    pub(super) value: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct HistogramTag {
    pub(super) session: u64,
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) start_us: u64,
    pub(super) end_us: u64,
    pub(super) tau_us: u64,
    pub(super) request: PreviewHistogramRequest,
}

impl HistogramTag {
    pub(super) fn accepted_by(self, current: Self) -> bool {
        self.session == current.session
            && self.width == current.width
            && self.height == current.height
            && self.tau_us == current.tau_us
            && self.request == current.request
            && self.end_us <= current.end_us
            && current.end_us.saturating_sub(self.end_us)
                <= current
                    .end_us
                    .saturating_sub(current.start_us)
                    .saturating_mul(3)
                    .max(100_000)
    }
}

pub(super) struct HistogramReadback {
    pub(super) buffer: wgpu::Buffer,
    pub(super) pending: Option<(
        HistogramTag,
        mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    )>,
}

/// CPU preparation/submission cost is learned separately for each representation.
/// Byte volume is the conservative prior before both paths have samples. GPU
/// completion is not inferred from queue submission time.
#[derive(Debug, Default)]
pub(super) struct CountUploadSelector {
    pub(super) events: bool,
    pub(super) frames: u64,
    pub(super) nanos_per_byte: [Option<f64>; 2],
}

impl CountUploadSelector {
    pub(super) fn choose(&mut self, event_bytes: usize, plane_bytes: usize) -> bool {
        self.frames = self.frames.wrapping_add(1);
        let bytes = [plane_bytes.max(1), event_bytes.max(1)];
        if self.frames == 1 {
            self.events = event_bytes < plane_bytes;
        }
        let current = usize::from(self.events);
        let alternate = 1 - current;
        let costs = [
            bytes[0] as f64 * self.nanos_per_byte[0].unwrap_or(1.0),
            bytes[1] as f64 * self.nanos_per_byte[1].unwrap_or(1.0),
        ];
        // Limit exploration to representations within twice the payload volume.
        // A 20% margin prevents density/timing noise from changing paths each frame.
        if self.nanos_per_byte.iter().all(Option::is_some)
            && costs[alternate] < costs[current] * 0.8
        {
            self.events = alternate == 1;
        } else if self.nanos_per_byte.iter().any(Option::is_none) {
            if bytes[alternate] * 5 < bytes[current] * 4 {
                self.events = alternate == 1;
            }
            if self.nanos_per_byte[alternate].is_none()
                && bytes[alternate] <= bytes[current].saturating_mul(2)
            {
                return alternate == 1;
            }
        }
        if self.frames.is_multiple_of(64) && bytes[alternate] <= bytes[current].saturating_mul(2) {
            return alternate == 1;
        }
        self.events
    }

    pub(super) fn record(&mut self, events: bool, bytes: usize, elapsed: std::time::Duration) {
        let sample = elapsed.as_nanos() as f64 / bytes.max(1) as f64;
        let estimate = &mut self.nanos_per_byte[usize::from(events)];
        *estimate = Some(estimate.map_or(sample, |previous| previous * 0.8 + sample * 0.2));
    }
}

pub(super) fn mode_id_and_colormap(mode: PreviewMode) -> (u32, u32) {
    match mode {
        PreviewMode::Intensity(colormap) => (MODE_INTENSITY, colormap.index()),
        PreviewMode::RedBlue => (MODE_RED_BLUE, Colormap::Grays.index()),
        PreviewMode::SignedCount => (MODE_SIGNED_COUNT, Colormap::BlueWhiteRed.index()),
        PreviewMode::TimeSurface => (MODE_TIME_SURFACE, Colormap::Grays.index()),
    }
}

/// Compute clamped display range parameters from preview display settings.
/// Returns `(display_min, inverse_range, gamma)` ready for shader uniforms.
pub(super) fn display_range_params(settings: PreviewDisplaySettings) -> (f32, f32, f32) {
    let display_min = settings
        .display_min
        .min(settings.display_max.saturating_sub(1));
    let display_max = settings.display_max.max(display_min.saturating_add(1));
    let range = f32::from(display_max.saturating_sub(display_min).max(1));
    (
        f32::from(display_min),
        1.0 / range.max(1.0),
        settings.gamma.max(0.01),
    )
}

pub(super) fn preview_uniforms(
    mode: PreviewMode,
    size: [usize; 2],
    settings: PreviewDisplaySettings,
    time_surface_tau_us: u64,
) -> PreviewUniforms {
    let (display_min, inverse_range, gamma) = display_range_params(settings);
    let (mode_id, colormap_row) = mode_id_and_colormap(mode);
    PreviewUniforms {
        mode: mode_id,
        colormap_row,
        width: size[0].max(1) as u32,
        height: size[1].max(1) as u32,
        display_min,
        inverse_range,
        gamma,
        time_surface_tau_us: time_surface_tau_us.max(1) as f32,
        time_surface_frame_end_tick: 0,
        time_surface_tick_us: 1,
        _pad0: 0,
        _pad1: 0,
    }
}

pub(super) fn count_preview_uniforms(
    mode: PreviewMode,
    size: [usize; 2],
    settings: PreviewDisplaySettings,
    event_count: usize,
    dispatch_width: u32,
) -> CountPreviewUniforms {
    let (display_min, inverse_range, gamma) = display_range_params(settings);
    let (mode_id, colormap_row) = mode_id_and_colormap(mode);
    CountPreviewUniforms {
        mode: mode_id,
        colormap_row,
        width: size[0].max(1) as u32,
        height: size[1].max(1) as u32,
        display_min,
        inverse_range,
        gamma,
        event_count: event_count.min(u32::MAX as usize) as u32,
        dispatch_width,
        _pad0: 0,
        _pad1: 0,
        _pad2: 0,
    }
}

pub(super) fn time_surface_accumulate_uniforms(
    size: [usize; 2],
    event_count: usize,
    dispatch_width: u32,
) -> TimeSurfaceAccumulateUniforms {
    TimeSurfaceAccumulateUniforms {
        width: size[0].max(1) as u32,
        height: size[1].max(1) as u32,
        event_count: event_count.min(u32::MAX as usize) as u32,
        dispatch_width,
    }
}

pub(super) fn time_surface_render_uniforms(
    size: [usize; 2],
    settings: PreviewDisplaySettings,
    frame_end_us: u64,
    time_surface_tau_us: u64,
) -> TimeSurfaceRenderUniforms {
    let (display_min, inverse_range, gamma) = display_range_params(settings);
    TimeSurfaceRenderUniforms {
        width: size[0].max(1) as u32,
        height: size[1].max(1) as u32,
        colormap_row: Colormap::Grays.index(),
        _pad0: 0,
        display_min,
        inverse_range,
        gamma,
        time_surface_tau_us: time_surface_tau_us.max(1) as f32,
        frame_end_tick: encode_time_surface_tick(frame_end_us),
        tick_period_us: TIME_SURFACE_TICK_US as u32,
        _pad1: 0,
        _pad2: 0,
    }
}

pub(super) fn time_surface_histogram_uniforms(
    size: [usize; 2],
    frame_end_us: u64,
    time_surface_tau_us: u64,
    sample_stride: usize,
    dispatch_width: u32,
) -> TimeSurfaceHistogramUniforms {
    TimeSurfaceHistogramUniforms {
        width: size[0].max(1) as u32,
        height: size[1].max(1) as u32,
        histogram_bin_count: TIME_SURFACE_BINS as u32,
        sample_stride: sample_stride.max(1).min(u32::MAX as usize) as u32,
        frame_end_tick: encode_time_surface_tick(frame_end_us),
        tick_period_us: TIME_SURFACE_TICK_US as u32,
        dispatch_width,
        _pad1: 0,
        time_surface_tau_us: time_surface_tau_us.max(1) as f32,
        _pad2: 0,
        _pad3: 0,
        _pad4: 0,
    }
}

pub(super) fn storage_uniform_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(super) fn storage_buffer_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    read_only: bool,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(super) fn create_storage_buffer(
    device: &wgpu::Device,
    size: u64,
    label: &str,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size.max(std::mem::size_of::<u32>() as u64),
        usage,
        mapped_at_creation: false,
    })
}

pub(super) fn pack_count_event(event: &augur_core::pipeline::CdEvent) -> u32 {
    u32::from(event.x) | (u32::from(event.y) << 16) | (u32::from(event.polarity) << 31)
}

pub(super) fn pack_time_surface_event(event: &augur_core::pipeline::CdEvent) -> [u32; 2] {
    [
        u32::from(event.x) | (u32::from(event.y) << 16),
        encode_time_surface_tick(event.timestamp),
    ]
}

/// A compute dispatch laid out so no dimension exceeds the device's limit.
///
/// One item per invocation is the natural shape for every compute pass here —
/// one per event, one per pixel — but a dispatch dimension is capped
/// (`max_compute_workgroups_per_dimension`, 65535 in the guaranteed floor and
/// on every desktop backend). At the 64-wide workgroup this file uses, a flat
/// `(n, 1, 1)` dispatch therefore dies above 4_194_240 items — and it dies as a
/// *validation panic*, not an error, taking the process with it.
///
/// A dense frame can reach that limit: 4_952_000 events ask for 77_375
/// workgroups.
///
/// So the grid grows into `y` once `x` is full, and the shader recovers the
/// linear index as `gid.x + gid.y * span`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DispatchGrid {
    pub(super) x: u32,
    pub(super) y: u32,
    /// Invocations covered by one full row of `x` — the shader's `y` stride.
    pub(super) span: u32,
}

impl DispatchGrid {
    /// `max_per_dimension` comes from the live device rather than a constant:
    /// the limit is a property of the adapter, and a machine that allows more
    /// should not be forced into a taller grid than it needs.
    pub(super) fn for_items(items: u32, max_per_dimension: u32) -> Self {
        let groups = items.max(1).div_ceil(COUNT_WORKGROUP_SIZE);
        let max = max_per_dimension.max(1);
        let x = groups.min(max);
        // `y` cannot overflow the same limit in turn: `items` is a `u32`, so
        // `groups` is at most 2^26, and dividing that by a limit of 65535
        // leaves at most 1024 rows.
        let y = groups.div_ceil(x);
        Self {
            x,
            y,
            span: x.saturating_mul(COUNT_WORKGROUP_SIZE),
        }
    }
}

#[cfg(test)]
pub(super) fn map_buffer_sync(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
    byte_len: u64,
    label: &str,
) -> Result<Vec<u32>, String> {
    let slice = buffer.slice(..byte_len);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .map_err(|err| format!("{label} readback poll failed: {err}"))?;
    rx.recv()
        .map_err(|_| format!("{label} readback callback failed"))?
        .map_err(|err| format!("{label} readback failed: {err}"))?;

    let mapped = slice.get_mapped_range();
    let values: Vec<u32> = bytemuck::cast_slice::<u8, u32>(&mapped).to_vec();
    drop(mapped);
    buffer.unmap();
    Ok(values)
}

pub(super) fn create_dummy_texture(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("augur_preview_dummy"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

pub(super) fn create_source_texture(
    device: &wgpu::Device,
    size: [usize; 2],
    format: wgpu::TextureFormat,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size[0].max(1) as u32,
            height: size[1].max(1) as u32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

pub(super) fn create_lut_texture(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::Texture {
    let mut bytes = Vec::with_capacity(256 * Colormap::ALL.len() * 4);
    for colormap in Colormap::ALL {
        for color in colormap.table() {
            bytes.extend_from_slice(&color.to_array());
        }
    }

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("augur_preview_lut"),
        size: wgpu::Extent3d {
            width: 256,
            height: Colormap::ALL.len() as u32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    write_texture(queue, &texture, [256, Colormap::ALL.len()], &bytes, 4);
    texture
}

pub(super) fn write_texture(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    size: [usize; 2],
    bytes: &[u8],
    bytes_per_pixel: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size[0].max(1) as u32 * bytes_per_pixel),
            rows_per_image: Some(size[1].max(1) as u32),
        },
        wgpu::Extent3d {
            width: size[0].max(1) as u32,
            height: size[1].max(1) as u32,
            depth_or_array_layers: 1,
        },
    );
}

/// Lets one test at a time use the graphics driver. The software driver of
/// Windows crashed when several tests set up a device at once, which the app
/// never does.
#[cfg(test)]
pub(crate) fn gpu_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
pub(crate) struct TestGpu {
    state: egui_wgpu::RenderState,
    // Below `state`, so the device is gone when the next test starts.
    _turn: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl std::ops::Deref for TestGpu {
    type Target = egui_wgpu::RenderState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

#[cfg(test)]
pub(crate) fn test_render_state() -> Option<TestGpu> {
    let turn = gpu_turn();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    let features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: features,
        ..Default::default()
    }))
    .ok()?;
    eprintln!(
        "GPU test adapter: {} ({:?}); timestamps={}",
        adapter.get_info().name,
        adapter.get_info().backend,
        features.contains(wgpu::Features::TIMESTAMP_QUERY)
    );
    let target_format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let renderer = egui_wgpu::Renderer::new(&device, target_format, Default::default());
    let state = egui_wgpu::RenderState {
        adapter,
        available_adapters: Vec::new(),
        device,
        queue,
        target_format,
        renderer: std::sync::Arc::new(egui::epaint::mutex::RwLock::new(renderer)),
        surface_config: egui_wgpu::WgpuConfiguration::default().surface,
    };
    Some(TestGpu { state, _turn: turn })
}
