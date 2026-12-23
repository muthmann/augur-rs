# WGPU Preview Rendering

## Summary

GPU-accelerated preview rendering for `augur-gui`.

- add preview-stage timing so the GUI can report an end-to-end accepted-frame total plus dequeue,
  analysis, histogram, line-profile, CPU-fallback render, texture stage/submit, and
  external-bridge costs
- refactor preview preparation around renderer-ready payloads instead of a mandatory CPU-colored
  `ColorImage`
- add dual-backend startup with `AUGUR_RENDERER=glow|wgpu|auto`
- prefer `wgpu` in `auto`, retry `glow` automatically on startup failure, and keep CPU preview
  fallback available even inside a successful `wgpu` app session
- move analysis overlay composition out of the preview image and into the shared viewer painter
- route both the embedded viewer and popup viewer through the same `PreviewRenderer` abstraction
- maintain cached total and signed histograms directly in the preview thread so the CPU fallback
  path does not rescan finished count frames
- select count-event accumulation or count-plane upload using measured CPU preparation/submission
  cost and conservative byte-volume priors, with a switching margin
- keep GPU-owned time-surface accumulation and decay, use bounded asynchronous histogram
  readback, and retain CPU hover and renderer fallbacks

Capture guarantees are unchanged: preview work remains lossy/latest-only, and the disk path does
not depend on GPU presentation.

## Runtime Behavior

- `AUGUR_RENDERER=auto` tries `wgpu` first, then retries `glow` if startup fails.
- `AUGUR_RENDERER=wgpu` forces the `eframe` WGPU backend.
- `AUGUR_RENDERER=glow` forces the legacy OpenGL backend.
- `wgpu` startup uses `Backends::PRIMARY | Backends::GL`, `HighPerformance`, and
  `desired_maximum_frame_latency = 1`.
- The `Settings -> Advanced` panel now reports:
  - requested renderer
  - active app renderer
  - active preview renderer
  - backend and adapter strings
  - rolling preview-stage timings with a `Reset timings` action
- The shared viewer stats line also reports preview-thread averages from `augur-core`:
  - decode
  - accumulation
  - raw-event copy
  - frame send
- WGPU count-mode previews (`Intensity`, `RedBlue`, `SignedCount`) now request raw preview events
  automatically so the renderer can accumulate those frames on the GPU.
- WGPU `TimeSurface` now keeps its per-pixel last-event ticks in persistent GPU storage and no
  longer uploads a full-frame CPU-owned tick texture on the happy path.
- The renderer/performance labels in that panel have hover descriptions so the benchmark stages can
  be interpreted in the same way as the main settings tooltips.
- `Frame total` is the primary glow-versus-wgpu comparison metric because it measures the accepted
  preview-frame hot path end to end after throttling has admitted a frame.
- `Texture stage/submit` is intentionally narrower: it measures CPU-side staging and render
  submission only, and does not wait for GPU completion.

## Preview Pipeline

- `augur-gui/src/preview.rs` now exposes `PreparedPreviewFrame` variants:
  - `IntensityR16`
  - `PolarityRg16`
  - `TimeSurfaceR8`
- `augur-core` preview frames now carry cached total and signed-count histograms, so the GUI can
  reuse incremental upstream histogram work instead of rescanning full pixel planes for the common
  intensity, red/blue, and signed-count modes.
- The CPU fallback renderer reuses a persistent `ColorImage` plus a cached brightness LUT, so the
  inner loop no longer recalculates `powf` per pixel or allocates a fresh staging image every
  frame.
- Time-surface state is stored as quantized timestamp ticks (`64 µs`), which lets the WGPU path
  keep a compact last-tick surface on the GPU instead of forcing the CPU to regenerate and upload
  a full-frame decay image or tick texture on every frame.
- Histogram recomputation is gated to the modes that actually need it:
  - auto-contrast
  - the histogram window being open
- Auto-contrast no longer forces full histogram materialization when the histogram window is
  closed; it can derive the display max directly from the cached histogram path.
- The time-surface histogram now reuses the cached histogram built during time-surface decay
  preparation instead of rescanning the prepared image values a second time.
- In the WGPU path, `TimeSurface` histogram requests and auto-contrast sampling run against the
  GPU-owned tick surface and only read back the small histogram buffer.
- Line-profile recomputation is gated to an active line plus either the line-profile window or the
  line tool itself.
- Analysis overlays are painted in `augur-gui/src/viewer_widget.rs`, which keeps the preview
  texture image-only and backend-neutral.

## WGPU Presentation

- `augur-gui/src/preview_renderer.rs` introduces a shared `PreviewRenderer` abstraction with:
  - `CpuPreviewRenderer`
  - `WgpuPreviewRenderer`
- The WGPU path uploads compact source textures and renders into one offscreen `RGBA8` display
  texture registered with egui.
- Phase-4 source formats are:
  - intensity: `R16Uint`
  - red/blue and signed count: `Rg16Uint`
  - time surface fallback texture: `R32Uint` timestamp ticks for the CPU compatibility path only
- A single fullscreen WGSL pipeline applies:
  - display min/max
  - gamma
  - LUT selection
  - mode-specific color mapping
- When the WGPU preview path is active for intensity, red/blue, or signed-count modes, the GUI now
  requests raw preview events and can accumulate the count preview on the GPU into storage buffers
  before shading the final display texture.
- Count-mode histograms use the existing CPU count planes and histogram caches. GPU shading
  clamps total, ON and OFF counts to the same `u16` range before signed differences, so the
  displayed saturation and histogram semantics agree across upload representations.
- `TimeSurface` now owns a persistent GPU last-tick buffer plus dedicated compute/render/histogram
  pipelines in the WGPU renderer:
  - raw preview events update the GPU tick surface with `atomicMax(last_tick, event_tick)`
  - the fullscreen render pass computes decay directly from that GPU tick surface
  - histogram and auto-contrast requests use GPU histogram compute, with a sampled path for
    auto-contrast and three asynchronous readback slots
  - completions carry session, geometry, frame, decay and request tags; stale results are discarded
  - a completion worker polls the GPU and requests repaint; the GUI only reads ready slots
  - hover readout uses the CPU fallback to avoid a synchronous GPU wait
- The CPU fallback path still materializes the grayscale decay image locally for `glow` and for
  runtime fallback when WGPU initialization or rendering fails.
- Preview tools still read from `PreviewFrame`; the GPU count-accumulation path is additive and
  does not remove the CPU frame planes or introduce full-frame GPU readback.

## Benchmarking

Run CPU-side preview microbenchmarks with:

```bash
cargo bench -p augur-gui --bench preview_bench -- --warm-up-time 0.1 --measurement-time 0.1
```

These fixtures are deterministic synthetic frames, not live camera captures. They are useful for tracking CPU-side regressions in preview preparation and fallback rendering, but they are not a valid glow-versus-wgpu renderer comparison by themselves.

For a renderer A/B comparison, use the same replay or live workload in `--release`, keep preview mode, zoom, window size, and preview cadence fixed, and hit `Reset timings`. Compare complete `GUI update` p95/p99 as well as accepted-preview `Frame total`; the latter excludes later panels and 3D work. `Frame input age` measures producer publication to GUI acceptance. GPU render-pass timestamps are an optional diagnostics checkbox, off by default, and require adapter support. They measure pass completion rather than CPU queue-submission time. See [measured results](../performance-results.md) for release-test comparisons and limits.

## Verification

```bash
cargo fmt --all
cargo check -p augur-core
cargo check -p augur-gui
cargo test -p augur-gui
cargo test -p augur-core
cargo clippy -p augur-gui --all-targets -- -D warnings
cargo bench -p augur-gui --bench preview_bench -- --warm-up-time 0.1 --measurement-time 0.1
```

## Notes

- `augur-core` keeps CPU frame planes and cached histograms because viewer tools, plugins, and external bridges consume `PreviewFrame` on the CPU.
- `TimeSurface` is fully GPU-backed only when the WGPU renderer is active and raw preview events are available; the CPU fallback path remains intact for `glow` and runtime fallback.
- Host-view density/image renderers use their own CPU texture path.

## Dispatch sizing

Every compute pass here runs one invocation per item — one per event for the
accumulate passes, one per pixel for the histograms. A dispatch dimension is
capped at `max_compute_workgroups_per_dimension` (65535 on every desktop
backend), so at the 64-wide workgroup a flat `(n, 1, 1)` dispatch is only valid
up to 4 194 240 items, and exceeding it is a **panic**, not a recoverable error.

Dispatches are therefore laid out as a grid that fills `x` up to the device's
reported limit and then grows into `y`; the shaders recover the linear index as
`gid.x + gid.y * dispatch_width`, where `dispatch_width` is one grid row's worth
of invocations. A single-row dispatch has `gid.y == 0`, so the ordinary case is
byte-for-byte the old behaviour.

A recorded failure involved 4 952 000 events in one preview frame, enough to
exceed the flat dispatch limit and terminate the application during recording
([ADR 035](../adr/035-preview-dispatch-grid.md)).
