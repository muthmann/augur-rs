# Recording Format

AugurRS records native packet streams as raw EVT3. For native-packet recording, every extension other than `.raw` (matched case-insensitively) is replaced with `.raw` before the final path is opened and checked for collisions. This normalization is enforced at the core `OpenedCamera` recording boundary as well as in the frontends, so direct core callers cannot create mislabeled native output. Already-decoded batch streams instead write standard Event Stream v2.0 DVS (`.es`) or DAT v2 (`.dat`) selected by the output extension; core does not synthesize vendor-specific `.raw` data. Every recording writes a companion sidecar that keeps the active camera configuration together with recording metadata.

## Output Files

Recording `captures/run.raw` produces:

- `captures/run.raw`
- `captures/run.toml`

A decoded recording to `captures/run.es` or `captures/run.dat` likewise produces that event file plus `captures/run.toml`. Decoded recording setup refuses to overwrite an existing event, telemetry, or sidecar file. The `.toml` sidecar stores the configuration used for that capture so recordings remain reproducible.
That includes the host-owned `[global]` settings block that records pixel scale, configured sensor
geometry, acquisition time, retained history budget, and advanced GUI/runtime tuning, plus a
`[metadata]` table with device identity, software provenance, and post-recording timing fields.

## RAW Header

Each `.raw` file starts with EVT3 metadata lines for the configured sensor geometry plus the
recorded device/provenance fields:

```text
% format EVT3;width=<sensor_width>;height=<sensor_height>
% geometry <sensor_width>x<sensor_height>
% evt 3.0
% serial_number <camera-serial>
% system_id <vendor-and-model>
% firmware_version <firmware>
% sensor_compatible <sensor-tags>
% driver_id <opened-driver-id>
% source_is_virtual <true-or-false>
% augur_version <augur-version>
% recording_date <utc-rfc3339>
% recording_hostname <host-name>
% pixel_pitch_nm <nm-per-pixel>
% end
```

If the user leaves the geometry untouched, those values default to `1280x720`. Older `.raw` files
that only contain geometry still open normally, and older Augur builds skip the newer metadata lines
without breaking replay.

## Decoded Event Output

`.es` output uses the Event Stream v2.0 DVS header and five-byte CD records, with `0xFF` overflow bytes for each full 127 µs timestamp gap. Timestamp regressions are clamped to the previous high-water timestamp. ES is the alternative for arbitrary absolute `u64` timestamp epochs. `.dat` output uses the DAT v2 geometry header and eight-byte little-endian CD records; timestamps occupy 32 bits and coordinates use the format's 14-bit fields. DAT recording rejects a first event timestamp above `u32::MAX` instead of silently rebasing or truncating that initial epoch. It also rejects later timestamp decreases and ambiguous sparse wraps or gaps of at least `2^32` µs that cannot round-trip reliably, rather than guessing an epoch. Geometry and coordinates outside the representable range are rejected as well. These CD-only outputs do not encode external trigger records. Multi-batch recordings can be reopened through the normal decoded replay readers, subject to the eager-input limit documented in [Replay](./features/raw-replay.md#decoded-file-formats).

## Sidecar Metadata

The sidecar keeps the effective camera config at the top level and adds a `[metadata]` table with:

- the same device identity and provenance values written into the EVT3 header
- `recording_duration_us`, computed from the first and last decoded event timestamps seen during recording
- `total_events`, derived from the pipeline event counter
- optional `driver_id` and `source_is_virtual` provenance from the actual opened source; older sidecars may omit them
- optional `annotations` such as `experiment_id`, `operator`, and `notes`

## CLI Behavior

The CLI prints current throughput once per second while recording:

- current Mev/s
- current MB/s
- elapsed time
- total GB written

Stop recording with `Ctrl+C`, `--duration-s`, or natural source EOF. Finite decoded sources finalize normally at EOF.

## Pipeline Behavior

The recording path is designed to stay bounded under load:

- output files and format headers are prepared before streaming starts
- native disk writes use bounded backpressure instead of unbounded buffering; decoded writers apply backpressure directly at batch boundaries
- already-read native packets are still drained into the disk queue during shutdown
- preview delivery is lossy so it does not block USB streaming
- worker errors are surfaced back to the CLI or GUI session

That split keeps capture stability ahead of preview smoothness when the host is under pressure. `MB/s` remains the authoritative throughput indicator; `Mev/s` is now derived from the decoded preview side so the USB reader does not spend capture time scanning every packet.
