# ADR 026 — External-trigger delivery and plugin execution context (ABI v5)

- **Status:** Accepted. Superseded in part by [ADR 040](./040-v3-generic-neuromorphic-architecture.md):
  the ABI v5 version/layout claims and secondary-GUI-executor references are
  historical. The current plugin contract is ABI v7 with one worker-owned live
  instance; replay and offline execution remain effects-free. Since
  [ADR 042](./042-native-plugin-cameras.md), each camera declares its trigger channels.
- **Date:** 2026-07-13

## Context

External devices can synchronize to a camera through its trigger input. The
sensor inserts timestamped `EXT_TRIGGER` words into the same stream as CD
events. The host must carry these observations through live preview, replay and
offline analysis instead of discarding them.

Plugins that own hardware also need an explicit signal identifying the active
live worker. Replay, offline analysis and secondary GUI instances must remain
effects-free. This is a generic execution-context contract, independent of any
instrument or protocol.

Both changes touch `FfiPreviewFrame` and `FfiPluginContext`, so they are
delivered as **one deliberate ABI bump (v4 → v5)**.

## Decision

1. **`ExternalTriggerEvent` is a public, ABI-stable event type** in
   `augur-event-types`: a fixed 16-byte `#[repr(C)]` record
   `{ timestamp_us: u64, id: u8, level: u8, _reserved: [u8; 6] }` with an
   ergonomic `is_rising()` accessor. The same type is used in-process and
   across the dynamic plugin boundary (`FfiExternalTriggerEvent` alias).

2. **One shared native timestamp epoch.** The decoder reconstructs observed
   sensor rollovers for CD events and triggers. `Evt3TimestampMapper` applies
   one fixed nonnegative seek-epoch offset to both streams, initialized from
   the earliest CD/trigger observation in the first nonempty batch. Each stream
   clamps regressions independently. Sparse trigger streams never infer their
   own wraps or receive an extra epoch from the CD tail. This policy was
   corrected on 2026-10-26 without changing the ABI.

3. **Frame-scoped delivery.** `PreviewFrame` (and its FFI mirror) carries
   the trigger edges whose timestamps fall inside the frame's accumulation
   window. CD events open and close preview windows; trigger edges annotate those
   windows. Pending trigger edges, including trigger-only streams, are flushed
   in a final partial frame at end of stream. CD-only partial tail
   windows keep the historical behavior (no tail frame). Live preview
   delivery remains best-effort (a dropped preview frame drops its triggers);
   exact results are recomputed from the recorded RAW file, where
   `RawReplayEventSource::fetch_range` now returns triggers in `EventChunk`
   and a trigger-only window is a valid (non-`OutOfTimeline`) result.
   Trigger edges also advance replay time and count toward the recording
   duration, so trigger-only recordings play back. Decoded (CSV/HDF5/packed)
   imports expose an empty trigger slice in v1 — a stated limitation.

4. **`ExecutionContext` in the plugin ABI.**
   `FfiPluginContext.execution` carries
   `{ mode: LiveCapture | Replay | OfflineAnalysis, effects_allowed, session_id }`.
   The safe wrapper exposes `HostContext::execution()` and
   `ExecutionContext::hardware_effects_allowed()`
   (`mode == LiveCapture && effects_allowed`). Hosts construct it
   fail-closed: only the live-capture worker job sets
   `LiveCapture + effects_allowed`; the synchronous GUI executor, every
   replay pass, and offline analysis are always effects-free. This is a
   generic execution boundary. Device ownership and instrument protocols stay
   in external plugins; the host does not inspect plugin identities.

5. **Sensor enable is configuration.** `CameraConfig.external_triggers`
   (`enabled`, `channel`; channel 0 only) maps to the OpenEB-derived IMX636
   register sequence (`Gen41TzTriggerEvent::enable`). Toggling while
   streaming is rejected.

## Consequences

- `PLUGIN_ABI_VERSION` is 5; all companion plugins must be rebuilt against
  the new `augur-plugin-api`. The vtable itself is unchanged — the bump
  guards the `FfiPreviewFrame` / `FfiPluginContext` layout change.
- `EventChunk` gained a `triggers` field; every `EventSource` implementation
  fills it (empty for sources without a trigger concept).
- `accumulate_compact_frame` takes the window's trigger slice.
- Plugins can rely on: triggers observed in replay/offline analysis are
  exact; triggers observed live are best-effort and must not be used for
  final results.

## Verification

Unit tests cover: EXT_TRIGGER decode (rising/falling edge + channel id),
rollover-straddle epoch assignment (with and without CD events in the
trigger's packet), frame-window assignment, trigger-only frame emission and
EOF flush, RAW-replay range fetch incl. trigger-only windows, trigger-only
recording duration/replay-time advance, ExecutionContext FFI round-trip,
IMX636 register sequences, and ABI layout/version guards.
