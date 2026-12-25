# Performance Safeguards

## Why This Exists

The live GUI and replay preview are intentionally lossy so the recording path can stay bounded and predictable. This note captures the runtime safeguards that keep live and replay mode responsive under load.

## Recording-Safety Changes

- The output file and EVT3 header are prepared before the camera starts streaming. If file creation or header writing fails, the pipeline fails fast instead of starting capture and erroring asynchronously later.
- Once the USB reader has accepted a packet, shutdown keeps trying to enqueue that packet to the disk writer instead of discarding it when stop and backpressure overlap.
- The disk writer thread drains its queue until the USB reader hangs up the channel, never on the stop flag. Exiting on the stop flag raced the USB reader's final packet (a bulk read can complete just after stop is requested) and silently dropped the tail of the recording. A regression test (`disk_writer_persists_packet_accepted_after_stop_request`) pins this.
- The in-flight budget between the USB reader and the disk writer (`RAW_BUFFER_POOL_CAPACITY` / `DISK_QUEUE_CAPACITY`) is 2,048 × 64 KiB = 128 MiB, about 0.6 s at 200 MB/s. This budget rides out pauses of the drive. 256 buffers (16 MiB) exist from the start, the others only when a drive falls behind. Once the pool is empty the USB reader waits for storage, and sustained pressure can overflow the camera FIFO. Host stall counters identify this risk but cannot establish all device-side loss.
- The disk writer counts the events of every packet it has written (`pipeline/tally.rs`). The count therefore matches the file, also when the preview skips packets. The USB reader itself does not scan packets during a recording. Without a recording the reader counts.
- The disk writer passes its data to the operating system every second. A separate thread asks the drive every 5 s to store what it has, because the operating system may keep data in memory much longer. It never delays the writer thread itself. If the drive reports an error later on, the host shows a warning.
- During a recording the USB reader runs in the real-time class on macOS and with the highest normal priority on Windows (`augur-core/src/priority.rs`), and so does the libusb thread that receives the transfers on macOS. With 16 busy processes on 8 cores, a reader of normal rank was up to 46 ms late, a raised one 0.5 ms. On Linux the reader gets the nice value -11, if the user has a limit that allows it.
- The disk writer is raised as well on Windows and Linux, and so is the thread that reads a camera of a plugin. In a Linux virtual machine with 16 busy processes on 8 cores the buffer ran full with a raised reader alone, because the writer had to wait. With both raised it stayed below 20 %. The real-time class of Linux was tried and dropped: 2 of 10 runs were much worse than with the nice value.
- The computer does not go to sleep on its own during a recording (`pipeline/keep_awake.rs`). A closed laptop lid still puts it to sleep.
- A failing preview ends the preview, not the recording. A crash of a thread that the recording needs ends the recording with a message (`spawn_vital_worker`).
- Camera control and stream reads run on separate threads for split-capable cameras (EVK4): sensor reconfiguration (USB control transfers) executes on a dedicated control thread while the stream thread keeps reading, so applying settings during a recording no longer pauses reads or overflows the device FIFO (see ADR 023). A regression test (`split_camera_keeps_reading_during_runtime_reconfigure`) pins this.
- The GUI asks for confirmation before applying settings during an active recording, because the reconfigure itself (bias/ROI/filter changes and a brief sensor disturbance) is still part of the recorded data even though the stream stays gap-free.
- EVK4 stream reads use an asynchronous multi-URB reader (64 × 64 KiB bulk transfers queued in the kernel at all times, or as many as the system allows), so the host keeps receiving data between `read_packet` calls with no dead time. If async setup fails, the reader falls back to synchronous single-transfer reads and logs the reason.
- The reader owns a spare buffer per transfer, so a completed transfer is re-armed immediately instead of waiting for its data to be copied into a pipeline buffer. While the raw-buffer pool is empty the stream loop calls `PacketStreamReader::service`, which reaps and re-arms without delivering a packet — otherwise the loop parked on the pool, stopped servicing libusb, and let the endpoint run dry, turning a short disk hiccup into a much longer FIFO overflow (ADR 030).
- Timed-out and cancelled transfers keep whatever bytes the device already sent, and `PacketStreamReader::take_buffered_packet` drains transfers that completed but were never delivered into the disk queue at stop, so the transfer queue's contents are not discarded with the reader. A regression test (`packets_already_received_by_the_reader_reach_the_recording_after_stop`) pins this.
- Every wait for a free raw buffer is counted, summed, and max-tracked in `PipelineStatsSnapshot` (`raw_pool_starvation_*`) and written into the recording sidecar (`reader_stall_*`), so a recording states whether the capture path ever failed to accept data. See [Recording Completeness](./recording-completeness.md).

## Preview / GUI Changes

- Preview packet fan-out uses a reusable buffer pool instead of allocating a fresh `Vec<u8>` for every packet on the USB thread.
- Preview packet cloning is lazy: the USB reader only copies bytes into the preview path when a preview buffer and queue slot are actually available.
- Preview frames recycle their large `pixels`, `pixels_on`, and `pixels_off` buffers instead of cloning full frame images on every acquisition window.
- `PipelineStatsSnapshot` exposes preview packet/frame drops, preview/disk queue high-water marks, and cumulative disk send/write time so overload is visible in **View ▸ Statistics**.
- The GUI only processes preview work at a capped cadence of roughly 30 Hz. This keeps egui from spending all of its time on texture uploads, overlay generation, and live-analysis dispatch when frames arrive faster than the UI can present them.
- Point-cloud mode runs at a lower presentation cadence than the 2D preview path so 3D view does not force the same repaint rate as texture mode.
- Preview rendering writes directly into `ColorImage` pixels as `Color32`, with reused histogram and ROI-grid scratch storage, instead of rebuilding an intermediate RGBA buffer every frame.
- Paused replay no longer forces a continuous repaint loop.
- Decoded replay opening runs on a worker thread, so large decoded replays do not block the egui thread before playback begins.
- Live runtime plugins run on a dedicated `augur-runtime` analysis worker. The
  worker may coalesce frame triggers, but retained-history plugins drain all
  upstream frames through their own cursor before processing.
- When 3D point-cloud view is the only raw-event consumer, the GUI skips runtime-plugin FFI event marshaling and `EventStore` updates.
- When no raw-event consumer is active, the preview thread skips per-event raw
  retention and live-ring archival entirely; count-plane preview accumulation
  still runs normally.
- Enabled `FrameOnly` / `DerivedData` plugins no longer force current-frame
  `FfiCdEvent` materialization. Only enabled `RawEvents` plugins receive the
  raw slice for the current frame.
- Dynamic-plugin settings/status reads are cached for 250 ms and invalidated on runtime mutations instead of being re-polled every update.
- Plugin `EventStoreHandle::frame_at` calls share one materialization cache
  per analysis pass (all plugins of a frame reuse it), and global settings
  context JSON is cached until the effective settings change.
- Host-view dataset snapshots are cached by dataset generation instead of being cleared unconditionally on every processed frame. Providers that report generation 0 (no counter) refresh once per analysis pass instead of freezing.
- The live worker decodes host-view dataset JSON on its own thread and skips
  fetching datasets whose generation is unchanged; results carry `Arc`-shared
  decoded payloads, so the GUI thread no longer parses dataset JSON or pays a
  per-frame re-serialization for unchanged tables/images/series.
- Worker host-view snapshots are also published on the 50 ms frame-independent
  control path. Analysis and control publications share a monotonic sequence,
  preventing stale cross-channel replacements without disabling generation
  caching.
- Worker results only trigger a host-view registry re-resolution when the
  registries actually changed, and density/image view textures re-render only
  on a real generation change — not on every frame.
- Providers that expose no generation counter get a **content-derived**
  generation (a hash of the fetched dataset bytes) in the worker. The worker
  therefore skips the JSON decode for unchanged data, and — because the
  generation no longer flips to `0` — the GUI keeps its decoded cache instead
  of re-parsing every dataset 20×/s on a fully idle app. The GUI's dataset
  refresh sequence is bumped only when a registry or a dataset generation
  actually changed.
- Plugin control-plane state is bounded and reset with the plugin instances
  that key it: request/reply dedupe maps evict oldest-answered-first, reply
  inboxes for disabled or unloaded plugins are pruned each tick, and every
  entry is cleared on plugin reload. Previously all four maps grew for the
  whole process lifetime (~29 k permanent entries per 8-hour session at
  1 request/s).
- The live worker's command handling is shared between its idle path and its
  pre-job drain instead of being duplicated, so the two cannot drift apart.
- The 3D investigation scene is only built when a 3D pane can actually be shown (3D/split layout or popup); 2D-only layouts skip selection resolution, dataset scans, and raw-event layer construction entirely.
- The memoized 3D point-cloud summary hands out its event list behind an `Arc` instead of cloning up to `point_limit` events on every UI read (the scene build, overlay status, and footer status all read it each frame).
- Raw-event 3D layers share one label allocation per layer instead of cloning a `String` per point, and per-event id hashing plus the occurrence map only run when a selection actually needs to be matched.
- Point-cloud window recomputes visit ring events in place (one lock, zero copies) instead of allocating two vectors per retained frame per recompute, and pre-reserve the output from the retained frame counts.
- The wgpu 3D point renderer fills a persistent instance staging buffer in one pass (no per-frame vec pairs), packs colors as `Unorm8x4` (24-byte instances instead of 36), and picks hover/click points directly from the scene instead of materializing a parallel prepared-point list.
- The 3D pipeline no longer writes depth for alpha-blended point sprites: a nearby faint (de-emphasised) point previously occluded brighter points drawn later, punching see-through holes in the cloud.

## Bounded Analysis and Replay

The 2026-10-21 implementation of the [performance review](../performance-literature-review.md)
adds forward-only offline RAW traversal, buffered binary reads, bounded decoded
file caching, analysis admission/result bounds and call-scoped history borrowing.
See [ADR 038](../adr/038-bounded-analysis-and-replay-performance.md) for memory,
lifetime and compatibility contracts, and [measurements](../performance-results.md)
for the per-task comparison and reproduction commands.

Count previews avoid synchronous histogram readback. GPU-owned surfaces retain
the last valid asynchronous result. Unchanged 3D scenes retain CPU data and GPU
instances; camera movement updates uniforms. Dataset changes request repaint
from the worker, while the separate camera-less plugin service tick remains.

Writer diagnostics retain bounded p95/p99 samples of host buffered writes.
`PipelineController::shutdown_with_stats` returns a final snapshot after drain
and flush; the CLI reports these final counters and shutdown latency. Ingress
bytes include packets recovered during the stop drain. Host counters do not
prove that the camera itself delivered every event.

Offline accumulation keeps the total pixel plane and all plugin-visible event,
trigger and count data. ON/OFF image planes and histogram caches are preview
products and are not built for offline plugin passes.

## Plugin Data Path

- `EventStoreHandle` gives plugins frame windows instead of one contiguous slice (`frame()`, `frames()`,
  `frames_in_range()`, `collect_events_in_range()`).
- `Plugin::host_view_dataset_generation(dataset_id)` tells the host when a dataset changed.
- `HostContext::publish_raw` and `publish_persistent_raw` let a plugin reuse its own serialized payload.

## Operational Implications

- Recording correctness takes priority over preview smoothness and preview completeness.
- `MB/s` and `Mev/s` are both exact. Neither depends on the preview. A camera without an event counter for its format (`PreviewDecoder::stream_tally`) is the exception: its events are counted in the preview, which may skip packets.
- Camera/USB overflow telemetry still depends on lower-level transport support. The current host telemetry covers queue pressure and write stalls, but it does not invent device-side overflow counters that the transport does not expose. Camera plugins can report the packets their driver lost, see [Camera Plugins](./camera-plugins.md).
