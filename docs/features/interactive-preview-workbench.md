# Interactive Preview Workbench

## Summary

`augur-gui` treats the preview area as a shared workspace instead of a single passive image. The same preview state drives the main center panel and enlarged popup, so zoom, crop, cursor readout, ROI selection, annotations, and the 2D/3D investigation layout stay synchronized while host-side viewer tools build on that workspace.

This note covers the behavior of the shared viewer. The user-facing description is in the [GUI guide](../gui.md). Current end-to-end ownership and rendering are documented in [Investigation Dataflow And Memory Model](./investigation-dataflow-and-memory-model.md), and current 3D behavior in [Investigation Workspace](./investigation-workspace.md).

## 2D Preview Behavior

- When the last camera or replay could not start, the empty canvas shows the error in place of the image. The line below repeats it only while an image is on screen.
- Hovering the preview shows the current sensor-space `x, y` cursor position and a mode-aware pixel readout.
- Compact toolbar icons expose ROI, line-profile, ruler, annotation, zoom, crop, contrast, and popup actions with hover tooltips.
- `Select ROI` turns the preview into a rectangular drag tool that writes back to `CameraConfig::roi`.
- The ROI settings section has a `Reset to full frame` button that restores `x 0, y 0` at the reported sensor size; it is disabled while the ROI already covers the whole sensor.
- Zoom-out, zoom-in, and fit-to-window controls adjust preview zoom, and drag-panning is available while zoomed in.
- `Crop to ROI` switches between full-sensor and ROI-only rendering without changing the allocated canvas size. It uses the selected software annotation when one exists, otherwise the hardware ROI.
- `Delete` / `Backspace` removes the selected annotation.
- Annotation-row clicks select the ROI, return to pointer/edit mode, keep visible numbering contiguous after deletion, and show the annotation's canvas color. Rectangle and ellipse annotations can be moved by dragging in pointer mode.
- Contrast and line profile are floating panels inside the window that shows the preview; `Esc` closes the one in front. They edit the viewer state directly; the former separate OS windows worked on a copy that the next frame overwrote. The line-profile panel opens after the drag completes.
- `Enlarge` opens a native popup through `show_viewport_deferred`, reusing the same preview state and replay controls; the main window shows a placeholder while the popup is active.

The configured hardware ROI is outlined on the full-frame preview, and an in-progress drag is drawn live over the image.

## 3D Point-Cloud View

The investigation layout provides **2D**, **Split**, and **3D** presentations rather than only a preview toggle.

The 3D path:

- retains recent raw events in a bounded GUI-owned history buffer, with `x`, `y`, and event age forming the coordinates;
- keeps that history in `augur-gui` rather than changing the capture-pipeline ownership model;
- requests raw events when required by the active view, preview mode, or enabled plugins;
- exposes time range, point budget/size, and camera controls;
- uses the WGPU investigation renderer in `augur-gui/src/inspection_3d/`; and
- can link the active ROI into the 3D scene as a host-owned focus volume and emphasis mask.

## Side Panels

- Settings and analysis panels are scrollable end to end.
- The panel icons at both ends of the menu bar show and hide them; hidden panels leave no strip behind.
- Both panels are resizable.
- The **Analysis** panel lists the installed plugins, or offers **Add Plugins…** when there are none. Hiding the panel does not disable execution, and it is not an ImageJ/external-tool status area.

## Menu Bar Layout

A single menu-bar row contains **File**, **Analysis**, **Camera**, **Settings**, **View**, **Tools**, **Plugins**, and **Help**:

- **File** — open and close recordings, configuration files, named profiles, and TIFF export where applicable.
- **Analysis** — deterministic analysis runs plus live plugin enablement.
- **Camera** — probe, preview, record, stop, apply, and replay transport actions appropriate to the current mode.
- **Settings** — pixel scale, sensor geometry, acquisition time, retained-history budget, and advanced tuning.
- **View** — side panels, investigation layout, scale bar, plugin views, theme, and [Statistics](../gui.md#statistics).
- **Tools** — host-owned Python event ingress (**Listen for Python Events…** / **Stop Listening for Python Events**).
- **Plugins** — **Add Plugins…**, **Plugin Manager…**, **Scan for New Plugins**, and **Open Plugins Folder**.
- **Help** — version, application updates, documentation, and issue reporting.

The right side contains the **2D / Split / 3D** layout selector, current camera/session status, and Python ingress status when active. Streaming to ImageJ or Fiji is a plugin and shows its status on its own card. See [Viewer Tools And ImageJ Bridge](./viewer-tools-and-imagej.md).

## Replay Transport Bar

During replay, a dedicated transport bar appears between the canvas and scrollable controls. It contains:

- **Restart**, step back, **Play/Pause**, step forward, and **Close replay** icon buttons. A step pauses a replay that is playing;
- a **Speed** selector using `REPLAY_SPEED_OPTIONS`;
- a full-width timeline slider for drag-seeking; and
- a `current / total` replay-time label with milliseconds.

Keeping transport outside the scroll area leaves playback and seeking accessible while settings or annotation controls overflow.

## Central Panel — Bounded Image Height

`draw_viewer` computes the available image height after reserving bottom chrome through `viewer_bottom_chrome_reserve`. `draw_viewer_canvas` passes that bound to the 2D canvas and 3D scene; the popup can instead use its available viewport size. When display controls, annotation statistics, scale settings, or status rows exceed the remaining area, a vertical `ScrollArea` keeps them reachable without allowing the canvas to consume the whole window.

Preview placeholders, 2D overlay painters, and the 3D canvas intersect their drawing rectangles with the current `egui` clip rectangle. Hover overlays and backgrounds therefore remain confined to the active viewer pane during resizing or split layouts.

## Files

| Path | Role |
|---|---|
| `augur-gui/src/app/mod.rs` | `CameraApp` state and focused-module composition |
| `augur-gui/src/app/ui_shell.rs` | menu bar, side panels, workspace layout, popup integration, and Plugin Manager UI |
| `augur-gui/src/app/capture_replay.rs` | preview/replay orchestration and frame processing |
| `augur-gui/src/app/investigation_panel.rs` | embedded and split investigation panes |
| `augur-gui/src/viewer_widget/` | reusable viewer state, canvas, chrome, and overlay rendering |
| `augur-gui/src/viewer_tools/` | host-owned histogram, annotation, ruler, line-profile, and scale-bar tools |
| `augur-gui/src/point_cloud.rs` | retained raw-event history used by the 3D investigation scene |
| `augur-gui/src/inspection_3d/` | WGPU-backed 3D renderer, scene, and interaction model |

## Verification

```bash
cargo fmt --all -- --check
cargo build -p augur-gui
cargo test -p augur-gui
cargo check -p augur-gui
```

Manual checks should cover popup state sharing, split-layout resizing, annotation/crop behavior, replay seeking, and the absence of any built-in ImageJ menu or status flow.
