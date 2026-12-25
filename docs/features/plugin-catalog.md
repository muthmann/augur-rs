# Plugin Catalog And First Start

## Summary

On its first start, AugurRS asks which plugins to install. The same window is
always available as `Plugins ▸ Add Plugins…`, where it also accepts the link of
any GitHub repository that follows the plugin template. It offers these plugins of
[`muthmann/augur-plugins`](https://github.com/muthmann/augur-plugins):

| Plugin | Folder | Preselected |
|---|---|---|
| Hot-Pixel Detection (`org.augur.hot-pixels`) | `hot-pixels` | yes |
| Event Cameras (`org.augur.event-cameras`), beta | `event-cameras` | no |
| ImageJ Bridge (`org.augur.imagej-bridge`) | `imagej-bridge` | no |

A plugin from the catalog is an ordinary external plugin. The host does not
know its ID anywhere else, and AugurRS is complete without any plugin.

## Behavior

- The window opens by itself once per user. It stays closed if every offered
  plugin is installed already, or if downloads are switched off.
- No plugin is downloaded before the user clicks **Install**.
- Each plugin reports its own result. A failed one can be tried again.
- New plugins are loaded and switched on as soon as nothing is running, so an
  installation during a preview takes effect after **Stop**.
- An existing plugin folder is never overwritten. Newer versions come through
  the [plugin updater](./plugin-auto-update.md).
- `AUGUR_NO_UPDATE_CHECK=1`, or a build without the `self-update` feature,
  disables **Add Plugins…**. Plugins can still be copied into the folder.

On the command line, `augur plugins available` lists the catalog and
`augur plugins install hot-pixels` installs from it.

## New Plugins

`muthmann/augur-plugins` can gain plugins between two AugurRS releases. AugurRS
lists the plugins of its latest release in two cases:

- at the start, together with the update check: at most once a day, and only
  with **Check on startup** switched on in the **Help** menu
- when **Add Plugins…** is opened, once per session

A plugin the user has not heard of is reported in one short message. The
**Plugins** menu, **Add Plugins…**, and the plugin itself carry the mark **New**
until the window was opened and closed. Nothing is installed without a click.

- Installed plugins are not reported, and neither are plugins that this computer
  or this AugurRS version cannot use. The latter follow once they can be used.
- The first start reports nothing, because its window shows everything.
- After an update from AugurRS 3.0, every plugin that 3.0 did not offer counts
  as new.
- If the check at the start fails, for example offline, nothing is shown. The
  window says when it could not look for new plugins.

## Plugins From Any GitHub Repository

Under **Add from GitHub**, paste a repository link and click **Find Plugins**.
AugurRS reads the latest stable release and lists each plugin in it with its
version and source. A plugin that needs a newer AugurRS, or has no library for
this computer, is listed with the reason and cannot be selected.

- Links to a page below the repository, `git@github.com:` addresses, and
  `owner/name` work too. Other hosts are not supported.
- The release must follow the
  [asset contract](./plugin-auto-update.md#release-asset-contract), as releases
  of the [plugin template](../../templates/plugin-repo/README.md) do. Source
  code alone is not enough, because AugurRS does not compile plugins.
- The checksums show that a download is complete and unchanged. They do not show
  that a plugin is harmless: it runs with all rights of the user account. The
  window says so.
- The first-start window does not contain this field.
- These plugins go into a folder named after their full ID, so plugins of
  different authors do not collide.
- A plugin that is installed already is not installed again, whatever its
  folder is called.

On the command line, add `--from`:

```bash
augur plugins available --from https://github.com/owner/repository
augur plugins install --from https://github.com/owner/repository
```

## Installation

`augur_update::install_catalog_plugin` and `install_repository_plugin` use the
release rules of the plugin updater: latest stable release, library for this platform, and `SHA256SUMS`.
A first installation also requires the `<prefix>-plugin.toml` asset, and its
ID, version, and minimum AugurRS version must match. The files are assembled in
a hidden folder next to the destination and renamed in one step. The plugin
scan ignores hidden folders.

## Remembered Choices

The GUI stores these choices and restores them at the next start:

- which plugins are switched on, by manifest ID
- that the first-start window was shown
- which plugins were reported, and which of them are still marked **New**
- the theme and the dock layout

They are written at once when a plugin is switched or the window is closed, and
otherwise on exit. A plugin that is missing or cannot be loaded keeps its
place, so it is on again once it is back. The file is `app.ron` in the
`AugurRS` folder of the platform's application-data directory. Plugin
settings and window positions are not stored.

## Adding A Plugin

A plugin in the latest release of `muthmann/augur-plugins` appears in
**Add Plugins…** without a new AugurRS version. The release has to follow the
[asset contract](./plugin-auto-update.md#release-asset-contract).

Also add it to `PLUGIN_CATALOG` in `augur-update/src/catalog.rs`. The next
AugurRS version then offers it on the first start and offline, and
`augur plugins install` knows its short name.

## Verification

```bash
cargo test -p augur-update catalog
cargo test -p augur-update repository
cargo test -p augur-gui plugin_picker
```

Debug builds accept `AUGUR_TEST_RELEASE_API=http://127.0.0.1:<port>` to run the
whole installation against a local server.
