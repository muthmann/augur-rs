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
| `File` | Open Recording, Save/Load Config, Named Profiles, Close Replay, Export TIFF Stack during replay |
| `Camera` | Probe Camera, dynamically registered Hardware drivers and Virtual / plugin sources, Start Preview, Record, Stop, Apply Settings; replay mode adds Play/Pause, Restart, and Speed selection |
| `Settings` | Pixel scale, sensor geometry, Acq time, EventStore budget, and advanced preview / point-cloud / disk-writer controls |
| `View` | Freeze live views, toggle Settings/Analysis panels and the scale bar (with its position), link the 2D ROI to 3D and tables, open plugin views, choose the Theme (System / Light / Dark), switch investigation layout (2D / Split / 3D) |
| `Tools` | Listen for Python Events or stop the active Python ingress listener |
| `Plugins` | Add Plugins, Plugin Manager, Scan for New Plugins, Open Plugins Folder |
| `Analysis` | New Analysis, Analysis Runs, and per-plugin enable/disable checkboxes when analysis tools exist |
| `Help` | Application version, update controls, documentation, and issue reporting |

The panel icons at the far left and far right of the menu bar show or hide the two side panels (`⌘[` and `⌘]`). The right side also shows the investigation layout selector (`2D` / `Split` / `3D`), Python ingress status when active, and the current camera/session status label.

### Camera-Source Plugins

The `Camera` menu is generated from registered hardware drivers and discovered ABI v7 camera-source plugins (`Hardware drivers` and `Virtual / plugin sources`). Connected cameras are listed by model and serial number, and the selected one is opened. Each camera model keeps its own settings until AugurRS is closed; a model seen for the first time starts from its defaults. While idle, select any plugin-provided source and choose `Camera -> Start Preview` to run live preview, investigation, and plugin analysis. Set an output such as `captures/session.es` and choose `Camera -> Record` to write Event Stream v2.0 DVS plus a `.toml` sidecar. Plugins that pass on the raw EVT 3.0 stream record `.raw` like the EVK4.

---

## Settings Panel (Left)

The left panel holds the recording target and the camera controls.

- the icon at the far left of the menu bar, or `⌘[`, hides the panel; drag its edge to resize it
- the panel body scrolls, and `Apply Settings` stays visible below it while the camera runs

### Recording

- `File name` and `Folder` say where the next recording goes. `Choose…` opens a dialog in the current folder
- a double-clicked app records to `~/AugurRS`; started from a terminal, it records to the current directory
- `Add timestamp to name`, `Record sensor monitoring` (cameras that support it), and `Lock settings while recording` apply to the next recording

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

The right-side **Analysis** panel shows the layers and one card per installed
plugin. Without plugins, it offers **Add Plugins…** instead.

- the eye icon on a card switches the plugin on or off; the choice is remembered for the next start
- runtime-loaded plugins expose declarative settings and status entries through the FFI host
- plugins can exchange per-frame derived data through the shared context bus
- hiding the panel does not disable plugin execution
- the full panel body is scrollable
- collapse and expand happen from the panel edge, not the top toolbar

### Available analysis tools

ABI v7 plugins loaded from `~/.augur/plugins/`, with host-managed enable toggles, DAG dependency ordering, declarative settings/status, host views, and unified actions/overlays

See the [Plugin Authoring Guide](./features/plugin-authoring-guide.md) for the plugin host model.

## Add Plugins

On the first start, AugurRS asks which plugins you want to use. **Hot-Pixel Detection** is preselected. **Event Cameras** (beta) connects cameras other than the EVK4, and **ImageJ Bridge** sends the preview to ImageJ or Fiji. AugurRS downloads the selected plugins from GitHub, verifies them, and switches them on. Choose **Plugins ▸ Add Plugins…** to do this later.

With Hot-Pixel Detection on, click **Mask detected pixels** on its card to add the highlighted pixels to **Pixel Mask (DEM)** in the camera settings, then click **Apply Settings**.

When a new plugin is released, AugurRS tells you once and marks the **Plugins** menu with **New** until you have looked at **Add Plugins…**. It checks at most once a day, together with the check for updates. To switch both off, clear **Check on startup** in the **Help** menu.

To add a plugin from someone else, paste the link of its GitHub repository under **Add from GitHub** and click **Find Plugins**. This works for every repository that publishes releases like the [plugin template](../templates/plugin-repo/README.md). Plugins can do anything your user account can, so only add plugins from people you trust.

See [Plugin Catalog And First Start](./features/plugin-catalog.md) for details.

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

## Start, Record, Replay

- The empty preview offers every way to begin: `Start Camera`, `Start Simulation` when a simulation plugin is installed (a menu if there are several), and `Open Recording…`. Each needs one click; no separate probe is required
- While a source runs, `Record` and `Stop` are at the top right of the preview. During a recording the red button reads `Stop Recording`
- After a recording, the empty preview names the saved file and offers `Replay` for it
- `⌘P` starts the preview and `⌘R` a recording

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

- **Results from**: which run or preview the results on screen come from. It only appears when there are results
- **Selected**: the linked selection, while there is one
- **Layers** section: grouped controls separating raw-event ON/OFF point-cloud styling from analysis layers, with per-layer visibility toggles, style presets, and color pickers
- **Notices**: one line at the bottom when there is something to report, such as a warning or an outdated parameter. Click it for the full list
- **Analysis Extensions** cards: installed plugins, each showing status metrics, dependency links, and collapsible parameter settings
- a reminder that raw-event history controls live in the 3D toolbar

### 2D preview tools

- hover the preview to read the current sensor-space `x, y` position together with a mode-aware pixel readout: most modes show ON / OFF / Total, while `Time Surface` shows the rendered decay `Value` plus `Total`
- the preview toolbar uses compact icon buttons with hover tooltips for ROI, line profile, ruler, annotation, zoom, crop, preview mode, contrast, and popup actions, and it stays on one row
- `Contrast` opens a panel with the histogram of the current frame. Drag its two markers, or edit `Range`, to set black and white; the strip below shows the resulting colors. `Auto` follows the image, `Manual` keeps the range, and `Reset` restores the defaults
- the mode list in the toolbar switches between ON/OFF polarity, signed count, time surface, and summed-intensity colormap rendering
- when `Time Surface` is active, the `decay` field next to the mode list sets the time constant in ms and Augur automatically requests raw preview events
- `Select ROI` turns the preview into a rectangular drag tool that writes back to `CameraConfig::roi`; during replay the disabled tooltip points users to rectangle annotations instead
- `Line Profile` samples ON and OFF intensity along a dragged line, opens a panel after the drag completes, and includes labeled axes plus an optional ON+OFF sum trace
- `Ruler` measures dragged distances in both pixels and µm using the current pixel scale
- `Rect` and `Ellipse` add host-side software annotations; selecting one shows ROI statistics for ON, OFF, and combined channels
- the `Annotations` list is directly interactive: each row shows the ROI color, clicking a row selects it immediately, switches back to pointer/edit mode, and keeps visible ROI numbering contiguous after deletes
- in pointer mode, drag an existing rectangle or ellipse to move it
- `Esc` clears the active ROI/line/ruler/annotation draft, while `Delete` / `Backspace` removes the selected annotation
- zoom-out, zoom-in, and fit-to-window icon buttons control zoom
- when zoomed in, dragging the image pans the viewport
- `Crop to ROI` switches between full-frame and ROI-only rendering without changing the allocated canvas size; with a selected software annotation it crops to that ROI, otherwise it falls back to the hardware ROI, and ellipse crop uses the ellipse bounding box
- a scale-bar overlay can be toggled and positioned in any corner from `View`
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
- **Axis presets**: `XY` is the front view and matches the 2D image, `XT` looks from above (x against time), and `YT` from the side (time against y)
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

When replay is paused, changing any plugin parameter triggers an immediate recompute of the current frame. All views update in place, providing instant feedback for parameter tuning without re-running the full recording.

At EOF, replay shuts down its controller threads but stays in replay mode so the last frame, timeline, and transport controls remain available. Use `Restart`, drag the timeline, or click `Stop` to leave replay mode.

---

## Preview Contrast And Colormaps

The 2D preview uses a shared display model for the base image and ROI-grid overlay:

- `Auto` mode follows the active mode's histogram; `Clip` sets the share of the brightest pixels that may saturate (`0` to `10` %)
- `Manual` mode lets you pin display min/max in the Contrast panel for repeatable inspection
- `Gamma` defaults to `0.5`, which keeps the previous square-root-like look while allowing flatter or steeper contrast curves
- `Polarity` uses magenta for ON-dominant and cyan for OFF-dominant pixels, the same colors as the 3D view and the statistics
- `Signed Count` maps the net polarity (`ON - OFF`) through a blue-white-red diverging ramp while preserving a black background for pixels with no events
- `Time Surface` renders `exp(-(t_now - t_last) / τ)` in grayscale; if the current frame does not yet carry raw events, Augur falls back to grayscale summed intensity until a raw-event frame arrives
- the intensity modes combine ON+OFF into one channel for grayscale or false-color inspection
- fire / red hot / grays / green / cyan hot / magenta hot / ice / blue white red use the shared official LUT set
- changing the preview mode, time-surface decay, or histogram contrast controls immediately re-renders the current frame, including paused replay frames
- ruler, line-profile, and scale-bar overlays use outline/shadow rendering so they remain readable on bright colormaps

The 3D canvas has its own controls: view direction, `History`, `Points` (size and maximum count), `Reset`, and `Fit`. All layouts share the replay transport, statistics, and `Diagnostics` below the image; opened diagnostics shrink the image instead of covering it.

---

## External Tools And Plugins

To stream live frames to ImageJ or Fiji, install the **ImageJ Bridge** with **Plugins ▸ Add Plugins…** and follow its [setup steps](https://github.com/muthmann/augur-plugins#use-the-imagej-bridge).

The built-in `Tools` menu is reserved for **Python Event Ingress**. Choose `Tools -> Listen for Python Events…` to accept finite NumPy event datasets published by the host-owned `augur_events` client. It accepts structured arrays produced by `faery`, `tonic`, and `expelliarmus`, as well as mappings or objects exposing event fields. See [Python Event Ingress](./features/python-event-ingress.md).

The contrast and line-profile panels float inside the window that shows the preview and can be moved freely.

---

## Status Colors

Status, warning, and error labels adapt to the active GUI theme.

- the GUI follows the appearance of the desktop, also when it changes while the app runs; `View -> Theme` fixes it to light or dark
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
