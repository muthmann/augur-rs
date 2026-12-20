# Viewer Tools And ImageJ Bridge

## Summary

In AugurRS v3.0, the general-purpose 2D inspection tools remain host-owned in `augur-gui`: pixel probing, histogram-based contrast, line profiles, ruler measurements, software annotations and ROI statistics, preview colormaps, and the scale bar. These tools are part of the recorder/investigation workspace, not runtime plugins.

The ImageJ/Fiji streaming bridge has been extracted from `augur-gui` into an **external ABI v7 showcase implementation**. That implementation exists, but public distribution is still pending and there is currently no public download link. The host no longer contains the built-in `Tools -> Stream to ImageJ...` action, `augur-gui/src/external_tools/imagej.rs`, or `augur-gui/imagej-plugin/`. ImageJ-compatible LUT tables are visualization resources shared by the host; they do not imply that the ImageJ transport is still built in.

## Host-Owned Viewer Tools

- Hovering the preview shows `x` and `y` plus a mode-aware pixel readout: most modes show `ON`, `OFF`, and `Total`, while `Time Surface` shows the rendered decay `Value` and `Total`.
- Compact toolbar icons expose ROI, histogram, line-profile, ruler, annotation, zoom, crop, and popup actions. `Esc` clears the active drawing mode; `Delete` / `Backspace` removes the selected software annotation.
- `Histogram` provides automatic percentile ranging, manual min/max, gamma, draggable range handles, and an inline display ramp. Its axes and caption follow the active preview semantics. A deferred OS viewport is used when supported, with an embedded fallback otherwise.
- Preview modes cover magenta/cyan polarity, signed net count, summed ON+OFF intensity, and host-side time-surface decay with a configurable `Decay τ [ms]` control. The legacy enum name `PreviewMode::RedBlue` remains in code, but the actual ON/OFF colors are magenta and cyan.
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

## External ImageJ/Fiji Showcase Plugin

ImageJ/Fiji interoperability now follows the same independent-plugin boundary as other domain workflows. The implementation has been validated locally, but it is not yet publicly distributed, so Augur does not currently provide a supported ImageJ installation procedure or repository URL.

After public release, use the project's own instructions to obtain compatible artifacts. The generic host-side flow will be:

1. Install its `plugin.toml` and platform library in a dedicated subdirectory under `~/.augur/plugins/`.
2. Restart AugurRS or choose **Plugins → Scan for New Plugins**.
3. Enable and configure it through the generic plugin UI it provides.

There is no host-owned ImageJ connection dialog, bundled `AugurBridge_.jar`, ImageJ status chip, or `Tools -> Stream to ImageJ...` menu in v3.0. Connection setup, any ImageJ-side companion artifact, streaming presentation, and transport/drop accounting belong to the external showcase project and must be verified against that project's documentation rather than assumed from the old built-in implementation.

The host **Tools** menu now contains the host-owned Python event ingress action, **Listen for Python Events…** (or **Stop Python Ingress** while active). Generic plugin management remains under **Plugins**. See [Dynamic Plugin Loading](./dynamic-plugins.md) and the [Plugin Authoring Guide](./plugin-authoring-guide.md).

This extraction does not remove TIFF export, host-view images, 2D annotations, scale calibration, or shared colormaps. It removes only the ImageJ-specific transport and its special-case host UI.

## Architecture Notes

- `augur-gui/src/viewer_tools/` owns histogram, line-profile, ruler, annotation, and scale-bar state/helpers.
- `augur-gui/src/viewer_widget/` is a module containing the reusable canvas, chrome, and overlay code shared by the embedded viewer and popup viewport through `ViewerState`, `ViewerInput`, and `ViewerOutput`.
- `augur-gui/src/preview.rs` owns preview display settings, preview modes, and time-surface preparation.
- `augur-gui/src/preview_renderer/` contains the 2D WGPU renderer, passes, uniforms, and shaders.
- `augur-gui/src/colormap.rs` owns the shared ImageJ-derived LUT ramps used by preview and host views.
- `augur-gui/src/host_views/` renders plugin-declared datasets and views without plugin-specific transport hooks.
- `augur-gui/src/app/mod.rs` owns application state. The former monolithic `app.rs` responsibilities are split across `app/ui_shell.rs` (menus and workspace UI), `app/capture_replay.rs` (preview/replay orchestration), `app/plugin_analysis.rs` (worker dispatch and plugin results), and the other focused `app/` modules.

The external ImageJ implementation is intentionally not listed as a host source path: it is no longer part of this workspace.

## Verification

Host-side checks:

```bash
cargo check -p augur-gui
cargo test -p augur-gui
cargo fmt --all -- --check
```

A manual GUI pass should cover polarity, signed-count, intensity, and time-surface modes in live and replay; histogram/manual contrast during paused replay; annotation movement and crop; line-profile distances; and calibrated versus uncalibrated scale readouts. ImageJ/Fiji connectivity belongs in the external showcase implementation's own test and release validation; public artifacts and instructions must be published before users can follow that flow.
