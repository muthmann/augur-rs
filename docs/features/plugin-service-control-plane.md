# Plugin Service Control Plane

## Summary

Dynamic plugin **ABI v7** provides an optional, worker-owned, frame-independent control plane. Workflow plugins can orchestrate device-owner plugins without opening the same hardware themselves, and enabled control plugins can issue narrowly scoped recording and camera-configuration commands with definitive replies.

The control plane is an extension, not a requirement for every plugin. Pure vision/analysis plugins implement `Plugin` and use `export_plugin!`; their `PluginVTable::control_vtable` pointer is null and they need no control methods. Control participants additionally implement `ControlPlugin` and use `export_control_plugin!`, which supplies a `PluginControlVTable` with:

- `process_control`;
- `handle_service_request`; and
- `control_snapshots`.

`DynPlugin::has_control_extension` reports whether that optional vtable is present. There is no `UiMirror`, `PluginRuntimeRole`, or `LivePluginStateSnapshot` in ABI v7.

## Identity, Instances, And Execution

Control-plane plugins declare a stable `id` in `plugin.toml`. IDs start with a lowercase ASCII letter or digit and otherwise contain only lowercase ASCII letters, digits, `.`, `-`, and `_`. Loaded duplicate IDs are rejected. Only enabled, ID-bearing plugins with a control vtable participate in control ticks.

Each plugin has one worker-owned instance. `process_control` runs on that same instance every 50 ms, even when no camera frame is available. `handle_service_request` runs on the enabled target's worker-owned instance. The GUI receives status, snapshots, and `PluginUiDescriptor` values from the worker rather than creating a second UI-side device connection.

`ExecutionContext` is the final hardware-effects gate. A plugin with side effects must require `ExecutionContext::hardware_effects_allowed()`, which means `ExecutionMode::LiveCapture` plus explicit effects permission. Replay and offline analysis are effects-free. The host synchronously revokes live effects before mode transitions complete and during worker shutdown.

## Peer Services

A coordinating plugin calls `PluginControlContext::request_service` with a `PluginServiceRequest`. The host owns the source identity and routes the target-defined `service` string and JSON `payload` to `target_plugin_id`.

The target implements `ControlPlugin::handle_service_request` and returns a `PluginServiceReply` containing either:

- `PluginServiceOutcome::Accepted` with an optional payload; or
- `PluginServiceOutcome::Rejected` with a machine-readable `code` and human-readable `message`.

The default handler rejects services as `unsupported_service`. An unavailable or disabled target produces `target_unavailable`; a target without the control extension cannot accept the operation. Device-specific command schemas remain in the external plugin projects.

`ControlPlugin::control_snapshots` publishes small, revisioned `PluginControlSnapshot` values. The host fills in each snapshot's `plugin_id` and delivers current peer snapshots through `PluginControlInbox` on subsequent ticks. Bulk telemetry or sample arrays belong in host datasets or plugin-owned files, not this JSON control channel.

Requests are deduplicated by `(source_plugin_id, request_id)`. Reusing an ID for different content produces `request_id_conflict`. Request IDs belong to the plugin instance, so reload/rescan clears request state; a discontinuity retires settled entries while retaining host requests still awaiting a reply. Dedupe maps are bounded, reply inboxes for disabled or removed plugins are pruned, and host replies are write-once.

## Host Commands And Capabilities

`PluginControlContext::request_host` emits a `HostCommandRequest`. The closed `HostCommand` set and required manifest verbs are:

| Command | `host_commands` entry | Result family |
|---|---|---|
| `HostCommand::StartRecording` | `start_recording` | `RecordingStarted`, then a terminal recording receipt |
| `HostCommand::StopRecording` | `stop_recording` | `RecordingFinalized` or `RecordingPartial` |
| `HostCommand::ApplyCameraConfiguration` | `apply_camera_configuration` | `CameraConfigurationApplied` |
| `HostCommand::RestoreCameraConfiguration` | `restore_camera_configuration` | `CameraConfigurationRestored` |
| `HostCommand::AddToPixelMask` | `add_to_pixel_mask` | `PixelMaskUpdated` |

A command without its manifest declaration is rejected as `undeclared_host_command`. Declaration is only the first gate: the GUI remains the host-command arbiter and applies its own persisted user consent and current-state validation. Replies arrive in the requesting plugin's `PluginControlInbox::host_replies` as `HostCommandReply` values. Other failures use `HostCommandOutcome::Rejected` with a code and message.

Host commands are routed independently of the analysis epoch. Starting and stopping a recording can bump that epoch, but their control replies must still reach the plugin. Snapshot/status results from superseded epochs are handled separately.

## Recording Commands

`HostCommand::StartRecording` accepts:

- `run_id`;
- a relative `base_path`;
- optional absolute `root_dir`; and
- string `metadata`.

Without `root_dir`, the host uses its configured output directory. Absolute base paths, parent traversal, symlink escapes, and existing targets are rejected; recorder exclusive creation remains the final collision guard. A successful start returns the actual path and UTC start time in `HostCommandOutcome::RecordingStarted`. Plugins using an explicit root must verify that returned path before starting companion acquisition.

`HostCommand::StopRecording` finalizes through the normal pipeline. `RecordingFinalized` reports the actual path, byte size, SHA-256, and duration. `RecordingPartial` reports the actual path and every available file fact plus a `reason`, so a failed finalization is not presented as a complete recording. Hashing runs off the GUI thread.

For a plugin-owned recording started from Preview and stopped by that plugin, the host restores Preview before delivering the final receipt. Manual and pipeline-error stops also produce a terminal receipt under the original start request ID, but do not reopen a device the operator closed or that failed. The write-once reply cache prevents that terminal receipt from displacing a cached `RecordingStarted` response.

## Pixel-Mask Command

`HostCommand::AddToPixelMask` adds pixels to the mask in the camera settings. The user sees them there and sends them to the camera with **Apply**. `PixelMaskUpdated` reports how many pixels were `added`, `already_masked`, and `over_limit` (no free mask slot). The command is rejected with `settings_locked`, `pixel_mask_unsupported`, or `pixel_outside_sensor`; a rejected command changes nothing.

## Camera-Configuration Commands

`HostCommand::ApplyCameraConfiguration` accepts a `CameraConfigurationSourceV1`:

- `Current` preserves and confirms the active host configuration;
- `NamedProfile` resolves a named host profile at apply time; or
- `Snapshot` applies an immutable `CameraConfigurationSnapshotV1`.

`HostCommand::RestoreCameraConfiguration` returns to the configuration captured before the owning plugin's session. Only that owner may restore it, and only the owner may start a recording against the confirmed session configuration.

The host normalizes bounded global values and resolves file-backed pixel masks before hashing, applying, returning, or recording a snapshot. `applied_configuration_generation` independently acknowledges the applied control-thread configuration, including for sources with no biases or empty monitoring. `bias_configuration_generation` is specific to bias readback: when biases exist, a fresh readback from that generation must confirm them, so an older sample cannot confirm new settings. `CameraConfigurationApplied` includes the resolved snapshot, `CameraConfigurationProvenanceV1`, `SensorBiasReadbackV1`, and `readback_age_s`.

During apply, rollback, restore, or a confirmed session, operator camera edits, manual capture transitions, plugin enable/disable, reload, and rescan are locked. Later applies by the same owner update the session without losing the original restore point. Restore failures keep ownership so the plugin can expose a retryable recovery state.

## Control And Host-View Publication

The same periodic control result carries worker-owned host-view registries and generation-cached datasets, allowing device telemetry to remain visible without camera frames. Analysis and control results share one worker-local monotonic `host_snapshot_sequence`; the GUI must not infer freshness from the arrival order of their separate channels. The worker also checks the 50 ms control deadline after commands and frame processing so analysis load does not starve control publication.

Host callbacks and contexts are call-scoped. A plugin may own background resources internally, but it must not call `PluginControlContext` or frame callbacks from another thread after the invoking call returns.

## Verification

Relevant regression coverage includes ABI v7 vtable export and message serialization, stable manifest-ID validation, optional control extension detection, no-frame control ticks and host-view publication, request deduplication, effect revocation, cross-channel snapshot ordering, recording receipts, and configuration-session ownership.

Related documents:

- [Plugin Authoring Guide](./plugin-authoring-guide.md)
- [Dynamic Plugin Loading](./dynamic-plugins.md)
- [Manifest-Driven Plugin Auto-Update](./plugin-auto-update.md)
