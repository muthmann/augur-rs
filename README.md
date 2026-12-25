<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/logo-dark.png" />
  <img src="assets/readme/logo-light.png" alt="AugurRS logo" width="150" />
</picture>

# AugurRS

**See what your event camera sees.**

Record, replay, and explore event-based vision data in linked 2D and 3D views.<br />
A fast, native desktop app for macOS, Linux, and Windows, written in Rust.

[![Release](https://img.shields.io/github/v/release/muthmann/augur-rs?label=release&color=e83eb0)](https://github.com/muthmann/augur-rs/releases/latest)
[![CI](https://github.com/muthmann/augur-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/muthmann/augur-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-3aa6b9.svg)](./LICENSE)
[![Collaboration Network](https://img.shields.io/badge/Collaboration_Network-Open_Neuromorphic-blue)](https://open-neuromorphic.org/neuromorphic-computing/)

[**Download**](https://github.com/muthmann/augur-rs/releases/latest) ·
[Getting started](./docs/getting-started.md) ·
[Documentation](./docs/README.md) ·
[Write a plugin](./docs/features/plugin-authoring-guide.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/workspace-dark.webp" />
  <img src="assets/readme/workspace-light.webp" alt="AugurRS replaying a street scene: pedestrians on a crossing, drawn as magenta ON and cyan OFF events" />
</picture>

</div>

## Why AugurRS

- **Explore in 2D and 3D.** Watch events as an image and as a space-time point cloud, side by side. Select something in one view and it is highlighted in the others.
- **Record with confidence.** Recording never waits for the display. If the computer ever falls behind, AugurRS reports it instead of hiding it, and every recording comes with a sidecar file describing how it was made.
- **Open what you already have.** Replay Prophesee, iniVation, Event Stream, and NumPy files with real-time pacing, frame stepping, and TIFF export.
- **Make it yours.** Add your own analysis or camera as a plugin, send events from Python, or automate recording and analysis with the `augur` command line.

## Try it in two minutes

**You don't need a camera.** Download the [latest release](https://github.com/muthmann/augur-rs/releases/latest):

| | Download | First start |
|---|---|---|
| **macOS** | `AugurRS-…-macos-universal.dmg` | Drag to Applications, then [allow the first launch](./docs/releases.md#installing) |
| **Windows** | `AugurRS-…-windows-x86_64-setup.exe` | Run the installer, no admin rights needed |
| **Linux** | `AugurRS-…-linux-x86_64.AppImage` | `chmod +x`, then run |

Then either

- open a recording with **File ▸ Open Recording…**, or
- install a camera-source plugin (such as a simulator), choose it under **Camera**, and click **Camera ▸ Start Preview**.

Press <kbd>1</kbd>, <kbd>2</kbd>, or <kbd>3</kbd> to switch between 2D, split, and 3D.

<div align="center">
<br />
<img src="assets/readme/split-view.webp" alt="Split view of a spinning coin: the 2D event image next to the same events as a 3D point cloud, in which every half turn is a band of its own" width="900" />
<br />
<sub>A spinning coin as an image, and its last 100&nbsp;ms as a point cloud over time.</sub>
</div>

## Cameras and formats

| | Supported |
|---|---|
| **Cameras** | Prophesee EVK4 (IMX636) over USB 3: built in and tested |
| **More cameras (beta)** | iniVation, Prophesee EVK1 and EVK3, CenturyArks, IDS, and Lucid through the [Event Cameras plugin](https://github.com/muthmann/augur-plugins/tree/main/plugins/event-cameras) |
| **Replay** | `.raw` (EVT3), `.dat`, `.es`, `.aedat4`, `.csv`, `.bin`, `.npy`, and `.h5` / `.hdf5` ([source build](./docs/features/hdf5-file-support.md)) |
| **Recording** | `.raw` from the EVK4 and camera plugins with a raw EVT 3.0 stream, `.es` or `.dat` from other sources |

AugurRS talks to the EVK4 directly, so macOS and Linux need neither the Metavision SDK nor OpenEB. Windows needs the [USB driver](./docs/getting-started.md#windows-camera-driver) that comes with the SDK installer. You can adjust biases, region of interest, pixel mask, and noise filters while the camera runs.

The other cameras are in beta: the plugin has not been tested with real devices yet. If you have one, please [tell us how it works](https://github.com/muthmann/augur-plugins/issues). You can also [connect your own camera](./docs/features/camera-plugins.md) with a plugin.

## Script it

The release archives (`augur-…`) include the command line tool:

```bash
augur devices                                            # list cameras and source plugins
augur record run.raw --duration-s 30                     # record from the EVK4
augur record demo.es --driver <plugin-driver> --duration-s 10
augur analyze run.raw --out results                      # run your plugins on a whole file
```

Or send NumPy events straight into the viewer with the [Python client](./python/README.md):

```python
import augur_events

augur_events.publish_events(x=x, y=y, p=p, t=t, geometry=(1280, 720), name="my data")
```

## Extend it

On the first start, AugurRS offers ready-made plugins: hot-pixel detection, support for more event cameras (beta), and a live bridge to ImageJ and Fiji. You can add them later under **Plugins ▸ Add Plugins…**, which also installs plugins from any GitHub repository that follows the plugin template.

Plugins are small Rust libraries that load at runtime. They receive events or frames and return overlays, tables, plots, and 3D layers, which AugurRS draws for you. Start from the [plugin template](./templates/plugin-repo/README.md), which includes tests and a release workflow, and read the [authoring guide](./docs/features/plugin-authoring-guide.md).

> [!IMPORTANT]
> AugurRS 3 uses a new plugin interface (ABI v7). Plugins built for version 2 need to be rebuilt.

## Build from source

With [Rust](https://rustup.rs) installed (Linux also needs [these packages](./.github/scripts/install-linux-deps.sh)):

```bash
git clone https://github.com/muthmann/augur-rs.git
cd augur-rs
cargo run --release --bin AugurRS
```

## Learn more

[GUI guide](./docs/gui.md) ·
[Command line](./docs/cli.md) ·
[Configuration](./docs/configuration.md) ·
[Recording format](./docs/recording.md) ·
[Performance](./docs/performance.md) ·
[Architecture decisions](./docs/adr/README.md)

Bug reports, ideas, and pull requests are welcome. See [CONTRIBUTING.md](./CONTRIBUTING.md) to get started.

## License

[MIT](./LICENSE)
