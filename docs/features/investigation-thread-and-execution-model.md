# Investigation Thread And Execution Model

## Summary

This note is the threading companion to [Investigation Dataflow And Memory Model](./investigation-dataflow-and-memory-model.md). The dataflow note explains what data exists and who owns it; this note explains which OS thread performs the work and where the hot paths are in AugurRS v3.0.

The short version is:

- Native packet capture uses a stream/USB reader and preview decoder, plus a disk writer while recording; supported cameras can also have independent control and sensor-telemetry workers. Decoded-batch sources instead use one batch worker that reads batches, applies live configuration and monitoring at batch boundaries, feeds the same preview accumulator, and optionally writes `.es`/`.dat` recordings; telemetry CSV output keeps its separate writer.
- All egui input, workspace state, host-tool execution, scene assembly, and WGPU command submission run on the GUI thread.
- ABI v7 plugins run on the persistent `augur-runtime` `LiveAnalysisWorker`, including paused-replay recomputation. The GUI does not keep a second `UiMirror` plugin instance.
- Deterministic analysis runs use separate worker threads and separate `PluginManager` instances with `ExecutionMode::OfflineAnalysis` and effects disabled.
- Replay opening, TIFF export, analysis runs, Python ingress, recording finalization, and update checks/downloads use focused background threads where blocking work would otherwise stall repaint.
- WGPU does not create a host-owned render thread. CPU command encoding is synchronous on the GUI thread; GPU execution proceeds through the driver.

The former built-in ImageJ TCP worker is gone. ImageJ/Fiji streaming was extracted into an external ABI v7 showcase plugin, so any transport threads it creates are owned and documented by that plugin, not by `augur-gui`.

## Thread Inventory

| Thread or task | Spawned/owned in | Lifetime | Purpose |
|---|---|---|---|
| GUI / main | `eframe` entry through `augur-gui/src/render_backend.rs` | process | egui repaints, menus, viewer state, built-in tools, scene assembly, GPU submission |
| `usb_thread` | `augur-core/src/pipeline/mod.rs` and `stream_loop.rs` | until native pipeline stop | reads packet-stream input and fans out preview and disk data |
| Camera control thread | `augur-core/src/pipeline/mod.rs` | while a split-stream camera is active | configures/starts/stops the camera and polls sensor monitoring without pausing the packet reader |
| Sensor telemetry writer | `augur-core/src/pipeline/mod.rs` and `telemetry.rs` | while companion telemetry recording is enabled | writes queued sensor samples and flushes the companion output |
| Batch stream worker | `spawn_batch_pipeline` in `augur-core/src/pipeline/mod.rs` | until the decoded source stops | reads/configures/monitors `EventBatchReader`, feeds `PreviewAccumulator`, and writes optional `.es`/`.dat` output directly at batch boundaries |
| `preview_thread` | `augur-core/src/pipeline/mod.rs` and `decoder.rs` | until native pipeline stop | decodes events, accumulates frames/histograms, appends retained frames, emits `PreviewFrame` |
| `disk_thread` | `augur-core/src/pipeline/mod.rs` | native recording session | writes raw recording chunks and flushes the writer |
| Live analysis worker | `augur-runtime/src/worker.rs` | application worker lifetime | owns plugin instances, executes frame passes and 50 ms control ticks, decodes host datasets |
| `preview-readback` | `augur-gui/src/preview_renderer/wgpu_renderer.rs` | WGPU preview renderer lifetime | waits for histogram GPU readbacks so the GUI can poll results without blocking |
| Replay-open task | `augur-gui/src/app/capture_replay.rs` | one-shot | opens decoded replay inputs without blocking egui |
| TIFF export task | `augur-gui/src/app/capture_replay.rs` | one-shot | writes a multi-page TIFF from a stored event source |
| Analysis-run task | `augur-gui/src/analysis_runs.rs` | one run | executes `run_offline_analysis` and reports progress/results |
| Python ingress listener | `augur-gui/src/python_ingress.rs` | while enabled | accepts host-owned `augur_events` requests and forwards them to the GUI |
| Plugin update tasks | `augur-gui/src/updates.rs` | one check/download batch | queries GitHub and stages verified plugin updates |
| WGPU device work | `wgpu` / `egui-wgpu` | driver-managed | executes submitted GPU work; not a separate host render loop |

External plugins can create their own internal workers, but host callback pointers remain call-scoped and cannot be invoked later from those workers.

## Channels And Shared State

### Capture pipeline

The main steady-state pipeline channels are bounded `crossbeam_channel` queues:

| Channel | From → To | Current bound | Item |
|---|---|---|---|
| Raw buffer pool | preview/disk/GUI → reader | `RAW_BUFFER_POOL_CAPACITY = 256` | reusable raw input buffers |
| Preview packet pool | preview → reader | `PREVIEW_PACKET_POOL_CAPACITY = 4` | reusable preview packet buffers |
| `preview_tx` | reader → preview | `PREVIEW_PACKET_QUEUE_CAPACITY = 4` | `PreviewChunk` |
| `disk_tx` | reader → disk | `DISK_QUEUE_CAPACITY = 256` | `DiskChunk` |
| `frame_tx` | preview → GUI | `PREVIEW_FRAME_QUEUE_CAPACITY = 4` | `PreviewFrame` |

Preview delivery is lossy under pressure: the reader uses `try_send` for preview chunks, and the preview decoder uses bounded frame delivery. The disk path uses `send_timeout(50 ms)` followed by blocking delivery, so storage pressure can push back on capture rather than silently discarding recording data. The raw pool and disk queue are sized together; their capacity is a recording-backpressure budget, not an unbounded queue.

The GUI drains `frame_rx` in `CameraApp::update_preview_texture`, projects drained frames into the point-cloud history, and retains the newest eligible frame for display/analysis. Preview drops therefore do not imply recording gaps.

### Live worker mailboxes

`LiveAnalysisWorker` uses:

- a mutex/condvar-protected FIFO for reliable control commands;
- one pending frame job, coalesced to the newest work while preserving persistent-context updates;
- a snapshot mailbox for the latest `LiveAnalysisResult`; and
- a separate snapshot mailbox for `LiveControlResult`.

Unread display snapshots can be replaced without blocking plugin execution. Reliable lifecycle, settings, action, host-reply, and shutdown commands are not treated as disposable frame jobs. Results carry analysis epochs, and host snapshots additionally carry a worker-local monotonic `host_snapshot_sequence` shared across analysis/control publication.

### Shared mutable state

Important synchronization points include:

- `Arc<Mutex<EventRing>>` inside `LiveEventSource`, shared by preview-frame archival and consumers that materialize retained ranges;
- `Arc<Mutex<PipelineStatsInner>>`, written by pipeline stages and read by the GUI;
- the global `OnceLock<Mutex<Vec<PreviewFrameBuffers>>>` preview buffer pool;
- worker inbox/snapshot mutexes and condvars;
- `PipelineController` atomics such as `stop`, `raw_events_needed`, and `acq_time_us`;
- `ReplayControls` atomics for pause, speed, seek/progress, and replay position; and
- thread-local `PREVIEW_SCRATCH` in `augur-gui/src/preview.rs`, used only by GUI-side preview preparation.

There is no host-owned general plugin thread pool. Concurrency is structured around the pipeline, the live worker, and focused task threads.

## Where Work Actually Runs

### Reader / capture thread

The native reader loop in `augur-core/src/pipeline/stream_loop.rs`:

1. acquires a reusable raw buffer;
2. reads live hardware or packet replay input;
3. records transfer statistics;
4. offers a preview copy through the bounded preview queue; and
5. sends recording chunks to the disk queue with backpressure.

An inline-camera worker applies configuration on that worker. A split-stream camera instead has a dedicated control thread for configure/start/stop and monitoring, keeping control transfers from pausing the packet reader. Replay pacing belongs to the replay/input implementations, not to egui; pause and speed changes are observed through shared replay controls.

`spawn_batch_pipeline` handles decoded sources differently: one worker calls `EventBatchReader::read_batch`, converts the batch events, optionally writes them as Event Stream v2.0 DVS (`.es`) or DAT v2 (`.dat`), and passes events/triggers directly to `PreviewAccumulator`. Runtime configuration and monitoring are applied between batch reads. It uses the same bounded `PreviewFrame` delivery and retained event source but does not create the native packet reader, preview-decoder, or raw disk-writer trio. Decoded writes are synchronous, so storage backpressure delays the next batch read rather than creating an unbounded queue.

### Disk writer thread

While recording native packets, `disk_thread` receives raw chunks, writes them through the buffered writer, returns buffers to the pool, and records write-side statistics. Decoded-batch recording instead writes from its existing batch worker and uses no separate disk thread. Both paths flush/finalize their writers according to the pipeline stop protocol. Preview load does not change the ownership of either recording path.

### Preview / decoder thread

The decoder loop in `augur-core/src/pipeline/decoder.rs`:

1. receives raw preview chunks;
2. decodes events into reusable storage;
3. updates count planes and mode-supporting histograms;
4. optionally copies raw frame events when a consumer needs them;
5. appends closed windows to `LiveEventSource` when retention is required; and
6. emits a `PreviewFrame` to the GUI.

This is the principal per-event host path. Extra per-event copies and histogram work scale with event rate, so `raw_events_needed` is derived from the active 2D/3D views, preview mode, and enabled plugin capabilities.

### GUI / main thread

The `eframe::App` implementation is in `augur-gui/src/app/ui_shell.rs`. Each repaint performs the high-level sequence:

1. apply theme and poll replay-open, Python-ingress, TIFF-export, and analysis-run tasks;
2. synchronize control execution and drain live control/analysis results;
3. call `CameraApp::update_preview_texture` from `app/capture_replay.rs`;
4. collect preview GPU performance and any completed histogram readback;
5. poll pipeline state;
6. resolve dirty host-view registries; and
7. draw menus, panels, viewer canvases, host views, and other egui windows.

`update_preview_texture` sends plugin work to the worker through `dispatch_live_analysis` for active live capture/playback. For paused replay and explicit current-frame recomputation, `CameraApp::run_analysis` also queues a `LiveAnalysisJob` to the same worker, but with effects disabled. It is not a synchronous GUI-side plugin pass. Built-in hotpixel processing remains GUI-owned.

The 2D renderer in `augur-gui/src/preview_renderer/` and 3D renderer in `augur-gui/src/inspection_3d/` build/upload CPU-side scene data and encode WGPU command buffers on this GUI thread.

### WGPU work

`WgpuPreviewRenderer` owns the 2D compute/render pipelines and persistent display resources. `WgpuInvestigation3dRenderer` owns the 3D pipeline, instance storage, and display target. Per render:

1. the GUI prepares current uniforms and, when 3D instances change, clears and refills the renderer's reusable `instance_scratch`;
2. buffers/textures are uploaded through the WGPU queue;
3. a `CommandEncoder` records passes; and
4. `queue.submit` hands work to the driver.

GPU execution is asynchronous relative to CPU submission, but CPU staging is not. Production histogram readback uses `map_async` in `preview_renderer/wgpu_passes.rs`; the named `preview-readback` thread waits for device completion, while the GUI collects ready slots with nonblocking `try_recv`. The synchronous `map_buffer_sync` helper in `preview_renderer/uniforms.rs` is compiled only for tests. The 3D display is registered as a native texture for egui without an equivalent CPU readback on every frame.

### One-shot and focused helpers

- Decoded replay opening and TIFF export live in `app/capture_replay.rs`; their results are polled without blocking repaint.
- `analysis_runs.rs` runs `run_offline_analysis` on a separate thread and reports progress and completion through channels.
- `python_ingress.rs` owns its listener thread and forwards requests to the GUI.
- `updates.rs` performs plugin release checks and verified downloads in the background. Actual GUI installation still follows the idle/unload/replace/reload sequence documented in [Manifest-Driven Plugin Auto-Update](./plugin-auto-update.md).

There is no built-in `external_tools/imagej.rs` worker in this inventory. That former path and `augur-gui/imagej-plugin/` were removed with the built-in bridge.

## ABI v7 Plugin Execution Model

The worker owns `PluginManager`, `PluginEventHistory`, persistent context, host snapshot cache, and control-plane state. Each loaded `DynPlugin` has one instance. The GUI receives `PluginUiDescriptor`, `LiveAnalysisResult`, and `LiveControlResult` data instead of instantiating a UI mirror.

For each analysis job, the worker:

1. applies persistent-context seeds/updates;
2. injects `StreamMetadata` and optional `SensorMonitoringV1` into the transient context;
3. synchronizes retained history only when an enabled plugin declares `PluginCapabilities::retained_event_history`;
4. materializes current raw events only when an enabled `PluginInput::RawEvents` plugin needs them;
5. calls `PluginManager::execute_pass`; and
6. collects sequenced, worker-decoded host-view snapshots.

`PluginManager::resolve_execution_order` performs DAG ordering over `dependencies()` entries, which are stable manifest IDs. `(phase_rank, record_index)` orders ready nodes, with `FrameOnly`, `RawEvents`, and `DerivedData` ranks `0`, `1`, and `2`; dependencies can override phase rank. Missing/disabled dependencies warn, and cycles fall back to phase/record order for the remaining nodes. Execution within the worker is sequential.

Each plugin call crosses `PluginVTable::process_frame` into the dynamic library. Its inputs are:

- `FfiPreviewFrame` — borrowed pixels, current raw events, external triggers, and window timestamps;
- `FfiOutputCallbacks` — unified `add_marker_overlay` and `add_warning` host callbacks;
- `FfiPluginContext` — transient/persistent context callbacks plus the `ExecutionContext`; and
- `FfiEventStoreHandle` — retained frame count/range/oldest-timestamp queries.

All callbacks execute on the worker thread that invoked the plugin. Their context pointers and slices are valid only for the call. A slow live plugin reduces result cadence but does not directly block egui repaint.

`process_control` runs every 50 ms for enabled, ID-bearing plugins with `PluginControlVTable`, even without camera frames. `Plugin::on_action` and `ControlPlugin::handle_service_request` also use the same worker-owned instance. Hardware effects are allowed only when `ExecutionContext::hardware_effects_allowed()` is true; replay and offline jobs are fail-closed.

Host `TableDatasetV1`, `Image2dV1`, and `Series1dV1` payloads are decoded and validated on the worker in `augur-runtime/src/datasets.rs`. Their `AGD1` binary framing avoids large JSON numeric arrays. `Arc`-shared snapshots and provider/content generations avoid repeated GUI-side decode and unchanged-data publication.

Offline analysis is deliberately separate: `run_offline_analysis` creates a fresh `PluginManager`, applies the run configuration, iterates exact timestamp windows, and executes with `ExecutionMode::OfflineAnalysis` and `effects_allowed = false`.

## Hot Paths And Bottlenecks

1. **Per-event decode/accumulation** in `pipeline/decoder.rs` scales with event rate. Bounds checks, pixel/histogram updates, retention, and raw-event copies belong in this budget.
2. **Worker plugin passes** scale with plugin count, algorithm cost, dependency graph, retained-history queries, and dataset publication. Live output can lag and is labeled approximate; deterministic runs provide gap-free analysis.
3. **`LiveEventSource` lock and range materialization** can serialize preview archival with retained-history consumers. Long range walks and copies must stay out of the ring lock where possible.
4. **GUI frame drain and point-cloud projection** run once per drained preview frame, although the channel bound caps queued display work.
5. **CPU renderer staging and uploads** run on the GUI thread. Large 3D windows increase `PointInstanceRaw` staging and GPU instance-buffer traffic.
6. **Histogram readback coordination** is asynchronous in production: GPU completion wait belongs to `preview-readback`, and the GUI processes only ready results. Excessive readback requests can still consume GPU/CPU resources, but they do not use a synchronous GUI-side device wait.
7. **Host-view rendering** remains GUI work even though dataset decoding moved to the worker. Large tables/plots can still make their render/layout cost visible.

## File Guide

| Path | Threading role |
|---|---|
| `augur-core/src/pipeline/mod.rs` | pipeline construction, controller, bounded queues, thread spawn/join |
| `augur-core/src/pipeline/stream_loop.rs` | reader loop and preview/disk backpressure |
| `augur-core/src/pipeline/decoder.rs` | preview decoder/accumulator and frame buffer pool |
| `augur-core/src/pipeline/event_source.rs` | shared retained event source and cursors |
| `augur-core/src/replay.rs` | RAW replay input and replay controls |
| `augur-core/src/decoded_replay.rs` | decoded replay input after the one-shot open |
| `augur-runtime/src/worker.rs` | persistent plugin worker, commands, mailboxes, analysis/control publication |
| `augur-runtime/src/manager.rs` | worker-owned plugin manager and DAG execution |
| `augur-runtime/src/datasets.rs` | worker-side dataset decoding and generation cache |
| `augur-runtime/src/offline.rs` | deterministic offline manager and exact-window execution |
| `augur-gui/src/render_backend.rs` | eframe startup and render-backend configuration |
| `augur-gui/src/app/mod.rs` | `CameraApp` state and decomposition into focused modules |
| `augur-gui/src/app/ui_shell.rs` | GUI repaint sequence, menus, and workspace UI |
| `augur-gui/src/app/capture_replay.rs` | frame drain, worker dispatch, replay-open and TIFF helper tasks |
| `augur-gui/src/app/plugin_analysis.rs` | live result/control polling and plugin lifecycle commands |
| `augur-gui/src/analysis_runs.rs` | offline-run threads and progress/result polling |
| `augur-gui/src/preview_renderer/` | GUI-encoded WGPU 2D compute/render work |
| `augur-gui/src/inspection_3d/` | GUI-encoded WGPU 3D rendering and scene staging |
| `augur-gui/src/updates.rs` | background plugin update checks/downloads |

## Verification

The current model was checked against the pipeline thread spawns and queue constants, the worker mailbox/dispatch implementation, offline-run thread creation, GUI repaint order, and the decomposed `app/` module layout. Relevant executable regression suites are:

```bash
cargo test -p augur-core pipeline
cargo test -p augur-runtime
cargo test -p augur-gui
```

For changes to this model, also trace every new thread's shutdown/join path, every queue's full behavior, and every plugin callback's lifetime. Validate ImageJ behavior in the external showcase plugin repository rather than adding it back to this host inventory.
