# Plugin Catalog And First Start

## Summary

On its first start, AugurRS asks which plugins to install. The same window is
always available as `Plugins ▸ Add Plugins…`. It offers the plugins of
[`muthmann/augur-plugins`](https://github.com/muthmann/augur-plugins):

| Plugin | Folder | Preselected |
|---|---|---|
| Hot-Pixel Detection (`org.augur.hot-pixels`) | `hot-pixels` | yes |
| ImageJ Bridge (`org.augur.imagej-bridge`) | `imagej-bridge` | no |

A plugin from the catalog is an ordinary external plugin. The host does not
know its ID anywhere else, and AugurRS is complete without any plugin.

## Behavior

- The window opens by itself once per user. It stays closed if every offered
  plugin is installed already, or if downloads are switched off.
- Nothing is downloaded before the user clicks **Install**.
- Each plugin reports its own result. A failed one can be tried again.
- New plugins are loaded and switched on as soon as nothing is running, so an
  installation during a preview takes effect after **Stop**.
- An existing plugin folder is never overwritten. Newer versions come through
  the [plugin updater](./plugin-auto-update.md).
- `AUGUR_NO_UPDATE_CHECK=1`, or a build without the `self-update` feature,
  disables **Add Plugins…**. Plugins can still be copied into the folder.

On the command line, `augur plugins available` lists the catalog and
`augur plugins install hot-pixels` installs from it.

## Installation

`augur_update::install_catalog_plugin` uses the release rules of the plugin
updater: latest stable release, library for this platform, and `SHA256SUMS`.
A first installation also requires the `<prefix>-plugin.toml` asset, and its
ID, version, and minimum AugurRS version must match. The files are assembled in
a hidden folder next to the destination and renamed in one step. The plugin
scan ignores hidden folders.

## Remembered Choices

The GUI stores these choices and restores them at the next start:

- which plugins are switched on, by manifest ID
- that the first-start window was shown
- the theme and the dock layout

They are written at once when a plugin is switched or the window is closed, and
otherwise on exit. A plugin that is missing or cannot be loaded keeps its
place, so it is on again once it is back. The file is `app.ron` in the
`AugurRS` folder of the platform's application-data directory. Plugin
settings and window positions are not stored.

## Adding A Plugin

Add an entry to `PLUGIN_CATALOG` in `augur-update/src/catalog.rs`. The plugin
needs a public repository whose latest release follows the
[asset contract](./plugin-auto-update.md#release-asset-contract).

## Verification

```bash
cargo test -p augur-update catalog
cargo test -p augur-gui plugin_picker
```

Debug builds accept `AUGUR_TEST_RELEASE_API=http://127.0.0.1:<port>` to run the
whole installation against a local server.
