# UI Feedback Tickets

## Summary

A development launcher runs the GUI with a click-to-comment tool. Clicking an element writes a ticket
with its label, position, screenshot and the source line that created it, so UI feedback can be handed
to an agent without describing which element is meant.

Start it with `just dev-gui`. Usage and settings: [launcher README](../../dev/augur-dev-gui/README.md).

## Boundaries

- The tool is the independent crate `egui-clicket`; nothing in this repository's workspace depends on
  it. Only `dev/augur-dev-gui`, a separate workspace, does.
- `augur-gui` contributes one generic entry point, `run_app_with_overlay`. The overlay is called once
  per frame in the main window, before the app's own UI. `run_app` and the released binary do not use it.
- `WithOverlay` in `render_backend.rs` forwards the `eframe::App` methods that `CameraApp` implements.
  A method added to `CameraApp` has to be added there as well, or the launcher skips it.
- Icon buttons in `theme.rs` report their tooltip as accessible name. The tool uses it as the label,
  and so do screen readers.

## Notes

- `augur-gui/src/theme.rs` is configured as a helper file: tickets point to the caller of
  `icon_button` and similar, not to the helper that every button shares.
- The launcher builds with optimisation but keeps debug assertions, which egui needs to report
  widgets. Do not use it for performance measurements.
