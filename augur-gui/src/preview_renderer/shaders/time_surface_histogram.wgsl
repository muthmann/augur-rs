struct TimeSurfaceHistogramUniforms {
    width: u32,
    height: u32,
    histogram_bin_count: u32,
    sample_stride: u32,
    frame_end_tick: u32,
    tick_period_us: u32,
    dispatch_width: u32,
    _pad1: u32,
    time_surface_tau_us: f32,
    _pad2: u32,
    _pad3: u32,
    _pad4: u32,
};

struct Values {
    data: array<u32>,
};

struct AtomicValues {
    data: array<atomic<u32>>,
};

@group(0) @binding(0)
var<uniform> uniforms: TimeSurfaceHistogramUniforms;
@group(0) @binding(1)
var<storage, read> tick_buf: Values;
@group(0) @binding(2)
var<storage, read_write> histogram_buf: AtomicValues;

fn decay_value(last_tick: u32) -> u32 {
    if last_tick == 0u {
        return 0u;
    }
    let dt_ticks = uniforms.frame_end_tick - last_tick;
    let dt_us = f32(dt_ticks) * f32(uniforms.tick_period_us);
    let decay = exp(-dt_us / max(uniforms.time_surface_tau_us, 1.0));
    return u32(round(clamp(decay, 0.0, 1.0) * 255.0));
}

@compute @workgroup_size(64)
fn cs_histogram(@builtin(global_invocation_id) gid: vec3<u32>) {
    let stride = max(uniforms.sample_stride, 1u);
    let index = (gid.x + gid.y * uniforms.dispatch_width) * stride;
    let pixel_count = uniforms.width * uniforms.height;
    if index >= pixel_count {
        return;
    }

    let bin_count = max(uniforms.histogram_bin_count, 1u);
    let bin = min(decay_value(tick_buf.data[index]), bin_count - 1u);
    atomicAdd(&histogram_buf.data[bin], 1u);
}
