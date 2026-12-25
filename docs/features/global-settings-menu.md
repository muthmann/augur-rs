# Global Settings Menu and Replay Pacing

## Summary

Host-owned runtime settings live in the top-bar `Settings` menu and are stored in the `[global]` section
of the configuration. Plugins receive them as `StreamMetadata`. The acquisition time stays editable during
replay, and the replay display rate follows from speed and acquisition time.

## Behavior

- `Pixel scale (nm/px)` reads `Pixel scale (nm/px), uncalibrated` until its calibration is
  confirmed, and its submenu carries the `Calibrated for this setup` checkbox.
- `Acquisition time`, `Pixel scale (nm/px)`, `Sensor geometry`, and `Memory for past events` open compact inline submenus instead of crowding the top-level menu with
  sliders.
- `Settings ▸ Advanced` holds the display rates of the image and the point cloud and the write buffer
  for recordings. Renderer details are under `Statistics ▸ For developers`.
- Sensor geometry and disk-writer buffer are idle-only controls because they shape a pipeline at
  start time. Pixel scale, replay/runtime history budget, preview cadences, and acquisition time
  update immediately when the underlying pipeline/controller supports it.

## Persisted Config

`CameraConfig` contains a `[global]` section. For an EVK4:

```toml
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

Missing fields take vendor-neutral defaults (`640x480`, `1000` nm per pixel), not the values of the EVK4.
[Configuration](../configuration.md#global) explains what that means for older files.

The GUI synchronizes those values when it:

- starts a live pipeline
- saves or loads a config file
- loads replay sidecars
- restores live state after replay closes

### Loading a config while a pipeline runs

`File ▸ Load Config…` is allowed during Preview, but it only changes what the panel *shows* — it
never reconfigures the running sensor. When a controller is active the load therefore leaves the
panel **dirty** rather than clean, and the toast reads
`Config loaded from <path> — click Apply Settings to send it to the running camera.` in warning
tone. Without that, the UI would report itself in sync with hardware running different settings
(ADR 033).

## Parameter Reference

| Parameter | Guidance |
|---|---|
| `nm_per_pixel` | Physical size of one sensor pixel in nanometers. The camera reports its pitch, `4860` nm for the EVK4. Shared with plugins for coordinate conversion and used by the ruler/scale bar. In optical setups with magnification, replace it with the effective sample-plane calibration. |
| `pixel_scale_calibrated` | Whether `nm_per_pixel` has been confirmed as the *sample-plane* scale for this setup. Defaults to `false`, including for config files written before the field existed, because the program cannot discover whether optics are in the path. While `false`, the scale bar, ruler and line-profile length note append `(uncal.)`. Ticked from `Settings ▸ Pixel scale (nm/px) ▸ Calibrated for this setup`. See [Pixel Scale Calibration](./pixel-scale-calibration.md). |
| `sensor_width`, `sensor_height` | Sensor pixel dimensions. They must match the connected camera (`1280x720` for the EVK4) and are used for ROI validation plus plugin coordinate systems. These are idle-time settings because they describe the pipeline shape. |
| `acq_time_ms` | Duration of each preview frame's accumulation window. Lower values give finer temporal resolution but fewer events per frame; higher values integrate more events for a brighter preview while reducing temporal detail. |
| `event_store_budget_mib` | Maximum memory for retained decoded-event history. Runtime plugins can access past frames from this buffer, so increase it for longer analysis windows or reduce it to save RAM. |
| `preview_interval_ms` | Shortest time between two updates of the live 2D preview. The menu shows it as a rate in Hz. Replay overrides the active 2D cadence from `speed × acq time`, while still preserving this value as the live-mode preference. The default `33` ms is about `30` fps. |
| `point_cloud_interval_ms` | Shortest time between two updates of the 3D point-cloud view, shown as a rate in Hz. The default `67` ms is about `15` fps. |
| `disk_writer_buffer_mib` | Write buffer size for the recording output file. Larger buffers reduce disk I/O pressure during high-bandwidth recordings but use more memory. This stays idle-only because the recording pipeline allocates it at startup. |
| `record_sensor_telemetry` | Whether recordings also write the sensor readings, see [Sensor Telemetry](./sensor-telemetry-recording.md). Set in the Recording section, not in this menu. |

## Plugin Context Contract

Plugins read the host settings from the per-frame context:

- key: `augur.stream_metadata`
- type: `augur_plugin_api::StreamMetadata`

It carries the sensor size, `pixel_pitch_nm` with `pixel_scale_calibrated`, `acq_time_ms`,
`event_store_budget_bytes`, the driver id, whether the source is virtual, the ROI, the masked pixels, and
the active sensor filters. See the [Plugin Authoring Guide](./plugin-authoring-guide.md).

## Replay Behavior

`ReplayControls` tracks a `speed_epoch` alongside `speed_bits` and a shared
`current_timestamp_us` timing value.

Replay speed changes reset a timestamp-based pacing baseline:

- raw replay resets from the latest packet-reader timestamp
- decoded replay resets from the current cached event timestamp

That makes `1x` map onto recorded event time instead of average bytes per second.

Replay also auto-derives the effective 2D display cadence from `acq_time_ms / speed`, clamped to
`10..=200` ms, and the `Settings -> Advanced` panel shows that effective replay rate as
informational text. The `Preview update [Hz]` control still applies to live preview.

Replay keeps `Acq time [ms]` enabled in the top-bar `Settings` menu. The GUI already
stores the value through `PipelineController::acq_time_us`, and the preview pipeline samples that
atomic on each frame boundary, so replay-time edits take effect on the next decoded frame window
without rebuilding the replay session. Replay controller rebuilds such as open, seek, restart, and
reopen-based stepping also resync that atomic immediately so replay does not silently fall back
to the pipeline default acquisition window. The preview accumulator also splits large decoded replay
chunks across multiple acquisition windows, so changing replay `Acq time [ms]` actually changes the
next frame's event count instead of staying pinned to file-read packet boundaries.

## Files

| File | Role |
|---|---|
| `augur-plugin-api/src/context/metadata.rs` | `StreamMetadata` payload and key |
| `augur-core/src/config.rs` | persisted `[global]` config block with defaults |
| `augur-core/src/pipeline/` | configurable disk-writer buffer, queue-aware frame drops |
| `augur-core/src/replay.rs` | raw replay timestamp pacing and speed-epoch baseline reset |
| `augur-core/src/decoded_replay.rs` | decoded replay timestamp pacing and speed-epoch baseline reset |
| `augur-gui/src/app/{ui_shell,capture_replay,plugin_analysis}.rs` | top-bar `Settings` menu, save/load sync, replay cadence override, plugin-context publication |
| `augur-gui/src/settings.rs` | ROI/mask controls now use editable sensor geometry |

## Verification

- `cargo fmt --all`
- `cargo test -p augur-plugin-api`
- `cargo test -p augur-core`
- `cargo test -p augur-gui`
- `cargo clippy --workspace`
- `cargo check -p augur-gui`
