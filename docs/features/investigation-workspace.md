# Investigation Workspace

## Summary

`augur-gui` has one host-owned investigation workspace that links 2D preview, 3D inspection, and tables.
It provides:

- a central `InvestigationState` in `augur-gui`
- three reusable layouts:
  - `2D only`
  - `split 2D + 3D`
  - `3D only`
- a WGPU-backed generic 3D inspection view with orbit, pan, zoom, focus,
  point-size, raw-history, max-point, and axis-preset controls
- host-owned linked selection between preview markers, linked tables, and 3D points
- stable row identity through additive dataset metadata in `augur-plugin-api`
- generic rich marker overlays through `Overlay::MarkerOverlay` plus the plugin-side
  `HostOutput::add_marker_overlay(...)` bridge
- host-owned layer styling and visibility controls keyed by dataset/layer id instead of plugin name
- the same layout model for the embedded viewer and the popup viewer
- a right-side investigation inspector for layout, ROI linking, selection state, layer visibility,
  style controls, stage cards, and stale/provenance signals
- a consistent viewer structure across 2D and 3D: a toolbar for navigation and
  render settings, and a footer for live status plus expandable diagnostics
- raw-event continuity across drained preview frames, so the 3D history has no avoidable gaps when the
  2D preview skips frames
- raw-event depth scaling against the history that is actually retained, so requesting more history
  than the buffer currently holds does not compress the existing cloud into a tiny time box
- a 3D ROI focus volume for linked raw-event inspection: points inside the ROI stay emphasized
  while surrounding points remain visible with low opacity instead of disappearing outright

The host remains generic. It only understands datasets, rows, coordinates, layers, and display
metadata. Plugin-specific research semantics are still outside this repository.

## UI Behavior

- The top bar exposes the prototype-style `2D` / `Split` / `3D` segmented layout switch and a
  consolidated source/status label such as `Live preview · EVK4 / IMX636`, `Replay · file.raw`, or
  `Idle`.
- The central viewer can show:
  - the 2D preview widget
  - the 3D inspection surface
  - both side by side with a persistent split ratio
- Split mode shares the viewer header, 2D tool row, replay transport, and
  diagnostics footer across the central column; the divider only separates the 2D and 3D canvas
  band.
- Popup viewing reuses the same layout model and linked investigation state.
- In 2D and split layouts, the replay transport is part of the viewer chrome below the canvas
  instead of being injected above the viewer from the outer shell.
- The split layout uses a visible draggable divider in both the embedded and popup viewers.
- Narrow split panes keep both the 2D preview and the 3D inspection surface clipped to their
  actual pane rects instead of letting either pane reserve space under the right inspector or over
  the neighboring split pane.
- The divider caps the 2D pane at the image's natural display width, derived from the hardware ROI
  aspect ratio, so a height-limited image adds no whitespace. That cap is floored at the minimum
  pane width: a tall, narrow ROI puts the natural width below the minimum, and letting the cap win
  would invert the divider's clamp range (this panicked the GUI on a `36x720`-style ROI). Keeping
  the pane usable takes priority over honouring the cap.
- The 2D preview toolbar and 3D controls scroll horizontally at narrow widths, so hover text,
  layer/status labels, and tool buttons no longer force the split panes wider than the divider
  allocation.
- Selecting a host-owned inspectable point in 2D highlights the same item in 3D and in linked
  tables.
- Selecting a point in 3D updates the same host selection state and focuses the camera target.
- Clicking a rich overlay marker in 2D resolves into the same host selection model when the
  plugin provides stable ids, and falls back to the nearest linked dataset point otherwise.
- After plugin reset or replay re-analysis, the host invalidates and rebuilds the host-view
  registry before the next investigation render, so 2D inspectable points keep their coordinate
  metadata instead of disappearing until a later refresh.
- When a boundary/highlight pixel overlaps a keyed marker overlay, the keyed marker wins the
  2D hit-test so candidate clicks resolve into the linked table/3D selection flow instead of
  silently landing on an unkeyed outline pixel.
- Table windows filter against the active linked ROI, sort through the shared investigation table
  state, and auto-scroll toward externally selected rows.
- The investigation inspector shows:
  - `Results from`, the origin of the results on screen, only while there are results
  - the linked selection, only while something is selected
  - compact `Layers` controls with stable per-row widget identities, truncated single-line labels,
    and raw-event ON/OFF point-cloud styling next to extra analysis layers. A click on a row opens
    its style editor. Only datasets that the 2D or 3D view can draw are listed: tables with 2D
    coordinates or a 3D scatter view, not images, curves, or plain tables
  - one collapsed line at the bottom that opens to all runtime analysis warnings, host-view
    registry warnings, notices, and errors; it is absent when there is nothing to say
  - `Extensions` cards for installed plugins, with local eye toggles
    and a Plugin Manager button in the section header
- Keyboard shortcuts:
  - `1` / `2` / `3` switch `2D only` / `split 2D + 3D` / `3D only`
  - `L` toggles 2D↔3D ROI linking
  - `Esc` clears the linked selection
  - `F` focuses the 3D camera on the current selection
- The 3D canvas carries compact overlay controls for reset/fit/focus, axis presets,
  point scale, raw-event history span, and max-point budget, keeping split-mode tuning close
  to the scene.
- Those 3D overlay controls are drawn on a dark contrast tray with bounded slider widths and
  explicit light text so the controls stay readable over dense point clouds and dark scene
  backgrounds.
- The 3D camera fits a new source by itself, and once more when its event history is full. After
  that the view belongs to the user until a source with another frame size starts.
- The Analysis panel is resizable within a bounded width range, and the open panel reserves
  enough inner width to keep its controls visible at the window edge.
- The open Analysis panel does not force child widgets to the global clip width. Its scroll content
  uses local inner margins so text, cards, and right-aligned controls stay inside the visible panel
  instead of overlapping the central viewport during narrow split layouts.
- Raw-event point clouds keep the events from every drained preview frame, not only the newest
  frame chosen for 2D rendering. This removes the avoidable time-axis packet gaps caused by the
  lossy preview queue.
- When the requested raw-event history is larger than the currently retained buffer, the 3D depth
  scale uses the retained span that actually exists. The footer also reports both requested
  and retained history so sparse buffers are obvious instead of visually misleading.
- Raw-event 3D coordinates flip the sensor `y` axis so the cloud reads like the top-left-origin 2D
  preview: `x` still points right, `y` points up, and older events extend deeper into the
  scene.
- When a linked ROI is active for raw events, the 3D view draws a matching focus cuboid across
  the current retained time span. Points inside that volume stay emphasized, while outside points
  remain visible at low opacity for context.
- The 3D status text under the viewport has a little more vertical room and a scrollable footer
  so layer, history, and control guidance does not clip away in shorter panes.
- When replay is paused, changing a plugin parameter reruns the current frame
  immediately so tuning feedback stays local and fast.

## Data Contracts

`augur-plugin-api` carries metadata that lets the host link views without domain knowledge:

- `TableSchema.row_id_column`
- `TableSchema.coordinate_space_3d`
- `TableSchema.time_column`
- `TableSchema.layer_id`
- `TableSchema.semantic_label`
- `HostViewKind::Scatter3dFromTable`
- `HostDatasetDescriptor.display`
  - `layer_title`
  - `default_visibility`
  - `default_color`
  - `default_marker_shape`
  - `default_size`
- `Overlay::MarkerOverlay`
  - point, cross, box, ellipse, diamond, and filled-circle marker shapes
  - per-item color and size
  - optional timestamp
  - optional stable id
  - optional dataset id / layer id / semantic source label at the overlay level

Plugins publish markers through `HostOutput::add_marker_overlay(...)`.

When plugins omit these fields, the host falls back to generated row ids and dataset ids.

## Host Architecture Notes

- `augur-gui/src/investigation.rs` owns the generic investigation model and row/layer helpers.
- `augur-gui/src/inspection_3d/` owns the offscreen WGPU point renderer and 3D interaction.
- `augur-gui/src/viewer_widget/` paints host-owned linked 2D markers on top of the existing
  preview image, including generic marker-overlay shapes and overlay hit-testing.
- `augur-gui/src/host_views/` supports stable-id linked tables for host-rendered table
  windows.
- `augur-gui/src/point_cloud.rs` keeps the frame ranges of the raw-event history for the 3D
  renderer. The events themselves stay in the upstream event source.

The host still avoids domain-specific analysis logic. The built-in raw-event layer is exposed as a
generic pair of host layers (`host.raw_events.on` and `host.raw_events.off`) instead of a
science-specific semantic type.

## Current Limits

- A changed parameter recomputes the displayed frame only. Use an [analysis run](./analysis-runs.md) for a
  whole range.

## Verification

```bash
cargo fmt --all
cargo test -p augur-core
cargo check -p augur-plugin-api
cargo check -p augur-gui --bin AugurRS
cargo test -p augur-plugin-api
cargo test -p augur-gui
AUGUR_RENDERER=wgpu cargo run --bin AugurRS --release
```
