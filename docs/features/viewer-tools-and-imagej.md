# Viewer Tools And ImageJ Bridge

## Summary

In AugurRS v3.0, the general-purpose 2D inspection tools remain host-owned in `augur-gui`: pixel probing, histogram-based contrast, line profiles, ruler measurements, software annotations and ROI statistics, preview colormaps, and the scale bar. These tools are part of the recorder/investigation workspace, not runtime plugins.

Streaming to ImageJ or Fiji is a plugin, the [ImageJ Bridge](https://github.com/muthmann/augur-plugins#use-the-imagej-bridge). The colormaps derived from ImageJ belong to the host and work without it.

## Host-Owned Viewer Tools

- Hovering the preview shows `x` and `y` plus a mode-aware pixel readout: most modes show `ON`, `OFF`, and `Total`, while `Time Surface` shows the rendered decay `Value` and `Total`.
- Compact toolbar icons expose ROI, line-profile, ruler, annotation, zoom, crop, contrast, and popup actions. `Esc` clears the active drawing mode; `Delete` / `Backspace` removes the selected software annotation.
- `Contrast` provides automatic ranging with an adjustable clip share, manual min/max, gamma, draggable range markers, and a strip with the resulting colors. Its caption follows the active preview semantics. Empty pixels are named as a share instead of plotted, because they would flatten every other bar. The panel floats inside the viewer window.
- Preview modes cover magenta/cyan polarity, signed net count, summed ON+OFF intensity, and host-side time-surface decay with a configurable `decay` field. The legacy enum name `PreviewMode::RedBlue` remains in code, but the actual ON/OFF colors are magenta and cyan.
- Intensity modes share `Colormap::{Grays, Fire, RedHot, Green, CyanHot, MagentaHot, Ice, BlueWhiteRed}` with host-rendered density views. The special polarity and time-surface paths have their own mode-aware display semantics.
- Time-surface mode requests raw preview events. Until a raw-event frame is available, Augur falls back to grayscale intensity.
- Preview-mode, time-surface, and contrast changes re-render the current frame immediately, including paused replay frames.
- `Line Profile` samples ON and OFF along a dragged line and can include the ON+OFF trace. Its x axis is Euclidean distance from the line start in sensor pixels, not the Bresenham sample index; its y axis is `Events per pixel`.
- `Ruler` reports dragged distances in pixels and auto-scaled physical units (`nm`, `µm`, `mm`, or `m`) using the current pixel scale.
- `Rect` and `Ellipse` create host-side annotations with live ROI statistics. Annotation rows support selection, matching color swatches, and stable underlying IDs; pointer mode can move an annotation directly on the preview.
- `Crop to ROI` uses the selected software annotation when present, otherwise the hardware ROI. Ellipse crop uses the ellipse bounding box; toggling again restores the full frame.
- `Scale bar` can be toggled and placed in a preview corner. Scale-bar, ruler, and line-profile length readouts append `(uncal.)` until the sample-plane pixel scale is confirmed; see [Pixel Scale Calibration](./pixel-scale-calibration.md).
- Ruler/scale-bar text and line overlays use outline/shadow rendering to remain legible over bright and false-color backgrounds.

These inspection aids do not add camera-specific behavior to `augur-core`. Plugin analysis overlays use the runtime marker/output path, while interactive viewer-tool overlays are painted by the host workspace.

## ImageJ Bridge Plugin

Install the ImageJ Bridge on the first start or with **Plugins ▸ Add Plugins…**, then follow its
[setup steps](https://github.com/muthmann/augur-plugins#use-the-imagej-bridge). The plugin owns the
connection, the ImageJ-side companion, and the count of dropped frames.

TIFF export, annotations, scale calibration, and colormaps are part of the host and do not need it.

## Architecture Notes

- `augur-gui/src/viewer_tools/` owns histogram, line-profile, ruler, annotation, and scale-bar state/helpers.
- `augur-gui/src/viewer_widget/` is a module containing the reusable canvas, chrome, and overlay code shared by the embedded viewer and popup viewport through `ViewerState`, `ViewerInput`, and `ViewerOutput`.
- `augur-gui/src/preview.rs` owns preview display settings, preview modes, and time-surface preparation.
- `augur-gui/src/preview_renderer/` contains the 2D WGPU renderer, passes, uniforms, and shaders.
- `augur-gui/src/colormap.rs` owns the shared ImageJ-derived LUT ramps used by preview and host views.
- `augur-gui/src/host_views/` renders plugin-declared datasets and views without plugin-specific transport hooks.
- `augur-gui/src/app/mod.rs` owns application state. The former monolithic `app.rs` responsibilities are split across `app/ui_shell.rs` (menus and workspace UI), `app/capture_replay.rs` (preview/replay orchestration), `app/plugin_analysis.rs` (worker dispatch and plugin results), and the other focused `app/` modules.

## Verification

Host-side checks:

```bash
cargo check -p augur-gui
cargo test -p augur-gui
cargo fmt --all -- --check
```

A manual GUI pass should cover polarity, signed-count, intensity, and time-surface modes in live and replay; histogram/manual contrast during paused replay; annotation movement and crop; line-profile distances; and calibrated versus uncalibrated scale readouts. ImageJ connectivity is tested in the plugin repository.
