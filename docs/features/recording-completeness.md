# Recording completeness

Recordings are unrecoverable if they have gaps: the events that were never read
off the camera do not exist anywhere. This brief describes what the capture path
does to avoid gaps, and — where a gap is unavoidable — how the system reports it
instead of hiding it.

Related: [ADR 030](../adr/030-recording-completeness-accounting.md),
[ADR 023](../adr/023-split-control-and-stream-transport.md),
[ADR 013](../adr/013-self-describing-recording-metadata.md),
[ADR 025](../adr/025-analysis-runs-primary-interface.md),
[ADR 042](../adr/042-native-plugin-cameras.md),
[Performance safeguards](./performance-safeguards.md).

## The capture path

```
camera ──USB bulk IN──▶ AsyncBulkStreamReader ──▶ stream loop ──▶ disk queue ──▶ writer ──▶ drive
          (64 queued         (+64 spare              (raw buffer     (2,048 ×
           transfers)         buffers)                pool)           64 KiB)
```

| Buffer | Size | Bridges at 200 MB/s |
| --- | --- | --- |
| USB transfers queued in the operating system | 4 MiB | 20 ms in which the reader thread does not run |
| Raw buffers between reader and drive | 128 MiB | 0.6 s in which the drive takes no data |

Everything left of the disk queue is lossless by contract. The preview branch
that hangs off the stream loop is explicitly best-effort and may drop packets;
that never affects the recording.

### The transfer queue never runs dry on a downstream stall

The reader keeps 64 bulk IN transfers queued in the kernel, or as many as the
system allows, so there is no dead time between reads. It owns a spare buffer per transfer, so a completed
transfer is re-armed *immediately* and its filled buffer is queued for delivery
separately — re-arming never waits for the pipeline to hand a buffer back.

While the raw-buffer pool is empty the stream loop calls
`PacketStreamReader::service`, which reaps completions and re-arms transfers
without delivering a packet. Without this the loop would park on the pool and
stop servicing libusb altogether, the endpoint would run dry, and a short disk
hiccup would turn into a much longer camera-FIFO overflow.

Timed-out and cancelled transfers keep the bytes the device already sent.

### The reader runs before other work

On a busy computer a thread of normal rank can wait for tens of milliseconds,
longer than the queued transfers bridge. During a recording the reader therefore
runs in the real-time class on macOS and with a raised priority on Windows and
Linux. The thread that writes the file is raised as well on Windows and Linux,
because the buffer fills up when it has to wait. So is the thread that reads a
camera of a plugin. Linux only allows this to users
with a matching limit, see
[Getting Started](../getting-started.md#linux-recording-while-the-computer-is-busy).
The computer also does not go to sleep on its own.

### Stopping does not truncate

At stop the reader usually still holds transfers that completed but were never
delivered. `PacketStreamReader::take_buffered_packet` hands those over, and the
stream loop drains them into the disk queue before the reader is torn down. The
disk thread already drains until the stream thread drops its sender, so nothing
accepted by the reader is lost to the stop flag.

The drain is bounded (500 ms, 256 packets). The camera is not guaranteed to have
stopped streaming yet — the control thread stops it on its own tick — so a
reader that keeps re-arming transfers could otherwise keep producing packets
forever. The drain flushes what the host already held; it does not keep
recording.

Regression tests: `packets_already_received_by_the_reader_reach_the_recording_after_stop`
and `disk_writer_persists_packet_accepted_after_stop_request`
(`augur-core/src/pipeline/tests.rs`).

### What is in the file when something goes wrong

The writer hands its data to the operating system every second, and the drive is
asked every 5 s to store what it has. At the end of a recording the whole file is
confirmed by the drive: **Statistics** shows this as **Safely on the drive**, and
`augur record` waits for it.

| Event | What is in the file | What you see |
| --- | --- | --- |
| Settings are refused, or the preview fails | Everything, the recording goes on | A warning |
| The camera is unplugged | Everything up to that point | An error, the recording ends |
| The drive is full | Everything that fitted | An error, the recording ends. A warning comes before, when less than 10 minutes or 2 GB are left |
| Closing the app during a recording | Everything up to that point | The app asks first |
| `Ctrl+C`, `SIGTERM`, or a closed terminal ends `augur record` | Everything up to that point | The normal summary |
| The program crashes or is killed | All but at most the last second | The sidecar keeps `finished = false`, and opening the file shows a notice |
| Power cut or a crash of the operating system | All but the last seconds, usually 5 to 10 | The same |
| The drive is unplugged | What it had stored until then | An error, the recording ends |

A file that breaks off in the middle of an event opens up to the last whole
event. This holds for `.raw`, `.es`, and `.dat`.

The sidecar is written at the start with `finished = false` and replaced as a
whole at the end, so it never exists half-written.

Tests: `augur-core/src/pipeline/recording_safety_tests.rs`. They stop and fill
drives, kill the program, and crash single threads.

### A recording starts with its own data

If a program that streams from an EVK4 is killed, the camera keeps some of its
old events and sends them at the start of the next session. Their timestamps are
ahead of the restarted camera clock, which delayed the first preview image by up
to 16 s and put foreign events into the recording. Opening the camera now
discards this data before streaming starts. Recordings made before this change
can still contain such events at the beginning.

### Natural decoded EOF

Natural EOF from a finite decoded source is normal completion. The GUI preserves
the final visible pixels and consumes the final plugin analysis result before
finalizing the recording and returning to Idle. The CLI likewise finalizes the
writer and sidecar and exits without requiring `--duration-s` or `Ctrl+C`.

## What is measured

The raw-buffer pool is the pipeline's backpressure. While it is empty the
recording path cannot accept data, and the transport only buffers a bounded
amount. A long wait can overflow the camera FIFO; these host counters warn of
possible gaps rather than proving device-side loss. Every wait is recorded:

| `PipelineStatsSnapshot` field | Meaning |
| --- | --- |
| `raw_pool_starvation_events` | How often the recording path could not accept the next packet |
| `raw_pool_starvation_max_us` | Longest single stall — the headline integrity number |
| `raw_pool_starvation_us` | Total time unable to accept data |
| `source_packets_dropped` | Packets the camera driver lost before the host read them; `None` when the driver keeps no count |
| `triggers_not_recorded` | Trigger edges missing from a decoded recording, because `.es` and `.dat` store no triggers |
| `stop_drain_packets` | Packets recovered from the reader at stop |
| `bytes_total` | Ingress payload bytes, including packets recovered at stop; excludes the file header |
| `events_total` | Events in the file, counted by the writer. In a preview without a recording, events that arrived |
| `events_outside_sensor`, `events_moved_in_time` | Decoded events that were left out because their pixel does not exist, or stored with the time of the event before them |
| `recording_closed` | The file was written to its end |
| `disk_queue_high_water`, `disk_queue_capacity` | Maximum observed queued writer packets, and the room for them |
| `disk_write_max_us` | Longest single write or flush |
| `disk_write_p95_us`, `disk_write_p99_us` | Recent host buffered write/flush duration; not physical storage latency |

`PipelineStatsSnapshot::recording_may_have_gaps()` is the single question a
caller should ask. `recording_warnings()` returns the reasons as sentences; GUI
and CLI show the same text.

The driver count comes from camera plugins (see
[Camera Plugins](./camera-plugins.md)). The built-in EVK4 driver has none.

## Where it is reported

- **GUI** — **View ▸ Statistics** says "No gaps detected" or "Possible gaps" with
  the reasons, and shows how full the buffer got. The footer marks possible gaps
  while the recording runs, and a message appears at the end.
- **CLI** — `augur record` prints the final counters after the last data was
  written: events, bytes, queue occupancy, stalls, writer times, recovered
  packets, and shutdown duration. Reasons for possible gaps follow as `WARNING`
  lines. Without any, it says "No gaps detected."
- **The recording itself** — the `.toml` sidecar carries `reader_stall_events`,
  `reader_stall_max_us`, and `reader_stall_total_us`. `reader_stall_events = 0`
  is a positive claim that the file was recorded without a single stall; absent
  fields mean the recording predates this accounting. `driver_packets_dropped` is
  present when the camera driver keeps a count, `triggers_not_recorded` when
  trigger edges are missing from the file. `finished` says whether the file was
  closed properly, and `settings_changes` lists settings that were applied during
  the recording.

## Live analysis is sampled, and says so

Live plugin output is best-effort by design (ADR 025): the GUI drains the
preview channel to the newest frame and dispatches only that frame to the
plugins, so a live series contains one sample per *processed* window, not per
accumulation window. That is a deliberate trade for GUI responsiveness, but a
sparsely sampled series looks exactly like a complete one.

The live-analysis notice therefore quantifies it, e.g. "Live plugin output is a
preview covering 1 of 16 accumulation windows (6 %), so live series have gaps —
start an analysis (Analysis ▸ New Analysis…) for exact, gap-free results."

**Complete measurement series come from analysis runs**, which tile the whole
recording into fixed windows and process every one of them
(`augur-runtime/src/offline.rs`). Live output is for watching, not for
measuring.

## External preview consumers are not capture paths

The same sampling rule applies to preview frames consumed by external plugins:
live delivery is best-effort and must not be presented as a gap-free recording.
The ImageJ Bridge plugin, for example, drops frames when ImageJ cannot keep up
and reports how many on its card. For host-owned gap-free outputs, use TIFF
export or a deterministic analysis run rather than a sampled live preview.

## Known limits

- The stall counter is host-side. It cannot observe a device-side FIFO overflow
  with another cause. A camera plugin can report losses its driver sees; the
  EVK4 transport has no such counter.
- "No gaps detected" therefore means that the computer kept up. It does not prove
  that the sensor sent every event. At very high event rates the sensor itself
  drops events. Use a region of interest or less sensitive settings there.
- If the sustained disk write rate is below the camera's event rate, the 128 MiB
  in-flight budget only delays the loss. The system will report it, but it
  cannot prevent it. Record to an internal SSD.
- Closing the lid of a laptop puts it to sleep and interrupts the recording.
- The USB transfers and the thread priority could so far only be tested without
  a camera.
