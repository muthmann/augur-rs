# Camera Plugins

A camera plugin connects an event camera that AugurRS does not know itself. In
the application the camera then behaves like the built-in EVK4: it appears when
it is plugged in, and it can be configured, previewed, and recorded.

Decision and alternatives: [ADR 042](../adr/042-native-plugin-cameras.md). For
manifests, export macros, and releases see the
[Plugin Authoring Guide](./plugin-authoring-guide.md). A complete example for
seven camera models is
[Event Cameras](https://github.com/muthmann/augur-plugins/tree/main/plugins/event-cameras).
It is in beta: only the built-in EVK4 driver has been tested with a real camera.

## Connected cameras

`CameraSourcePlugin::list_devices` returns the cameras connected right now. The
host calls it many times per second, also while a camera streams. Return a
cached list; never open or claim a device there.

- Use the serial number as `device_id`, so that a camera keeps its identity when
  it is plugged in again.
- One plugin can serve several models. Put the capabilities of each model into
  its device entry.
- `open_source` has two seconds to return. Analysis plugins pause meanwhile.

The Camera menu shows model and serial number and opens the selected device.

## Stream format

`CameraSourceCapabilitiesV1::stream_format` decides how a session delivers data:

| Format | Session method | Recording | Triggers in the file |
| --- | --- | --- | --- |
| `Evt3` | `read_packet` | `.raw`, bytes unchanged | yes |
| `Decoded` (default) | `read_batch` | `.es` or `.dat` | no |

Choose `Evt3` whenever the camera sends EVT 3.0. The host then uses the pipeline
of the EVK4, including replay and sensor telemetry.

`read_packet` writes whole 16-bit words into the host's buffer and returns
within roughly the given timeout. Settings wait until the read returns. When a
recording ends, the host reads up to 64 more packets with a timeout of 0, so
that data already received reaches the file.

Drivers need their own USB thread and buffer. The host does not read while its
own buffers are full.

## Lost data

Return the driver's running count of lost packets from `CameraSourceSession::loss`.
Return `None` if the driver cannot tell. The host asks four times per second and
once after the camera has stopped. See
[Recording Completeness](./recording-completeness.md) for where the count
appears.

## Settings

Biases, ROI, pixel mask, digital filters, and triggers have their own fields in
the capabilities. Everything else goes into `extra_parameters`:

```rust
CameraParameterSpecV1 {
    key: "exposure_us".into(),
    label: "Exposure".into(),
    description: "Time per frame.".into(),
    kind: CameraParameterKindV1::Integer {
        min: 1,
        max: 1_000_000,
        default: 4_000,
        unit: Some("µs".into()),
    },
}
```

- Kinds are `Switch`, `Integer`, and `Choice`. State a unit only if the vendor
  documents one.
- Values arrive in `CameraConfigurationSnapshotV1::parameters`. Use the default
  for a missing key.
- `biases` can contain keys the camera did not declare. Ignore them.
- The host stores the values in profiles and sidecars and rejects values outside
  the declared range.

AugurRS reports extra settings as applied once `configure` returns. There is no
readback for them, so return an error if the camera refuses a value.

## Settings per camera model

Settings belong to the model they were made for. When another model is opened,
the GUI puts them aside and loads that model's settings, or its defaults the
first time. They last until AugurRS is closed; use a named profile to keep them.
A configuration file that does not name a camera applies to the next one opened.

The CLI uses the camera's defaults unless `--config` is given.

## Compatibility

Camera plugins built for AugurRS 3.0.0 must be rebuilt. The Plugin Manager,
`augur plugins list`, and `augur devices` name such a plugin. Plugins without a
camera are not affected.

## Tests

- `raw_packet_plugin_camera_records_unchanged_bytes_and_applies_settings_while_reading`
  (`augur-runtime/src/tests.rs`)
- `decoded_recording_reports_driver_loss_and_triggers_it_cannot_store`
  (`augur-core/src/pipeline/tests.rs`)
- `each_camera_model_keeps_its_own_settings_and_the_selected_device_is_opened`
  (`augur-gui/src/app/tests.rs`)

These use simulated cameras. Test a new driver with the real device: unplug it
while recording, change settings under load, and compare trigger counts.
