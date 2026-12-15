# Performance

AugurRS is designed around a small set of architectural choices that keep capture reliable and latency predictable.

For proposed improvements, code evidence, primary sources, and baseline checks,
see the [efficiency literature review](./performance-literature-review.md).
The [implementation results](./performance-results.md) give the per-task
comparison, tests, reproduction commands and measurement limits.

## Pipeline Architecture

The recording pipeline uses three dedicated threads:

1. **USB reader** — pulls raw EVT3 packets from the EVK4 as fast as the device delivers them
2. **Disk writer** — receives packets through a bounded channel with backpressure. If the disk can't keep up, the channel blocks the reader rather than growing memory indefinitely
3. **Preview decoder** — receives packets through a lossy channel (`try_send`). Frames are dropped rather than blocking the USB hot path

The preview path does not block the USB reader, and capture queue memory stays
bounded. Slow storage or contention for host resources can still exhaust the
buffers and cause device-side event loss. See
[recording completeness](./features/recording-completeness.md) for the available
host-side evidence and its limits. Other application memory, including decoded
replay files and plugin jobs, has separate bounds and behavior.

## Direct Control Path

AugurRS talks to the EVK4 through its own Treuzell USB transport and IMX636 register interface — no C++ bindings, no vendor runtime, no plugin system in the capture path. The result is a short, auditable code path from sensor to disk.

## Runtime Updates Without Restart

Biases, ROI, pixel mask, digital filters, and acquisition window can all be changed mid-session. Updates are applied through the same register interface without stopping the pipeline or restarting the USB stream.

## What This Means in Practice

- Capture queues do not grow with recording duration
- Preview delivery does not block the capture thread
- The full capture path fits in a single workspace you can read end-to-end
- No vendor SDK initialization is required; the runtime performs plugin discovery separately

## Benchmarking

Formal side-by-side benchmarks against Metavision/OpenEB have not been published
yet. Bounded capture queues, nonblocking preview delivery, and the direct USB
path are structural properties. They do not establish an end-to-end throughput
figure or prove that a recording contains every sensor event.

If you run your own comparisons, control for: hardware model, host machine, USB path (direct USB 3 — avoid hubs), scene, and recording target.
