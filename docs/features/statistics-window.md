# Statistics Window

`augur-gui/src/statistics.rs` holds everything the application says about how it is running: the line below the image, the
window `View ▸ Statistics`, and the message after a recording. The [guide](../gui.md#statistics) explains the values to
users.

## Rules

- **The first line answers the main question:** is the recording complete? "No gaps detected" means that the computer took
  over everything the camera delivered. It does not claim more, see [Recording Completeness](./recording-completeness.md).
- Every value has a name in plain words and an explanation on hover. Values without a meaning at the moment are left out.
- Numbers that only help developers are in a closed section at the end. **Copy report** has all of them as text.
- Warnings about free space come from the rate of the last second, at less than 10 minutes or 2 GB.
- **Safely on the drive** says *yes* only after the drive has confirmed the whole file. This runs on its own thread.

## Sources

| Value | From |
| --- | --- |
| Events, bytes, buffer, pauses of the drive | `PipelineStatsSnapshot`, counted by the writer |
| Preview and timings | `augur-gui/src/preview_perf.rs` |
| Free space | `augur_core::pipeline::free_space`, every 3 s |
