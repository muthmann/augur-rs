# GUI Usage

`AugurRS` is the desktop app: live preview, recording, replay, linked 2D and 3D views, and plugins.
Install it from a [release](./releases.md#installing), or start it from a source checkout:

```bash
cargo run -p augur-gui --bin AugurRS
```

**On this page:** [Window](#window) · [Start, record, replay](#start-record-replay) ·
[Keyboard shortcuts](#keyboard-shortcuts) · [Camera settings](#camera-settings-left-panel) ·
[2D preview](#2d-preview) · [Contrast and colors](#contrast-and-colors) ·
[3D view](#3d-view) · [Linked selection](#linked-selection) ·
[Replay](#replay) · [Analysis](#analysis-right-panel) · [Plugins](#plugins) ·
[Settings menu](#settings-menu) · [Statistics](#statistics)

If something does not work, see [Troubleshooting](./troubleshooting.md).

This guide is also in the app: press `F1`, or click a `?` next to a setting for its section.

---

## Window

The window has three columns: camera settings on the left, the viewer in the center, analysis on the
right. The icons at both ends of the menu bar show and hide the side panels. Drag a panel's edge to
resize it.

| Menu | Contents |
|---|---|
| `File` | Open Recording, Save/Load Config, Named Profiles; during replay also Close Replay and Export TIFF Stack |
| `Analysis` | New Analysis, Analysis Runs, and a switch for every installed plugin |
| `Camera` | Probe Camera, the list of cameras and plugin sources, Start Preview, Record, Stop, Apply Settings; during replay Play/Pause, Restart, and Speed |
| `Settings` | Acquisition time, pixel scale, sensor geometry, event history, and advanced options, see [Settings menu](#settings-menu) |
| `View` | Freeze live views, side panels, scale bar, 2D/3D link, plugin views, theme (System / Light / Dark), [Statistics](#statistics), layout |
| `Tools` | Listen for [Python events](./features/python-event-ingress.md) |
| `Plugins` | Add Plugins, Plugin Manager, Scan for New Plugins, Open Plugins Folder |
| `Help` | AugurRS Help, Keyboard Shortcuts, version, updates, issue reporting |

The right end of the menu bar shows the session status and the layout: **2D**, **Split**, or **3D**.

---

## Start, Record, Replay

- The empty preview offers every way to begin: `Start Camera`, `Start Simulation` when a simulation
  plugin is installed, and `Open Recording…`.
- While a source runs, `Record` and `Stop` are at the top right of the preview. During a recording the
  red button reads `Stop Recording`.
- After a recording, the empty preview names the saved file and offers `Replay` for it.

### Choosing a camera

The `Camera` menu lists the connected cameras by model and serial number under `Hardware drivers`, and
simulators and other plugin sources under `Virtual / plugin sources`. Select one before you start the
preview. Each camera model keeps its own settings until AugurRS is closed; a model seen for the first
time starts from its defaults. A [named profile](./features/camera-configuration-profiles.md) keeps
settings permanently.

### Where recordings go

The **Recording** section of the left panel holds the target:

- `File name` and `Folder` say where the next recording goes. A double-clicked app records to
  `~/AugurRS`; started from a terminal, it records to the current directory.
- Closing AugurRS during a recording asks first. It then closes as soon as the drive has stored the file.
- An existing file is never overwritten. AugurRS adds the time to the name instead and shows the real
  path. `Add timestamp to name` does this for every recording.
- `Record sensor monitoring` also writes temperature, illumination, and dead time to a CSV file, for
  cameras that measure them.
- `Lock settings while recording` (on by default) prevents changes during a recording.

The EVK4 and camera plugins with a raw EVT 3.0 stream record `.raw`. Other camera plugins record `.es`
or `.dat`, which contain no trigger edges. See [Recording Format](./recording.md).

---

## Keyboard Shortcuts

On Windows and Linux, use `Ctrl` where this table says `⌘`. Shortcuts pause while you type in a text
field.

| Key | Action |
|---|---|
| `⌘O` | Open a recording |
| `⌘P` | Start the preview |
| `⌘R` | Start a recording |
| `⌘.` | Stop |
| `⌘B` | Show or hide the camera settings |
| `⌘J` | Show or hide the analysis panel |
| `1` | 2D layout |
| `2` | Split layout |
| `3` | 3D layout |
| `L` | Link the 2D ROI to the 3D view and the tables |
| `F` | Center the selected point in 3D |
| `Esc` | Close the front window, leave the active tool, or clear the linked selection |
| `Delete / Backspace` | Remove the selected annotation |
| `Space` | Play or pause |
| `←` | One frame back |
| `→` | One frame forward |
| `F1` | Open the help |
| `?` | Show all shortcuts |

The arrow keys, and the step buttons of the replay bar, pause a replay that is playing.

---

## Camera Settings (left panel)

The panel shows only the sections the selected camera supports. Click a heading to open it, or the `?`
next to it for its explanation.

When do changes reach the camera?

- **Idle:** with the next preview or recording.
- **Preview or recording:** after `Apply Settings` below the panel.
- **Replay:** the panel is read-only and shows the settings stored with the recording.

### Biases

Biases set how the pixels react to light. They are offsets from the factory setting of your sensor: `0`
is the factory value.

| Bias | Higher value |
|---|---|
| `diff_on` | Fewer ON events: a pixel needs a stronger increase in brightness |
| `diff_off` | Fewer OFF events: a pixel needs a stronger decrease in brightness |
| `fo` | Lets faster changes through. Lower values reduce noise and add delay |
| `hpf` | Suppresses slow changes, such as drifting light |
| `refr` | Shorter pause of a pixel after each event, so more events |

Start with the factory values. If the image is noisy, raise `diff_on` and `diff_off` in small steps. The
offsets have no physical unit; the line below each slider shows the codes the sensor uses. Only for
`refr` does the EVK4 also measure the effect, the dead time in µs. See
[Absolute Setting Values](./features/absolute-setting-values.md).

### Further Camera Settings

Settings a camera plugin adds, such as an exposure time. The plugin defines their names and limits.

### Sensor Readout

Illumination in lux and the temperature of the sensor, measured by the camera itself. The values refresh
while the camera runs; the age is shown when they are older than expected.

### ROI

The region of interest is the rectangle of the sensor that is read out. Everything outside is not
recorded. A smaller region means fewer events and less load.

- Drag it in the image with the **Hardware ROI** tool, or enter `X`, `Y`, `W`, and `H`.
- `Reset to full frame` restores the whole sensor.

### Pixel Mask

Single pixels that fire all the time ("hot pixels") can be switched off on the sensor. Enter `x` and `y`
to add one, or let the [Hot-Pixel Detection plugin](#add-plugins) find them. The EVK4 can mask 64 pixels.

### External Triggers

Records the edges of the camera's trigger input with the events, so other devices can be synchronized.
The counter shows how many edges arrived.

- The EVK4 cannot change its trigger input while it runs. Stop the camera first.
- Only `.raw` recordings store trigger edges.

See [External Triggers](./features/external-triggers.md) for wiring.

### Digital Filters

Noise filters in the sensor. What they remove is not in the recording either.

- `STC` keeps an event only if the same pixel fires again within the threshold. It removes random noise.
- `Trail` keeps the first event after a change of polarity and removes the ones that follow it.

The EVK4 can use one of the two at a time.

---

## 2D Preview

The bottom line shows the position under the mouse with its ON, OFF, and total counts, or the decay
value in `Time Surface` mode. The toolbar above the image offers:

| Tool | Use |
|---|---|
| Pointer | Select and move annotations, pan when zoomed in, click markers |
| Hardware ROI | Drag a rectangle to set the camera's ROI. Not available during replay or while settings are locked |
| Line profile | Drag a line to plot ON and OFF events along it. The panel opens after the drag |
| Measure distance | Drag to measure in pixels and in µm |
| Rectangle, ellipse | Add an annotation with statistics |
| Zoom out, zoom in, fit | Change the zoom. Drag the image to pan |
| Crop to ROI | Show only the selected annotation, or the hardware ROI if none is selected |
| Preview mode | See [Contrast and colors](#contrast-and-colors) |
| Contrast | Histogram and display range |
| Separate window | Move the viewer into its own window. The main window shows a button to bring it back |

- `Esc` or the pointer tool leaves a drawing tool.
- The `Annotations` list in the right panel selects and deletes annotations.
- `View ▸ Show Scale Bar` adds a scale bar, `Scale Bar Position` places it.
- Lengths are marked `(uncal.)` until you confirm the pixel scale, see
  [Pixel Scale Calibration](./features/pixel-scale-calibration.md).

## Contrast And Colors

| Mode | Shows |
|---|---|
| Polarity | Magenta where ON events dominate, cyan where OFF events dominate |
| Signed Count | ON minus OFF, from blue over white to red |
| Time Surface | How recently each pixel fired. `decay` next to the mode sets the time constant |
| Intensity | ON plus OFF in one of eight colormaps |
| From plugins | Images of the active plugins, in the colors of the plugin. Listed only if a plugin offers one |

For a plugin image, the line below the preview names the plugin and says if the image is older than
the events shown. A warning sign next to the mode means that the plugin has no fitting image right
now; the preview then shows Augur's own image.

The **Contrast** panel shows the histogram of the current frame:

- `Auto` follows the image. `Clip` sets the share of the brightest pixels that may saturate.
- `Manual` keeps the range. Drag the two markers or edit `Range`.
- `Gamma` changes the curve in between, `Reset` restores the defaults.

These settings change only the display, never the recording.

---

## 3D View

The 3D view shows events in space and time: `x` and `y` as in the image, time as depth.

| Mouse | Action |
|---|---|
| Drag | Orbit |
| Right-drag, middle-drag, or `Shift`-drag | Pan |
| Scroll | Zoom |
| Double-click | Fit all visible points |
| Click a point | Select it in all views |

| Control | Action |
|---|---|
| `ISO` | Angled view |
| `XY` | Front view, like the 2D image |
| `XT` | `x` to the right, time upwards, newest on top |
| `YT` | Time to the right, `y` upwards |
| `History` | How far back the view reaches, 5 to 5,000 ms |
| `Points` | Point size and maximum count. Beyond the maximum, events are sampled down |
| `Reset` / `Fit` / `Focus` | Default view / frame all points / center the selected point |

The line below the view compares the requested with the available history. Plugins can add their own
points as [layers](#layers).

## Linked Selection

A selection in one view appears in all of them: a table row, a marker in 2D, or a point in 3D. During a
paused replay, selecting a table row also moves the timeline to that moment.

With **Link 2D ROI to 3D and Tables** (`L`), the 2D ROI limits the tables and stands out in 3D, while
points outside stay visible at low opacity. The selected annotation counts as the ROI, otherwise the
hardware ROI. See [Investigation Workspace](./features/investigation-workspace.md).

---

## Replay

Open a file with `File ▸ Open Recording…`: `.raw`, `.dat`, `.es`, `.aedat4`, `.csv`, `.bin`, `.npy`, and
in [HDF5 builds](./features/hdf5-file-support.md) `.h5` / `.hdf5`. [Replay](./features/raw-replay.md#decoded-file-formats)
lists what each format supports and its limits.

- The bar below the image has restart, step back, play/pause, step forward, close, the speed (`0.25x`
  to `Max`), and the timeline.
- `1x` follows the recorded event times. `Max` plays as fast as possible.
- `Settings ▸ Acquisition time` stays adjustable and changes how many events one frame collects.
- While paused, a changed plugin parameter recomputes the current frame at once.
- If the camera had a [ROI](#roi), the image shows only this region.
- At the end, the last frame stays. Restart, drag the timeline, or close the replay.
- A `.toml` file with the same name next to the recording supplies its settings and origin.

### TIFF export

`File ▸ Export TIFF Stack…` writes one 16-bit image per time window with the number of events per pixel.
Choose the time range, the window length, and whether to crop to the ROI. See
[TIFF Stack Export](./features/tiff-stack-export.md).

---

## Analysis (right panel)

The panel shows, from top to bottom: the source of the results on screen, the current selection, the
layers, annotations, plugin actions, and one card per installed plugin. The eye icon on a card switches
the plugin on or off. Hiding the panel does not stop plugins.

There are two kinds of results, and they are not equally complete:

| | Live preview ≈ | Analysis run |
|---|---|---|
| Runs | while a camera or replay plays | on a file, in the background |
| Covers | the frames the computer keeps up with | every time window without gaps |
| Use it for | watching and adjusting | measurements and exports |

**To start a run**, choose `Analysis ▸ New Analysis…`, select the file, time range, window length, and
plugins, then click `Start analysis`. `Analysis ▸ Analysis Runs` shows progress and results and opens the output
folder. See [Analysis Runs](./features/analysis-runs.md).

### Layers

A layer is one group of points in the 2D and 3D views, such as the ON events or the results of a plugin.
Click a layer to set its color, shape, and size. The eye shows or hides it. The settings of the two raw
event layers apply to the 3D view.

Plugin results without points, such as images, curves, and plain tables, have their own views and are not
listed here.

---

## Plugins

### Add plugins

On the first start, AugurRS asks which plugins you want to use. **Hot-Pixel Detection** is preselected.
**Event Cameras** (beta) connects cameras other than the EVK4, and **ImageJ Bridge** sends the preview to
ImageJ or Fiji ([setup](https://github.com/muthmann/augur-plugins#use-the-imagej-bridge)). AugurRS
downloads the selected plugins from GitHub, verifies them, and switches them on. Choose
**Plugins ▸ Add Plugins…** to do this later.

With Hot-Pixel Detection on, click **Mask detected pixels** on its card to add the highlighted pixels to
**Pixel Mask (DEM)** in the camera settings, then click **Apply Settings**.

When a new plugin is released, AugurRS tells you once and marks the **Plugins** menu with **New** until
you have looked at **Add Plugins…**. It checks at most once a day, together with the check for updates.
To switch both off, clear **Check on startup** in the **Help** menu.

To add a plugin from someone else, paste the link of its GitHub repository under **Add from GitHub** and
click **Find Plugins**. This works for every repository that publishes releases like the
[plugin template](../templates/plugin-repo/README.md). Plugins can do anything your user account can, so
only add plugins from people you trust. See [Plugin Catalog](./features/plugin-catalog.md).

### Plugin Manager

`Plugins ▸ Plugin Manager…` lists every installed plugin with its version, status, and load errors.

- **Enabled** switches a plugin on or off, like the eye icon on its card.
- **Check Plugin Updates** looks for newer releases, **Update** installs one. This needs an idle session.
- **Reload** loads a plugin again after you rebuilt it, **Scan for New Plugins** finds new ones in
  `~/.augur/plugins/`.

To write your own plugin, start with the [Plugin Authoring Guide](./features/plugin-authoring-guide.md).

---

## Settings Menu

These settings apply to the program and to every camera.

| Entry | Effect |
|---|---|
| Acquisition time | See [Acquisition time](#acquisition-time) |
| Pixel scale (nm/px) | See [Pixel scale](#pixel-scale) |
| Sensor geometry | Sensor size, only while idle |
| Memory for past events | How much memory AugurRS keeps for past events that plugins can access |
| Advanced ▸ Preview update, Point cloud update | Display rates in Hz. Higher is smoother and costs more. Recording is not affected |
| Advanced ▸ Disk writer buffer | Write buffer for recordings, only while idle |

During replay, the 2D display rate follows from speed and acquisition time; the menu shows the result.

### Acquisition Time

One preview frame collects the events of this time window. A short window shows fast motion sharply but
contains few events. A long window gives a fuller image and blurs motion. Recordings always contain every
event with its own time, whatever the window is.

### Pixel Scale

The size of one pixel in the sample, in nanometers. AugurRS starts with the pixel size of the sensor
itself, which is only correct without optics. With a lens or microscope, divide it by the magnification,
or measure a target of known size.

Lengths are marked `(uncal.)` until you tick `Calibrated for this setup`. See
[Pixel Scale Calibration](./features/pixel-scale-calibration.md).

## Statistics

The line below the image shows how many events the camera sends, how many are in the image, the share of
ON and OFF events, and, for cameras that measure them, illumination and temperature. During a recording it
starts with the answer to the most important question: **No gaps detected** or **Possible gaps**. After a
recording it names the file, its size, and its number of events. Messages you can act on appear below it.

**Statistics** on the right opens a window with the details. Hover over a value to see what it means.

- **Recording:** the state, file, size, number of events, and length of the running or last recording.
  *Fullest the buffer got* tells how much reserve was left while the drive paused: at 100 % the camera has
  to wait, and events may be lost. *Safely on the drive* turns to *yes* when the drive has confirmed the
  whole file. Do not unplug an external drive before.
- **Free space:** the space on the drive of the output folder, during a recording with the time it lasts.
  AugurRS warns when less than ten minutes or 2 GB are left.
- **Camera:** the current event rate, trigger edges, and losses that the camera driver reports.
- **Preview:** how smoothly the picture runs. The preview may skip data when the computer is busy. A
  recording never depends on it.
- **For developers:** queues, timings, and the graphics renderer. **Copy report** copies all numbers for a
  bug report, **Copy log path** the place of the [session log](./features/session-log-and-crash-visibility.md).

"No gaps detected" means that the computer took over everything the camera delivered and that the camera
reported no loss. What a sensor drops inside itself at extreme event rates stays invisible. See
[Recording Completeness](./features/recording-completeness.md).
