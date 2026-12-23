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

// Layer colors arrive sRGB-encoded, but the render target is sRGB and encodes
// again on write. Without this the cloud washes out and no longer matches the
// layer swatches.
fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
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
    out.color = vec4<f32>(srgb_to_linear(vertex.color.rgb), vertex.color.a);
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
