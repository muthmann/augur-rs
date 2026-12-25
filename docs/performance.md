# Performance

AugurRS is designed around a small set of architectural choices that keep capture reliable and latency predictable.

For proposed improvements, code evidence, primary sources, and baseline checks,
see the [efficiency literature review](./performance-literature-review.md).
The [implementation results](./performance-results.md) give the per-task
comparison, tests, reproduction commands and measurement limits.

## Pipeline Architecture

The recording pipeline separates its work into dedicated threads:

1. **USB reader** — pulls raw EVT3 packets from the EVK4 as fast as the device delivers them. During a recording, macOS and Windows run it before other work
2. **Disk writer** — receives packets through a bounded queue of 128 MiB and counts the events in the file. A drive may pause for about 0.6 s at 200 MB/s. Only when the queue is full does the reader have to wait
3. **Preview decoder** — receives packets through a lossy channel (`try_send`). Frames are dropped rather than blocking the USB hot path
4. **Camera control** — applies settings and reads sensor monitoring, so neither pauses the USB reader

Cameras that deliver decoded events use one worker instead, which reads, records, and previews batch by batch.
See [Investigation Thread And Execution Model](./features/investigation-thread-and-execution-model.md) for the full list.

The preview path does not block the USB reader, and capture queue memory stays
bounded. Slow storage or contention for host resources can still exhaust the
buffers and cause device-side event loss. See
[recording completeness](./features/recording-completeness.md) for the available
host-side evidence and its limits. Other application memory, including decoded
replay files and plugin jobs, has separate bounds and behavior.

## Direct Control Path

AugurRS talks to the EVK4 through its own Treuzell USB transport and IMX636 register interface — no C++ bindings, no vendor runtime, no plugin system in the capture path. The result is a short, auditable code path from sensor to disk.

## Runtime Updates Without Restart

Biases, ROI, pixel mask, digital filters, and acquisition window can all be changed mid-session. The external trigger input of the EVK4 is the exception and needs a restart of the preview. Updates are applied through the same register interface without stopping the pipeline or restarting the USB stream.

## What This Means in Practice

- Capture queues do not grow with recording duration
- Preview delivery does not block the capture thread
- The full capture path fits in a single workspace you can read end-to-end
- No vendor SDK initialization is required; the runtime performs plugin discovery separately

## Benchmarking

One stress test records from a stand-in for the camera that cannot wait, at a fixed rate, and compares every byte of
the file afterwards. Measured on 2026-12-25 on an Apple M1 Pro with the internal SSD:

| Load | Result |
| --- | --- |
| 200 MB/s for 20 s | All 4.0 GB in the file, reader at most 0.5 ms late, buffer up to 20 % full |
| 200 MB/s for 15 s while 16 busy processes compete for 8 cores | All 3.0 GB in the file, reader at most 0.4 ms late, buffer 8 % full |

```sh
AUGUR_STRESS_SECONDS=15 cargo test --release -p augur-core --lib \
  performance_recording_at_peak -- --ignored --nocapture
```

On Linux, 200 MB/s for 3 to 5 s in a virtual machine, on 4 cores with 8 busy processes and the file in memory:

| AugurRS may [run before other programs](./getting-started.md#linux-recording-while-the-computer-is-busy) | Result |
| --- | --- |
| Yes | 10 of 10 runs without a gap, reader at most 17 ms late, buffer 4 % full |
| No | In 4 of 10 runs the reader was too late, a camera could have lost events |

The queued USB transfers bridge 21 ms at this rate.

The test covers everything between the USB driver and the file. It does not cover the sensor, the cable, or the USB
driver, so it does not replace a test with a real EVK4.

Formal side-by-side benchmarks against Metavision/OpenEB have not been published
yet. Bounded capture queues, nonblocking preview delivery, and the direct USB
path are structural properties. They do not establish a throughput
figure for a real camera or prove that a recording contains every sensor event.

If you run your own comparisons, control for: hardware model, host machine, USB path (direct USB 3 — avoid hubs), scene, and recording target.
