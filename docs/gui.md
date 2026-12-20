# GUI Usage

The `AugurRS` desktop app wraps the same backend as the CLI with live preview, file replay, runtime controls, and plugin-driven analysis.

## Start the App

```bash
cargo run -p augur-gui --bin AugurRS
```

---

## Menu Bar

A single menu bar row at the top of the window:

| Menu | Contents |
|---|---|
| `File` | Output path/browse, Open Replay, Save/Load Config, Named Profiles, Close Replay, Export TIFF Stack during replay |
| `Camera` | Probe Camera, dynamically registered Hardware drivers and Virtual / plugin sources, Preview, Record, Stop, Apply Settings; replay mode adds Play/Pause, Restart, and Speed selection |
| `Settings` | Pixel scale, sensor geometry, Acq time, EventStore budget, and advanced preview / point-cloud / disk-writer controls |
| `View` | Freeze live views, toggle Settings/Analysis panels and the scale bar, open plugin views, toggle Dark Mode, switch investigation layout (2D / Split / 3D) |
| `Tools` | Listen for Python Events or stop the active Python ingress listener |
| `Plugins` | Plugin Manager, Scan for New Plugins, Open Plugins Folder |
| `Analysis` | New Analysis, Analysis Runs, Hotpixel Detection, and per-plugin enable/disable checkboxes when analysis tools exist |
| `Help` | Application version, update controls, documentation, and issue reporting |

The right side of the menu bar shows the investigation layout selector (`2D` / `Split` / `3D`), Python ingress status when active, and the current camera/session status label.

### Hardware-Free Live Preview

While idle, choose `Camera -> Virtual / plugin sources -> Simulated Event Camera (simulated)` to select the built-in simulator, then choose `Camera -> Preview`. The Camera menu is generated from the registered drivers, so discovered camera-source plugins appear in the same dynamic groups. The simulator generates a `640x480` synthetic stream with moving edges, an orbiting spot, and sparse background noise. Preview, investigation, plugin analysis, and recording work without hardware. Set an output such as `captures/simulated.es` and choose `Camera -> Record` to write Event Stream v2.0 DVS plus a `.toml` sidecar.

---

## Settings Panel (Left)

Camera-only controls are shown in the left panel.

- the panel collapses from a separator-edge arrow instead of the toolbar
- the full panel body is scrollable

### Live camera sessions

- In `Idle`, edits affect the next preview or recording session
- In `Previewing` or `Recording`, edits stay local until `Apply Settings`
- `Lock settings while recording` prevents runtime changes during capture

### Replay sessions

- the left camera settings panel becomes read-only
- if a companion `<capture>.toml` sidecar exists, both the panel and the top-bar `Settings` menu use it as replay reference data
- `Acq time [ms]` in the top-bar `Settings` menu stays editable during replay and applies on the next replay frame boundary
- `Preview update [Hz]` stays as the live-preview preference; during replay the GUI shows an auto-derived effective display rate from `speed × acq time`
- if no sidecar exists, the GUI shows a default geometry-matched reference config instead and reuses the raw header's recorded pixel pitch when present

### Camera sections

- Biases
- ROI
- Pixel Mask (DEM)
- Digital Filters

---

## Analysis Panel (Right)

When built-in hotpixel detection or at least one runtime plugin is enabled, a
right-side **Analysis Tools** panel appears.

- built-in **Hotpixel Detection** gets its own host-owned section in the panel
- each enabled runtime plugin gets its own section below that
- runtime-loaded plugins expose declarative settings and status entries through the FFI host
- plugins can exchange per-frame derived data through the shared context bus
- hiding the panel does not disable plugin execution
- disabling hotpixel detection and all runtime plugins hides the panel automatically
- the full panel body is scrollable
- collapse and expand happen from the panel edge, not the top toolbar

### Available analysis tools

- **Hotpixel Detection** — built-in persistent hotpixel detection plus one-click DEM-mask copy
- **Runtime plugins** — ABI v7 plugins loaded from `~/.augur/plugins/`, with host-managed enable toggles, DAG dependency ordering, declarative settings/status, host views, and unified actions/overlays

See the [Plugin Authoring Guide](./features/plugin-authoring-guide.md) for the plugin host model.

## Plugin Manager

Use the toolbar **Plugins** menu to open the **Plugin Manager** window.

- the default plugin directory is `~/.augur/plugins/`
- each ABI v7 plugin lives in its own subdirectory with a `plugin.toml` manifest plus one `.dylib`, `.so`, or `.dll`
- `Scan for New Plugins` refreshes the loader without restarting the GUI
- the **Enabled** checkbox is the host-managed runtime toggle for each successfully loaded plugin
- `Reload` unloads and reloads one plugin, which is useful while iterating on plugin code
- load failures stay visible in the manager instead of crashing the app
- `Check Plugin Updates` checks the latest stable GitHub release for every plugin with an `[update]` manifest section
- plugins with an available newer version expose a per-plugin `Update` button; the manager also shows checking, up-to-date, downloading, installing, and error states
- update controls require a build with the default `self-update` feature, and installation is unavailable while the session or another update blocks plugin replacement
- public and private GitHub releases are supported; private feeds use the environment variable named by the manifest's `token_env`, and every downloaded asset must match `SHA256SUMS`

The equivalent CLI workflow is `augur plugins list`, `augur plugins check-updates`, and `augur plugins update`. For release configuration, see the [plugin repository template](../templates/plugin-repo/README.md#3-configure-release-updates).

---

## Investigation Workspace

The center panel is an interactive investigation workspace where 2D preview, GPU-accelerated 3D point cloud, data tables, and plugin overlays are linked views of the same data. The embedded viewer and the enlarged popup share the same layout model and investigation state.

For the current ownership and buffer model behind those linked views, see
[Investigation Dataflow And Memory Model](./features/investigation-dataflow-and-memory-model.md).

- the entire central viewer, including the heading strip, toolbar, canvas, replay transport, and
  lower control area, is rendered by one shared viewer component
- when the popup is open, that same viewer state moves into the popup host and the main window
  shows a placeholder plus a return button instead of running a second divergent renderer
- the replay transport strip stays available in the popup/external viewer

### Investigation layouts

Switch between three layouts with the toolbar selector or keyboard shortcuts:

| Shortcut | Layout | Description |
|---|---|---|
| `1` | **2D only** | Full-size event preview with all 2D tools |
| `2` | **Split 2D + 3D** | Side-by-side with a draggable divider |
| `3` | **3D only** | Full-size GPU-accelerated 3D point cloud |

The split layout uses a visible draggable divider. Narrow panes clip correctly to their allocated rects, and toolbars scroll horizontally at narrow widths.

### Cross-view linked selection

Selecting a point in any view propagates the selection to all other views:

- **Table row click** highlights the matching marker in 2D and point in 3D
- **2D marker click** scrolls the linked table to the matching row and highlights in 3D; rich overlay markers with stable IDs resolve into the host selection model
- **3D point click** updates the table and 2D highlight, focuses the 3D camera on the selection
- **ROI linking** (`L` key): when active, the 2D ROI filters the 3D point cloud spatially with a visible focus volume — points inside stay emphasized, outside points remain at low opacity for context

Additional keyboard shortcuts:

| Key | Action |
|---|---|
| `L` | Toggle 2D-to-3D ROI linking |
| `Esc` | Clear the linked selection |
| `F` | Focus the 3D camera on the current selection |

### Investigation inspector (right panel)

The right-side investigation inspector shows:

- **Workspace** section: ROI linking controls, selected and hovered rows
- **Layers** section: grouped controls separating raw-event ON/OFF point-cloud styling from analysis layers, with per-layer visibility toggles, style presets, and color pickers
- **Status & warnings** section: concrete warning messages, stale-parameter indicators, and provenance notices
- **Analysis Extensions** cards: host hotpixel detection plus enabled runtime plugins, each showing status metrics, dependency links, and collapsible parameter settings
- a reminder that raw-event history controls live in the 3D toolbar

### 2D preview tools

- hover the preview to read the current sensor-space `x, y` position together with a mode-aware pixel readout: most modes show ON / OFF / Total, while `Time Surface` shows the rendered decay `Value` plus `Total`
- the preview toolbar uses compact icon buttons with hover tooltips for ROI, line profile, ruler, annotation, histogram, zoom, and popup actions, and it stays on one row instead of wrapping the hover readout below the preview
- `Histogram` opens a mode-aware histogram plus brightness/contrast window with labeled intensity/count axes, hover readouts, Auto percentile, manual min/max, gamma controls, draggable marker handles, and a display-ramp preview
- the scroll area below the preview includes a `Mode` selector for red-blue polarity, signed count, time surface, and summed-intensity colormap rendering
- when `Time Surface` is active, a logarithmic `Decay τ [ms]` slider controls the temporal decay constant and Augur automatically requests raw preview events
- `Select ROI` turns the preview into a rectangular drag tool that writes back to `CameraConfig::roi`; during replay the disabled tooltip points users to rectangle annotations instead
- `Line Profile` samples ON and OFF intensity along a dragged line, opens after the drag completes, and includes labeled axes plus an optional ON+OFF sum trace
- `Ruler` measures dragged distances in both pixels and µm using the current pixel scale
- `Rect` and `Ellipse` add host-side software annotations; selecting one shows ROI statistics for ON, OFF, and combined channels
- the `Annotations` list is directly interactive: each row shows the ROI color, clicking a row selects it immediately, switches back to pointer/edit mode, and keeps visible ROI numbering contiguous after deletes
- in pointer mode, drag an existing rectangle or ellipse to move it
- `Esc` clears the active ROI/line/ruler/annotation draft, while `Delete` / `Backspace` removes the selected annotation
- zoom-out, zoom-in, and fit-to-window icon buttons control zoom
- when zoomed in, dragging the image pans the viewport
- `Crop to ROI` switches between full-frame and ROI-only rendering without changing the allocated canvas size; with a selected software annotation it crops to that ROI, otherwise it falls back to the hardware ROI, and ellipse crop uses the ellipse bounding box
- a scale-bar overlay can be toggled from `View` or from the preview controls and positioned in any corner
- `Enlarge` opens a larger resizable popup that reuses the same zoom/crop/ROI state as the main preview
- host-owned linked markers are painted on top of the preview image, including generic marker-overlay shapes and overlay hit-testing for cross-view selection

If a ROI is configured, the full-frame preview shows its outline. While dragging a new ROI, the pending selection rectangle is drawn live on top of the image.

### 3D point-cloud inspection

The 3D view renders raw events and plugin data on a GPU-accelerated WGPU point cloud with proper depth testing.

**Camera controls:**
- **Left drag**: orbit (azimuth + elevation)
- **Right drag**: pan (translate orbit target)
- **Scroll**: zoom (distance)
- **Middle-click / Reset button**: reset camera
- **Double-click / `F`**: focus on selection

**3D toolbar controls:**
- **Axis presets** (`XY` / `XT` / `YT`): snap to standard orthographic-like views
- **Depth slab sliders**: clip the visible depth (time) range
- **Point scale**: adjust rendered point size
- **History range**: how far back in time to show raw events
- **Point budget**: cap the rendered sample count for performance
- all controls have hover tooltips

**Raw-event behavior:**
- raw events from every drained preview frame are retained, not only the newest frame — this removes temporal gaps caused by 2D display throttling
- depth scaling adapts to the actually retained buffer span, so requesting more history than available does not compress the cloud
- the 3D coordinate system flips the sensor `y` axis to match the 2D preview: `x` right, `y` up, older events deeper
- the footer reports both requested and retained history

**Plugin data in 3D:**
- datasets exposed through `HostViewKind::Scatter3dFromTable` are projected into the point cloud with distinct layer styling
- marker overlays remain a 2D annotation / hit-testing path; they are not the current source of 3D plugin points
- per-layer visibility and style controls live in the investigation inspector

**Linked ROI focus:**
- when ROI linking is active, the 3D view draws a focus cuboid across the retained time span
- points inside the ROI stay emphasized, outside points remain visible at low opacity for context

## Replay Mode

Opening a replay file starts a preview-only pipeline:

- `.raw` EVT3 files use `RawFileCamera`
- decoded `.dat`, `.es`, `.aedat4`, `.csv`, `.bin`, `.npy`, and optional `.h5` / `.hdf5` files use `DecodedEventFileCamera`
- `.dat` supports Prophesee DAT v2 CD events
- `.es` supports Event Stream v2.0 DVS and ATIS streams
- `.aedat4` supports iniVation DV AEDAT 4.0 event streams with no compression or LZ4 compression; ZSTD-compressed AEDAT 4.0 is not supported
- optional HDF5 replay accepts both Prophesee compound `CD/events` datasets and Open Neuromorphic/DSEC columnar `events/{t,x,y,p}` datasets
- all formats share the same transport controls, plugin path, and preview rendering
- DAT, ES, and AEDAT4 replay is currently eager and rejects input files above 256 MiB until file-backed replay is available; large CSV, BIN, NPY, and HDF5 inputs use bounded file-backed replay
- AEDAT4 also enforces cumulative decoded-length and vector-capacity limits in addition to its compressed-input limit, preventing highly compressible files from bypassing memory bounds
- replay uses recorded `driver_id` / `source_is_virtual` provenance from RAW headers or decoded companion sidecars, never the currently selected live camera; missing legacy provenance remains unknown
- the full investigation workspace (2D, Split, 3D layouts) is available during replay
- raw EVT3 replay also restores recorded device identity, firmware, serial, and pixel-pitch metadata from the file header

Decoded replay files carry geometry differently:

- `.csv` requires a `%geometry:W,H` header
- `.bin` stores geometry in its binary header
- `.npy` infers geometry from `max(x) + 1` / `max(y) + 1`
- `.dat` and `.aedat4` use header or stream metadata when available and otherwise infer geometry from event bounds; `.es` reads the required dimensions from its header
- `.h5` / `.hdf5` use the file-level `geometry` attribute or columnar `width` / `height` attributes when present and otherwise infer geometry from event bounds

HDF5 replay is optional at build time. Build or run `AugurRS` with `--features hdf5` on a machine with the HDF5 system library installed to enable `.h5` / `.hdf5` support. ECF-compressed Prophesee input additionally requires the HDF5 filter plugin setup described in [HDF5 File Support](./features/hdf5-file-support.md).

The center panel switches to a `Replay` heading and shows a transport bar between the canvas and the scrollable controls area:

- play/pause, restart, and stop icon buttons
- `Space` toggles play/pause
- `←` / `→` pause replay if needed and step one acquisition-window frame backward / forward
- a Speed combo box (`0.25x`, `0.5x`, `1x`, `2x`, `4x`, `Max`)
- a full-width timeline slider for seeking within the recording
- current / total replay time
- after a seek or single-step, the transport snaps to the actual decoded frame position once that replacement frame arrives; the previous frame stays visible until then instead of dropping to the empty placeholder

Enabled plugins continue to process replayed frames through the normal `PreviewFrame` path.

Finite replay speeds now follow recorded event timestamps instead of average file throughput, so
`1x` stays close to real event time even when dense and sparse regions alternate. `Max` still
removes replay throttling entirely.

The top-bar `Settings -> Acq time [ms]` control remains active during replay. Changing it updates
the replay preview accumulation window on the next frame boundary without restarting replay.

During replay, the 2D preview cadence is auto-derived from the current speed and acquisition time
and shown in `Settings -> Advanced` as `Effective display rate`. The manual `Preview update [Hz]`
setting still applies to live preview instead of replay.

`File -> Export TIFF Stack…` opens a modal batch-export dialog during replay. It lets you choose a
time range, acquisition time, optional ROI crop, and output path, then writes one 16-bit grayscale
TIFF page per accumulation window.

When replay is paused, changing any hotpixel or plugin parameter triggers an immediate recompute of the current frame. All views update in place, providing instant feedback for parameter tuning without re-running the full recording.

At EOF, replay shuts down its controller threads but stays in replay mode so the last frame, timeline, and transport controls remain available. Use `Restart`, drag the timeline, or click `Stop` to leave replay mode.

---

## Preview Contrast And Colormaps

The 2D preview uses a shared display model for the base image and ROI-grid overlay:

- `Auto` mode updates the display max from the active mode's histogram percentile (`90.0` to `100.0`)
- `Manual` mode lets you pin display min/max from the histogram window for repeatable inspection
- `Gamma` defaults to `0.5`, which keeps the previous square-root-like look while allowing flatter or steeper contrast curves
- `Red-Blue Polarity` uses red for ON-dominant pixels, blue for OFF-dominant pixels, and magenta when both polarities balance at the same pixel
- `Signed Count` maps the net polarity (`ON - OFF`) through a blue-white-red diverging ramp while preserving a black background for pixels with no events
- `Time Surface` renders `exp(-(t_now - t_last) / τ)` in grayscale; if the current frame does not yet carry raw events, Augur falls back to grayscale summed intensity until a raw-event frame arrives
- the intensity modes combine ON+OFF into one channel for grayscale or false-color inspection
- fire / red hot / grays / green / cyan hot / magenta hot / ice / blue white red use the shared official LUT set
- changing the preview mode, time-surface decay, or histogram contrast controls immediately re-renders the current frame, including paused replay frames
- ruler, line-profile, and scale-bar overlays use outline/shadow rendering so they remain readable on bright colormaps

In 3D-only layout, the scroll area switches to point-cloud metrics instead of 2D display controls. In split layout, both sets of controls are accessible within their respective panes.

---

## External Tools And Plugins

ImageJ/Fiji streaming is **not a built-in GUI menu or tool** in v3.0. An external ABI v7 showcase implementation exists, but public distribution is still pending and there is currently no public download link. Once it is published, follow that project's actual installation and ImageJ-side setup instructions; the generic host installation location is a dedicated `plugin.toml` plus platform library directory under `~/.augur/plugins/`. There is no `Tools -> Stream to ImageJ...` menu in the host.

The built-in `Tools` menu is reserved for **Python Event Ingress**. Choose `Tools -> Listen for Python Events…` to accept finite NumPy event datasets published by the host-owned `augur_events` client. It accepts structured arrays produced by `faery`, `tonic`, and `expelliarmus`, as well as mappings or objects exposing event fields. See [Python Event Ingress](./features/python-event-ingress.md).

Histogram and line-profile tools also use deferred OS windows when the backend supports them, with embedded `egui::Window` fallbacks on backends that do not.

---

## Status Colors

Status, warning, and error labels adapt to the active GUI theme.

- `View -> Dark Mode` lets you switch the whole GUI between light and dark appearance explicitly instead of relying only on the OS default
- warning and error text uses egui's theme-aware foreground colors, so replay notices, missing-dependency warnings, load errors, and runtime error messages stay readable in both light and dark mode
- replay and plugin success labels use a darker mid-green instead of a very bright light-green
- analysis info messages use a darker blue for better contrast on light backgrounds

---

## Runtime Notes

- acquisition time is adjustable during live preview, recording, and replay; replay applies changes on the next frame boundary
- sensor geometry and disk-writer buffer are start-time controls, so they are only editable while idle
- EventStore budget and live preview/point-cloud cadence update immediately from the `Settings` menu, which now shows those cadences in Hz instead of milliseconds; replay auto-derives its active 2D display cadence from speed and acquisition time
- preview histogram work stays bounded even when a frame contains very large per-pixel counts, and
  time-surface mode reuses one cached decay pass for both the image and histogram views
- natural EOF from a finite decoded source preserves the final visible pixels and consumes the final plugin analysis before recording finalization and the return to Idle
- output path editing is disabled during active recording and replay
- the camera/replay status line below the toolbar shows the current session state
- the stats area also shows per-frame `ON % | OFF %` plus the event count for the latest preview frame
