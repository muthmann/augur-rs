use super::{
    uniforms::{
        count_preview_uniforms, map_buffer_sync, pack_time_surface_event, preview_uniforms,
        storage_buffer_entry, storage_uniform_entry, time_surface_histogram_uniforms,
        CountPreviewUniforms, CountUploadSelector, DispatchGrid, HistogramTag,
    },
    COUNT_COMPUTE_SHADER, COUNT_RENDER_SHADER, COUNT_WORKGROUP_SIZE, MODE_INTENSITY,
    MODE_SIGNED_COUNT, PREVIEW_SHADER, TIME_SURFACE_COMPUTE_SHADER, TIME_SURFACE_HISTOGRAM_SHADER,
    TIME_SURFACE_RENDER_SHADER,
};
use crate::{
    colormap::Colormap,
    preview::{
        compute_frame_histogram, encode_time_surface_tick, with_prepared_preview_frame,
        CpuPreviewImageCache, PreparedPreviewFrame, PreviewDisplaySettings, PreviewMode,
        TIME_SURFACE_BINS, TIME_SURFACE_TICK_US,
    },
};
use augur_core::pipeline::{CdEvent, PreviewFrame, PREVIEW_HISTOGRAM_BINS};
use egui::Color32;
use egui_wgpu::wgpu;

/// The dispatch limit every desktop backend reports, and wgpu's guaranteed
/// floor. Hard-coded here so the expectations below are readable.
const LIMIT: u32 = 65_535;

/// The crash, as a number. 4_952_000 events at a 64-wide workgroup is
/// 77_375 workgroups — past the limit, and fatal as a validation panic
/// rather than an error.
#[test]
fn the_dispatch_that_killed_a_protocol_run_now_fits() {
    let items = 4_952_000u32;
    let flat = items.div_ceil(COUNT_WORKGROUP_SIZE);
    assert!(
        flat > LIMIT,
        "the regression case no longer overflows: {flat}"
    );

    let grid = DispatchGrid::for_items(items, LIMIT);
    assert!(grid.x <= LIMIT && grid.y <= LIMIT, "{grid:?}");
    assert!(grid.y > 1, "the grid did not grow into y: {grid:?}");
    // Every item is still covered — this fix must not silently drop events.
    assert!(
        u64::from(grid.x) * u64::from(grid.y) * u64::from(COUNT_WORKGROUP_SIZE) >= u64::from(items),
        "{grid:?} does not cover {items} items"
    );
}

/// The shader recovers `i` from `gid.x + gid.y * span`. If `span` and the
/// grid ever disagree, the preview silently reads the wrong events — so the
/// mapping is checked here rather than trusted.
#[test]
fn the_grid_and_its_span_address_every_item_exactly_once() {
    for items in [1u32, 63, 64, 65, 4096, 4_194_240, 4_194_241, 9_000_000] {
        let grid = DispatchGrid::for_items(items, LIMIT);
        assert_eq!(grid.span, grid.x * COUNT_WORKGROUP_SIZE, "items={items}");
        let mut highest = 0u64;
        for y in 0..u64::from(grid.y) {
            for x in 0..u64::from(grid.span) {
                highest = highest.max(x + y * u64::from(grid.span));
            }
        }
        assert!(
            highest + 1 >= u64::from(items),
            "items={items}: the grid reaches {highest}, short of {items}"
        );
    }
}

/// A single row stays one-dimensional, so the ordinary case is unchanged.
#[test]
fn a_small_dispatch_is_still_flat() {
    let grid = DispatchGrid::for_items(1_000, LIMIT);
    assert_eq!(grid.y, 1);
    assert_eq!(grid.x, 1_000u32.div_ceil(COUNT_WORKGROUP_SIZE));
}

/// A device to run the shaders on, or `None` where there is none. Callers
/// skip rather than fail: a machine without a GPU cannot answer the
/// question, which is different from answering it "no".
///
/// **`PRIMARY` only — deliberately not `all()`, which is what the renderer
/// itself asks for.** The GL backend is unusable from a test binary on a
/// headless runner: `wgpu-hal`'s EGL context does an `unwrap` inside
/// `make_current`, so a GL adapter panics somewhere in the middle of wgpu
/// rather than returning an error this code could skip on. Excluding it
/// means a runner with no Vulkan/Metal/DX12 adapter reports nothing at all
/// and the test skips cleanly, which is the honest outcome.
///
/// Coverage is not lost: `create_shader_module` runs naga's validation,
/// which is what these tests are checking and is backend-independent.
fn test_device() -> Option<(
    std::sync::MutexGuard<'static, ()>,
    wgpu::Device,
    wgpu::Queue,
)> {
    let turn = super::uniforms::gpu_turn();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
    Some((turn, device, queue))
}

/// The linearization, executed rather than argued about. A wrong
/// `gid.x + gid.y * span` would not crash — it would silently count the
/// wrong events, which is worse than the panic this change removes.
///
/// The grid is forced two-dimensional by handing `DispatchGrid` a limit of
/// one workgroup per dimension, so 200 events exercise exactly the shape
/// the bench reaches with five million.
#[test]
fn the_count_shader_reads_every_event_across_a_two_dimensional_grid() {
    let Some((_turn, device, queue)) = test_device() else {
        eprintln!("no wgpu device available — skipping");
        return;
    };

    const WIDTH: u32 = 8;
    const EVENTS: u32 = 200;
    // Pixel `p` receives every event whose index is `p mod 8`, and those
    // all share one polarity because the stride is even — so the expected
    // on/off split is exact rather than statistical.
    let packed: Vec<u32> = (0..EVENTS)
        .map(|i| {
            // Packed as the shader unpacks it: x in the low 16 bits, y in
            // the next 15 (always row 0 here), polarity in the top bit.
            let x = i % WIDTH;
            let polarity = i % 2;
            x | (polarity << 31)
        })
        .collect();

    let grid = DispatchGrid::for_items(EVENTS, 1);
    assert!(grid.y > 1, "the test did not force a 2D grid: {grid:?}");

    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("count_compute"),
        source: wgpu::ShaderSource::Wgsl(COUNT_COMPUTE_SHADER.into()),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            storage_uniform_entry(0, wgpu::ShaderStages::COMPUTE),
            storage_buffer_entry(1, wgpu::ShaderStages::COMPUTE, true),
            storage_buffer_entry(2, wgpu::ShaderStages::COMPUTE, false),
            storage_buffer_entry(3, wgpu::ShaderStages::COMPUTE, false),
            storage_buffer_entry(4, wgpu::ShaderStages::COMPUTE, false),
            storage_buffer_entry(5, wgpu::ShaderStages::COMPUTE, false),
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: Some(&pipeline_layout),
        module: &module,
        entry_point: Some("cs_accumulate"),
        compilation_options: Default::default(),
        cache: None,
    });

    let counts_bytes = (WIDTH as u64) * 4;
    let storage = |size: u64, label: &str| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    };
    let events_buffer = storage((packed.len() * 4) as u64, "events");
    let total = storage(counts_bytes, "total");
    let on = storage(counts_bytes, "on");
    let off = storage(counts_bytes, "off");
    let histogram = storage((PREVIEW_HISTOGRAM_BINS * 4) as u64, "histogram");
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("uniforms"),
        size: std::mem::size_of::<CountPreviewUniforms>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: counts_bytes,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    queue.write_buffer(&events_buffer, 0, bytemuck::cast_slice(&packed));
    queue.write_buffer(
        &uniform,
        0,
        bytemuck::bytes_of(&count_preview_uniforms(
            PreviewMode::Intensity(Colormap::Green),
            [WIDTH as usize, 1],
            PreviewDisplaySettings::default(),
            EVENTS as usize,
            grid.span,
        )),
    );

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: events_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: total.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: on.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: off.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: histogram.as_entire_binding(),
            },
        ],
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.clear_buffer(&total, 0, None);
    encoder.clear_buffer(&on, 0, None);
    encoder.clear_buffer(&off, 0, None);
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(grid.x, grid.y, 1);
    }
    encoder.copy_buffer_to_buffer(&total, 0, &readback, 0, counts_bytes);
    queue.submit(Some(encoder.finish()));

    let totals = map_buffer_sync(&device, &readback, counts_bytes, "total").expect("readback");
    assert_eq!(
        totals.iter().sum::<u32>(),
        EVENTS,
        "events were lost or double-counted: {totals:?}"
    );
    assert!(
        totals.iter().all(|count| *count == EVENTS / WIDTH),
        "events were not spread as written: {totals:?}"
    );
}

/// WGSL is compiled by the driver at pipeline creation, so a mistake in a
/// shader is a *runtime* fault on the bench, not a build error here. These
/// are the edits this change made, so they are validated against a real
/// device — skipped, not failed, where no adapter exists.
#[test]
fn every_shader_still_compiles_on_a_real_device() {
    let Some((_turn, device, _queue)) = test_device() else {
        eprintln!("no wgpu device available — skipping shader validation");
        return;
    };

    for (label, source) in [
        ("preview", PREVIEW_SHADER),
        ("count_compute", COUNT_COMPUTE_SHADER),
        ("count_render", COUNT_RENDER_SHADER),
        ("time_surface_compute", TIME_SURFACE_COMPUTE_SHADER),
        ("time_surface_render", TIME_SURFACE_RENDER_SHADER),
        ("time_surface_histogram", TIME_SURFACE_HISTOGRAM_SHADER),
    ] {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        if let Some(error) = pollster::block_on(scope.pop()) {
            panic!("{label} shader failed validation: {error}");
        }
    }
}

fn frame() -> PreviewFrame {
    PreviewFrame {
        produced_at: std::time::Instant::now(),
        width: 2,
        height: 1,
        pixels: vec![4, 6],
        pixels_on: vec![3, 2],
        pixels_off: vec![1, 4],
        cached_total_histogram: Vec::new(),
        cached_signed_histogram: Vec::new(),
        on_count: 5,
        off_count: 5,
        events: None,
        event_range: None,
        event_source: None,
        external_triggers: Vec::new(),
        window_start_us: 0,
        window_end_us: 1,
    }
}

fn normalize_value(value: u16, settings: PreviewDisplaySettings) -> f32 {
    let display_min = settings
        .display_min
        .min(settings.display_max.saturating_sub(1));
    let display_max = settings.display_max.max(display_min.saturating_add(1));
    let range = f32::from(display_max.saturating_sub(display_min).max(1));
    let normalized = (f32::from(value.saturating_sub(display_min)) / range).clamp(0.0, 1.0);
    normalized.powf(settings.gamma.max(0.01))
}

fn lut_color(colormap: Colormap, value: f32) -> Color32 {
    colormap.table()[(value * 255.0).round().clamp(0.0, 255.0) as usize]
}

fn shader_reference_pixel(
    prepared: PreparedPreviewFrame<'_>,
    mode: PreviewMode,
    settings: PreviewDisplaySettings,
    index: usize,
) -> Color32 {
    match (prepared, mode) {
        (PreparedPreviewFrame::IntensityR16 { values, .. }, PreviewMode::Intensity(colormap)) => {
            lut_color(colormap, normalize_value(values[index], settings))
        }
        (PreparedPreviewFrame::PolarityRg16 { on, off, total, .. }, PreviewMode::RedBlue) => {
            let total = total[index];
            if total == 0 {
                Color32::BLACK
            } else {
                let brightness = (normalize_value(total, settings) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let scale = |c: u8| {
                    ((c as f32) * (brightness as f32 / 255.0))
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                let mix = |a: [u8; 3], b: [u8; 3]| -> [u8; 3] {
                    [
                        ((a[0] as u16 + b[0] as u16) / 2) as u8,
                        ((a[1] as u16 + b[1] as u16) / 2) as u8,
                        ((a[2] as u16 + b[2] as u16) / 2) as u8,
                    ]
                };
                let on_tint = crate::theme::POLARITY_ON_RGB;
                let off_tint = crate::theme::POLARITY_OFF_RGB;
                match on[index].cmp(&off[index]) {
                    std::cmp::Ordering::Greater => {
                        Color32::from_rgb(scale(on_tint[0]), scale(on_tint[1]), scale(on_tint[2]))
                    }
                    std::cmp::Ordering::Less => Color32::from_rgb(
                        scale(off_tint[0]),
                        scale(off_tint[1]),
                        scale(off_tint[2]),
                    ),
                    std::cmp::Ordering::Equal => {
                        let m = mix(on_tint, off_tint);
                        Color32::from_rgb(scale(m[0]), scale(m[1]), scale(m[2]))
                    }
                }
            }
        }
        (PreparedPreviewFrame::PolarityRg16 { on, off, total, .. }, PreviewMode::SignedCount) => {
            if total[index] == 0 {
                Color32::BLACK
            } else {
                let diff = on[index].abs_diff(off[index]);
                let magnitude = normalize_value(diff, settings);
                let signed_t = match on[index].cmp(&off[index]) {
                    std::cmp::Ordering::Greater => 0.5 + 0.5 * magnitude,
                    std::cmp::Ordering::Less => 0.5 - 0.5 * magnitude,
                    std::cmp::Ordering::Equal => 0.5,
                };
                lut_color(Colormap::BlueWhiteRed, signed_t)
            }
        }
        _ => panic!("unexpected payload/mode combination"),
    }
}

#[test]
fn polarity_shader_literals_match_theme_constants() {
    // The WGSL fragment shaders hardcode the polarity tints as normalized
    // float literals. They must stay byte-identical to the CPU-path theme
    // constants, or the GPU and CPU previews would render different colours.
    fn wgsl_rgb(rgb: [u8; 3]) -> String {
        format!(
            "vec3<f32>({:.4}, {:.4}, {:.4})",
            f32::from(rgb[0]) / 255.0,
            f32::from(rgb[1]) / 255.0,
            f32::from(rgb[2]) / 255.0,
        )
    }
    let on = wgsl_rgb(crate::theme::POLARITY_ON_RGB);
    let off = wgsl_rgb(crate::theme::POLARITY_OFF_RGB);
    for shader in [super::PREVIEW_SHADER, super::COUNT_RENDER_SHADER] {
        assert!(
            shader.contains(&on),
            "shader missing polarity-on literal {on}"
        );
        assert!(
            shader.contains(&off),
            "shader missing polarity-off literal {off}"
        );
    }
}

#[test]
fn preview_uniforms_use_mode_specific_rows() {
    let intensity = preview_uniforms(
        PreviewMode::Intensity(Colormap::Green),
        [2, 1],
        PreviewDisplaySettings::default(),
        30_000,
    );
    assert_eq!(intensity.mode, MODE_INTENSITY);
    assert_eq!(intensity.colormap_row, Colormap::Green.index());

    let signed = preview_uniforms(
        PreviewMode::SignedCount,
        [2, 1],
        PreviewDisplaySettings::default(),
        30_000,
    );
    assert_eq!(signed.mode, MODE_SIGNED_COUNT);
    assert_eq!(signed.colormap_row, Colormap::BlueWhiteRed.index());
}

#[test]
fn pack_time_surface_event_encodes_sensor_coordinates_and_tick() {
    let event = CdEvent {
        x: 13,
        y: 29,
        timestamp: 12_345,
        polarity: true,
    };

    let packed = pack_time_surface_event(&event);
    assert_eq!(packed[0], u32::from(event.x) | (u32::from(event.y) << 16));
    assert_eq!(packed[1], encode_time_surface_tick(event.timestamp));
}

#[test]
fn time_surface_histogram_uniforms_encode_sampling_and_tau() {
    let uniforms = time_surface_histogram_uniforms([320, 240], 64_000, 30_000, 4, 1_024);

    assert_eq!(uniforms.width, 320);
    assert_eq!(uniforms.height, 240);
    assert_eq!(uniforms.histogram_bin_count, TIME_SURFACE_BINS as u32);
    assert_eq!(uniforms.sample_stride, 4);
    assert_eq!(uniforms.frame_end_tick, encode_time_surface_tick(64_000));
    assert_eq!(uniforms.tick_period_us, TIME_SURFACE_TICK_US as u32);
    assert_eq!(uniforms.time_surface_tau_us, 30_000.0);
}

#[test]
fn polarity_payload_packs_on_and_off_counts() {
    let frame = frame();
    let mut payload: Vec<[u16; 2]> = Vec::new();
    let mut size = [0, 0];
    with_prepared_preview_frame(&frame, PreviewMode::SignedCount, 30_000, |prepared| {
        if let crate::preview::PreparedPreviewFrame::PolarityRg16 {
            size: s, on, off, ..
        } = prepared
        {
            size = s;
            payload.resize(s[0] * s[1], [0, 0]);
            for ((packed, &on), &off) in payload.iter_mut().zip(on).zip(off) {
                *packed = [on, off];
            }
        }
    });

    assert_eq!(size, [2, 1]);
    assert_eq!(payload, vec![[3, 1], [2, 4]]);
}

#[test]
fn cpu_reference_image_matches_histogram_mode_expectations() {
    let frame = frame();
    let settings = PreviewDisplaySettings {
        display_min: 0,
        display_max: 6,
        gamma: 1.0,
    };
    let image = with_prepared_preview_frame(&frame, PreviewMode::SignedCount, 30_000, |prepared| {
        let mut cache = CpuPreviewImageCache::default();
        cache
            .render_prepared(prepared, settings, PreviewMode::SignedCount)
            .clone()
    });
    let histogram = compute_frame_histogram(&frame, PreviewMode::SignedCount, 30_000);

    assert_eq!(image.size, [2, 1]);
    assert_eq!(histogram, vec![0, 0, 2]);
}

#[test]
fn shader_reference_matches_cpu_reference_for_small_frame_modes() {
    let frame = frame();
    let settings = PreviewDisplaySettings {
        display_min: 0,
        display_max: 6,
        gamma: 1.0,
    };

    for mode in [
        PreviewMode::Intensity(Colormap::Green),
        PreviewMode::RedBlue,
        PreviewMode::SignedCount,
    ] {
        let cpu = with_prepared_preview_frame(&frame, mode, 30_000, |prepared| {
            let mut cache = CpuPreviewImageCache::default();
            cache.render_prepared(prepared, settings, mode).clone()
        });
        let reference = with_prepared_preview_frame(&frame, mode, 30_000, |prepared| {
            let size = prepared.size();
            (0..size[0] * size[1])
                .map(|index| shader_reference_pixel(prepared, mode, settings, index))
                .collect::<Vec<_>>()
        });

        assert_eq!(cpu.pixels, reference, "mode {mode:?}");
    }
}
#[test]
fn histogram_tags_reject_old_sessions_geometry_settings_and_future_frames() {
    let tag = HistogramTag {
        session: 1,
        width: 8,
        height: 4,
        start_us: 100,
        end_us: 200,
        tau_us: 30_000,
        request: crate::viewer_widget::PreviewHistogramRequest::Full,
    };
    assert!(tag.accepted_by(tag));
    for changed in [
        HistogramTag { session: 2, ..tag },
        HistogramTag { width: 9, ..tag },
        HistogramTag { height: 5, ..tag },
        HistogramTag {
            tau_us: 40_000,
            ..tag
        },
        HistogramTag {
            request: crate::viewer_widget::PreviewHistogramRequest::AutoContrast,
            ..tag
        },
        HistogramTag {
            start_us: 0,
            end_us: 199,
            ..tag
        },
        HistogramTag {
            start_us: 200_000,
            end_us: 200_100,
            ..tag
        },
    ] {
        assert!(!tag.accepted_by(changed), "{changed:?}");
    }
}

#[test]
fn upload_selector_uses_measured_cost_and_a_switching_margin() {
    let mut selector = CountUploadSelector::default();
    assert!(!selector.choose(20_000_000, 1_843_200));
    selector.record(false, 1000, std::time::Duration::from_micros(10));
    selector.record(true, 1000, std::time::Duration::from_micros(100));
    assert!(!selector.choose(1000, 1000));
    selector.nanos_per_byte = [Some(100.0), Some(10.0)];
    assert!(selector.choose(1000, 1000));
    selector.nanos_per_byte = [Some(9.0), Some(10.0)];
    assert!(
        selector.choose(1000, 1000),
        "10% noise must not change representation"
    );
    selector.nanos_per_byte = [Some(7.0), Some(10.0)];
    assert!(!selector.choose(1000, 1000));
}

fn count_fixture(width: u16, height: u16, count: usize, concentrated: bool) -> PreviewFrame {
    use augur_event_types::CompactEvent;
    let events: Vec<_> = (0..count)
        .map(|index| {
            CompactEvent::from(CdEvent {
                x: if concentrated {
                    0
                } else {
                    (index % usize::from(width)) as u16
                },
                y: if concentrated {
                    0
                } else {
                    ((index / usize::from(width)) % usize::from(height)) as u16
                },
                timestamp: index as u64 + 1,
                polarity: index % 3 != 0,
            })
        })
        .collect();
    augur_core::pipeline::accumulate_compact_frame(
        &events,
        &[],
        width,
        height,
        0,
        count as u64 + 1,
        true,
    )
}

fn read_preview_rgba(renderer: &super::WgpuPreviewRenderer) -> Vec<u8> {
    let [width, height] = renderer.size.unwrap();
    let stride = (width * 4).div_ceil(256) * 256;
    let readback = renderer.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("preview parity"),
        size: (stride * height) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = renderer
        .device()
        .create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        renderer.display_texture.as_ref().unwrap().as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride as u32),
                rows_per_image: Some(height as u32),
            },
        },
        wgpu::Extent3d {
            width: width as u32,
            height: height as u32,
            depth_or_array_layers: 1,
        },
    );
    renderer.queue().submit(Some(encoder.finish()));
    let words = map_buffer_sync(
        renderer.device(),
        &readback,
        (stride * height) as u64,
        "preview parity",
    )
    .unwrap();
    bytemuck::cast_slice::<u32, u8>(&words)
        .chunks(stride)
        .flat_map(|row| row[..width * 4].iter().copied())
        .collect()
}

#[test]
fn gpu_count_and_plane_paths_match_with_saturated_polarities_and_filtered_pixels() {
    let Some(state) = super::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut renderer =
        super::WgpuPreviewRenderer::new(state.clone(), egui::Context::default()).unwrap();
    // Both polarities exceed u16 independently; signed magnitude must be zero.
    let mut frame = count_fixture(8, 4, 240_000, true);
    // A masked pixel is absent from both the retained events and CPU planes.
    assert_eq!(frame.pixels[1], 0);
    assert_eq!(
        (frame.pixels_on[0], frame.pixels_off[0]),
        (u16::MAX, u16::MAX)
    );
    let settings = PreviewDisplaySettings {
        display_max: u16::MAX,
        ..Default::default()
    };
    let mut perf = crate::preview_perf::PreviewPerfStats::default();
    for mode in [
        PreviewMode::Intensity(Colormap::Grays),
        PreviewMode::RedBlue,
        PreviewMode::SignedCount,
    ] {
        renderer
            .render_count_accumulated(&frame, settings, mode, &mut perf)
            .unwrap();
        let event_image = read_preview_rgba(&renderer);
        with_prepared_preview_frame(&frame, mode, 30_000, |prepared| {
            let payload = renderer.pack_payload(prepared);
            renderer
                .render_packed_payload(payload, settings, mode, 30_000, &mut perf)
                .unwrap();
        });
        let plane_image = read_preview_rgba(&renderer);
        assert_eq!(event_image, plane_image, "{mode:?}");
        let histogram = renderer
            .compute_histogram(
                &frame,
                mode,
                30_000,
                crate::viewer_widget::PreviewHistogramRequest::Full,
            )
            .unwrap()
            .unwrap();
        assert_eq!(histogram, compute_frame_histogram(&frame, mode, 30_000));
        assert_eq!(histogram.iter().sum::<u64>(), 32);
    }
    // Coordinates outside the image are ignored by GPU accumulation.
    frame.events.as_mut().unwrap().push(CdEvent {
        x: 90,
        y: 90,
        timestamp: 1,
        polarity: true,
    });
    frame.window_end_us += 1;
    renderer
        .render_count_accumulated(&frame, settings, PreviewMode::SignedCount, &mut perf)
        .unwrap();
    assert_eq!(read_preview_rgba(&renderer)[4..8], [0, 0, 0, 255]);
}

#[test]
fn gpu_time_histograms_are_async_bounded_and_drop_reset_and_decay_completions() {
    use crate::viewer_widget::PreviewHistogramRequest::Full;
    let Some(state) = super::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut renderer =
        super::WgpuPreviewRenderer::new(state.clone(), egui::Context::default()).unwrap();
    let frame = count_fixture(8, 4, 100, false);
    assert!(renderer
        .compute_histogram(&frame, PreviewMode::TimeSurface, 30_000, Full)
        .unwrap()
        .is_none());
    renderer
        .device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .unwrap();
    let histogram = renderer
        .compute_histogram(&frame, PreviewMode::TimeSurface, 30_000, Full)
        .unwrap()
        .unwrap();
    assert_eq!(histogram.iter().sum::<u64>(), 32);
    assert!(renderer
        .compute_histogram(&frame, PreviewMode::TimeSurface, 40_000, Full)
        .unwrap()
        .is_none());
    renderer.reset();
    renderer
        .device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .unwrap();
    assert!(renderer
        .compute_histogram(&frame, PreviewMode::TimeSurface, 40_000, Full)
        .unwrap()
        .is_none());
    assert_eq!(renderer.histogram_readbacks.len(), 3);
    for tau in 1..20 {
        let _ = renderer
            .compute_histogram(&frame, PreviewMode::TimeSurface, tau, Full)
            .unwrap();
        assert!(
            renderer
                .histogram_readbacks
                .iter()
                .filter(|slot| slot.pending.is_some())
                .count()
                <= 3
        );
    }
    // A mode change retires surface completions before count histograms
    // are used. Returning to the surface starts a fresh request context.
    renderer
        .device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .unwrap();
    let count_histogram = renderer
        .compute_histogram(&frame, PreviewMode::SignedCount, 30_000, Full)
        .unwrap()
        .unwrap();
    assert_eq!(
        count_histogram,
        compute_frame_histogram(&frame, PreviewMode::SignedCount, 30_000)
    );
    assert!(renderer
        .compute_histogram(&frame, PreviewMode::TimeSurface, 30_000, Full)
        .unwrap()
        .is_none());
    let resized = count_fixture(16, 8, 200, false);
    assert!(renderer
        .compute_histogram(&resized, PreviewMode::TimeSurface, 30_000, Full)
        .unwrap()
        .is_none());
    renderer
        .device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .unwrap();
    let resized_histogram = renderer
        .compute_histogram(&resized, PreviewMode::TimeSurface, 30_000, Full)
        .unwrap()
        .unwrap();
    assert_eq!(resized_histogram.iter().sum::<u64>(), 128);
}

#[test]
fn switching_count_uploads_preserves_the_gpu_time_surface() {
    let Some(state) = super::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut renderer =
        super::WgpuPreviewRenderer::new(state.clone(), egui::Context::default()).unwrap();
    let frame = count_fixture(8, 4, 100, false);
    let mut perf = crate::preview_perf::PreviewPerfStats::default();
    renderer
        .render_time_surface_accumulated(&frame, Default::default(), 30_000, &mut perf)
        .unwrap();
    let surface = read_preview_rgba(&renderer);
    assert!(surface.chunks_exact(4).any(|pixel| pixel[0] > 0));
    let surface_key = renderer.time_surface_accumulation_key;
    renderer
        .render_count_accumulated(
            &frame,
            Default::default(),
            PreviewMode::SignedCount,
            &mut perf,
        )
        .unwrap();
    with_prepared_preview_frame(&frame, PreviewMode::SignedCount, 30_000, |prepared| {
        let payload = renderer.pack_payload(prepared);
        renderer
            .render_packed_payload(
                payload,
                Default::default(),
                PreviewMode::SignedCount,
                30_000,
                &mut perf,
            )
            .unwrap();
    });
    assert_eq!(renderer.time_surface_accumulation_key, surface_key);
    let mut next = count_fixture(8, 4, 0, false);
    next.window_start_us = frame.window_end_us;
    next.window_end_us = frame.window_end_us + 1;
    renderer
        .render_time_surface_accumulated(&next, Default::default(), 30_000, &mut perf)
        .unwrap();
    assert_eq!(read_preview_rgba(&renderer), surface);
}

#[test]
fn optional_gpu_timestamps_complete_without_a_gui_wait() {
    let Some(state) = super::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut renderer =
        super::WgpuPreviewRenderer::new(state.clone(), egui::Context::default()).unwrap();
    let supported = renderer.gpu_timer.lock().unwrap().is_some();
    renderer.gpu_timing_enabled = true;
    let frame = count_fixture(8, 4, 20, false);
    let mut perf = crate::preview_perf::PreviewPerfStats::default();
    renderer
        .render_count_accumulated(
            &frame,
            Default::default(),
            PreviewMode::Intensity(Colormap::Grays),
            &mut perf,
        )
        .unwrap();
    renderer
        .device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .unwrap();
    if let Some(timer) = renderer.gpu_timer.lock().unwrap().as_mut() {
        let samples = timer.collect();
        assert_eq!(samples.len(), 1);
        assert!(samples[0].as_nanos() > 0);
    } else {
        assert!(!supported);
        eprintln!("TIMESTAMP_QUERY unsupported");
    };
}

#[test]
#[ignore = "release CPU+GPU comparison; run explicitly with --release --ignored --nocapture"]
fn count_upload_performance_comparison() {
    let Some(state) = super::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut renderer =
        super::WgpuPreviewRenderer::new(state.clone(), egui::Context::default()).unwrap();
    let mode = PreviewMode::Intensity(Colormap::Grays);
    let mut perf = crate::preview_perf::PreviewPerfStats::default();
    for (label, count, concentrated) in [
        ("sparse", 1000, false),
        ("dense", 1_000_000, false),
        ("concentrated", 1_000_000, true),
    ] {
        let mut frame = count_fixture(1280, 720, count, concentrated);
        for events in [true, false] {
            let mut elapsed = Vec::new();
            for iteration in 0..18 {
                frame.window_end_us += 1;
                let started = std::time::Instant::now();
                if events {
                    renderer
                        .render_count_accumulated(&frame, Default::default(), mode, &mut perf)
                        .unwrap();
                } else {
                    with_prepared_preview_frame(&frame, mode, 30_000, |prepared| {
                        let payload = renderer.pack_payload(prepared);
                        renderer
                            .render_packed_payload(
                                payload,
                                Default::default(),
                                mode,
                                30_000,
                                &mut perf,
                            )
                            .unwrap();
                    });
                }
                renderer
                    .device()
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    })
                    .unwrap();
                if iteration >= 3 {
                    elapsed.push(started.elapsed().as_secs_f64() * 1000.0);
                }
            }
            elapsed.sort_by(f64::total_cmp);
            eprintln!(
                "COUNT {label} events={events} median_ms={:.6} p95_ms={:.6} bytes={}",
                elapsed[elapsed.len() / 2],
                elapsed[elapsed.len() - 1],
                if events { count * 4 } else { 1280 * 720 * 2 }
            );
        }
    }
}
#[test]
#[ignore = "release histogram request latency comparison; requires a GPU adapter"]
fn histogram_readback_performance_comparison() {
    use crate::viewer_widget::PreviewHistogramRequest::Full;
    use std::time::Instant;
    let Some(state) = super::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut renderer =
        super::WgpuPreviewRenderer::new(state.clone(), egui::Context::default()).unwrap();
    let module = renderer
        .device()
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reference count histogram"),
            source: wgpu::ShaderSource::Wgsl(super::COUNT_COMPUTE_SHADER.into()),
        });
    let layout = renderer
        .device()
        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&renderer.count_compute_bind_group_layout)],
            immediate_size: 0,
        });
    let pipeline = renderer
        .device()
        .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: Some(&layout),
            module: &module,
            entry_point: Some("cs_histogram"),
            compilation_options: Default::default(),
            cache: None,
        });
    let bytes = (PREVIEW_HISTOGRAM_BINS * 4) as u64;
    let readback = renderer.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mode = PreviewMode::Intensity(Colormap::Grays);
    for (label, count) in [("sparse", 1000), ("dense", 1_000_000)] {
        let frame = count_fixture(1280, 720, count, false);
        renderer.ensure_count_accumulation(&frame, mode).unwrap();
        renderer
            .device()
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        for synchronous in [true, false] {
            let mut elapsed = Vec::new();
            for iteration in 0..23 {
                let started = Instant::now();
                let mut histogram = if synchronous {
                    let grid = renderer.dispatch_grid(1280 * 720);
                    renderer.queue().write_buffer(
                        &renderer.count_uniform_buffer,
                        0,
                        bytemuck::bytes_of(&count_preview_uniforms(
                            mode,
                            [1280, 720],
                            Default::default(),
                            count,
                            grid.span,
                        )),
                    );
                    let mut encoder = renderer
                        .device()
                        .create_command_encoder(&Default::default());
                    encoder.clear_buffer(&renderer.count_histogram_buffer, 0, None);
                    {
                        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                            label: None,
                            timestamp_writes: None,
                        });
                        pass.set_pipeline(&pipeline);
                        pass.set_bind_group(
                            0,
                            renderer.count_compute_bind_group.as_ref().unwrap(),
                            &[],
                        );
                        pass.dispatch_workgroups(grid.x, grid.y, 1);
                    }
                    encoder.copy_buffer_to_buffer(
                        &renderer.count_histogram_buffer,
                        0,
                        &readback,
                        0,
                        bytes,
                    );
                    renderer.queue().submit(Some(encoder.finish()));
                    map_buffer_sync(renderer.device(), &readback, bytes, "reference histogram")
                        .unwrap()
                        .into_iter()
                        .map(u64::from)
                        .collect::<Vec<_>>()
                } else {
                    renderer
                        .compute_histogram(&frame, mode, 30_000, Full)
                        .unwrap()
                        .unwrap()
                };
                histogram.truncate(
                    histogram
                        .iter()
                        .rposition(|&count| count != 0)
                        .map_or(1, |index| index + 1),
                );
                if iteration >= 3 {
                    elapsed.push(started.elapsed().as_secs_f64() * 1000.0);
                }
                assert_eq!(histogram.iter().sum::<u64>(), 1280 * 720);
                assert_eq!(histogram, compute_frame_histogram(&frame, mode, 30_000));
            }
            elapsed.sort_by(f64::total_cmp);
            eprintln!("HIST count={label} synchronous={synchronous} median_ms={:.6} p95_ms={:.6} p99_ms={:.6}", elapsed[10], elapsed[18], elapsed[19]);
        }
    }
    let mut frame = count_fixture(1280, 720, 100_000, false);
    for synchronous in [true, false] {
        let mut elapsed = Vec::new();
        let mut completion = Vec::new();
        for iteration in 0..23 {
            frame.window_end_us += 1;
            let started = Instant::now();
            renderer
                .compute_histogram(&frame, PreviewMode::TimeSurface, 30_000, Full)
                .unwrap();
            if synchronous {
                renderer
                    .device()
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    })
                    .unwrap();
                assert!(renderer
                    .compute_histogram(&frame, PreviewMode::TimeSurface, 30_000, Full)
                    .unwrap()
                    .is_some());
            }
            let call_ms = started.elapsed().as_secs_f64() * 1000.0;
            // Drain outside the measured GUI call on the asynchronous path.
            renderer
                .device()
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                })
                .unwrap();
            assert!(renderer
                .compute_histogram(&frame, PreviewMode::TimeSurface, 30_000, Full)
                .unwrap()
                .is_some());
            if iteration >= 3 {
                elapsed.push(call_ms);
                completion.push(started.elapsed().as_secs_f64() * 1000.0);
            }
        }
        elapsed.sort_by(f64::total_cmp);
        completion.sort_by(f64::total_cmp);
        eprintln!("HIST time_surface synchronous={synchronous} median_ms={:.6} p95_ms={:.6} p99_ms={:.6} completion_p95_ms={:.6}", elapsed[10], elapsed[18], elapsed[19], completion[18]);
    }
}
