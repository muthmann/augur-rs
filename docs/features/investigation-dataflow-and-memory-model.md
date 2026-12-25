# Investigation Dataflow And Memory Model

## Summary

This note documents how the current investigation stack in `augur-rs` moves
data from capture or replay into:

- the 2D preview image
- the host-owned 2D investigation markers
- the 3D raw-event cloud
- the plugin-facing retained event history exposed as `EventStoreHandle`
- plugin-provided table/image/series datasets and host views

The short version is:

- the **2D preview image** is rendered from the latest `PreviewFrame`'s
  accumulated pixel planes
- the **3D raw-event cloud** is rendered from GUI-owned projection metadata in
  `PointCloudState`; it stores upstream source handles and frame ranges, then
  materializes sampled events only for the renderer
- the **plugin retained history** is another projection: `PluginEventHistory`
  registers a dedicated lossless upstream cursor, copies complete frame windows
  from that cursor under the existing memory budget, and materializes
  `FfiCdEvent` slices when an `EventStoreHandle` callback is invoked
- the **host-view datasets** are a fourth path: plugins serialize datasets to
  bytes, the host copies those bytes, decodes them into cached snapshots, and
  then builds 2D/3D investigation layers from those snapshots

The raw 3D cloud and the plugin history are projections over one upstream event
source, not independent owners of raw events (ADR 020). That source receives
decoded events before the bounded preview-frame channel can drop a frame. The
remaining gap is an index for raw replay, see
[below](#raw-replay-has-no-index).

## End-To-End Runtime Flow

### 1. Decode and accumulate in `augur-core`

`augur-core/src/pipeline/` owns the capture/replay preview pipeline.

For each decoded batch of `CdEvent`s, the preview thread:

1. updates pooled per-pixel accumulators:
   - `pixels`
   - `pixels_on`
   - `pixels_off`
   - cached histograms
2. when `raw_events_needed == true`, appends the closed frame's raw events into
   the upstream `LiveEventSource` / `EventRing`
3. when `raw_events_needed == true`, keeps an inline `PreviewFrame.events` copy
   for compatibility consumers
4. emits a `PreviewFrame` once the acquisition window closes

`PreviewFrame` contains:

- image-sized count planes
- cached histograms
- optional `events: Option<Vec<CdEvent>>` compatibility cache
- optional `event_range: Option<Range<u64>>` plus `event_source` handle for
  resolving raw events from the upstream ring
- `window_start_us` / `window_end_us`

The image/count buffers are pooled and recycled on `Drop`. The raw-event
`Vec<CdEvent>` is not pooled the same way; it is moved into the frame only when
raw events were requested. The upstream ring receives the frame before the
bounded preview-frame queue can drop the UI projection only when a real raw
consumer is active; pure 2D preview skips both the raw-event vector and ring
archival.

### 2. Drain preview frames in `augur-gui`

`CameraApp::update_preview_texture()` drains the preview-frame queue and keeps:

- **all drained frame ranges** for the GUI raw-history projection
- **the newest drained `PreviewFrame` candidate** for 2D rendering, plugin
  execution, histograms, line profile, and replay snapshots

That single choice is one of the most important current design facts:

- the 3D raw-event view can see data from multiple drained frames
- the 2D preview and plugins only process the newest frame that survived the
  drain

If the GUI throttles processing for display cadence, that newest candidate is
kept in `pending_preview_frame` instead of being dropped. This keeps the
intended asymmetry between 3D continuity and 2D current-frame processing
without allowing the 3D raw-history path to advance while the 2D preview never
receives a display frame.

Runtime plugins that request retained event history have one extra live-worker
requirement: the worker owns a dedicated upstream cursor and drains it before
processing the newest coalesced frame trigger. Plugin analysis can still publish
only the newest processed result, but the lossless upstream cursor advances
independently of GUI display throttling.

Replay seeks and source replacements clear retained plugin history and reset
runtime plugins before the new upstream source publishes frames. This keeps the
frame window deque monotonic for timestamp-range lookups and prevents
pre-seek/post-seek frames from being double counted by accumulating plugins.
The history additionally drops the older timeline on its own when an upstream
source is replaced or a frame window jumps backwards, so the deque stays
searchable even if a host-side boundary is missed.

## Allocation And Ownership Map

### `PreviewFrame` buffers

Owner: `augur-core`

- `pixels`, `pixels_on`, `pixels_off`, and cached histograms come from a small
  global pool
- those buffers are reused across frames
- `PreviewFrame::drop` returns them to the pool

This is the most allocation-aware part of the pipeline today.

### `PreviewFrame.events`

Owner: `augur-core`, then `augur-gui`

- allocated only when `raw_events_needed` is true
- moved into the emitted `PreviewFrame`
- consumers call `PreviewFrame::events_snapshot()`, which returns this vector or
  reads the frame's range from the upstream source

`PreviewFrame.event_range` is the preferred identity of a frame's raw events.

### `LiveEventSource`

Owner: `augur-core`, shared with `augur-gui` through cloned handles

- wraps the upstream `augur_event_types::EventRing`
- stores decoded frame events before the bounded preview channel can drop a
  `PreviewFrame`
- exposes logical event ranges to `PreviewFrame::events_snapshot()`
- registers a recording cursor in recording sessions; this cursor is advanced
  after each append because the raw-byte disk writer has already received the
  packet stream independently

### `latest_frame`

Owner: `augur-gui::CameraApp`

- stores the newest processed `PreviewFrame`
- is the authoritative source for the displayed 2D preview image
- is also the frame passed into runtime plugins

### `PointCloudState`

Owner: `augur-gui`

- type: `VecDeque<RetainedEventFrame>` projection metadata
- filled from **all drained `PreviewFrame` event ranges**, not just the newest
  frame
- trimmed by time and point-count limits, not by the plugin memory budget

It owns no raw events. It stores upstream source handles and
logical frame ranges, then materializes a sampled `Vec<CdEvent>` only when the
3D scene asks for visible events. It remains independent from the plugin
retained-history projection.

### Plugin retained history / `EventStoreHandle`

Owner: `augur-runtime`, implementation in `augur-runtime/src/event_history.rs`

- type: `VecDeque<PluginEventFrame>`
- each stored frame normally keeps a `LiveEventSource` handle plus a logical
  event range
- fallback inline storage exists only for compatibility frames that do not
  carry an upstream source/range
- limited by `event_store_budget_bytes`
- filled by the worker's dedicated upstream cursor, in live mode and replay

This is the retained-history source for plugins. The ABI-facing
`EventStoreHandle` remains unchanged: plugins still request frame counts,
specific frames, timestamp ranges, and the oldest timestamp. The host resolves
those requests by materializing `FfiCdEvent` frame slices on demand from the
upstream source.

### Host-view dataset cache

Owner: `augur-gui`

- plugin exposes descriptors via `host_views()`
- plugin returns serialized bytes via `host_view_dataset(dataset_id)`
- host copies those bytes into `Vec<u8>`
- host deserializes them into `Arc<TableDatasetV1>`, `Arc<Image2dV1>`, or
  `Arc<Series1dV1>`
- cache lifetime is controlled by plugin-reported
  `host_view_dataset_generation(dataset_id)`

This is the source for host-rendered tables, 2D investigation points, density
maps, scatter plots, and plugin-provided 3D scatter layers.

### Preview-renderer scratch and GPU state

Owner: `augur-gui`

- CPU time-surface scratch lives in thread-local `PreviewRenderScratch`
- WGPU preview rendering keeps persistent textures/buffers
- the WGPU 3D renderer keeps persistent render targets plus a grow-on-demand
  instance buffer

These are presentation-side copies/derivations, not authoritative data
stores. `CameraApp` also keeps the last built `Investigation3dScene`. Its key covers
the viewer state, the raw-history revision, the displayed frame, and the dataset
generations, so an edit to the ROI, a layer, the selection, or the history rebuilds
the scene at once.

## How The 2D Scene Is Rendered

There are really three 2D layers:

### 1. The base preview image

Source:

- `latest_frame.pixels`
- `latest_frame.pixels_on`
- `latest_frame.pixels_off`
- optionally `latest_frame.events` for time-surface and some WGPU preview modes

Path:

1. `CameraApp::render_preview_texture_payload()`
2. `preview.rs::with_prepared_preview_frame(...)`
3. `preview_renderer/`
4. `PreviewDisplayTexture`
5. `viewer_widget/` paints the resulting texture

Important detail:

- normal 2D preview is count-plane based
- it is not rendered from the 3D raw-history buffer
- time-surface is reconstructed through `PreviewFrame::events_snapshot()` when
  upstream raw events are available; otherwise it falls back

### 2. Overlay layers

Source:

- `analysis_output.overlays`

Produced by:

- runtime plugins through `HostOutput`

These are painted on top of the preview image in `viewer_widget/`.

### 3. Host-owned 2D investigation points

Source:

- cached plugin datasets with `TableSchema.coordinate_space_2d`

Path:

1. `CameraApp::build_investigation_points_2d()`
2. filter rows by active ROI and current frame span
3. convert rows into `Investigation2dPoint`
4. paint them in `viewer_widget/`

These points are not derived from raw preview events. They are derived from
plugin datasets cached in the host-view system.

## How The 3D Scene Is Rendered

The 3D scene has two independent data families.

### 1. Raw-event layers

Source:

- `viewer.workspace.point_cloud.visible_summary_at()`

Those events came from:

- drained `PreviewFrame.event_range` values
- retained in `PointCloudState` as source/range projection metadata
- materialized into a sampled temporary `Vec<CdEvent>` when `visible_summary_at()`
  is called

Path:

1. `update_preview_texture()` drains all queued frames
2. all drained frame projections are appended into `PointCloudState`
3. `build_investigation_scene_3d()` pulls `visible_summary_at()`
4. each event becomes an `Investigation3dPoint`
5. `inspection_3d/` prepares GPU instance data and uploads it

`build_investigation_scene_3d()` returns the previous scene while its key is
unchanged. Without a visible 3D pane it builds nothing.

Coordinate mapping:

- `x` stays sensor `x`
- `y` is flipped so 3D matches the 2D preview orientation
- `z` is event age relative to the newest visible raw event

### 2. Plugin-provided 3D scatter layers

Source:

- cached table datasets referenced by `HostViewKind::Scatter3dFromTable`

Path:

1. `build_investigation_scene_3d()` iterates visible `Scatter3dFromTable`
   views
2. it loads the cached table snapshot for that dataset id
3. it filters rows by ROI and current frame span
4. it converts each row into an `Investigation3dPoint`
5. the WGPU 3D renderer uploads those points alongside the raw-event layers

Important detail:

- marker overlays do **not** currently become 3D points
- the current plugin 3D path is table-driven, not overlay-driven

### 3. GPU upload path

`inspection_3d/renderer.rs` fills one persistent staging buffer and uploads it to a
GPU instance buffer that only grows. An unchanged scene keeps its instances; moving
the camera updates only the uniforms.

## Do 2D And 3D Share The Exact Same Data?

No, not in the strict sense.

### What is shared conceptually

- the base 2D preview image and the raw 3D cloud both originate from the same
  decoded `CdEvent`s when raw-event capture is enabled
- a plugin dataset can feed both 2D and 3D host views if the plugin publishes
  both coordinate spaces/views for the same dataset

### What is not shared physically

- the 2D preview image uses accumulated count planes
- the raw 3D cloud uses upstream frame ranges and samples materialized events
  for rendering
- plugins use upstream frame ranges through `PluginEventHistory`, with
  `FfiCdEvent` slices materialized only during `EventStoreHandle` callbacks
- host views use decoded dataset snapshots built from serialized plugin bytes

### What is not even the same temporal slice

- 2D preview + current-frame plugin execution operate on the newest processed
  display frame
- raw 3D history can include intermediate drained frames that never became the
  visible 2D frame, but visible raw 3D rendering is anchored to the displayed
  2D frame's `window_end_us`

That means the raw 3D cloud can be temporally richer than both the 2D preview
and current-frame plugin execution, but it should not run ahead of the 2D
preview timestamp. If the 2D frame covers `[t-x, t]` and the 3D history control
is set to `y ms`, the raw 3D cloud is selected from `[t-y, t]`.

## Replay And Seeking Behavior

### Replay sources

- raw `.raw` replay uses `RawFileCamera`
- decoded replay (all other formats) uses
  `DecodedEventFileCamera`

### Replay allocation model

Raw replay:

- reopens the file at aligned byte offsets
- does not keep the whole file decoded in memory

Decoded replay:

- opens the file as `DecodedEventData`: small files are read completely, larger
  `.csv`, `.bin`, `.npy`, and HDF5 files are read page by page through a bounded
  cache (ADR 038)
- seek/reopen reuses that storage
- each emitted replay frame can still create a new per-frame raw-event vector,
  but the GUI point cloud and plugin retained history keep upstream ranges
  rather than owning additional raw-event copies


### Replay seeking details that matter for investigation state

- paused seek/forward-step can keep decoding until the requested target frame
  is actually reached
- while waiting, drained raw events are already appended into the upstream event
  source and can feed point-cloud projections
- plugin analysis and plugin retained history are only updated when the chosen
  display frame is finally processed

This again means raw 3D history and plugin history can diverge during seeking.

### Replay frame history snapshots

Backward stepping can restore a cached `ReplayFrameSnapshot` instead of
reopening the replay source.

That snapshot restores:

- the displayed `PreviewFrame`
- the cached `analysis_output`
- the preview histogram
- a point-cloud history rebuilt from `snapshot.frame`'s upstream source/range

When a snapshot carries an upstream source/range, it intentionally drops the
temporary inline `PreviewFrame.events` cache. Restoring the snapshot can still
resolve raw events through `PreviewFrame::events_snapshot()`.

It does **not** rewind plugin retained history.

That remains an important state-coherence caveat: when the user is looking at
an older snapshot, the visible 2D frame, visible 3D cloud, and saved plugin
outputs can all reflect the snapshot, while plugin retained history may still
reflect the later controller state.

## Plugin Interface Boundary

At runtime, the worker calls each enabled plugin
with four main inputs:

1. `PluginFrame`
   - width / height
   - `pixels()` total-count plane
   - `events()` raw current-frame `FfiCdEvent`s
   - frame time span
2. `HostContext`
   - per-frame context bus
   - persistent context bus
   - `raw_events()` access
3. `EventStoreHandle`
   - retained frame count
   - random access to retained frames
   - frame range lookup by timestamp
4. `HostOutput`
   - overlays
   - marker overlays
   - warnings

Separately, plugins may publish declarative host views:

- `host_views()`
- `host_view_dataset(dataset_id)`
- `host_view_dataset_generation(dataset_id)`

This means the plugin boundary itself already has three distinct data paths:

- current frame
- retained raw-event history
- structured host-view datasets

## Known Differences And Limits

### Raw 3D history and plugin history are separate projections

They retain different metadata, under different policies, with different
temporal coverage:

- `PointCloudState`: time-window + point-limit
- `PluginEventHistory`: memory-budgeted frame windows exposed through
  `EventStoreHandle`

Both are projections over the upstream event source.

### Queue draining favors 3D continuity over single-source consistency

Drained intermediate frames feed the upstream source and can feed the raw 3D
projection. Runtime plugin retained history now catches those frames by draining
its own upstream cursor even when the bounded preview-frame queue drops a GUI
projection. Visible 2D rendering and current-frame plugin execution still use
the newest processed preview frame.

This improves 3D continuity while keeping the visible 3D raw cloud anchored to
the same display-frame end timestamp as the 2D preview. The remaining
"multiple truths" are deliberate projection differences: 2D count planes,
current-frame plugin input, plugin retained history, and sampled 3D raw history
can have different storage and retention windows.

### Raw-event marshaling is demand-gated

Current-frame `Vec<FfiCdEvent>` materialization happens only when an enabled
`RawEvents` plugin needs it. Frame-only and derived-data-only plugins do not
force current-frame raw-event copies.

### Raw replay has no index

`RawReplayEventSource` answers a time-range request by decoding the file from the
start. The result is correct, but late ranges in long files take longer. Offline
analysis avoids this by reading forward only (ADR 038).

## File Guide

| File | Role |
|---|---|
| `augur-core/src/pipeline/` | preview frames, upstream event source, buffer pooling |
| `augur-core/src/replay.rs` | raw EVT3 replay |
| `augur-core/src/decoded_replay.rs`, `decoded_replay/storage.rs` | decoded replay and its paged storage |
| `augur-event-types/src/lib.rs` | event type, event ring, `EventSource` trait, cursor policy |
| `augur-runtime/src/worker.rs` | live worker |
| `augur-runtime/src/event_history.rs` | retained plugin history |
| `augur-gui/src/app/capture_replay.rs` | queue drain policy, replay stepping |
| `augur-gui/src/app/plugin_analysis.rs` | analysis jobs and results |
| `augur-gui/src/app/investigation_panel.rs` | 2D points and 3D scene |
| `augur-gui/src/preview.rs`, `preview_renderer/` | 2D rendering |
| `augur-gui/src/point_cloud.rs` | 3D projection metadata |
| `augur-gui/src/inspection_3d/` | 3D renderer and interaction |
| `augur-gui/src/host_views/` | host datasets and views |
| `augur-plugin-api/src/helpers.rs` | `PluginFrame`, `EventStoreHandle`, `HostContext` |
| `augur-plugin-api/src/context/` | host-view, action, and metadata types |
