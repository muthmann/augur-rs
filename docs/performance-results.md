# Performance review implementation and comparison

> A record of the work from October 2026. Numbers and test counts are those of that day. Capture has changed since: 64
> USB transfers, a 128 MiB buffer, exact event counts, and a raised reader priority. See
> [performance](./performance.md) and [recording completeness](./features/recording-completeness.md) for the present
> state.

Date: 2026-10-21. Baseline: `142ccb3877151a172979c2cec6a5efee599831d0`.
Host: macOS 26.6.2, Apple M1 Pro, arm64, Rust/Cargo 1.95.0, Metal.

The nine prioritized changes in the [review](./performance-literature-review.md)
are implemented. The tests cover their behavior and preservation requirements.
[ADR 038](./adr/038-bounded-analysis-and-replay-performance.md) records the
architecture and Rust API changes. No plugin ABI or recording-format change is
required. No camera configuration, commit, push or installation was performed.
Physical-camera validation remains pending because an EVK4 is unavailable.

## Per-task comparison

Numbers below describe the stated local workload. Reader time, GUI call time,
completed render time, RSS and copied bytes are separate quantities. Their
ratios cannot be added together or treated as whole-application speedups.

| Task | Before | After | Observed result |
| --- | --- | --- | --- |
| 1. Forward RAW traversal | 493.23 ms for CLI analysis with 1,000 windows | 10.17 ms | **48.5× full CLI speedup** on the review's 100k-event, 16×16, no-plugin fixture. Reader-only traversal fell from 464.88 MB to 0.800 MB. |
| 2. Buffered BIN/NPY reads | BIN 430.7 ms; NPY 424.8 ms per 1M-event parse | BIN 3.53 ms; NPY 4.73 ms with 64 KiB buffering | **122× / 90× parser speedup**. Underlying reads fell from about 1M to 214 / 245. |
| 3. Bounded pending analysis | 64 stalled jobs: 358.1 MB of frame payloads; 364.1 MB peak RSS | One pending job: 5.60 MB; 14.1 MB median peak RSS | **64× less pending frame data**, about **96% lower peak RSS** in this isolated backlog probe. Controls and persistent updates retain delivery semantics. |
| 4. Histogram waits | Sparse count histogram request median 3.877 ms, p95 3.967 ms | Cached CPU count request median 0.00163 ms, p95 0.00167 ms | Removes the synchronous GPU wait. Time-surface request median fell from 4.332 to 0.476 ms (**9.1×**); GPU completion still took about 4.4 ms. |
| 5. Count upload choice | 1M uniform events: 2.782 ms and 4.00 MB upload; concentrated events: 5.459 ms | Count plane: 1.576 ms and 1.843 MB; concentrated case: 1.643 ms | **1.76× / 3.32× completed render speedup** for these dense cases, 54% fewer upload bytes. Sparse input retains the event path. |
| 6. Retained 3D data | 100k-point orbit: 2.4 MB instance upload per render; 4.565 ms | No instance upload for camera-only changes; 3.935 ms | **100% of repeat instance upload traffic removed**, **1.16× render speedup** (14% less elapsed time) in this component test. Unchanged panes submit no new render. |
| 7. File-backed decoded replay | 10M-event eager BIN: about 163 MB peak RSS | Bounded source: 12–24 MB peak RSS; decoded cache capped at 8 MiB | **85–93% less peak RSS** in separate-process probes. Large BIN first frame improves; NPY opening, full scans and seeks have tradeoffs below. |
| 8. Borrowed retained history | 240 MB of history cloned across 30 passes | Zero inline-history bytes copied | **100% of those repeat copies removed**. Descriptor access median was 9.9 µs versus 4.40 ms for cloning; this excludes plugin processing and initial archival. |
| 9. Producer notifications | Preview has a 2 ms stop timer; dataset GUI polling schedules up to 1,200 checks per minute | Preview waits for packets/shutdown; stable worker state requested zero repaints in 60 s | Removes those timer-driven preview checks and stable worker repaint requests. Service ticks remain active. No physical-camera energy saving is inferred. |

The table uses medians across three fresh release-test processes, except the CLI
comparison, which uses 11 alternating process trials. Parser and file-opening
cases also contain five trials within each process. GPU cases exclude three
warmup frames. Raw samples and commands are retained in the linked JSON files.

## RAW analysis

The CLI comparison includes process startup, accumulation, progress output and
export orchestration. It uses the exact fixture and SHA-256 from the review,
an empty plugin directory, and fresh output directories. OS caches are warm.
The small 16×16 geometry does not represent the per-window cost of a full sensor.

| Windows | Window width | Before median [min, max] | After median [min, max] | Ratio |
| --- | --- | --- | --- | --- |
| 10 | 10,000 µs | 12.44 [12.03, 13.99] ms | 8.31 [7.67, 9.60] ms | 1.50× |
| 100 | 1,000 µs | 58.07 [56.50, 59.65] ms | 9.20 [8.21, 30.97] ms | 6.31× |
| 1,000 | 100 µs | 493.23 [490.41, 588.93] ms | 10.17 [9.01, 14.45] ms | 48.48× |

A separate reader-only fixture includes one padding byte. For 1,000 windows,
the cold range reader decoded 464,880,913 bytes; the forward reader decoded
800,001 bytes exactly once. Reader-only times were 490–512 ms versus
1.541–1.544 ms across three processes. These numbers isolate traversal and must
not be substituted for the complete CLI result.

The regression fixture also runs an FFI plugin against the cold reader/full
accumulator and the forward reader/headless accumulator. Exported JSON is byte
identical and records every window, CD event, trigger and total pixel count.
Cancellation after traversal starts aborts the forward reader; it must be
reopened before retrying, so a retry cannot silently skip consumed events.

Data: [final CLI trials](./benchmarks/performance-offline-final-measurements.json),
[earlier independent CLI trials](./benchmarks/performance-offline-measurements.json),
[reader and other component trials](./benchmarks/performance-measurements.json).

## Buffered reads and bounded file storage

At 1M records, underlying BIN reads were 1,000,001 without buffering and
1,709 / 214 / 54 with 8 / 64 / 256 KiB buffers. NPY used 1,000,004 and
1,954 / 245 / 62 reads. Production uses 64 KiB buffering. Across the final three
processes, BIN parser medians were 428.4–435.1 ms unbuffered and 3.508–3.530 ms
buffered; NPY was 424.3–425.4 ms and 4.588–4.875 ms.

Large fixed-record cache pages also use a reusable encoded block. The first
cache experiment showed a per-record call cost. Block parsing reduced BIN
sequential-copy time from 8.727 to 5.360 ms and NPY from 7.889 to 5.398 ms. It
keeps a single encoded page, at most 256 KiB, beside the decoded cache.

These comparisons use buffered eager storage as the file-backed reference,
so parser buffering is not counted twice:

| 1M-event format | First usable frame, eager → backed | Sequential range copies, eager → backed | Seek p95, eager → backed |
| --- | --- | --- | --- |
| BIN | 3.492 → 0.221 ms | 1.367 → 5.360 ms | 0.002 → 0.133 ms |
| NPY | 5.986 → 6.476 ms | 1.374 → 5.398 ms | 0.002 → 0.132 ms |
| HDF5 deflate, indexed | 23.058 → 1.776 ms | 1.680 → 19.656 ms | 0.002 → 0.575 ms |
| HDF5 ECF, indexed | 11.106 → 1.576 ms | 1.619 → 7.788 ms | 0.002 → 0.199 ms |
| HDF5 deflate, no indexes | 22.527 → 0.551 ms | 1.680 → 19.089 ms | 0.002 → 1.224 ms |
| HDF5 ECF, no indexes | 11.510 → 0.361 ms | 1.655 → 7.548 ms | 0.002 → 0.442 ms |

The bounded path is a memory/startup tradeoff, not a universal throughput gain.
NPY still scans to validate timestamps and infer geometry. Small files keep the
eager path. HDF5 without geometry also needs a bounded-memory inference scan.
Eager copies above read already decoded RAM; backed copies include parsing or
decompression and cache replacement.

For 10M BIN events, three separate eager processes peaked at 162.9–163.0 MB;
backed processes peaked at 11.8–24.0 MB. Backed first-event access took
0.81–0.91 ms versus 45.5–48.1 ms for eager loading. The decoded event cache stays
within 8 MiB and each sparse index within 4,096 entries. Caller-owned responses,
OS file caches and HDF5 internal decompression buffers are separate costs.
Input timestamps must be nondecreasing; sparse BIN/HDF5 metadata probes do not
constitute a complete ordering scan of an otherwise malformed file.

Data: [final block/cache/memory trials](./benchmarks/performance-bulk-measurements.json),
[initial cache and HDF5 trials](./benchmarks/performance-measurements.json).

## GUI, overload and idle behavior

The GPU tests ran on **Apple M1 Pro / Metal**, with timestamp queries available.
They verify event/plane image parity, separately saturated ON/OFF counts, signed
counts, invalid coordinates, stale readback tags and bounded pending reads.
Mode, decay, geometry and session changes invalidate old histogram completions.
Count upload changes preserve the separate GPU time-surface state.

At 1280×720 with 1,000 sparse events, the event path took 1.354 ms versus
1.587 ms for a plane and uploaded 4 KB versus 1.843 MB. At 1M events the plane
won, especially for concentrated input. Runtime selection learns **CPU
preparation/submission cost**, uses byte-volume priors and a switching margin,
and probes comparable alternatives. It does not label CPU submission time as
completed GPU time or guarantee an optimum on every adapter/distribution.

The histogram comparison reconstructs the former synchronous count compute and
readback path for measurement. Counts come from the same planes and agree
exactly. For time surfaces, asynchronous GUI call p95 was 0.552–0.899 ms,
compared with 4.363–4.529 ms when waiting. Completion p95 was still
4.387–4.737 ms. The gain is removal of a GUI wait, not faster GPU computation.
These are request-component measurements. The separate root-callback probe
below does not isolate histogram behavior or native-window presentation.

The 3D component comparison includes CPU instance packing/upload and completed
GPU rendering while orbiting a retained scene. It excludes UI scene generation.
At 12k points it improved about 4%; at 100k, about 1.16× (14% less elapsed time). The 18-render 100k-point
probe removed 43.2 MB of repeat uploads. Tests also cover unchanged panes,
resize, selection, data/style changes and separate popup targets; scene keys
cover ROI, visibility, history/anchor and dataset generation.

A separate **complete root GUI callback** probe exercises the actual app at
1440×900 with 12k/100k points, all three layouts and a fixed line dataset on/off.
It uses offscreen Metal, an empty temporary plugin directory, five warmup
updates and 80 measured updates per case in each of three fresh processes.
The reference forces scene reconstruction and instance upload on each update;
it is a reconstruction of that former behavior, not a full baseline executable.
GPU completion is awaited outside the timed callback to prevent queue growth.
The native event loop, egui compositor and presentation are excluded.

Selected medians across the three process results are shown below. Each cell
is **median process mean / median process p95 / median process p99, in ms**.

| Points, dataset, layout | Rebuild each update | Retain scene |
| --- | --- | --- |
| 100k, off, 3D only | 2.380 / 3.112 / 3.528 | 0.967 / 2.625 / 8.168 |
| 100k, on, 3D only | 2.370 / 3.385 / 3.511 | 0.920 / 3.347 / 6.935 |
| 100k, off, split | 2.380 / 2.560 / 2.852 | 1.882 / 3.765 / 8.797 |
| 100k, on, split | 2.339 / 2.557 / 2.812 | 2.414 / 6.051 / 7.222 |
| 12k, off, split | 1.203 / 1.927 / 2.457 | 2.366 / 4.217 / 14.104 |

Retention reduces data traffic, but this callback experiment does **not** show
consistent tail-latency improvement. Some split-view cases became slower, and
p99 varied substantially between runs. No general full-GUI speedup is claimed.
A native frame trace is needed to separate scheduling, renderer backpressure
and panel work. Data: [all callback trials](./benchmarks/performance-gui-measurements.json).

The backlog probe pauses consumption while submitting 64 complete frames.
Pending payloads fell from 358,088,704 to 5,595,136 bytes. Optimized peak RSS was
14.1 MB median (14.1–25.2 MB range), compared with 364.1 MB. A separate real FFI
slow-plugin test checks retained history, persistent updates, latest results and
control acknowledgement after the plugin is released. Queue bounds cannot
interrupt an indefinitely blocked plugin. Reliable controls/host requests and
arbitrary plugin state have their own memory costs.

The 60-second worker run requested **zero idle repaints**, retained 1,111 service
ticks, and delivered an injected analysis result in 67 µs. Shutdown took 288 µs.
Reported process CPU time rose from 0.01 to 0.05 s. This is a synthetic idle
worker run, without a camera or GUI, and is not a power/energy measurement.
Packet-receiver tests separately verify blocking, update/disconnection wakeup,
shutdown and draining already queued packets. Polling providers retain a GUI
fallback; the camera-less 50 ms plugin service contract and USB servicing remain.

Four additional 60-second probes run the actual root GUI callback driver with
an empty temporary plugin directory and offscreen Metal: idle/paused replay,
with/without a fixed host dataset snapshot. The driver honors repaint deadlines
and producer callbacks rather than imposing a periodic UI update. All four
runs requested **zero repaints and zero GUI updates** during the stable minute.
An injected worker result then reached the GUI in 0.624 / 0.926 / 5.581 / 7.189 ms;
shutdown took 0.807 / 0.831 / 1.128 / 1.684 ms respectively. Process CPU time
rose by 0.03–0.04 s per minute (the worker's service ticks remain active).
These one-run probes establish notification behavior for this fixture, not
native window-system wakeups, GPU utilization or energy use. Data:
[GUI idle trials](./benchmarks/performance-gui-idle-measurements.json).

An Instruments Activity Monitor trace of the paused/dataset fixture recorded
**1,098 process idle wakeups in 61.45 s**, including startup, and 123.75 ms total
CPU time. The reported steady CPU median was about 0.030% of one core. Zero
GUI repaints therefore does **not** mean zero process wakeups: the retained
plugin service deadline still runs. This trace has no matched baseline or direct
energy metric. The [exported process samples](./benchmarks/performance-gui-activity-measurements.json)
retain the counters and command without unrelated process data.

GUI diagnostics now expose complete root-update p95/p99, producer-to-acceptance
frame age and displayed-frame age. Optional asynchronous GPU render-pass timing
is off by default. It excludes event accumulation, staging, the egui pass and
presentation. Writer diagnostics expose p95/p99 of the last 2,048 **host buffered
write/flush calls**, not physical device I/O latency. `shutdown_with_stats`
returns counters after all transfer draining and writer flushing; CLI capture
prints those final counters, queue high-water, starvation and shutdown duration.
A stop-drain regression checks that the returned byte count includes the tail.
That regression exposed a prior counter omission: drained packets were written
but absent from `bytes_total`. They now update ingress and queue counters too.

## Headless work and profiling overhead

Headless accumulation omits preview-only ON/OFF planes and histogram caches,
while preserving the total pixel plane, counts, raw events and triggers.
Across three release processes, 12k-event windows improved 3.3–3.8× without raw
retention and 3.8× with it. At 1M events, improvements were 2.18–2.24× and
2.42–2.50×. These are accumulator-only timings. About 3.75 MB of preview-plane
and histogram initialization traffic is avoided per 1280×720 window.

Writer timing samples are recorded on the existing writer statistics path.
Percentile sorting runs **after** the shared capture-statistics lock is released.
The isolated update primitive took about 0.65 ns without samples and 3.22 ns
with the bounded sample ring. A full snapshot averaged 0.95 µs with samples
versus 0.07 µs without. This excludes I/O and concurrent lock contention; it is
not a live capture overhead estimate. No new USB-loop profiling lock was added.

## Release profile experiment

The opt-in `release-thin` profile enables ThinLTO and one codegen unit. With the
same runtime edit and dependencies cached, rebuilding runtime + CLI took
7.42 s under default release and 23.73 s under ThinLTO (**3.2× longer**).
The CLI binary shrank from 6.18 to 5.10 MB, about 17.5%.

Eleven alternating RAW process trials showed only 1.01× for 100/1,000 windows
and 1.04× for 10 windows, with overlapping timing ranges. This does not justify
changing the shipping profile. Portable release defaults remain unchanged.

Data: [build cost](./benchmarks/performance-profile-measurements.json),
[profile runtime trials](./benchmarks/performance-profile-runtime-measurements.json).

## Regression coverage and reproduction

| Task | Tests added or extended |
| --- | --- |
| 1 | Exact cold/forward ranges; duplicate boundaries; trigger-only/empty windows; rollover; odd word splits; padding; nonzero start/end; partial tail; cancellation/reopen; byte-identical FFI plugin exports |
| 2 | Buffered/direct parser equality; geometry; malformed magic/version/header/size/dtype/negative timestamps; capacities and underlying read counts |
| 3 | Slow FFI plugin and paused consumer; admission replacement; persistent merges and clear/full-seed barriers; epochs, receipts, delayed cursor attachment and history eviction |
| 4 | CPU/GPU count parity; saturation and polarity; async pending limits; mode/decay/session/geometry invalidation; supported GPU timestamp completion |
| 5 | Cost learning and switching margin; sparse/dense/concentrated render cases; image parity and retained time-surface continuity |
| 6 | Scene-key invalidation and GPU instance retention for idle/orbit/resize/popup/selection/data/style; ROI/history/dataset key changes |
| 7 | Eager/backed exact events/ranges/seeks; bounded eviction and encoded staging; cancellation; HDF5 indexes/offsets/absent indexes, deflate and ECF; fresh-process missing-filter error |
| 8 | Borrowed pointer identity and zero inline copies across multiple plugins/passes, then eviction/reset; upstream materialization sharing |
| 9 | Explicit packet/shutdown/disconnection delivery and drain; stable-state notifications; worker and actual offscreen GUI idle/paused cases with datasets on/off; injected update and shutdown after 60 s |

Final verification passed **431 workspace tests**, two separately invoked
installed-ECF tests, actual Metal regressions, strict all-target Clippy,
no-default GUI compilation and formatting. The ignored release probes were run
separately and their complete outputs are in the measurement files.

Run correctness, lint and format checks with the pinned compiler:

```sh
HDF5_DIR=/opt/homebrew HDF5_PLUGIN_PATH="$HOME/.local/share/hdf5/plugin" \
  cargo test --workspace --all-features --locked --offline
HDF5_DIR=/opt/homebrew HDF5_PLUGIN_PATH="$HOME/.local/share/hdf5/plugin" \
  cargo test -p augur-core --features hdf5 ecf --locked --offline -- \
  --ignored --nocapture --test-threads=1
HDF5_DIR=/opt/homebrew cargo clippy --workspace --all-targets --all-features \
  --locked --offline -- -D warnings
cargo check -p augur-gui --no-default-features --locked --offline
cargo fmt --all -- --check
```

HDF5 paths above are this host's setup. The optional tests require an installed
ECF filter; Metal tests require adapter access. See [HDF5 support](./features/hdf5-file-support.md).

Run the release comparisons sequentially, after other builds stop:

```sh
HDF5_DIR=/opt/homebrew HDF5_PLUGIN_PATH="$HOME/.local/share/hdf5/plugin" \
  python3 scripts/benchmark-performance.py --repeats 3 --include-idle \
  --out /tmp/performance-measurements.json
# Select affected cases when repeating a specific experiment:
HDF5_DIR=/opt/homebrew HDF5_PLUGIN_PATH="$HOME/.local/share/hdf5/plugin" \
  python3 scripts/benchmark-performance.py --case binary_reads_and_backing \
  --case peak_memory_backed --repeats 3 --out /tmp/file-backed.json
cargo build -p augur-cli --release --locked --offline
python3 scripts/benchmark-offline.py --before /path/to/baseline/augur \
  --after target/release/augur --trials 11 --out /tmp/offline-comparison.json
cargo build -p augur-cli --profile release-thin --locked --offline
```

The saved baseline CLI SHA-256 was
`a7a950af745f4df5b1c73b99d7f126896cb0a42e8b423ab5859e170f7d890da0`.
The CLI JSON records both executable hashes and checks the review's fixture
hash. Component JSON records commands, every process result and peak RSS.
Small samples establish local observations, not cross-platform guarantees or
rare-tail confidence bounds. No OS-cache eviction was performed.

## Conditional later work and remaining measurement limits

The review distinguishes the nine proposals from later, evidence-gated options:

- Arbitrary RAW seek indexing needs complete EVT3 checkpoints or verified
  resynchronization. This change implements the forward-reader task; the cold
  arbitrary-range reader remains. A byte offset alone is not a valid checkpoint.
- This change kept eight asynchronous transfers, the 256-buffer pool, stop-drain
  behavior and USB servicing. Existing partial-transfer/drain tests remain.
  Queue sizing and physical ingress under competing disk I/O still need camera
  burst/stall traces; no new pool size is justified by these replay results.
- Transport ownership transfer, statistics-lock replacement, allocators, SIMD
  and concurrent plugins require a profile that proves a material bottleneck.
  No such change is implied by copy-volume arithmetic or a different workload.
- 3D LOD/culling/compute rasterization are later options. Retention removes
  unchanged work while preserving point populations and linked selection.
- PGO requires representative camera, replay, sparse/dense and plugin training
  workloads on every shipped target. Those data are not available here, so PGO
  is not a shipping default. The measured ThinLTO option remains available.

The installed Instruments `Power Profiler` rejected a trace with the diagnostic
that it does not support macOS and requires iOS/iPadOS. No energy values were
obtained from it. The exact command and error are retained in
[profiler availability](./benchmarks/performance-profiler-availability.json).

Physical-camera/dark-camera runs, native GUI energy traces, cold-storage I/O
and cross-platform timing were not performed. The available offscreen callback
and worker probes do not establish native frame p95/p99, sensor-to-display
latency, device energy savings or recording completeness. The user confirmed
that an EVK4 cannot be connected for this run; those checks remain pending.

The [capture comparison script](../scripts/benchmark-capture.py) is ready for a
connected EVK4. It alternates quiet-storage and competing-write trials, retains
configuration/sidecar/counter evidence in JSON, and removes its own temporary
recordings and bounded 256 MiB load file. Its success, CLI-failure,
launch-failure and interruption cleanup paths were checked with a stand-in executable; that is not a
camera validation. It applies the explicitly supplied config to the camera.
Use the same scene and config for each comparison; `--scene` is an operator
label and does not verify darkness.

```sh
python3 scripts/benchmark-capture.py --binary target/release/augur \
  --config /path/to/approved-camera.toml --work-dir /path/to/recording-volume \
  --duration-s 60 --trials 3 --scene covered-lens --out /tmp/dark-capture.json
```

Verification status for the complete request:

- All nine primary code changes and their automated regression tests are in place.
- Local release comparisons, GUI callback tails, offscreen idle/paused probes,
  headless accumulation and build-profile experiments are recorded above.
- Physical live/dark-camera capture under competing I/O is pending.
- Native GUI energy/frame-presentation traces, OS-cold storage and other shipped
  platforms remain unmeasured. No claimed gain substitutes for those checks.
- Conditional later changes retain their evidence gates; this work does not
  assert that arbitrary seeking, PGO, SIMD, new allocators or plugin concurrency
  are required or justified.
