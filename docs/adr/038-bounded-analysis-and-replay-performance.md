# ADR 038: Bounded Analysis, Replay Storage, and Retained Rendering

Date: 2026-10-21

Status: Accepted

## Context

The [performance review](../performance-literature-review.md) found repeated
RAW prefix scans, small unbuffered reads, analysis queues that could retain
unlimited frames, blocking histogram readbacks, and repeated scene uploads.
Capture already has separate bounded recording and best-effort preview paths.

## Decision

- Offline RAW windows use one forward decoder, bounded block lookahead and
  exact half-open boundaries. Arbitrary RAW range requests retain the existing
  cold reader. A byte offset without decoder state is not a seek checkpoint.
- Small decoded files keep eager storage. Large files use a shared file-backed
  source, a bounded decoded-page cache and bounded sparse indexes. HDF5 reads
  use slices and native chunk alignment when chunks fit the cache. Range
  results belong to the caller and have a separate lifetime and memory cost.
- Live analysis admits one replaceable pending frame. Reliable ordered
  commands use a separate path. Unread display results are replaced; host
  commands and acknowledgements retain delivery semantics.
- Plugin history stored in immutable owned segments is borrowed for each FFI
  call. Ring-backed history is copied into call-scoped stable storage. No ring
  mutex spans plugin execution. The plugin ABI does not change.
- Count-mode histograms use the CPU planes after matching GPU saturation and
  filtering semantics. GPU-owned surfaces use bounded asynchronous readback;
  stale completions are discarded. Count upload choice uses measured costs and
  hysteresis. Time-surface history remains independent of that choice.
- Scene data, instance uploads, camera uniforms and render targets have
  separate invalidation. Producer notifications wake the preview and GUI.
  The plugin service tick and USB event servicing keep their own deadlines.
- Headless accumulation produces the pixel plane, counters, raw events and
  triggers exposed to plugins, without preview-only planes and histograms.

## Consequences

`DecodedEventFileCamera::open` returns `DecodedEventData` instead of
`Arc<Vec<CdEvent>>`. Consumers use `read_events` or `event_at`; they must handle
I/O errors during reads. `open_at` and `DecodedReplayEventSource::new` accept
existing owned vectors through `Into<DecodedEventData>`. This is a Rust API
change, without a file-format or plugin ABI change.

Rust struct literals for `PreviewFrame` now include `produced_at: Instant`,
which measures host publication age. `LiveEventFrameBatch` also carries its
logical `event_range` for atomic backlog attachment. The RAW forward reader
must be reopened after a range fails during traversal; an aborted reader rejects
further reads so cancellation cannot silently skip consumed observations.

`PipelineController::shutdown_with_stats` adds a final snapshot after worker
join/drain/flush; existing `shutdown` retains its return type and behavior.

The live receiver is a latest-snapshot receiver rather than a standard
unbounded channel receiver. A slow plugin can still delay control execution;
queue bounds do not provide plugin isolation. Offline analysis remains complete
and phase ordered.

Cache bounds exclude caller-owned responses, OS caches and internal HDF5
decompression buffers. Opening CSV/NPY and HDF5 without geometry can still
require a bounded-memory scan to validate records or infer geometry.

GPU timestamps are optional and adapter dependent. CPU submission time must
not be reported as GPU completion time. Build-profile and further transport,
SIMD, allocator, parallel-plugin or LOD changes require measured evidence.
See [implementation results](../performance-results.md) for checks and limits.
