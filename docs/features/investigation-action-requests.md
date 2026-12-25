# Plugin Actions

## Summary

A plugin can offer buttons that act on the whole plugin, a dataset, a selected row, or a selected group
of rows. The host draws the button, checks that the selection fits, asks for parameters if needed, and
calls `Plugin::on_action` on the worker-owned instance. It never interprets the action.

ABI v7 replaced the earlier request queue on the context bus with this direct call, see
[ADR 040](../adr/040-v3-generic-neuromorphic-architecture.md).

## Declaring Actions

`HostViewRegistry.actions` lists `HostActionDescriptor { id, title, scope, param_schema }`:

| `HostActionScope` | The button is active when |
|---|---|
| `Plugin` | always |
| `Dataset { dataset_id }` | the dataset is resolved |
| `Row { dataset_id }` | exactly one row of the dataset is selected |
| `Group { dataset_id, group_column }` | the selected rows share one value in `group_column` |

`param_schema` is an optional `SettingsSchema`. With it, the host opens a dialog first; without it, a
click calls the plugin at once. A `SettingKind::Button` in the plugin's settings uses the same entry
point with the `Plugin` scope.

Actions that refer to an unresolved dataset are left out with a warning.

## Handling Actions

```rust
fn on_action(
    &mut self,
    request: &PluginActionRequest,
    execution: &ExecutionContext,
) -> Result<(), String>
```

- `request.request_id` is assigned by the host.
- `request.scope` is the resolved `ActionScopePayload`. `Row` carries the `row_id`; `Group` carries
  `group_value` and the selected `row_ids`.
- `request.params` holds the dialog values, keyed by `SettingItem.key`. The host does not validate them,
  so tolerate missing values.
- Actions with hardware effects must check `execution.hardware_effects_allowed()`.
- An `Err` appears as a message in the GUI. The default implementation returns
  `Err("action not supported")`.

Each click is delivered once. Closing the dialog sends nothing. After an action, the worker drops its
cached host-view datasets, so new results show up without a new frame.

## Files

| File | Role |
|---|---|
| `augur-plugin-api/src/context/actions.rs` | descriptors, scopes, `PluginActionRequest` |
| `augur-gui/src/host_views/registry.rs` | resolves actions against the available datasets |
| `augur-gui/src/app/investigation_panel.rs` | action buttons |
| `augur-gui/src/app/host_view_dock.rs` | scope resolution and parameter dialog |
| `augur-runtime/src/worker.rs` | calls the plugin and reports the outcome |

## Related

- [ADR 018: Host Action Bus](../adr/018-host-action-bus.md), the original design
- [Plugin Authoring Guide](./plugin-authoring-guide.md#unified-marker-overlays-and-actions)
