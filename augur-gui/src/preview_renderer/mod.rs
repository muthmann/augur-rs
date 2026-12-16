use std::time::Instant;

use egui::{TextureHandle, TextureOptions};

use crate::{
    preview::{
        query_time_surface_value, with_prepared_preview_frame, CpuPreviewImageCache,
        PreviewDisplaySettings, PreviewMode,
    },
    preview_perf::PreviewPerfStats,
    viewer_widget::PreviewHistogramRequest,
};

#[cfg(test)]
mod tests;
mod uniforms;
mod wgpu_passes;
mod wgpu_renderer;

#[cfg(test)]
pub(crate) use uniforms::test_render_state;
pub use wgpu_renderer::WgpuPreviewRenderer;

pub(super) const MODE_INTENSITY: u32 = 0;
pub(super) const MODE_RED_BLUE: u32 = 1;
pub(super) const MODE_SIGNED_COUNT: u32 = 2;
pub(super) const MODE_TIME_SURFACE: u32 = 3;
pub(super) const COUNT_WORKGROUP_SIZE: u32 = 64;
pub(super) const TIME_SURFACE_AUTO_CONTRAST_TARGET_SAMPLES: usize = 65_536;

pub(super) fn uses_gpu_count_accumulation(mode: PreviewMode) -> bool {
    matches!(
        mode,
        PreviewMode::Intensity(_) | PreviewMode::RedBlue | PreviewMode::SignedCount
    )
}

pub(super) const PREVIEW_SHADER: &str = include_str!("shaders/preview.wgsl");
pub(super) const COUNT_COMPUTE_SHADER: &str = include_str!("shaders/count_compute.wgsl");
pub(super) const COUNT_RENDER_SHADER: &str = include_str!("shaders/count_render.wgsl");
pub(super) const TIME_SURFACE_COMPUTE_SHADER: &str =
    include_str!("shaders/time_surface_compute.wgsl");
pub(super) const TIME_SURFACE_RENDER_SHADER: &str =
    include_str!("shaders/time_surface_render.wgsl");
pub(super) const TIME_SURFACE_HISTOGRAM_SHADER: &str =
    include_str!("shaders/time_surface_histogram.wgsl");

#[derive(Clone)]
pub enum PreviewDisplayTexture {
    Managed(TextureHandle),
    Native {
        id: egui::TextureId,
        size: [usize; 2],
    },
}

impl PreviewDisplayTexture {
    pub fn paint_at(&self, ui: &mut egui::Ui, rect: egui::Rect, uv: egui::Rect) {
        match self {
            Self::Managed(handle) => {
                egui::Image::new(handle).uv(uv).paint_at(ui, rect);
            }
            Self::Native { id, size } => {
                egui::Image::new((*id, egui::vec2(size[0] as f32, size[1] as f32)))
                    .uv(uv)
                    .paint_at(ui, rect);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct PreviewRenderRequest<'a> {
    pub ctx: &'a egui::Context,
    pub frame: &'a augur_core::pipeline::PreviewFrame,
    pub settings: PreviewDisplaySettings,
    pub mode: PreviewMode,
    pub time_surface_tau_us: u64,
}

pub enum PreviewRenderer {
    Cpu(CpuPreviewRenderer),
    Wgpu(Box<WgpuPreviewRenderer>),
}

impl PreviewRenderer {
    pub fn new(cc: &eframe::CreationContext<'_>) -> (Self, Option<String>) {
        if let Some(render_state) = cc.wgpu_render_state.clone() {
            match WgpuPreviewRenderer::new(render_state, cc.egui_ctx.clone()) {
                Ok(renderer) => return (Self::Wgpu(Box::new(renderer)), None),
                Err(err) => {
                    return (
                        Self::Cpu(CpuPreviewRenderer::default()),
                        Some(format!("WGPU preview renderer disabled: {err}")),
                    );
                }
            }
        }

        (Self::Cpu(CpuPreviewRenderer::default()), None)
    }

    pub fn render(
        &mut self,
        request: PreviewRenderRequest<'_>,
        perf: &mut PreviewPerfStats,
    ) -> Result<PreviewDisplayTexture, String> {
        match self {
            Self::Cpu(renderer) => renderer.render(request, perf),
            Self::Wgpu(renderer) => renderer.render(request, perf),
        }
    }

    pub fn prefers_raw_events(&self, mode: PreviewMode) -> bool {
        matches!(self, Self::Wgpu(_)) && uses_gpu_count_accumulation(mode)
    }

    pub fn compute_histogram(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        mode: PreviewMode,
        time_surface_tau_us: u64,
        histogram_request: PreviewHistogramRequest,
    ) -> Result<Option<Vec<u64>>, String> {
        match self {
            Self::Cpu(_) => Ok(None),
            Self::Wgpu(renderer) => {
                renderer.compute_histogram(frame, mode, time_surface_tau_us, histogram_request)
            }
        }
    }

    pub fn set_gpu_timing_enabled(&mut self, enabled: bool) {
        if let Self::Wgpu(renderer) = self {
            renderer.gpu_timing_enabled = enabled;
        }
    }

    pub fn gpu_timing_supported(&self) -> bool {
        matches!(self, Self::Wgpu(renderer) if renderer.gpu_timer.lock().unwrap().is_some())
    }

    pub fn collect_gpu_perf(&self, perf: &mut PreviewPerfStats) {
        if let Self::Wgpu(renderer) = self {
            if let Some(timer) = renderer.gpu_timer.lock().unwrap().as_mut() {
                for elapsed in timer.collect() {
                    perf.record_gpu_render_pass(elapsed);
                }
            }
        }
    }

    pub fn histogram_pending(&self) -> bool {
        matches!(self, Self::Wgpu(renderer) if renderer.histogram_readbacks.iter().any(|slot| slot.pending.is_some()))
    }

    pub fn query_time_surface_value(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        time_surface_tau_us: u64,
        index: usize,
    ) -> Option<u8> {
        match self {
            Self::Cpu(renderer) => {
                renderer.query_time_surface_value(frame, time_surface_tau_us, index)
            }
            Self::Wgpu(renderer) => {
                renderer.query_time_surface_value(frame, time_surface_tau_us, index)
            }
        }
    }

    pub fn reset(&mut self) {
        match self {
            Self::Cpu(renderer) => renderer.reset(),
            Self::Wgpu(renderer) => renderer.reset(),
        }
    }

    pub fn cpu_fallback() -> Self {
        Self::Cpu(CpuPreviewRenderer::default())
    }

    pub fn is_wgpu(&self) -> bool {
        matches!(self, Self::Wgpu(_))
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Cpu(_) => "cpu-fallback",
            Self::Wgpu(_) => "wgpu-preview",
        }
    }
}

#[derive(Default)]
pub struct CpuPreviewRenderer {
    texture: Option<TextureHandle>,
    cache: CpuPreviewImageCache,
}

impl CpuPreviewRenderer {
    fn render(
        &mut self,
        request: PreviewRenderRequest<'_>,
        perf: &mut PreviewPerfStats,
    ) -> Result<PreviewDisplayTexture, String> {
        let PreviewRenderRequest {
            ctx,
            frame,
            settings,
            mode,
            time_surface_tau_us,
        } = request;
        let render_started = Instant::now();
        let image = with_prepared_preview_frame(frame, mode, time_surface_tau_us, |prepared| {
            self.cache.render_prepared(prepared, settings, mode).clone()
        });
        perf.record_cpu_fallback_render(render_started.elapsed());

        let submit_started = Instant::now();
        if let Some(texture) = &mut self.texture {
            texture.set(image, TextureOptions::LINEAR);
        } else {
            self.texture = Some(ctx.load_texture("preview", image, TextureOptions::LINEAR));
        }
        perf.record_upload_submit(submit_started.elapsed());

        self.texture
            .as_ref()
            .cloned()
            .map(PreviewDisplayTexture::Managed)
            .ok_or_else(|| "preview texture upload failed".to_owned())
    }

    fn reset(&mut self) {
        self.texture = None;
        self.cache = CpuPreviewImageCache::default();
    }

    fn query_time_surface_value(
        &self,
        frame: &augur_core::pipeline::PreviewFrame,
        time_surface_tau_us: u64,
        index: usize,
    ) -> Option<u8> {
        query_time_surface_value(frame, time_surface_tau_us, index)
    }
}
