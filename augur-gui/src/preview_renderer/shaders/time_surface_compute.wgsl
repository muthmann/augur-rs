struct TimeSurfaceAccumulateUniforms {
    width: u32,
    height: u32,
    event_count: u32,
    dispatch_width: u32,
};

struct AtomicValues {
    data: array<atomic<u32>>,
};

@group(0) @binding(0)
var<uniform> uniforms: TimeSurfaceAccumulateUniforms;
@group(0) @binding(1)
var<storage, read> packed_events: array<u32>;
@group(0) @binding(2)
var<storage, read_write> tick_buf: AtomicValues;

@compute @workgroup_size(64)
fn cs_accumulate(@builtin(global_invocation_id) gid: vec3<u32>) {
    // See the count shader: `dispatch_width` is one grid row's worth of
    // invocations, and is 0-free even for a single-row dispatch.
    let event_index = gid.x + gid.y * uniforms.dispatch_width;
    if event_index >= uniforms.event_count {
        return;
    }

    let base = event_index * 2u;
    let packed_xy = packed_events[base];
    let tick = packed_events[base + 1u];
    let x = packed_xy & 0xffffu;
    let y = (packed_xy >> 16u) & 0xffffu;
    if x >= uniforms.width || y >= uniforms.height {
        return;
    }

    let pixel = y * uniforms.width + x;
    atomicMax(&tick_buf.data[pixel], tick);
}
