# Getting Started

## Install

Download the installer for your system from the
[latest release](https://github.com/muthmann/augur-rs/releases/latest). See
[Installing](./releases.md#installing) for the first launch on each platform and
[Known Limitations](./releases.md#known-limitations) before you rely on a binary release.

To build AugurRS yourself, continue below.

## Requirements

- Rust toolchain with Cargo installed
- macOS, Linux, or Windows
- On Linux, the packages listed in [install-linux-deps.sh](../.github/scripts/install-linux-deps.sh)

**For live camera capture only** (not needed for replay and analysis):
- Prophesee EVK4 with IMX636 sensor, which AugurRS supports directly and is tested with
- Direct USB 3.0 connection to the host machine
- Any other camera needs a plugin, see [Other event cameras](#other-event-cameras-beta)

## Build

Binary releases do not include HDF5 replay support. Use a source build for `.h5` / `.hdf5` replay.

```bash
cargo build --workspace

# Optional: enable `.h5` / `.hdf5` replay in the GUI
# Requires a system HDF5 installation such as `brew install hdf5`.
export HDF5_DIR="$(brew --prefix hdf5)"   # macOS / Homebrew
./scripts/install-ecf-plugin.sh
export HDF5_PLUGIN_PATH="$HOME/.local/share/hdf5/plugin"
cargo build -p augur-gui --bin AugurRS --features hdf5
```

`HDF5_PLUGIN_PATH` must be set before launching `AugurRS` for ECF-compressed Prophesee files and, on macOS, should also be present for HDF5-enabled build/test commands. See [HDF5 file support](./features/hdf5-file-support.md) for the manual plugin fallback and environment details.

Optional local checks:

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Install AugurRS.app On macOS

For day-to-day use on macOS, prefer building the app bundle once and launching it from
Applications instead of rerunning `cargo run` every time.

```bash
./scripts/build-macos-app.sh --install
```

This builds `target/release/AugurRS`, assembles `dist/local-macos/AugurRS.app`, and copies the app
into `/Applications` by default.

Useful variants:

```bash
# Install without admin rights
./scripts/build-macos-app.sh --install --install-dir "$HOME/Applications"

# Create a local DMG for installer testing
./scripts/build-macos-app.sh --dmg
```

After that you can launch `AugurRS.app` from Finder, Spotlight, or the Dock like a normal desktop
application.

## Replay-Only Quick Start (No Camera Required)

You do not need a camera to use AugurRS. Open any supported event file and get the full
investigation workspace with 2D preview, GPU-accelerated 3D inspection, cross-view linked
selection, and plugin analysis.

```bash
cargo run -p augur-gui --bin AugurRS
```

1. Use `File -> Open Recording…` to load a `.raw`, `.dat`, `.es`, `.aedat4`, `.csv`, `.bin`, `.npy`, or `.h5` / `.hdf5` file.
2. Press `2` or use the toolbar to switch to split 2D+3D view.
3. Use the timeline to scrub through the recording.
4. Switch plugins on in the **Analysis** panel on the right to analyze the replayed data. For exact results, use `Analysis -> New Analysis…`.
5. Click markers in 2D, rows in tables, or points in 3D — selections are linked across all views.
6. Press `L` to link the 2D ROI to the 3D view for spatial filtering.

HDF5 replay requires a build with the `hdf5` feature as described above. AEDAT 4.0 replay supports uncompressed and LZ4-compressed files; Event Stream replay supports v2.0 DVS and ATIS streams. DAT, ES, and AEDAT4 currently reject input files above 256 MiB because their replay path is eager until file-backed support lands. AEDAT4 additionally enforces cumulative decoded-length and vector-capacity limits, so compressed inputs cannot expand without bound.

## Camera-Source Plugins & Virtual Cameras

AugurRS does not bundle a built-in camera simulator. Virtual cameras, simulators, and third-party hardware backends are loaded dynamically as ABI v7 **camera-source plugins** (`CameraSourcePlugin`).

In the GUI, installed camera-source plugins appear automatically in the `Camera` menu under `Hardware drivers` or `Virtual / plugin sources`. Connected cameras are listed by model and serial number. Select one and choose `Camera -> Start Preview`. On the CLI, enumerate registered drivers and inspect a specific driver with:

```bash
cargo run --bin augur -- devices
cargo run --bin augur -- status --driver <DRIVER_ID>
```

Automatic camera opening skips virtual drivers, so pass `--driver <DRIVER_ID>` (and optionally `--device <DEVICE_ID>`) for virtual sources.

### Other Event Cameras (Beta)

The [Event Cameras plugin](https://github.com/muthmann/augur-plugins/tree/main/plugins/event-cameras) connects cameras from iniVation, Prophesee (EVK1 and EVK3), CenturyArks, IDS, and Lucid. Install it under **Plugins ▸ Add Plugins…**. Its page lists the models, what each one can do, and how to set it up.

These cameras are in beta: the plugin has not been tested with real devices yet. Check a short test recording before you rely on it, and [report](https://github.com/muthmann/augur-plugins/issues) what works and what does not.

If you have a Prophesee EVK4 and want to do physical camera capture, continue below.

---

## Camera Access

macOS needs no setup.

### Windows Camera Driver

AugurRS opens the EVK4 through libusb, which on Windows only works for devices bound to **WinUSB**.
Windows ships no driver for the EVK4, so without one the camera appears in Device Manager under
**Other devices** (Code 28) and AugurRS reports:

```text
No camera found. Check the cable, and that no other program uses the camera.
```

Install the [Prophesee Metavision SDK](https://www.prophesee.ai/metavision-intelligence/) for
Windows. Its installer includes the EVK driver; AugurRS uses only that driver, not the SDK itself.
Then replug the camera. It should now appear under **Universal Serial Bus devices**.

### Linux Permissions

A non-root user needs write access to the USB device. Create `/etc/udev/rules.d/88-evk4.rules` with
the USB IDs of the EVK4:

```text
SUBSYSTEM=="usb", ATTRS{idVendor}=="04b4", ATTRS{idProduct}=="00f4", MODE="0666"
SUBSYSTEM=="usb", ATTRS{idVendor}=="04b4", ATTRS{idProduct}=="00f5", MODE="0666"
```

Then reload the rules and replug the camera:

```bash
sudo udevadm control --reload-rules
```

### Linux: Recording While the Computer Is Busy

During a recording AugurRS wants to run before other programs, so that a busy computer cannot cause gaps. macOS and
Windows allow this. Linux only allows it to users with a matching limit. To set it, create
`/etc/security/limits.d/augur.conf` with your user name:

```text
your-name - nice -11
```

Log out and in again. `bash -c "ulimit -e"` should then print `31`. Without this, do not run other heavy work during a
recording.

### Linux: File Dialogs

`Open Recording…` and the other file dialogs come from the desktop. If nothing opens, install `xdg-desktop-portal`
with the package for your desktop, such as `xdg-desktop-portal-gtk`, or `zenity`.

## Confirm the Camera Is Reachable

Run:

```bash
cargo run --bin augur -- status
```

Expected result:

- device model, vendor, and optionally serial and firmware
- current ROI
- number of masked pixels
- current digital filter state

If the command fails to open the EVK4:

- confirm the camera is powered and connected directly over USB 3.0
- use a direct cable — hubs and adapters can limit throughput
- close other applications that may already own the device
- rebuild after dependency changes so `rusb` and the binaries are up to date

## First Recording

Record with defaults:

```bash
cargo run --bin augur -- record captures/first.raw --duration-s 10
```

This writes:

- `captures/first.raw`
- `captures/first.toml`

The `.toml` file stores the effective camera configuration used for the capture.

## First GUI Session

Launch the desktop app from Applications if you used the install flow above. For active development
or quick testing, you can also run it directly from Cargo:

```bash
cargo run -p augur-gui --bin AugurRS
```

Suggested first run:

1. Click `Start Camera` in the empty preview to detect the EVK4 and start live display. Without a camera, click `Start Simulation` (needs a simulation plugin) or `Open Recording…`.
2. Click the contrast icon in the preview toolbar if the image is too dark or too bright.
3. Press `2` to switch to split 2D+3D view and see live events in both preview and 3D point cloud.
4. Adjust pixel scale, acquisition time, or retained history budget from the top-bar `Settings` menu.
5. Adjust ROI, pixel mask, or digital filters in the left settings panel when the selected driver supports those controls.
6. Click `Apply Settings` to push live camera changes while previewing.
7. Set the file name and folder under `Recording` in the left panel and click `Record` when ready. The EVK4 and camera plugins that pass on the raw EVT 3.0 stream produce `.raw`; camera plugins that deliver decoded events support `.es` recording (and `.dat` when its timestamp/coordinate limits fit).

## Next Steps

- Use [Troubleshooting](./troubleshooting.md) when something does not work
- Use [GUI usage](./gui.md) for the investigation workspace, cross-view analysis, and plugin workflows
- Use [Investigation Workspace](./features/investigation-workspace.md) for details on linked 2D/3D views, selection, and layer styling
- Use [Configuration reference](./configuration.md) to create a reusable TOML file
- Use [CLI usage](./cli.md) for headless operation and scripting
- Use [HDF5 file support](./features/hdf5-file-support.md) when replaying `.h5` / `.hdf5` files
- Read [Performance](./performance.md) for architecture and design rationale
