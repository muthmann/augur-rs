# External triggers & plugin execution context

> Feature brief — ADR 026, ADR 042

## What it does

- **Sensor:** cameras that declare trigger channels show an **External
  Triggers** section in the left settings panel (TOML: `[external_triggers]`).
  On the EVK4 this is the `TRIG_IN` input, channel 0. Each electrical edge
  inserts an EVT3 `EXT_TRIGGER` event into the stream, timestamped on the same
  clock as pixel events. The EVK4 rejects a change while it streams, so set the
  toggle before starting the preview.
- **Delivery:** trigger edges are carried through live decode, RAW
  recording/replay, and offline analysis, and delivered to plugins as
  `frame.external_triggers()` (`&[FfiExternalTriggerEvent]`,
  `{timestamp_us, id, is_rising()}`) beside `frame.events()`.
- **Live counter:** the same section shows a decode-level edge
  counter (`PipelineStatsSnapshot.triggers_total`) plus the age of the last
  edge. It counts *every* decoded edge (rising **and** falling) at decode
  time — before frame windowing, best-effort preview drops, and the
  rising-only filter plugins apply. Use it to tell an upstream fault (count
  stuck at zero → wiring / TRIG_IN levels / enable-while-streaming / decoded
  import) from a downstream one (count climbing but a plugin still reports
  "free-running" → falling-only edges, dropped preview frames, or plugin
  wiring).
- **Execution context:** plugins receive
  `HostContext::execution()` → `{ mode, effects_allowed, session_id }`.
  `hardware_effects_allowed()` is `true` only in the active live-capture
  worker. Hardware-owning plugins must fail
  closed on everything else — a replayed recording can never re-arm
  laboratory hardware.

## Guarantees and limitations

| Path | Trigger delivery |
|------|------------------|
| Live preview / live worker | Best-effort (a dropped preview frame drops its triggers) |
| RAW recording → replay | Exact — recompute final results from the `.raw` file |
| Decoded recording (`.es`, `.dat`) | Not stored. GUI and CLI say so before the recording and count the missing edges afterwards (ADR 042) |
| Offline analysis (RAW input) | Exact, windowed like CD events |
| Decoded imports (all formats except `.raw`) | Not carried (empty slice) |

- **Preview is annotations-only.** CD events alone open and close preview
  frame windows; trigger edges ride along on whichever CD-driven frame their
  timestamp falls in, and any trailing edges are flushed at EOF. The live
  preview never *forces* a frame on trigger time — doing so injected empty
  (black) frames whenever an edge ran ahead of a sparse CD stream, which
  showed up as preview flicker. Exact trigger-only windows come from the
  replay/offline `fetch_range` path.
- **The pending-annotation buffer is bounded.** Because only a CD-driven frame
  emission or the EOF flush drains it, a stream with too few CD events to close
  a window (a dark box, or a trigger-only protocol) would otherwise accumulate
  edges for the whole session. The buffer is capped at `MAX_PENDING_TRIGGERS`
  (65 536 edges, ~1 MB) and drops oldest-first — the recent tail is what an
  upcoming frame would annotate anyway. Drops are counted in
  `PipelineStatsSnapshot.triggers_dropped` and surfaced as a warning line under
  the trigger toggle, so they are never silent.
- **Recording is independent of the preview.** The `.raw` file is the raw
  EVT3 byte stream written verbatim on a lossless disk channel, so
  `EXT_TRIGGER` edges are always saved regardless of preview drops, the
  annotations-only windowing above, or a pending-buffer drop.

- Trigger-only recordings report a duration, advance replay time, produce
  preview frames, and return trigger-only (CD-empty) windows from
  `fetch_range`.
- The decoder extends CD and trigger timestamps across observed sensor
  rollovers. Augur applies one fixed seek-epoch offset to both streams and
  clamps regressions independently; it never adds another rollover per trigger.
- Each camera declares its trigger channels. Enabling a channel that the opened
  camera does not declare is rejected; the EVK4 has channel 0 only.

## Key code

- `augur-event-types`: `ExternalTriggerEvent`, `EventChunk.triggers`
- `augur-core/src/evt3_timestamps.rs`: `Evt3TimestampMapper`
- `augur-core/src/pipeline/{decoder,stats}.rs`: decoder + frame windowing + EOF flush;
  `bound_pending_triggers` cap; `PipelineStatsSnapshot.{triggers_total,
  last_trigger_age_s, triggers_dropped}` edge counters
- `augur-gui/src/settings.rs`: live edge-counter and drop readout under the
  toggle
- `augur-core/src/replay.rs`: replay fetch, duration scan, time advance
- `augur-prophesee/src/sensors/imx636.rs`: enable/disable register sequences
- `augur-plugin-api`: `FfiPreviewFrame.external_triggers`,
  `FfiPluginContext.execution`, `ExecutionContext`
- `augur-runtime`: `LiveAnalysisJob.execution`, offline pass context
