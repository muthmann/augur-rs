# AugurRS SDK Overview

AugurRS is a Rust workspace for event cameras on macOS, Linux, and Windows. This page maps its crates and
the guarantees they give. To write a plugin, start with the [authoring guide](./plugin-authoring-guide.md).

## Crates

| Crate | Role |
|---|---|
| `augur-event-types` | Compact event and trigger types, the event ring, and the `EventSource` trait |
| `augur-core` | Camera traits, configuration, recording and preview pipeline, file formats, replay, TIFF export |
| `augur-prophesee` | EVK4 USB transport and IMX636 register programming |
| `augur-plugin-api` | Plugin ABI, safe plugin traits, settings schema, host-view contract |
| `augur-runtime` | Plugin discovery and loading, the live analysis worker, offline analysis |
| `augur-update` | Update checks, downloads, and checksum verification |
| `augur-cli` | The `augur` command, see [CLI Usage](../cli.md) |
| `augur-gui` | The `AugurRS` desktop app, see [GUI Usage](../gui.md) |

`augur-core` contains no plugin loading and no domain-specific analysis. Neither the GUI nor the CLI knows
individual plugins.

## Cameras

The EVK4 driver is built in. It speaks the Treuzell protocol over `rusb` and programs the IMX636: five bias
offsets, hardware ROI, 64 pixel-mask slots, the STC and Trail filters, the trigger input, and monitoring.

Other cameras are [plugins](./camera-plugins.md). A camera delivers either a raw EVT 3.0 packet stream or
batches of decoded events, and declares which settings and trigger channels it has.

## Pipeline

A raw packet stream passes through separate threads with bounded queues:

| Thread | Input | When it falls behind |
|---|---|---|
| USB reader | device | waits for a free buffer; the wait is counted |
| Disk writer | lossless queue, 256 buffers | the reader waits, nothing is discarded in the host |
| Preview decoder | lossy queue | drops preview packets and counts them |
| Camera control | settings, monitoring | never pauses the reader |
| Telemetry writer | monitoring samples | the recording continues |

Cameras with decoded batches use one worker that reads, records, and previews in sequence.

- The output file is created before streaming starts, so an unwritable path fails early.
- A USB timeout is normal: a still scene produces no events.
- What the capture path could not accept is measured and written to the sidecar, see
  [Recording Completeness](./recording-completeness.md).
- Plugins run on a worker in `augur-runtime`, never on the GUI thread.

The complete list of threads and channels is in the
[Investigation Thread And Execution Model](./investigation-thread-and-execution-model.md).

## Files and Configuration

- [Recording Format](../recording.md): `.raw`, `.es`, or `.dat`, plus a `.toml` sidecar
- [Replay](./raw-replay.md): supported input formats and their limits
- [Configuration](../configuration.md): the TOML sections shared by GUI and CLI

## Related Decisions

- [ADR 030](../adr/030-recording-completeness-accounting.md): how recording losses are avoided and counted
- [ADR 040](../adr/040-v3-generic-neuromorphic-architecture.md): generic v3 architecture
- [ADR 042](../adr/042-native-plugin-cameras.md): camera plugins
