# Reusable Viewer Widget

## Summary

The full central viewer panel of `augur-gui` lives in the `viewer_widget` module, so the same
viewer component can render inside the main window or inside the popup viewport without diverging
toolbar, canvas, replay, or footer behavior.

## Scope

The shared viewer owns:

- the heading and camera-info strip
- the 2D toolbar, including preview mode, decay, and contrast
- the main canvas or placeholder surface
- replay transport controls
- a compact footer for status readouts, pipeline diagnostics, warnings, notices, and errors
- the floating contrast and line-profile panels through one `ViewerState`

The host app still owns pipeline lifecycle, replay controller actions, config writes, analysis
execution, and texture generation.

When the shared viewer runs in the popup deferred viewport, it also requests its own repaint
cadence during live preview or replay and explicitly wakes the root viewport when it queues
host-owned actions such as replay transport changes. That keeps the popup transport controls
responsive even when focus is in the external window.

## Host Contract

`viewer_widget` exposes three core types:

- `ViewerState` for viewer-owned mutable state such as view mode, zoom/pan, tools, contrast,
  annotations, scale bar, and auxiliary windows
- `ViewerInput` for per-frame host data such as texture handles, frames, pipeline stats,
  `sensor_monitoring` (the latest sensor readback, surfaced in the diagnostics footer), replay
  status, warnings, and error strings
- `ViewerOutput` for host actions such as ROI commits, popup toggles, replay
  transport commands, and preview-rerender triggers

This keeps `CameraApp` in charge of side effects while the viewer module owns the UI tree.

## Popup Behavior

Only one viewer is active at a time.

- in the embedded path, `CameraApp` renders `draw_viewer()` with its local `ViewerState`
- when the popup opens, the full `ViewerState` moves into shared popup data
- the main window shows a placeholder plus a return button while the popup is active
- when the popup closes, the same `ViewerState` moves back to the main host with zoom, tool,
  annotation, contrast, and replay-UI state preserved

This replaces the old popup-specific mini-renderer with the same viewer component used in the main
window.

## Future Hosts

This extraction keeps the viewer reusable for any future popup-style host without copying the
central panel UI again.

## Files

| File | Role |
|---|---|
| `augur-gui/src/viewer_widget/` | shared viewer state, inputs/outputs, toolbar/canvas/footer rendering |
| `augur-gui/src/app/ui_shell.rs` | host-side viewer orchestration, popup handoff, pipeline integration, and side effects |
| `augur-gui/src/viewer_tools/` | histogram, line profile, ruler, annotation, and scale-bar helpers owned by `ViewerState` |
| `docs/adr/011-reusable-viewer-widget.md` | architectural rationale for the extracted viewer-host boundary |
