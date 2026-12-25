# Configuration Reference

AugurRS uses a TOML camera configuration with these top-level sections:

| Section | Contents | Required in a file |
|---|---|---|
| `biases` | relative bias offsets | yes, single keys may be missing |
| `roi` | active sensor rectangle | yes, all four fields |
| `pixel_mask` | suppressed pixels | yes, may be empty |
| `digital_filter` | on-sensor noise filters | yes, all three fields |
| `external_triggers` | trigger input | no, default is off |
| `parameters` | settings only some cameras have | no |
| `global` | pixel scale, geometry, preview and recording settings | no, see [below](#global) |

A file without one of the required sections is rejected with an error such as
`missing field roi`. The easiest way to a complete file is `augur config show`
or `File ▸ Save Config…`.

An example file is available at [examples/augur.toml](../examples/augur.toml).

## How Configuration Is Loaded

- `augur status` and `augur record` use built-in defaults unless `--config <path>` is provided
- `augur config show` prints the effective config
- `augur config set-bias`, `set-roi`, and `set-mask` update `augur.toml` by default unless `--config <path>` is provided
- `AugurRS` starts with defaults. `File ▸ Load Config…` and `File ▸ Save Config…` read and write TOML files, and `File ▸ Named Profiles` keeps named settings, see [Camera Configuration Profiles](./features/camera-configuration-profiles.md)
- while a camera runs, loading a file changes only the panel; click `Apply Settings` to send the values to the camera

## Example

```toml
[biases]
diff_on = 0
diff_off = 0
fo = 0
hpf = 0
refr = 0

[roi]
x = 0
y = 0
width = 1280
height = 720

[pixel_mask]
masked_pixels = []

[digital_filter]
stc_enabled = false
stc_threshold_us = 1000
trail_enabled = false

[external_triggers]
enabled = false
channel = 0

[global]
nm_per_pixel = 4860.0
pixel_scale_calibrated = false
sensor_width = 1280
sensor_height = 720
acq_time_ms = 50
event_store_budget_mib = 100
preview_interval_ms = 33
point_cloud_interval_ms = 67
disk_writer_buffer_mib = 4
record_sensor_telemetry = false
```

The values are those of the EVK4.

## `biases`

Bias values are relative offsets from factory defaults.

- `diff_on`: ON-event contrast threshold
- `diff_off`: OFF-event contrast threshold
- `fo`: low-pass filter cutoff
- `hpf`: high-pass filter cutoff
- `refr`: refractory period tuning

The offsets have no physical unit. Only for `refr` does the sensor report the
resulting value, the dead time in µs, see
[Absolute Setting Values](./features/absolute-setting-values.md).

The GUI exposes these as sliders with inline descriptions. The CLI exposes them through `augur config set-bias <key> <value>`.

These keys belong to the EVK4. Camera plugins can declare other bias keys.

## `roi`

The hardware ROI activates only a rectangular sensor region.

- `width` and `height` must both be greater than zero
- `x + width` must stay within `global.sensor_width`, `y + height` within `global.sensor_height` (`1280 x 720` for the EVK4)

Use ROI when you want to reduce event bandwidth and ignore unused parts of the image.

## `pixel_mask`

The pixel mask suppresses individual defective pixels on the sensor.

- `masked_pixels` is a list of `[x, y]` pairs
- `mask_file` can point to a precomputed bitfield file instead of explicit coordinates
- `hot_pixels` is accepted as a backward-compatible alias for `masked_pixels`

Operational notes:

- Coordinates must stay inside the sensor area
- The IMX636 of the EVK4 has 64 mask slots
- The Hot-Pixel Detection plugin can add the pixels it finds to the mask list

## `digital_filter`

The digital filter block configures on-sensor noise suppression.

- `stc_enabled`
- `stc_threshold_us`
- `trail_enabled`

Rules:

- On the IMX636, STC and Trail are mutually exclusive
- On the IMX636, `stc_threshold_us` should stay within `1000..=100000`

Use STC to suppress isolated noise bursts. Use Trail to keep the first event after a polarity transition and suppress redundant trailing events.

## `external_triggers`

- `enabled`: record edges of the camera's trigger input as events
- `channel`: trigger channel. The EVK4 has channel `0` only

The EVK4 cannot change this while it streams. See
[External Triggers](./features/external-triggers.md).

## `parameters`

Settings that only some cameras have, such as an exposure time. The camera
plugin defines the names and the allowed values; AugurRS shows them under
**Camera Settings**. A missing entry means the camera's default. An unknown name
or a value outside the allowed range is an error.

```toml
[parameters]
exposure_us = 4000
low_power = true
readout = "fast"
```

The names above are examples. The EVK4 has no such settings.

## `global`

The `global` section persists host-owned GUI/runtime settings.

- `nm_per_pixel`: physical size of one sensor pixel in nanometers. The EVK4 has a pitch of `4860` nm (`4.86 µm`). This value is shared with plugins for coordinate conversion and used by the ruler/scale bar. In optical setups with magnification, replace it with the effective sample-plane calibration instead of the raw sensor pitch.
- `pixel_scale_calibrated`: whether `nm_per_pixel` was confirmed for this setup. While `false`, every length on screen is marked `(uncal.)`. See [Pixel Scale Calibration](./features/pixel-scale-calibration.md).
- `sensor_width`, `sensor_height`: sensor pixel dimensions used by the GUI, ROI validation, plugin coordinate systems, and RAW header metadata. They must match the connected camera, `1280 x 720` for the EVK4. These are effectively hardware-shape settings, so changing them only makes sense while idle or when switching camera models.
- `acq_time_ms`: accumulation window for each preview frame. Lower values preserve finer temporal detail but produce dimmer frames with fewer events; higher values integrate more events into a brighter preview at the cost of temporal resolution.
- `event_store_budget_mib`: maximum retained decoded-event history budget for runtime plugins after the host has copied complete frame windows from the upstream lossless plugin cursor. Increase it for longer look-back windows and multi-frame analysis; decrease it when you want to reduce RAM usage. This is separate from the live upstream ring capacity, which is currently a code-level `PipelineOptions` setting sized to hold large acquisition frames without truncation.
- `preview_interval_ms`: shortest time between two updates of the 2D preview. The GUI shows it as a rate in Hz. Lower values make the display feel smoother but increase CPU/GPU work. This only affects presentation cadence, not recording correctness or replay timing. The default `33` ms is about `30` fps.
- `point_cloud_interval_ms`: shortest time between two updates of the 3D point-cloud view. Lower values make the 3D view smoother but cost more GPU time. The default `67` ms is about `15` fps and is intentionally looser than the 2D preview cadence.
- `disk_writer_buffer_mib`: how much the disk writer collects before it writes. Larger values mean fewer and larger writes. It applies from the next recording on. Pauses of the drive are bridged by a separate buffer of 128 MiB, which this setting does not change.
- `record_sensor_telemetry`: write the sensor readings of a recording to a companion CSV file. See [Sensor Telemetry](./features/sensor-telemetry-recording.md).

When you load a file for a camera, `sensor_width`, `sensor_height`, and `nm_per_pixel` come from the camera if the file
leaves them out. All other missing fields take their defaults. A file from an older version therefore keeps working.

## Environment Variables

| Variable | Effect |
|---|---|
| `AUGUR_RENDERER` | `auto` (default), `wgpu`, or `glow`. Use `glow` if the window stays empty or crashes at the start |
| `AUGUR_LOG_DIR` | folder of the [session log](./features/session-log-and-crash-visibility.md) |
| `AUGUR_NO_UPDATE_CHECK` | `1` switches off update checks and plugin downloads |
| `AUGUR_UPDATE_REPO` | `owner/name` of another repository to take application updates from |
| `AUGUR_PLUGIN_GITHUB_TOKEN`, `GITHUB_TOKEN` | access to private plugin repositories, see [Plugin Updates](./features/plugin-auto-update.md#public-and-private-github-repositories) |
| `HDF5_DIR`, `HDF5_PLUGIN_PATH` | HDF5 library and filter plugin, see [HDF5 File Support](./features/hdf5-file-support.md) |
