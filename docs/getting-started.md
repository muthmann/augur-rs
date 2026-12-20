# Getting Started

## Requirements

- Rust toolchain with Cargo installed
- macOS, Linux, or Windows

**For live camera capture only** (not needed for replay and analysis):
- Prophesee EVK4 with IMX636 sensor
- Direct USB 3.0 connection to the host machine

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

1. Use `File -> Open Replay` to load a `.raw`, `.dat`, `.es`, `.aedat4`, `.csv`, `.bin`, `.npy`, or `.h5` / `.hdf5` file.
2. Press `2` or use the toolbar to switch to split 2D+3D view.
3. Use the timeline to scrub through the recording.
4. Enable plugins from `Analysis` to run live analysis on the replayed data.
5. Click markers in 2D, rows in tables, or points in 3D — selections are linked across all views.
6. Press `L` to link the 2D ROI to the 3D view for spatial filtering.

HDF5 replay requires a build with the `hdf5` feature as described above. AEDAT 4.0 replay supports uncompressed and LZ4-compressed files; Event Stream replay supports v2.0 DVS and ATIS streams. DAT, ES, and AEDAT4 currently reject input files above 256 MiB because their replay path is eager until file-backed support lands. AEDAT4 additionally enforces cumulative decoded-length and vector-capacity limits, so compressed inputs cannot expand without bound.

## Hardware-Free Live Preview

The built-in **Simulated Event Camera** generates a `640x480` synthetic event stream, so you can exercise live preview and plugin analysis without connecting hardware.

In the GUI, choose `Camera -> Virtual / plugin sources -> Simulated Event Camera (simulated)`, then `Camera -> Preview`. The Camera menu is populated dynamically from registered hardware and virtual/plugin drivers, so camera-source plugins appear there as well. On the CLI, enumerate the registered drivers and query the simulated device with:

```bash
cargo run --bin augur -- devices
cargo run --bin augur -- status --driver simulated
```

The simulated device ID is `sim-0`; select it explicitly with `--device sim-0` when needed. Automatic camera opening skips virtual drivers, so use `--driver simulated` for this source.

If you have a Prophesee EVK4 and want to do physical camera capture, continue below.

---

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

1. Choose `Camera -> Probe Camera` to detect the EVK4 and populate device information. For a hardware-free session, select `Simulated Event Camera (simulated)` under `Camera -> Virtual / plugin sources` instead.
2. Choose `Camera -> Preview` to start live display.
3. Press `2` to switch to split 2D+3D view and see live events in both preview and 3D point cloud.
4. Adjust pixel scale, acquisition time, or retained history budget from the top-bar `Settings` menu.
5. Adjust ROI, pixel mask, or digital filters in the left settings panel when the selected driver supports those controls.
6. Click `Apply Settings` to push live camera changes while previewing.
7. Choose an output path and `Camera -> Record` when ready. Native EVK4 packets produce `.raw`; decoded sources, including the simulator, support `.es` recording (and `.dat` when its timestamp/coordinate limits fit). For example, use `captures/simulated.es` for a simulated recording.

## Next Steps

- Use [GUI usage](./gui.md) for the investigation workspace, cross-view analysis, and plugin workflows
- Use [Investigation Workspace](./features/investigation-workspace.md) for details on linked 2D/3D views, selection, and layer styling
- Use [Configuration reference](./configuration.md) to create a reusable TOML file
- Use [CLI usage](./cli.md) for headless operation and scripting
- Use [HDF5 file support](./features/hdf5-file-support.md) when replaying `.h5` / `.hdf5` files
- Read [Performance](./performance.md) for architecture and design rationale
