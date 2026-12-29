# Dynamic Analysis Plugin Architecture

## Summary

AugurRS v3.0 uses runtime-loaded, independently distributed plugins built against **Plugin ABI v7**. `augur-plugin-api` owns the generic contract, `augur-runtime` loads libraries and executes plugins, and `augur-gui` renders settings, status, overlays, and declarative host views. Domain algorithms and companion payload types belong in external plugin repositories, not in `augur-core` or the host workspace.

The 2D viewer tools remain built into `augur-gui`; they are not plugins. [Hot-Pixel Detection](https://github.com/muthmann/augur-plugins) is a compact example of a frame plugin that draws an overlay and uses a host command.

## Quick Start From The Standalone Template

Copy [`templates/plugin-repo/`](../../templates/plugin-repo/README.md) into a new standalone repository. The template provides:

- a `cdylib` implementing `Plugin` for ABI v7;
- an `EventActivityPlugin` example with settings, status entries, and `export_plugin!`;
- a top-level `plugin.toml` with `min_augur_version = "3.0.0"` and an `[update]` table;
- local build/install instructions; and
- [`.github/workflows/release-plugins.yml`](../../templates/plugin-repo/.github/workflows/release-plugins.yml), which builds and checksums release assets.

The template depends on `augur-plugin-api` through the Augur `v3.0.0` tag; use a path dependency instead when you develop against a local checkout. Rename its package, library name, manifest `id`, manifest/workflow asset prefixes together. Keep the versions in `Cargo.toml` and `plugin.toml` identical, then follow the template's stable-tag and release instructions. See [Manifest-Driven Plugin Auto-Update](./plugin-auto-update.md) for the update and asset contracts.

A minimal installation contains:

```text
~/.augur/plugins/
  event-activity/
    plugin.toml
    libtemplate_plugin.dylib   # .so on Linux; template_plugin.dll on Windows
```

Use **Plugins → Scan for New Plugins** or restart AugurRS after copying the files.

## Runtime Model

At startup or rescan, the runtime:

1. walks `~/.augur/plugins/`;
2. parses each `plugin.toml`;
3. validates an optional `min_augur_version` before opening the library;
4. resolves the configured library or auto-discovers exactly one platform library;
5. loads the exported `augur_plugin_vtable` symbol; and
6. validates `PluginVTable::vtable_size` and `PluginVTable::abi_version` before calling plugin function pointers.

`PLUGIN_ABI_VERSION` is `7` and `PLUGIN_ENTRY_SYMBOL` is `augur_plugin_vtable`. Libraries built for ABI v6 or earlier must be rebuilt. Load failures are non-fatal and remain visible in the Plugin Manager and the analysis panel's status/warning output.

Each loaded plugin has one runtime-owned instance in its `PluginManager`. In the GUI, the `LiveAnalysisWorker` owns that manager; the GUI receives `PluginUiDescriptor` values, settings/status metadata, analysis output, and host snapshots instead of constructing a second UI instance. Offline analysis creates its own manager and instances for the deterministic run.

Enablement is host-managed through `ManagedPlugin::enabled`. Disabling a plugin sends `PluginDiscontinuity::Disabled`; enabling it does not require a plugin-defined runtime role. Hardware side effects must still check `ExecutionContext::hardware_effects_allowed()`, which is true only for `ExecutionMode::LiveCapture` with effects explicitly permitted.

## Core API Surface

The main safe authoring types exported by `augur-plugin-api` are:

- `Plugin`, `PluginFrame`, `HostOutput`, `HostContext`, and `EventStoreHandle`;
- `export_plugin!` for ordinary analysis/vision plugins;
- `ControlPlugin`, `PluginControlContext`, and `export_control_plugin!` for the optional control plane;
- `CameraSourcePlugin`, `CameraSourceSession`, and `export_plugin!(Type, source)` for optional cameras, with raw or decoded streams;
- `PluginInput`, `PluginStateKind`, `PluginCapabilities`, and `PluginDiscontinuity`;
- `ExecutionContext` and `ExecutionMode`;
- `SettingsSchema`, `SettingItem`, `SettingKind`, and `StatusEntry`;
- `HostViewRegistry`, `HostDatasetDescriptor`, `HostViewDescriptor`, and `HostActionDescriptor`;
- `PluginActionRequest`, delivered to `Plugin::on_action`;
- `TableDatasetV1`, `Image2dV1`, `RgbImage2dV1`, and `Series1dV1`;
- `StreamMetadata`, `SensorMonitoringV1`, and `SensorBiasReadbackV1`; and
- `CTX_STREAM_METADATA` and `CTX_SENSOR_MONITORING`.

The corresponding FFI boundary uses `PluginVTable`, `FfiPreviewFrame`, `FfiOutputCallbacks`, `FfiPluginContext`, `FfiEventStoreHandle`, and `FfiMarkerOverlayItem`. Plugin authors should normally use the safe wrappers rather than constructing these FFI values directly.

## Manifest

A manifest uses top-level fields, not a `[plugin]` table:

```toml
id = "org.example.event-activity"
name = "Event Activity"
version = "0.1.0"
min_augur_version = "3.0.0"
description = "Counts events and reports active accumulation windows."
domain = "analysis"
library = "event_activity"
host_commands = []

[update]
github_repo = "your-org/your-augur-plugins"
asset_prefix = "event_activity"
token_env = "AUGUR_PLUGIN_GITHUB_TOKEN"
```

`id` is required for control-plane routing and is the stable identity used by `dependencies()`. IDs start with a lowercase ASCII letter or digit and otherwise contain only lowercase ASCII letters, digits, `.`, `-`, and `_`. `name` and `version` are required. `description`, `domain`, `library`, `min_augur_version`, `host_commands`, `provides_camera_source`, and `update` are optional. Set `provides_camera_source = true` for a source plugin so an unloaded manifest still describes its capability; loaded drivers are discovered from the actual source vtable. See [Dynamic Plugin Loading](./dynamic-plugins.md) for library resolution and manager workflows.

`min_augur_version` declares the oldest host release with every context key, command, and behavior the plugin needs. ABI compatibility alone does not make a plugin behaviorally compatible with an older host.

## Processing, Dependencies, And Context

Implement the required `Plugin::name`, `Plugin::reset`, and `Plugin::process_frame` methods, plus optional metadata and output methods. `input_kind()` selects:

- `PluginInput::FrameOnly`;
- `PluginInput::RawEvents`; or
- `PluginInput::DerivedData`.

Only `RawEvents` plugins receive the current frame's raw event slice. `PluginCapabilities { retained_event_history: true }` separately requests host-retained history through `EventStoreHandle`; it is not implied by `RawEvents`.

`dependencies()` returns stable **manifest plugin IDs**, not display names:

```rust
fn dependencies(&self) -> &[&'static str] {
    &["org.example.upstream"]
}
```

`PluginManager::resolve_execution_order` performs deterministic topological sorting over enabled plugins. Phase rank and record index break ties among ready nodes. Missing or disabled dependencies and cycles produce warnings; nodes left in a cycle fall back to phase/record order rather than being silently dropped. If an upstream payload is optional, prefer a runtime warning over a hard dependency.

`HostContext` provides transient and persistent publish/get methods. Host-published stream configuration is available through `HostContext::stream_metadata()` under `CTX_STREAM_METADATA`. The domain-neutral `StreamMetadata` fields are:

- `sensor_width`, `sensor_height`, `driver_id`, `source_is_virtual`, `pixel_pitch_nm`, and `pixel_scale_calibrated`;
- `acq_time_ms` and `event_store_budget_bytes`;
- `record_sensor_telemetry`;
- `roi`, `masked_pixels`, and `active_filters`.

For live capture, `driver_id` and `source_is_virtual` describe the actual opened camera driver. Replay and offline analysis instead use recorded provenance restored into `ReplayFileInfo`: RAW input reads these fields from its header, and decoded input reads its companion `.toml` sidecar when present. They never attribute replayed data to the currently selected live camera. Legacy files without these fields retain unknown provenance: `driver_id` is empty and `source_is_virtual` remains its default `false`; that combination means **unknown**, not an affirmative physical-source classification.

Use `HostContext::sensor_monitoring()` for optional sensor measurements. It returns `None` on replay, decoded imports, offline analysis, and cameras without monitoring data. Do not make deterministic analysis results depend on its presence; use it for provenance, logging, and sanity checks. Each measurement is independently optional, and `age_s` describes how old the reading is relative to the frame.

## Unified Marker Overlays And Actions

ABI v7 uses `HostOutput::add_marker_overlay` as the general marker-overlay path, with one shared `MarkerShape` enum:

- `Circle`, `FilledCircle`, `Square`, and `Box`;
- `Diamond`, `Cross`, `Point`, and `Ellipse`.

Each `FfiMarkerOverlayItem` carries `x`, `y`, `shape`, `size`, `color`, optional timestamp state, `stable_id`, and optional `source_dataset_id` / `source_row_id` links. `HostOutput::add_marker_overlay` also accepts optional overlay-level `dataset_id`, `layer_id`, and `source_label`. Convenience methods `add_highlight_pixels` and `add_crosshair_markers` build the same marker representation. Use `add_warning` for severity-tagged messages.

There is no separate plugin UI mirror for overlay callbacks. Calls execute against the worker-owned instance during `process_frame`, and host callback pointers are valid only for that call.

User actions share one entry point:

```rust
fn on_action(
    &mut self,
    request: &PluginActionRequest,
    execution: &ExecutionContext,
) -> Result<(), String> {
    match request.action_id.as_str() {
        "refresh" => Ok(()),
        other => Err(format!("unsupported action: {other}")),
    }
}
```

The host invokes `Plugin::on_action` for a `SettingKind::Button` or a declared `HostActionDescriptor`. `PluginActionRequest` contains `request_id`, `action_id`, an `ActionScopePayload`, and JSON `params`. The default implementation returns `Err("action not supported")`. Actions with hardware effects must apply the same `ExecutionContext` fail-closed check as frame/control processing.

## Host Views And Binary Datasets

Plugins describe host-rendered outputs through:

- `host_views()`;
- `host_view_dataset(dataset_id)`; and
- `host_view_dataset_generation(dataset_id)`.

Dataset kinds are `HostDatasetKind::TableV1`, `Image2dV1`, `RgbImage2dV1`, and `Series1dV1`. View kinds are `CompactTable`, `TableWindow`, `Density2dFromTable`, `Scatter2dFromTable`, `Scatter3dFromTable`, `ImageWindow`, and `LineSeriesWindow`, placed in `HostViewPlacement::AnalysisPanel`, `Window`, or `Preview`. The host owns rendering, selection, exports, caching, and window state; plugins do not render `egui` directly.

To offer a finished colour image as the main preview, return an `RgbImage2dV1` with the sensor's size and place its `ImageWindow` view in `HostViewPlacement::Preview`:

```rust
let image = RgbImage2dV1::new(width, height, rgb_bytes)?
    .with_time_span_us(window_start_us, window_end_us);
```

The time span lets the host say when the image is older than the events on screen. Older hosts do not know these two values, so set `min_augur_version = "3.3.0"` in `plugin.toml`.

The host reads the settings schema again after every change, so controls may depend on other settings. While a replay is paused, a changed setting makes the host send the frame on screen again. A plugin that adds up over time must recognize the repeated window. A pressed button does not send the frame again.

For bulk numeric data, return binary framing instead of large JSON arrays:

```rust
fn host_view_dataset(&self, dataset_id: &str) -> Option<Vec<u8>> {
    match dataset_id {
        "image.activity" => self.image.as_ref().and_then(|image| image.to_binary().ok()),
        "table.detections" => self.table.as_ref().and_then(|table| table.to_binary().ok()),
        _ => None,
    }
}
```

`TableDatasetV1::to_binary` and `Image2dV1::to_binary` produce the `AGD1` binary format implemented in `dataset_codec`. `Series1dV1` has the same binary helpers. Their `from_bytes` methods accept that binary representation and retain JSON decoding as a compatibility path. Tables support `U64`, `I64`, `F64`, `String`, and `Bool` columns; `Image2dV1` contains `f32` pixels, `RgbImage2dV1` three bytes per pixel, both with explicit `width` and `height`. The runtime validates table payloads against the declared `TableSchema` and decodes datasets on the worker before sharing them with the GUI.

A nonzero `host_view_dataset_generation` lets the worker skip fetching an unchanged dataset. Generation `0` means no provider counter: bytes are fetched each collection pass and content-hashed, so unchanged payloads still avoid repeated decode/publication work. Clear or change generations whenever instance contents change; the host snapshot cache is cleared on reconfiguration, reload, and reset.

## Optional Control Extension

Pure vision/analysis plugins implement `Plugin` and export with:

```rust
augur_plugin_api::export_plugin!(EventActivityPlugin);
```

That macro emits a `PluginVTable` whose `control_vtable` pointer is null. No control-plane methods or boilerplate are required.

A device owner or workflow coordinator additionally implements `ControlPlugin` and exports with:

```rust
augur_plugin_api::export_control_plugin!(DeviceOwnerPlugin);
```

This attaches a `PluginControlVTable` containing `process_control`, `handle_service_request`, and `control_snapshots`. The runtime exposes its presence through `DynPlugin::has_control_extension`. `process_control` runs on the same worker-owned plugin instance at a bounded 50 ms cadence, even without camera frames. `request_service_with_binary` and `handle_service_request_binary` carry an exact byte payload alongside the JSON envelope. The dedupe cache retains only the request plus a payload length/hash fingerprint, never the raw bytes. See [Plugin Service Control Plane](./plugin-service-control-plane.md) for request routing, capabilities, receipts, and safety rules.

## Optional Camera Source Extension

Implement `CameraSourcePlugin` and export with `augur_plugin_api::export_plugin!(Type, source)` (add `control` as well when both extensions are needed). The source descriptor identifies the generic driver, capabilities describe geometry and optional controls, and each opened `CameraSourceSession` delivers either decoded events or raw camera packets. [Camera Plugins](./camera-plugins.md) describes both, together with loss counts and camera-specific settings. Sessions are `Send`, self-contained, and support configuration and selective monitoring through the same versioned API types used by the control plane.

The runtime validates every source callback, opens sources on the worker-owned plugin instance for the GUI bridge or under the manager mutex for direct CLI use, and adapts sessions to `augur-core`'s `EventBatchReader` or, for raw streams, `PacketStreamCamera`. Analysis-pass enablement is independent: any loaded source plugin may provide a camera stream. Open sessions retain their dynamic library and prevent unload, reload, and rescan until the reader is dropped. The GUI lists loaded sources in the Camera menu alongside built-in drivers; CLI `devices`, `status`, and `record` discover them from the default plugin directory or an explicit `--plugins-dir`. Decoded sources record to `.es` by default or `.dat` when explicitly selected; raw EVT 3.0 sources record to `.raw`.

## Lifecycle And State

Plugins are accumulating by default. The default `on_discontinuity` implementation calls `reset()` for accumulating plugins on `Seek`, `SourceChanged`, `HistoryEvicted`, and `SettingsChanged`; `Disabled` is delivered without that default reset. Return `PluginStateKind::Stateless` only when every output can be recomputed from the current frame and host context.

Do not retain host borrows or cache `EventStoreHandle` frame ranges across `process_frame` calls or discontinuities. Query the handle in the pass that needs the data. A slow plugin blocks its analysis worker; it must not call host callbacks from a plugin-created thread because callback context pointers are call-scoped.

## Implementation Map

| Path | Role |
|---|---|
| `augur-plugin-api/src/ffi.rs` | ABI v7 constant, C layouts, `MarkerShape`, and `PluginVTable` |
| `augur-plugin-api/src/helpers.rs` | `Plugin`, `HostOutput`, `HostContext`, and execution wrappers |
| `augur-plugin-api/src/control.rs` | `ControlPlugin`, `PluginControlVTable`, services, snapshots, and host commands |
| `augur-plugin-api/src/source.rs` | `CameraSourcePlugin`, source sessions, stream formats, and the camera FFI |
| `augur-plugin-api/src/context/` | stream metadata, host-view descriptors, and dataset types |
| `augur-plugin-api/src/dataset_codec.rs` | `AGD1` binary dataset framing and JSON fallback decoding |
| `augur-plugin-api/src/macros.rs` | `export_plugin!` and `export_control_plugin!` |
| `augur-runtime/src/loader.rs` | dynamic loading and FFI callback bridges |
| `augur-runtime/src/camera_source.rs` | API/core conversion, source drivers, and session lifetime management |
| `augur-runtime/src/manager.rs` | host-managed enablement and DAG execution order |
| `augur-runtime/src/worker.rs` | worker-owned instances, live analysis, and control ticks |
| `augur-runtime/src/datasets.rs` | worker-side dataset validation, decoding, and generation caching |
| `augur-gui/src/host_views/` | host registry resolution and rendering |
| `augur-gui/src/plugin_settings_ui.rs` | declarative settings/status UI |
| `templates/plugin-repo/` | standalone ABI v7 starter and release workflow |

## Verification

For a plugin repository, run its own tests and release build. For host contract changes, the relevant workspace checks are:

```bash
cargo test -p augur-plugin-api
cargo test -p augur-runtime
cargo test -p augur-gui host_view
cargo check -p augur-gui
```

Also verify installation and reload in the Plugin Manager, and test any `[update]` release through `augur plugins check-updates` before publishing it to users.
