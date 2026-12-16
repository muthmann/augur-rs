struct TimeSurfaceRenderUniforms {
    width: u32,
    height: u32,
    colormap_row: u32,
    _pad0: u32,
    display_min: f32,
    inverse_range: f32,
    gamma: f32,
    time_surface_tau_us: f32,
    frame_end_tick: u32,
    tick_period_us: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0)
var<uniform> uniforms: TimeSurfaceRenderUniforms;
@group(0) @binding(1)
var<storage, read> tick_buf: array<u32>;
@group(0) @binding(2)
var lut_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(2.0, 0.0),
    );
    var out: VsOut;
    out.position = vec4<f32>(positions[vertex_index], 0.0, 1.0);
    out.uv = uvs[vertex_index];
    return out;
}

fn clamp_coord(uv: vec2<f32>) -> vec2<u32> {
    let width = max(uniforms.width, 1u);
    let height = max(uniforms.height, 1u);
    let x = min(u32(floor(clamp(uv.x, 0.0, 0.999999) * f32(width))), width - 1u);
    let y = min(u32(floor(clamp(uv.y, 0.0, 0.999999) * f32(height))), height - 1u);
    return vec2<u32>(x, y);
}

fn normalize_value(value: u32) -> f32 {
    let normalized = clamp(
        (f32(value) - uniforms.display_min) * uniforms.inverse_range,
        0.0,
        1.0,
    );
    return pow(normalized, uniforms.gamma);
}

fn lut_color(row: u32, t: f32) -> vec3<f32> {
    let idx = min(u32(round(clamp(t, 0.0, 1.0) * 255.0)), 255u);
    return textureLoad(lut_tex, vec2<i32>(i32(idx), i32(row)), 0).rgb;
}

fn pixel_index(x: u32, y: u32, width: u32) -> u32 {
    return y * width + x;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let coord = clamp_coord(in.uv);
    let index = pixel_index(coord.x, coord.y, uniforms.width);
    let last_tick = tick_buf[index];
    var value = 0u;
    if last_tick > 0u {
        let dt_ticks = uniforms.frame_end_tick - last_tick;
        let dt_us = f32(dt_ticks) * f32(uniforms.tick_period_us);
        let decay = exp(-dt_us / max(uniforms.time_surface_tau_us, 1.0));
        value = u32(round(clamp(decay, 0.0, 1.0) * 255.0));
    }
    return vec4<f32>(lut_color(uniforms.colormap_row, normalize_value(value)), 1.0);
}
