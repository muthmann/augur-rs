# Dynamic Plugin Loading

## Goal

Allow plugin authors to build a `cdylib`, copy it with a manifest into the user plugin directory, and load, reload, or update it without recompiling AugurRS. AugurRS v3.0 expects **Plugin ABI v7** (`PLUGIN_ABI_VERSION = 7`).

## Plugin Directory

The default plugin directory is:

```text
~/.augur/plugins/
```

Each plugin gets its own immediate subdirectory:

```text
~/.augur/plugins/
  example/
    plugin.toml
    libaugur_plugin_example.dylib   # macOS
```

Library extensions are `.dylib` on macOS, `.so` on Linux, and `.dll` on Windows. On Windows, the default root is derived from `USERPROFILE`, with `HOMEDRIVE` plus `HOMEPATH` as a fallback.

The standalone [plugin repository template](../../templates/plugin-repo/README.md) is the quickest way to create an ABI v7 plugin and its release workflow. Plugin source, domain documentation, and distribution remain in that independent repository.

## Manifest

Every plugin directory must contain a top-level `plugin.toml`, not a `[plugin]` section:

```toml
id = "org.example.plugin"
name = "Example Plugin"
version = "0.2.0"
min_augur_version = "3.0.0"
description = "Demonstrates the runtime plugin manifest format."
domain = "general"
library = "augur_plugin_example"
host_commands = [
  "start_recording",
  "stop_recording",
  "apply_camera_configuration",
  "restore_camera_configuration",
]

[update]
github_repo = "your-org/your-augur-plugins"
asset_prefix = "augur_plugin_example"
token_env = "AUGUR_PLUGIN_GITHUB_TOKEN"
```

| Field | Required | Description |
|---|---|---|
| `id` | for control plane | Stable, unique routing and dependency identity. It starts with a lowercase ASCII letter or digit and otherwise uses lowercase ASCII letters, digits, `.`, `-`, and `_`. |
| `name` | yes | Display name shown in the Plugin Manager. |
| `version` | yes | Semantic version used for compatibility information and update comparison. |
| `min_augur_version` | no | Oldest compatible Augur release. The runtime rejects a newer requirement before opening the library. |
| `description` | no | One-line summary shown by the host. |
| `help` | no | How to use the plugin, as Markdown. The host shows it behind the `?` on the plugin's card. |
| `domain` | no | Category tag; the manager displays `-` when omitted. |
| `library` | no | Library file or base name. If omitted or unresolved, the loader auto-discovers exactly one library with the current platform extension. |
| `host_commands` | no | Closed allowlist of host-operation verbs: `start_recording`, `stop_recording`, `apply_camera_configuration`, `restore_camera_configuration`, and `add_to_pixel_mask`. The default is empty. GUI consent and execution checks still apply. |
| `update` | no | `[update]` table with required `github_repo` and optional `asset_prefix` / `token_env`. Omission disables update checks for this plugin, not loading. |

For `library = "augur_plugin_example"`, the loader tries `augur_plugin_example.<ext>` and `libaugur_plugin_example.<ext>`. A value already ending in the platform extension is also accepted. If auto-discovery finds multiple candidate libraries, specify `library` explicitly.

See [Manifest-Driven Plugin Auto-Update](./plugin-auto-update.md) for asset naming, private repositories, checksum verification, and the GUI/CLI update workflows.

## Loading And Instance Ownership

At startup or rescan, `PluginManager::scan_and_load`:

1. reads each immediate plugin subdirectory;
2. parses and validates its manifest;
3. resolves the dynamic library;
4. loads `augur_plugin_vtable` through `libloading`;
5. validates `PluginVTable::vtable_size`, `PluginVTable::abi_version`, and the optional `PluginControlVTable`; and
6. creates one runtime-owned instance and caches its declarative metadata.

Each `DynPlugin` owns its instance and dynamic library. In the GUI, the `LiveAnalysisWorker` owns the `PluginManager`; the GUI sends lifecycle, enablement, settings, and action commands and receives descriptors and result snapshots. The GUI has no plugin instance of its own. Offline analysis creates separate instances for its own deterministic run.

`ManagedPlugin` owns the `enabled` flag. Newly discovered plugins start disabled; a successful rescan preserves enablement by plugin directory. Disabling sends `PluginDiscontinuity::Disabled` without destroying the instance. Unload disables and drops it. Reload replaces the instance and preserves the previous enabled state only when the new library loads successfully.

Load failures are recorded per plugin instead of aborting the application. They also appear in the notices line at the bottom of the analysis panel, so an unavailable plugin cannot be hidden by an otherwise clean session.

## Plugin Manager Workflow

Open **Plugins → Plugin Manager…**. The menu and window provide:

- **Scan for New Plugins** to rescan the plugin directory;
- **Reload** to unload and reload one plugin;
- **Open Plugins Folder** to open the installation root in the OS file browser;
- per-plugin **Enabled** controls; and
- **Check Plugin Updates** plus a per-plugin **Update** action for configured release feeds.

Update installation has a stricter lifecycle than manual reload/rescan: it waits for `AppMode::Idle`, no running analysis, and no active camera-configuration workflow, then waits for worker confirmation that the library is unloaded before replacing it. See the [auto-update guide](./plugin-auto-update.md).

The corresponding CLI inspection and update commands are:

```bash
augur plugins list
augur plugins check-updates
augur plugins update
augur plugins update --yes
```

`--plugins-dir <DIR>` can be placed after `plugins` and before the subcommand to use a non-default installation root. The two update subcommands are available with the default `self-update` feature.

## Installing An Independent Plugin

1. Build the plugin in `--release` mode against an ABI v7-compatible `augur-plugin-api` and host release.
2. Create `~/.augur/plugins/<plugin-name>/`.
3. Copy its `plugin.toml` and the platform library into that directory.
4. Restart AugurRS or choose **Plugins → Scan for New Plugins**.
5. Enable the plugin in the Plugin Manager or Analysis menu.

The host requires only the manifest and library contract. No plugin registration code or host recompilation is needed.

## Troubleshooting

### `missing field name`

The manifest uses the deprecated wrapper:

```toml
[plugin]
name = "..."
```

Move `name`, `version`, and the other manifest keys to the top level.

### `no .dylib / .so / .dll library found`

A source directory was copied without a built library, the library is for another platform, or `library` does not resolve. Build in release mode and copy the generated dynamic library into the same directory as `plugin.toml`.

### `multiple … libraries found`

Auto-discovery found more than one library for the current platform. Remove stale versions or set `library` to the intended file/base name. The GUI updater likewise requires exactly one installed library before it can preserve its filename safely.

### `loading symbol augur_plugin_vtable failed`

The library does not export the ABI entry point. Export it with `augur_plugin_api::export_plugin!(PluginType)`, or with `export_control_plugin!` when the type also implements `ControlPlugin`.

### `plugin ABI mismatch`

The plugin was compiled against another vtable layout or ABI version. ABI v7 removes the old UI mirror/runtime-role model, unifies marker output and `Plugin::on_action`, uses manifest-ID DAG dependencies and binary dataset framing, and adds `PluginVTable::control_vtable` for the optional control extension. Rebuild every pre-v7 plugin against the current API; do not copy an ABI v6 library into a v3.0 host.

## Why C FFI + `libloading`

The ABI boundary explicitly covers frame input, marker/warning output, settings/status, context publish/get, host actions, declarative host views and binary datasets, and the optional control vtable. A hand-rolled C ABI keeps that boundary versioned and testable without imposing a plugin-specific UI or domain framework on the host.

Related documents:

- [Plugin Authoring Guide](./plugin-authoring-guide.md)
- [Plugin Service Control Plane](./plugin-service-control-plane.md)
- [Manifest-Driven Plugin Auto-Update](./plugin-auto-update.md)
