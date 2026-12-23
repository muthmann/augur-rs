struct CountUniforms {
    mode: u32,
    colormap_row: u32,
    width: u32,
    height: u32,
    display_min: f32,
    inverse_range: f32,
    gamma: f32,
    event_count: u32,
    dispatch_width: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0)
var<uniform> uniforms: CountUniforms;
@group(0) @binding(1)
var<storage, read> packed_events: array<u32>;
@group(0) @binding(2)
var<storage, read_write> total_counts: array<atomic<u32>>;
@group(0) @binding(3)
var<storage, read_write> on_counts: array<atomic<u32>>;
@group(0) @binding(4)
var<storage, read_write> off_counts: array<atomic<u32>>;
@group(0) @binding(5)
var<storage, read_write> histogram: array<atomic<u32>>;

fn packed_event_xy(event: u32) -> vec2<u32> {
    return vec2<u32>(event & 0xffffu, (event >> 16u) & 0x7fffu);
}

fn packed_event_polarity(event: u32) -> u32 {
    return (event >> 31u) & 1u;
}

fn pixel_index(x: u32, y: u32, width: u32) -> u32 {
    return y * width + x;
}

@compute @workgroup_size(64)
fn cs_accumulate(@builtin(global_invocation_id) gid: vec3<u32>) {
    // The grid is two-dimensional once one row of workgroups is not enough to
    // cover the events; `dispatch_width` is that row's length in invocations.
    // For a single-row dispatch `gid.y` is 0 and this is just `gid.x`.
    let event_index = gid.x + gid.y * uniforms.dispatch_width;
    if event_index >= uniforms.event_count {
        return;
    }

    let packed = packed_events[event_index];
    let xy = packed_event_xy(packed);
    if xy.x >= uniforms.width || xy.y >= uniforms.height {
        return;
    }

    let index = pixel_index(xy.x, xy.y, uniforms.width);
    atomicAdd(&total_counts[index], 1u);
    if packed_event_polarity(packed) == 1u {
        atomicAdd(&on_counts[index], 1u);
    } else {
        atomicAdd(&off_counts[index], 1u);
    }
}

@compute @workgroup_size(64)
fn cs_histogram(@builtin(global_invocation_id) gid: vec3<u32>) {
    let index = gid.x + gid.y * uniforms.dispatch_width;
    let pixel_count = uniforms.width * uniforms.height;
    if index >= pixel_count {
        return;
    }

    let total = atomicLoad(&total_counts[index]);
    var bin = min(total, 4095u);
    if uniforms.mode == 2u {
        let on = atomicLoad(&on_counts[index]);
        let off = atomicLoad(&off_counts[index]);
        bin = min(u32(abs(i32(on) - i32(off))), 4095u);
    }
    atomicAdd(&histogram[bin], 1u);
}
