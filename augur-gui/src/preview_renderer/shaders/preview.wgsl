struct PreviewUniforms {
    mode: u32,
    colormap_row: u32,
    width: u32,
    height: u32,
    display_min: f32,
    inverse_range: f32,
    gamma: f32,
    time_surface_tau_us: f32,
    time_surface_frame_end_tick: u32,
    time_surface_tick_us: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0)
var<uniform> uniforms: PreviewUniforms;
@group(0) @binding(1)
var intensity_tex: texture_2d<u32>;
@group(0) @binding(2)
var polarity_tex: texture_2d<u32>;
@group(0) @binding(3)
var timesurface_tex: texture_2d<u32>;
@group(0) @binding(4)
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

fn clamp_coord(uv: vec2<f32>) -> vec2<i32> {
    let width = max(uniforms.width, 1u);
    let height = max(uniforms.height, 1u);
    let x = min(u32(floor(clamp(uv.x, 0.0, 0.999999) * f32(width))), width - 1u);
    let y = min(u32(floor(clamp(uv.y, 0.0, 0.999999) * f32(height))), height - 1u);
    return vec2<i32>(i32(x), i32(y));
}

fn normalize_value(value: u32) -> f32 {
    let display_min = uniforms.display_min;
    let normalized = clamp((f32(value) - display_min) * uniforms.inverse_range, 0.0, 1.0);
    return pow(normalized, uniforms.gamma);
}

fn lut_color(row: u32, t: f32) -> vec3<f32> {
    let idx = min(u32(round(clamp(t, 0.0, 1.0) * 255.0)), 255u);
    return textureLoad(lut_tex, vec2<i32>(i32(idx), i32(row)), 0).rgb;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let coord = clamp_coord(in.uv);
    if uniforms.mode == 0u {
        let value = textureLoad(intensity_tex, coord, 0).r;
        return vec4<f32>(lut_color(uniforms.colormap_row, normalize_value(value)), 1.0);
    }
    if uniforms.mode == 1u {
        let counts = textureLoad(polarity_tex, coord, 0).rg;
        let on = counts.r;
        let off = counts.g;
        let total = min(on + off, 65535u);
        if total == 0u {
            return vec4<f32>(0.0, 0.0, 0.0, 1.0);
        }
        let brightness = normalize_value(total);
        let polarity_on = vec3<f32>(0.9098, 0.2431, 0.6902);
        let polarity_off = vec3<f32>(0.0000, 0.7216, 0.8314);
        if on > off {
            return vec4<f32>(polarity_on * brightness, 1.0);
        }
        if off > on {
            return vec4<f32>(polarity_off * brightness, 1.0);
        }
        return vec4<f32>(((polarity_on + polarity_off) * 0.5) * brightness, 1.0);
    }
    if uniforms.mode == 2u {
        let counts = textureLoad(polarity_tex, coord, 0).rg;
        let on = counts.r;
        let off = counts.g;
        let total = min(on + off, 65535u);
        if total == 0u {
            return vec4<f32>(0.0, 0.0, 0.0, 1.0);
        }
        let magnitude = normalize_value(u32(abs(i32(on) - i32(off))));
        var signed_t = 0.5;
        if on > off {
            signed_t = 0.5 + 0.5 * magnitude;
        } else if off > on {
            signed_t = 0.5 - 0.5 * magnitude;
        }
        return vec4<f32>(lut_color(uniforms.colormap_row, signed_t), 1.0);
    }

    let last_tick = textureLoad(timesurface_tex, coord, 0).r;
    var decay_value = 0u;
    if last_tick > 0u {
        let dt_ticks = uniforms.time_surface_frame_end_tick - last_tick;
        let dt_us = f32(dt_ticks) * f32(uniforms.time_surface_tick_us);
        let decay = exp(-dt_us / max(uniforms.time_surface_tau_us, 1.0));
        decay_value = u32(round(clamp(decay, 0.0, 1.0) * 255.0));
    }
    return vec4<f32>(lut_color(uniforms.colormap_row, normalize_value(decay_value)), 1.0);
}
