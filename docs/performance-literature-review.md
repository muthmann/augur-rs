# Application efficiency: literature review and proposed work

> A record from October 2026. It describes the code before the nine proposals were implemented, and the capture buffers of
> that time. See [performance](./performance.md) for the present state.

Date: 2026-10-21. Code baseline: `142ccb3` (workspace version 2.2.0).

Implementation tracking, tests and before/after measurements are in
[performance results](./performance-results.md). The source observations and
smoke baselines below describe the pre-implementation code.

The first work should address repeated RAW decoding, small unbuffered file
reads, unbounded analysis backlog, and synchronous GPU histogram reads. These
have direct evidence in the current source. Cache 3D scene data and compare
event uploads with image uploads next. Larger file-backed replay changes need
more design work.

This is a targeted engineering review of research papers, format specifications,
and official library documentation. It covers throughput, response time, memory,
and energy use. It is not an exhaustive systematic review. Recommendations were
proposals; this review itself changed no runtime behavior.

## Existing work to retain

The application already uses bounded capture queues, reusable USB/preview
buffers, asynchronous USB transfers, separate camera control, worker-owned
plugins, segmented retained history, per-pass history materialization caching,
dataset generations, demand-gated viewer tools, and GPU preview rendering.
Paused replay already avoids a general continuous repaint loop. Hidden 3D panes
already skip scene construction, and point-history summaries use shared `Arc`
storage. These are not new recommendations.

See [performance safeguards](./features/performance-safeguards.md),
[GPU preview](./features/wgpu-preview-rendering.md), and
[analysis execution](./features/analysis-execution-model.md).

Keep camera capture independent of preview and analysis load. Bounded buffering
does not prove lossless camera delivery: a sustained writer deficit can exhaust
host buffers and overflow the device FIFO. Host stall counters cannot detect all
device-side loss. Preview sampling and display decimation must never become
silent recording or offline-analysis sampling.

## Priority and evidence

Priorities reflect code structure and likely scope of benefit, not measured
before/after gains. Effort is relative engineering scope, not a time estimate.

| Order | Proposal | Main benefit | Effort | Evidence |
| --- | --- | --- | --- | --- |
| 1 | Decode offline RAW input once in forward order | Full-file analysis throughput | Medium | Repeated prefix scans in source; local scaling probe |
| 2 | Buffer `.bin` and `.npy` record reads | File-open throughput | Small | One small `File::read_exact` per event |
| 3 | Bound pending analysis jobs and replaceable results | Memory and result age under overload | Medium | Unbounded channels; coalescing occurs after enqueue |
| 4 | Remove synchronous histogram readback from the GUI | GUI response time | Medium | Blocking GPU poll and channel receive |
| 5 | Select count-event or count-plane upload by measured cost | CPU/GPU work and upload volume | Medium | Both paths exist; event path is selected whenever available |
| 6 | Cache 3D scene data and GPU instances separately from the camera | CPU work and upload volume while inspecting | Medium | Rebuild/repack/upload on render |
| 7 | Read large decoded files through bounded file-backed caches | Peak memory and first usable frame | Large | Eager whole-file loading, including HDF5 |
| 8 | Borrow immutable retained-history segments during plugin calls | Repeated copy volume | Medium | Inline segments are cloned again per pass |
| 9 | Replace unnecessary polling with producer notifications | Idle energy and CPU wakeups | Small–medium | 2 ms preview timeout and 50 ms dataset refresh |

### 1. Decode offline RAW input once

The offline loop calls `fetch_half_open` for every window
([offline.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-runtime/src/offline.rs#L357)).
`RawReplayEventSource::fetch_range` opens the file, seeks to the payload start,
and constructs a new decoder each time
([replay.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-core/src/replay.rs#L141)).

For approximately uniform input with `N` events and `W` windows, the decoded
prefixes sum to about `N(W+1)/2`, plus block read granularity. Input work is
therefore approximately `O(NW)`. If event rate and window width stay fixed as
duration increases, this component can grow quadratically with duration. This
is a code-derived estimate, not a measured speedup.

Use one forward reader for monotonic offline windows. Keep decoded lookahead
for the next window. Target `O(N+W)` input traversal. Total analysis still pays
for pixel-plane work, plugin processing, and export. Add a sparse seek index
later for arbitrary range requests, as already anticipated by
[ADR 020](./adr/020-unified-upstream-event-source.md).

Prophesee documents timestamp-to-file-location indexing. EVT3 requires decoder
state, so an arbitrary byte offset alone is not a valid checkpoint. Preserve
coordinate state, timestamps and rollover epochs, trigger mapping, and partial
words. A checkpoint must restore sufficient state or start from a verified
resynchronization point.
Sources: [RAW indexing](https://docs.prophesee.ai/stable/data/file_formats/raw.html#event-stream-raw-index-file),
[EVT3 specification](https://docs.prophesee.ai/stable/data/encoding_formats/evt3.html).

Validation: compare exact event/trigger sequences and plugin exports against
the current reader. Include duplicate boundary timestamps, `[start,end)`
windows, trigger-only and empty windows, rollover, split words, permitted
trailing padding, nonzero start, configured end, and final partial windows.
Count decoded bytes as well as elapsed time.

### 2. Buffer binary record reads

Both `.bin` and `.npy` parsers use a plain `File` and read one record per event:
14 bytes for BIN and 16 bytes for NPY
([decoded_replay.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-core/src/decoded_replay.rs#L490),
[BIN loop](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-core/src/decoded_replay.rs#L544),
[NPY loop](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-core/src/decoded_replay.rs#L625)).
Test `BufReader` first. Reusable block parsing is a later option if needed.
Rust explicitly recommends buffering repeated small file reads.
[Source: BufReader](https://doc.rust-lang.org/std/io/struct.BufReader.html).

Validation: identical events, geometry, size checks, and malformed-input errors.
Measure cold/warm open time and underlying read calls while varying buffer
capacity. This change does not solve whole-file memory use.

### 3. Bound analysis backlog at enqueue time

Command, analysis-result, and control-result channels use `mpsc::channel`
([lib.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-runtime/src/lib.rs#L266)). Jobs own a `PreviewFrame`.
The worker merges pending jobs before the next analysis pass
([coalescing](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-runtime/src/lib.rs#L1960)), but queued frames can build
up while the current plugin call runs. Rust defines this channel as logically
unbounded.
[Source: channel contract](https://doc.rust-lang.org/std/sync/mpsc/fn.channel.html).

Use a bounded pending-frame slot with replacement before enqueue. Preserve the
existing merge of persistent updates. Keep ordered configuration, epoch changes,
reset, acknowledgements, and host requests on a reliable control path. Replace
stale display snapshots separately from messages that require delivery. Simply
blocking the GUI sender or a worker result sender can introduce new stalls.

The staged-service literature supports queue-specific admission control and
graceful reduction of optional work. Applying it here is an engineering
inference: the paper studies servers, not camera software. Reduce optional
preview/3D work under pressure; keep complete offline analysis and disk delivery
semantics.
[Source: Welsh and Culler, Adaptive Overload Control (2003)](https://www.usenix.org/legacy/event/usits03/tech/full_papers/welsh/welsh_html/usits.html).

Validation: inject a slow plugin and pause GUI result consumption. Measure
resident memory, pending frames, result age, and control latency. Check epoch
barriers, persistent update merging, receipts, and retained-history cursors.
A bounded queue cannot make an indefinitely blocked plugin responsive; that
requires a separate lifecycle/isolation design.

### 4. Avoid synchronous GUI histogram waits

Auto contrast requests a GPU histogram before checking the existing CPU count
histogram ([app.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/app.rs#L8275)). Histogram readback reaches
`map_buffer_sync`, which calls `device.poll(PollType::Wait { timeout: None })`
and `rx.recv()` ([preview_renderer.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/preview_renderer.rs#L2669)).
The synchronization can matter more than the small histogram payload.

For count modes, first test the existing CPU histogram after checking parity.
For GPU-owned time surfaces, use a bounded asynchronous readback ring and retain
the last completed result. Tag results with session, frame, geometry, mode, and
decay settings. Discard stale completions. A later option is to compute only the
required auto-contrast percentile on the GPU.
Sources: [wgpu 29 Device::poll](https://docs.rs/wgpu/29.0.4/wgpu/struct.Device.html#method.poll),
[Apple resource synchronization](https://developer.apple.com/documentation/metal/resource-synchronization).

Validation: histogram/auto-contrast on and off, sparse/dense input, and mode
changes with pending reads. Compare GUI p95/p99 and histogram age. Check count
saturation, masks, bounds, polarity, and signed counts: CPU planes use `u16`,
while GPU accumulation uses `u32`. Do not substitute histograms until their
meaning matches. Existing hover reads already use a CPU fallback to avoid a GPU
stall; that is not new work.

### 5. Choose count upload representation by measured cost

The renderer uses event accumulation whenever raw events are available
([selection](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/preview_renderer.rs#L1422)). It snapshots and packs
events ([packing](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/preview_renderer.rs#L1741)), although CPU count
planes already exist. The existing texture path uploads these planes
([texture path](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/preview_renderer.rs#L2402)).

With `E` events and `P` pixels, count-event upload uses `4E` bytes, intensity
upload uses `2P`, and polarity-plane upload uses `4P`. The byte-volume crossovers
are `E=P/2` and `E=P`. These are not runtime thresholds. At 1280×720 and 4.952
million events, these payloads are about 19.8 MB versus 1.84 MB for intensity.
Event snapshots, packing, clears, and atomic contention add work.

Benchmark both existing paths and select conservatively with hysteresis. Include
spatially concentrated events, not just uniform events. Keep time-surface state
continuity as a separate problem. The Roofline model motivates checking memory
traffic before adding compute parallelism; its original floating-point model
does not by itself predict this integer/atomic workload.
Sources: [Williams et al., Roofline (2008 report; 2009 article)](https://www2.eecs.berkeley.edu/Pubs/TechRpts/2008/EECS-2008-134.html),
[wgpu staging behavior](https://docs.rs/wgpu/29.0.4/wgpu/struct.Queue.html#method.write_buffer).

Validation: full GUI/GPU time, bytes uploaded, allocations, and output parity
over event density, concentration, image size, and modes. Preserve saturation
and filtering behavior when switching paths.

### 6. Retain unchanged 3D data on the GPU

Visible 3D scenes are rebuilt in the UI update
([app.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/app.rs#L11582)). The renderer repacks all visible
points and uploads instances on each render
([inspection_3d.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/inspection_3d.rs#L664)). Buffers and staging
vectors are already reused; avoiding unchanged work is the next step.

Separate scene-data generation, style/selection, camera uniforms, and target
size. Orbiting should normally update uniforms without re-uploading point
instances. An unchanged pane can retain its display texture. Invalidate data for
history/anchor, dataset generation, ROI, visibility, style, and selection.
At the current 24-byte stride, 100,000 instances occupy 2.4 MB per upload.
[Source: wgpu upload contract](https://docs.rs/wgpu/29.0.4/wgpu/struct.Queue.html#method.write_buffer).

Validation: paused replay at 12k and 100k points; idle, orbit, selection, ROI,
resize, and popup. Check no instance upload for camera-only changes and immediate
updates for data/style changes. Screen-space LOD, batch culling, and compute
rasterization are later options. Point-cloud research supports those techniques,
but its huge opaque clouds and hardware differ from the current translucent
sprites and linked selection.
[Source: Schütz, Kerbl and Wimmer (2022)](https://www.cg.tuwien.ac.at/research/publications/2022/SCHUETZ-2022-PCC/).

### 7. Make large decoded replay file-backed

Async opening protects the GUI thread but still loads the full dataset.
HDF5 first reads all `CD/events`, then constructs another event vector
([decoded_replay.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-core/src/decoded_replay.rs#L679)). Subsequent decoded
range requests already use binary search; replacing that search is not the
opportunity.

For large inputs, add a bounded chunk cache and file-backed event source.
Prophesee HDF5 supplies event indexes at 2,000 µs intervals and an index timestamp
offset. Use them to locate chunks, then trim exact boundaries. Respect compressed
chunk layout and size the cache to avoid repeated decompression. Keep the eager
path for small files when it performs better.
Sources: [HDF5 event format](https://docs.prophesee.ai/stable/data/file_formats/hdf5.html),
[HDF Group compressed-data guidance](https://support.hdfgroup.org/documentation/hdf5/latest/improve_compressed_perf.html).

Validation: peak RSS, first usable frame, sequential throughput, and seek p95.
Include absent indexes, nonzero offsets, ECF compression, eviction, cancellation,
and exact range equality. Async loading alone must not be reported as bounded
memory or faster parsing.

### 8. Avoid another copy of immutable plugin history

History already drains from the live ring into owned batches, so no capture ring
lock needs to span plugin execution. Runtime stores inline boxed segments
([lib.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-runtime/src/lib.rs#L635)) but clones them when materializing
a frame ([materialization](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-runtime/src/lib.rs#L686)). The cache shares
that copy across plugins within one pass, then starts again next pass.

Borrow stable inline segments through call-scoped FFI descriptors; keep copies
only where the backing source requires them. With `H` history bytes visited per
pass at rate `R`, removable clone traffic is approximately `H×R`. This depends
on actual plugin access, not just configured budget. Explicit ownership and
lifetimes are required. Arrow's C interface is a useful precedent; adopting
Arrow itself is unnecessary.
[Source: Arrow C Data Interface](https://arrow.apache.org/docs/format/CDataInterface.html).

Validation: copied bytes and allocations across sliding windows and multiple
plugins; eviction, reset, reload, and FFI lifetime checks. Do not hold a ring
mutex or pin capture storage during an arbitrary plugin call.

### 9. Reduce unnecessary wakeups

The preview receiver wakes on a 2 ms timeout to check stop
([pipeline.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-core/src/pipeline.rs#L2482)). The GUI also requests
50 ms updates when plugin datasets exist
([app.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-gui/src/app.rs#L12325)), even if their generations are stable.
These are up to roughly 500 and 20 scheduled checks per second respectively;
actual wakeups depend on traffic and scheduling.

Use explicit shutdown notification/channel disconnection for the preview
receiver, after checking all stop/error paths. Publish dataset-change
notifications from the worker and coalesce repaint requests. Retain deadlines
for actual control-plane work and a compatible fallback for polling providers.
Do not remove the 50 ms plugin service tick indiscriminately: it has a separate
camera-less control contract. Do not slow USB event servicing to save energy.
[Source: Apple, Minimize Timer Usage](https://developer.apple.com/library/archive/documentation/Performance/Conceptual/power_efficiency_guidelines_osx/Timers.html).

Validation: 60-second idle, dark-camera, and paused-replay runs with/without
datasets, followed by an injected update and shutdown. Measure wakeups, CPU/GPU
activity, energy impact, update age, and stop latency.

## Capture and later optimization work

Capture already has eight asynchronous 64 KiB transfers and a 256-buffer raw
pool. The 16 MiB pool represents about 84 ms at an illustrative 200 MB/s decimal
ingress rate; it cannot absorb a permanent disk deficit. Size queues from
measured burst/stall distributions and a memory budget. Measure writer p95/p99,
maximum pool starvation, queue occupancy, and sustained ingress under competing
I/O. Keep stop-drain and partial-transfer tests. libusb requires continued event
handling; increasing timeouts without servicing transfers is not a remedy.
[Source: libusb asynchronous I/O](https://libusb.sourceforge.io/api-1.0/libusb_io.html).

There is still a transport-to-pipeline copy
([async_stream.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-prophesee/src/async_stream.rs#L328)). Consider buffer
ownership transfer only if profiling proves it material. Protect immediate
re-arming and bounded storage. Likewise, profile before reducing statistics
mutex traffic, changing allocators, adding SIMD, or parallelizing plugins.

Headless accumulation also builds ON/OFF planes and histogram caches
([pipeline.rs](https://github.com/muthmann/augur-rs/blob/142ccb3877151a172979c2cec6a5efee599831d0/augur-core/src/pipeline.rs#L457)). A specialized accumulator
could omit GUI-only work, but plugins are still permitted to read the total
pixel plane. Preserve that contract and deterministic phase order.

Finally, A/B-test release profile options such as ThinLTO/codegen units after
the structural work. PGO requires representative capture, replay, sparse/dense,
and plugin workloads per shipped target. Neither flags nor PGO guarantee a gain;
retain portable release binaries and benchmark build cost as well.
Sources: [Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html),
[rustc PGO](https://doc.rust-lang.org/rustc/profile-guided-optimization.html).

The event-vision literature distinguishes per-event processing from batches and
frame representations. Use that distinction to choose efficient representations,
not to add research algorithms to `augur-core` or change recorded observations.
[Source: Gallego et al., Event-based Vision: A Survey, Section III](https://arxiv.org/html/1904.08405v3#S3).

## Measurement plan and checks completed

Add measurements where the current counters stop: `PreviewPerfStats` reports
last/mean/max, not p95/p99. Accepted-preview `Frame total` excludes later 3D/UI
work; upload submission time is not completed GPU time. Measure complete GUI
updates, frame age, optional GPU pass timestamps with asynchronous readback,
peak RSS, allocation/copy volume, and wakeups. Keep profiling instrumentation
out of the USB hot loop unless its overhead is measured.

GPU timestamp queries require adapter support. Use supported pass-boundary
queries; timestamps inside passes are unavailable on Apple GPUs.
[Source: wgpu 29 timestamp queries](https://docs.rs/wgpu/29.0.4/wgpu/struct.Features.html#associatedconstant.TIMESTAMP_QUERY).

Use fixed inputs and settings, release builds, the pinned toolchain, and separate
cold/warm trials. Vary event rate and spatial concentration, recording duration,
window size, 2D/3D layout, plugin type, and file format. Track no-plugin operation
as a baseline. Repeat independent runs and report uncertainty. Tail latency
matters for responsiveness and buffer exhaustion. The server literature informs
this measurement choice; it does not establish a camera loss probability.
Sources: [Kalibera and Jones, Rigorous Benchmarking (2013)](https://kar.kent.ac.uk/33611/),
[Dean and Barroso, The Tail at Scale (2013)](https://research.google/pubs/the-tail-at-scale/).

Checks on 2026-10-21: macOS 26.6.2, arm64, Cargo/Rust 1.95.0. All 15 existing
CPU preview benchmark cases completed using:

```sh
cargo bench -p augur-gui --bench preview_bench --locked --offline -- \
  --warm-up-time 0.2 --measurement-time 0.5 --sample-size 20 --noplot
cargo build -p augur-cli --release --locked --offline
```

Indicative 1280×720 estimates from this one short local run:

| Existing benchmark | Estimate across fixture densities |
| --- | --- |
| CPU `frame_to_color_image` | 0.651–0.682 ms |
| Uncached signed histogram | 0.772–0.778 ms |
| Reset time-surface preparation | 1.995–4.793 ms |
| Line profile | 0.00587–0.00591 ms |

These are smoke baselines, not application bottleneck measurements. The image
helper creates a fresh image/LUT cache each call; the production CPU renderer
retains its cache. Histogram fixtures omit upstream cached histograms, and the
time-surface benchmark resets state each iteration. They do not measure live
capture, GPU execution, 3D rendering, or a warm end-to-end GUI path.

A separate local CLI probe used one 800,066-byte RAW file with 100,000 events,
16×16 geometry, timestamps `0..99999` µs, and no plugins. Each case had one
warmup followed by three measured process runs. The median elapsed times were:

| Windows over the same file | Window width | Median elapsed |
| --- | --- | --- |
| 10 | 10,000 µs | 0.0155 s |
| 100 | 1,000 µs | 0.0605 s |
| 1,000 | 100 µs | 0.5132 s |

This confirms strong window-count sensitivity on a fixed input. It does not
isolate prefix scanning from per-window accumulation, startup, and export, and
is not a before/after speedup. Use byte-count instrumentation to isolate input
amplification in an implementation experiment.

To reproduce the fixture, write this exact ASCII header followed by four
little-endian `u16` words for each timestamp `t` in `range(100_000)`:

```text
% format EVT3;width=16;height=16
% geometry 16x16
% evt 3.0
% end
```

The words are `(0x8000 | (t >> 12), 0x6000 | (t & 0xfff), 0x0001, 0x2801)`.
Include a final newline in the header. SHA-256:
`402ad0db47c0dad98ce4c0ee8009f55c630be97fdb337e054446bcaacc24bc23`.
Set `acq_time_us` to each width in a TOML configuration and run
`augur analyze INPUT --config CONFIG --out NEW_OUTPUT --plugins-dir EMPTY_DIR`.
Use an empty plugin directory and a distinct output directory for each trial;
capture stdout instead of rendering every progress line in a terminal.

No camera capture test, GPU trace, energy measurement, cross-platform timing,
or optimized implementation was performed. All nine proposals were
implemented afterwards, see [performance results](./performance-results.md).
