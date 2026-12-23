# ADR 039: Preserve decoder-native stream timestamps

- **Status:** Accepted
- **Date:** 2026-10-26

## Context

The RAW decoder already reconstructs observed sensor-clock rollovers. The host
previously treated its extended CD/trigger times as modulo values and could add
epochs again. Sparse triggers and first observations after long quiet prefixes
exposed this mismatch. Materializing decoded rows solely to obtain packet time
also repeated storage work on the replay reader.

## Decision

- Consume the decoder through a reproducible public dependency, independently of
  a maintainer's local checkout or plugin repositories.
- Let the decoder own native clock reconstruction. The host adds at most one
  fixed nonnegative epoch offset, chosen from the earliest first-batch CD/trigger
  observation and the replay seek hint.
- Share that offset across CD and triggers while clamping each stream's
  regressions independently. Empty batches do not establish the epoch.
- Use public summary sinks for packet time and geometry; deliver compact records
  directly to range/forward readers. Keep concrete row output for preview until
  a measured alternative is consistently better in the chosen build profile.
- Keep application clients, transport protocols, event windows and consumer
  acceptance tests in the host repository. Decoder libraries and plugins remain
  independently useful and buildable.

## Consequences

Trigger times no longer drift after multiple rollovers. Timing and metadata
probes do not allocate temporary event rows, and compact readers avoid a row
conversion pass. Decoder workers remain disabled by default. Recording bytes,
plugin ABI and file formats are unchanged.

This does not introduce exact random-seek checkpoints, a new decoder API, a
cross-project workspace or an implicit instrument workflow. Those require their
own public contracts and measurements. See [RAW Decoder Boundary](../features/raw-decoding.md).
