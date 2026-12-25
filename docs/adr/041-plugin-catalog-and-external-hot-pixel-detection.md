# ADR 041: Plugin Catalog And External Hot-Pixel Detection

- **Status:** Accepted
- **Date:** 2026-12-23

## Context

Hot-pixel detection was compiled into `augur-gui` but shown among the plugins
as an extension. Users could not tell which of the two it was, and the host
carried an analysis algorithm that the plugin API can express.

Moving it out raises a second question: a new user should still get it without
searching for a download.

## Decision

1. **Hot-pixel detection is a plugin** in `muthmann/augur-plugins`. `augur-gui`
   contains no detector.
2. **Plugins can add pixels to the mask** through the generic host command
   `AddToPixelMask`, declared as `add_to_pixel_mask`. It edits the camera
   settings like the user would: the pixels appear in the settings panel, and
   the camera receives them with **Apply**. It respects locked settings, the
   sensor size, and the number of mask slots, and reports what was left out.
3. **A catalog in `augur-update` lists plugins that can be installed.** It holds
   names and release feeds only. Runtime and GUI behavior never depend on an
   entry, which keeps ADR 028 intact.
4. **The first start offers the catalog**, with hot-pixel detection preselected.
   Nothing is downloaded without a click.
5. **Enabled plugins stay enabled** across restarts. The built-in detector was
   always on; a plugin that has to be switched on at every start would be a step
   back.
6. **Any GitHub repository can be a source** (added 2026-12-25). The user enters
   a link, and AugurRS lists the plugins of the latest release. The repository
   has to publish releases like the plugin template; there is no second format
   and no compilation on the user's computer. The checksums protect the download,
   not against a malicious author, so the window asks to trust the source.
7. **New plugins of the project's repository are reported** (added 2026-12-25).
   The daily update check also lists that repository's latest release. A new
   plugin is reported once and marked until the user has looked. The embedded
   catalog stays as the offline list and for the first start.

## Alternatives

- **Bundle the plugin in the installers.** This would work offline, but the
  plugin builds against a released `augur-plugin-api` tag, so the first AugurRS
  release could not contain it. It would also need a second path for updates.
- **Fetch the catalog from the network.** The list is short. An embedded
  list needs no request before the user decides, and can be replaced later.

- **Move Python event ingress into a plugin as well.** It opens a finite dataset
  as a replay, with timeline, seeking, and stepping. Plugins can provide live
  event streams but cannot open a replay, so the move would lose these controls
  or need a new host command with one user. It is a way to open data, like a
  file format, and stays in the host.

## Consequences

- The plugin repository must publish its release right after an AugurRS release
  that changes the plugin ABI. Until then the window reports that no release
  has been published yet.
- An offline first start ends without hot-pixel detection. The window says so
  and can be opened again.
- `augur-gui` now enables eframe's `persistence` feature. Theme and dock layout
  were written to storage before, but the storage did not exist without it.
