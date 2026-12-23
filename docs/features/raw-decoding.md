# RAW Decoder Boundary

Augur consumes an independent EVT3 decoder through its public byte-stream and
`EventSink` APIs. Recording, replay controls, metadata, frame windows and plugin
delivery stay in the host. No local sibling checkout is required to build it.

## Dependency and execution

The workspace uses the `evt3` package under the existing `evt3-core` import
alias. The lockfile pins its exact source. Version 0.5.0 is not yet available on
crates.io, so the manifest temporarily pins an immutable upstream Git revision;
replace that source with the published registry version when available. No
`path` override, bundled source copy or application-specific decoder API is used.

Decoding is serial by default, with optional decoder worker features disabled.
The preview adapter retains the optimized concrete row API. Generic sinks are
used where the host needs a summary or already owns the destination storage:

- Packet pacing records first/max CD and trigger times without event vectors.
- Header geometry probes retain only coordinate maxima.
- Forward analysis decodes directly into bounded-block compact lookahead.
- Cold range queries filter compact records during decoder delivery.

These sinks still receive individual decoded events. They avoid temporary rows;
they do not skip encoded vector expansion. Replay pacing remains independent of
the lossy preview branch, so the preview still decodes its own encoded packets.
The recording writer continues to receive original encoded bytes.

## Timestamp ownership

The decoder extends the sensor clock across observed wraps. Its CD and trigger
times already share one native epoch. Augur must not reconstruct those wraps a
second time.

After a mid-file seek, `Evt3TimestampMapper` selects one nonnegative multiple of
the sensor period from the caller's expected-time hint. It anchors to the earlier
of the first CD/trigger observations in the first nonempty batch. That fixed
offset applies to both streams for the rest of the decoder session. CD and
trigger regressions clamp independently, preserving a trigger before a CD event
in the same packet. Empty packets do not consume the hint.

This fixes double-counted epochs after multiple rollovers and when the first
observation follows a long quiet prefix. Trigger-only streams retain decoder
history even when no CD reference is available.

## Limits

Byte-position seeks still estimate the missing absolute epoch and resynchronize
from nearby encoded state. Fast duration probing samples the head and tail; it
does not establish exact duration for arbitrary variable-rate recordings. Cold
random range queries still scan from the beginning. Exact indexed seeks require
a public decoder checkpoint contract and are not implemented by duplicating its
private state machine in the host.

The capture and preview buffer pools remain separate. This change does not
alter raw recording backpressure, preview drop policy, plugin ABI or file formats.
It does not establish physical-camera throughput or native GUI latency.

## Verification

Core regressions cover multiple rollovers, delayed first observations, duplicate
times, trigger-only gaps, seek hints, independent clamps, odd-byte splits and
half-open windows. Packet timing is compared with the preview adapter; compact
range reads are compared with forward reads. The optional Python client is
tested separately against the host protocol.
