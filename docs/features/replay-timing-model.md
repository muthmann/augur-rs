# Replay Timing Model

Replay follows recorded event time instead of average file throughput.

## Behavior

### Timestamp-driven pacing

Replay speed maps directly onto event timestamps:

- `1x` replays one second of recorded event time in about one second of wall-clock time
- `2x` replays the same data in about half the wall-clock time
- `Max` still skips throttling entirely

`RawFileCamera` updates `ReplayControls::current_timestamp_us` directly from the
raw EVT3 packets it reads, so pacing is no longer coupled to the lossy preview
queue. The decoder owns sensor-rollover reconstruction. Packet timing and
preview add the same fixed epoch offset after a mid-file seek, with independent
CD/trigger monotonic clamps. Timing uses a summary sink, retaining no temporary
event vectors; empty input and trigger-only periods keep decoder state.
`DecodedEventFileCamera` reads event times from decoded replay storage.

Speed changes and seeks reset the replay pacing baseline from the current
timestamp instead of the previous byte/event position.

### Replay display cadence

The top-bar `Settings -> Advanced -> Preview update [Hz]` control remains the
live-preview cadence preference. During replay, Augur auto-derives the
effective 2D display cadence from:

`effective_interval_ms = clamp(acq_time_ms / speed, 10 ms .. 200 ms)`

That keeps the visible preview closer to the actual frame-production cadence
and the GUI shows the derived effective rate as informational text during
replay.

### Scrubbing and 2D/3D window alignment

The 2D frame shows one acquisition window `[T - acq_time, T]`; the 3D point
cloud shows its own look-back window `[T - time_window, T]`. Both share the
same right-edge timestamp `T` (the displayed frame's `window_end_us`). Seeks
and steps preserve that contract:

- **Paused seeks decode a 3D look-back.** When the 3D view is open, a paused
  scrub to `T` reopens the transport one 3D time window before `T` and sprints
  forward unthrottled. Every decoded frame is archived into the event ring, so
  after the sprint the 3D history is rebuilt from the ring and shows the full
  `[T - window, T]` span instead of a single acquisition frame. The user's
  replay speed is restored when the target frame is displayed.
- **The 2D view never overshoots the seek target.** During the sprint, the
  first frame whose window reaches the target is displayed; later frames only
  feed the 3D history. Frames that arrive after replay is paused (in-flight
  packets, sprint leftovers) are added to the 3D history but do not advance
  the paused 2D display.
- **Backward steps keep the 3D history.** Stepping back through the frame
  snapshot history re-anchors the 3D summary to the older frame's end
  timestamp without clearing retained history, so the look-back window stays
  full. Only when the retained history no longer covers the snapshot's window
  does the view fall back to that single frame.

### Acquisition time during replay

The `Settings -> Acquisition time` slider applies to the running pipeline
immediately (it is a host-side preview parameter, not a sensor setting, so it
does not go through Apply Settings — which replay mode locks out). While
replay is paused, releasing the slider rebuilds the displayed frame at the
same position with the new window.

### Preview-thread load shedding

If the preview-frame queue is already full when the preview thread reaches the
next frame boundary, the thread drops that frame before constructing a
`PreviewFrame`. The per-frame drop counter still records the loss, but the
thread avoids building a frame object and reallocating/recycling image buffers
for work the GUI cannot consume anyway.

Images that are shown have all of their events:

- **A file waits for the preview.** The reader takes the next packet only when
  the preview thread has a free buffer (`PacketStreamCamera::can_wait`). A
  sprint or a paused image therefore never leaves packets out. Cameras cannot
  wait, and a recording never waits for its preview: both still leave out
  preview packets and count them (`preview_packet_drops`).
- **An image keeps all of its events or none.** Whether events are needed is
  decided at the start of an image. A plugin that is switched on in the middle
  of one starts with the next.
- **An image without events is not analyzed as an empty one.** Live analysis
  skips it with a warning. A paused replay builds the image again, with its
  events.

## Scope

- Recording stays unchanged.
- Live camera mode keeps the manual preview-rate control.
- Replay progress still uses byte position because it remains a good seek/progress metric.
- Plugin APIs (`EventStore`, `PreviewFrame`, host views) do not change.

## Files

| File | Role |
|---|---|
| `augur-core/src/replay.rs` | raw EVT3 timestamp-based replay pacing |
| `augur-core/src/decoded_replay.rs` | decoded-event timestamp-based replay pacing |
| `augur-core/src/pipeline/decoder.rs` | queue-aware preview-frame drops, images with all or none of their events |
| `augur-core/src/pipeline/stream_loop.rs` | files wait for the preview |
| `augur-runtime/src/worker.rs` | no live analysis of images without their events |
| `augur-gui/src/app/capture_replay.rs` | replay pipeline wiring, effective replay display cadence, settings UI note |

## Verification

- `cargo fmt --all`
- `cargo test -p augur-core speed_epoch_reset_restarts_throttle_baseline`
- `cargo test -p augur-core speed_epoch_reset_restarts_decoded_replay_baseline`
- `cargo check -p augur-gui`
