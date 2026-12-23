# Rich Recording Metadata

Augur recordings now carry device identity and provenance in the EVT3 header and persist richer
context in the companion `.toml` sidecar.

## Behavior

### EVT3 header

New recordings add these metadata lines between `% evt 3.0` and `% end`:

- `serial_number`
- `system_id`
- `firmware_version`
- `sensor_compatible`
- optional `driver_id` and `source_is_virtual` for the source that was actually opened
- `augur_version`
- `recording_date`
- `recording_hostname`
- `pixel_pitch_nm`

That makes a `.raw` file self-describing even without its sidecar.

### Sidecar

The sidecar keeps the existing top-level `CameraConfig` sections and adds a `[metadata]` table.
That table mirrors the header fields and also stores:

- `recording_duration_us`
- `total_events`
- optional `driver_id` and `source_is_virtual` provenance from the opened camera source
- optional `annotations` with `experiment_id`, `operator`, and `notes`

Because the metadata lives in its own table, older code that deserializes the sidecar as
`CameraConfig` still ignores it cleanly.

### Replay

Raw replay parses the header lines into `ReplayFileInfo::metadata` and uses them to rebuild
the replay `DeviceInfo`. Decoded replay restores the same metadata from its optional companion
`.toml` sidecar. This includes `driver_id` and `source_is_virtual`: both GUI replay and offline
analysis consume the restored values for `StreamMetadata` instead of inheriting the currently
selected live camera. The shared viewer info strip therefore shows the recorded sensor identity,
serial number, and firmware instead of the old generic replay label. If a raw replay is missing its
sidecar, Augur still reuses the recorded `pixel_pitch_nm` value from the header for the default
replay config.

Legacy recordings without driver provenance stay **unknown**. They do not fall back to the active
live selection and are not assumed to be physical: replay/offline `StreamMetadata` uses an empty
`driver_id` and the default `source_is_virtual = false` to represent that unavailable provenance.

### CLI

`augur record` now accepts optional metadata annotations:

- `--experiment-id`
- `--operator`
- `--notes`

Those values are stored in the sidecar metadata. GUI annotation input is still deferred.

## Compatibility

- Older `.raw` files without the new metadata lines still replay with an empty `RecordingMetadata`.
- Older RAW headers and decoded sidecars may omit `driver_id` and `source_is_virtual`; both fields are optional for backward compatibility and missing values remain unknown during replay/offline analysis.
- Older Augur builds skip the extra `% key value` lines in new `.raw` files without breaking.
- Unknown future header keys are preserved in `RecordingMetadata::extra` so replay parsing stays
  extensible.

## Files

| File | Role |
|---|---|
| `augur-core/src/metadata.rs` | shared metadata model, header serialization, sidecar wrapper |
| `augur-core/src/pipeline/` | header writing, sidecar persistence, post-recording timing updates |
| `augur-core/src/replay.rs` | raw header parsing and replay metadata restoration |
| `augur-core/src/decoded_replay.rs` | decoded replay camera and companion-sidecar restoration into `ReplayFileInfo` |
| `augur-core/src/decoded_replay/storage.rs` | eager and bounded file-backed decoded event storage |
| `augur-cli/src/main.rs` | CLI metadata annotations and recording provenance |
| `augur-gui/src/app/capture_replay.rs` | GUI recording metadata hookup and replay pixel-pitch fallback |

## Verification

- `cargo fmt --all`
- `cargo test -p augur-core`
- `cargo clippy --workspace --all-targets -- -D warnings`
