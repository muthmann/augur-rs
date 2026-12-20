# CLI Usage

The `augur` binary provides camera discovery and capture, deterministic offline analysis, configuration editing, plugin management, and application updates.

Examples below use the installed `augur` binary. From a source checkout, replace `augur` with `cargo run --bin augur --`; for example:

```bash
cargo run --bin augur -- --help
cargo run --bin augur -- status --driver simulated
```

## Command Summary

```text
augur devices [--plugins-dir <DIR>]
augur status [--config <PATH>] [--plugins-dir <DIR>] [--driver <ID>] [--device <ID>]
augur record <OUTPUT> [--config <PATH>] [--plugins-dir <DIR>] [--driver <ID>] [--device <ID>]
             [--duration-s <SECONDS>] [--experiment-id <ID>]
             [--operator <NAME>] [--notes <TEXT>]
augur analyze <INPUT> --out <DIR> [--config <PATH>] [--plugins-dir <DIR>]
              [--t-start-us <US>] [--t-end-us <US>]
augur config show [--config <PATH>]
augur config set-bias <KEY> <VALUE> [--config <PATH>]
augur config set-roi <X> <Y> <WIDTH> <HEIGHT> [--config <PATH>]
augur config set-mask <X> <Y> [--config <PATH>]
augur plugins [--plugins-dir <DIR>] list
augur plugins [--plugins-dir <DIR>] check-updates
augur plugins [--plugins-dir <DIR>] update [--yes]
augur update [--check-only] [--yes]
```

`--yes` also has the short form `-y`. The plugin update commands and application `update` command are compiled with the default `self-update` feature; builds using `--no-default-features` omit them.

## Camera Selection

`status` and `record` accept the same selection flags:

- `--driver <ID>` selects a registered camera driver. Use `simulated` for the built-in Simulated Event Camera.
- `--device <ID>` selects a device ID. It can be combined with `--driver` or used on its own to find a matching registered device.
- With neither flag, Augur opens the first available physical camera. Virtual drivers are not selected automatically.

Run `augur devices` to see the driver and device IDs available on the current machine. The simulated camera always enumerates device `sim-0` with a `640x480` stream. `devices`, `status`, and `record` also accept `--plugins-dir <DIR>` to load camera-source plugins from an explicit existing directory; without the flag they use `~/.augur/plugins/` when present. Registered drivers are labelled `[hardware]` or `[virtual]`.

## `devices`

List registered camera drivers and detected devices, including each driver's default geometry and any enumeration warnings.

```bash
augur devices
```

The registered drivers include the Prophesee hardware backend and the built-in simulated backend, plus any loaded camera-source plugins, so this command is also useful without camera hardware.

## `status`

Open a camera and print its identity, geometry, configured ROI and pixel-mask state, digital-filter state, and available sensor readback.

```bash
augur status
augur status --config augur.toml
augur status --driver simulated
augur status --driver simulated --device sim-0
```

Flags:

- `--config <PATH>` reads camera settings from a TOML file; without an existing file, built-in defaults are shown.
- `--driver <ID>` selects the driver.
- `--device <ID>` selects the device.

`status` does **not** apply the configuration file to the sensor. Sensor monitoring and bias readback describe the device's current state after opening it.

## `record`

Record a camera stream to `<OUTPUT>`. For an EVK4, the output is an EVT3 `.raw` stream with a companion `.toml` sidecar containing effective configuration and recording metadata. For native-packet requests, every extension other than `.raw` (matched case-insensitively) is normalized to `.raw`, including at the core `OpenedCamera` recording boundary. Decoded sources, including the simulated camera and camera-source plugins, default to `.es`; an explicit `.es` or `.dat` extension is preserved, while a decoded `.raw` request is normalized to `.es`. DAT rejects a first timestamp above `u32::MAX`, later timestamp decreases, and ambiguous sparse wraps or gaps of at least `2^32` µs that cannot round-trip; choose ES for arbitrary absolute timestamp epochs or timelines with such gaps.

```bash
augur record captures/session.raw
augur record captures/session.raw --config augur.toml --duration-s 30
augur record captures/session.raw --driver prophesee-evk4 --device <DEVICE_ID>
augur record captures/simulated.es --driver simulated --duration-s 10
augur record captures/session.raw --experiment-id exp-42 --operator "Ada Lovelace" --notes "baseline"
```

Flags:

- `--config <PATH>` loads the camera configuration; otherwise defaults appropriate to the opened camera are used.
- `--plugins-dir <DIR>` loads camera-source plugins from an explicit existing directory instead of the default plugin directory.
- `--driver <ID>` and `--device <ID>` select the camera as described above.
- `--duration-s <SECONDS>` stops automatically after the requested whole-second duration. Without it, recording continues until natural source EOF or `Ctrl+C`.
- `--experiment-id <ID>` stores a lab or notebook reference in the sidecar metadata.
- `--operator <NAME>` stores who ran the recording.
- `--notes <TEXT>` stores free-form recording notes.

During recording, the CLI prints throughput, elapsed time, written data, and writer statistics once per second. Natural EOF from a finite decoded source finalizes the writer and sidecar and exits normally. Shutdown reports final writer and buffer statistics and warns when host buffer starvation may have caused event gaps.

## `analyze`

Run deterministic whole-file plugin analysis and export host-view datasets. Inputs use the same replay readers as the GUI: `.raw`, `.dat`, `.es`, `.aedat4`, `.csv`, `.bin`, `.npy`, and, when compiled with HDF5 support, `.h5` / `.hdf5`.

```bash
augur analyze captures/session.raw --out analysis/session
augur analyze captures/session.raw --config analysis.toml --out analysis/session
augur analyze captures/session.raw --plugins-dir ~/.augur/plugins --out analysis/session
augur analyze captures/session.raw --out analysis/window --t-start-us 1000 --t-end-us 5000
```

Flags:

- `--out <DIR>` is required and selects the output directory.
- `--config <PATH>` loads an `OfflineAnalysisConfig` TOML file; without it, the default offline analysis configuration is used.
- `--plugins-dir <DIR>` overrides the default plugin directory.
- `--t-start-us <US>` overrides the configured inclusive start timestamp.
- `--t-end-us <US>` overrides the configured exclusive end timestamp.

The output directory must not already exist. The runner writes into a temporary directory and renames it only after analysis and exports complete. Press `Ctrl+C` to cancel cleanly and remove partial output.

Example analysis config:

```toml
t_start_us = 0
acq_time_ms = 1

[plugins."Example Plugin"]
enabled = true

[plugins."Example Plugin".settings]
threshold = 12.5
```

## `config`

The mutating subcommands default to `augur.toml` in the current working directory. Each also accepts `--config <PATH>` after its positional arguments to use another file.

### `config show`

Print the loaded configuration as TOML. If no existing file is supplied, print the built-in defaults.

```bash
augur config show
augur config show --config augur.toml
```

### `config set-bias`

Set one signed integer bias offset.

```bash
augur config set-bias diff_on 10
augur config set-bias refr 40 --config profiles/fast.toml
```

The key must be non-empty ASCII alphanumeric text with optional `_` or `-` characters.

### `config set-roi`

Replace the ROI rectangle with `x`, `y`, `width`, and `height`, then validate it against the configured sensor geometry.

```bash
augur config set-roi 100 50 640 360
augur config set-roi 0 0 640 480 --config profiles/simulated.toml
```

### `config set-mask`

Append one masked pixel coordinate and validate it against the configured sensor geometry.

```bash
augur config set-mask 512 288
augur config set-mask 10 20 --config profiles/fast.toml
```

## `plugins`

Plugin commands scan `~/.augur/plugins/` by default. Pass the parent-level `--plugins-dir <DIR>` **before** `list`, `check-updates`, or `update` to use another directory.

### `plugins list`

Load and list installed plugins, including version, status, stable manifest ID when available, configured update repository, and load errors.

```bash
augur plugins list
augur plugins --plugins-dir ./plugins list
```

### `plugins check-updates`

Check the latest stable GitHub release for every installed plugin with an `[update]` manifest section. The command reports up-to-date plugins, available versions, and per-plugin check failures; it does not download or install anything.

```bash
augur plugins check-updates
augur plugins --plugins-dir ./plugins check-updates
```

### `plugins update`

Check all configured plugin feeds and install every available update after confirmation. Downloads are accepted only when their SHA-256 digest matches the release's `SHA256SUMS` asset.

```bash
augur plugins update
augur plugins update --yes
augur plugins --plugins-dir ./plugins update -y
```

`--yes` / `-y` skips the confirmation prompt. Public repositories need no token. For private repositories, the plugin manifest's `token_env` names the environment variable that supplies its GitHub token. See the [plugin repository template](../templates/plugin-repo/README.md#3-configure-release-updates) for manifest and release setup.

## `update`

Check for a newer AugurRS application release and, unless `--check-only` is set, install it.

```bash
augur update --check-only
augur update
augur update --yes
```

- `--check-only` reports the installed and available versions without downloading or installing.
- `--yes` / `-y` skips the installation confirmation prompt.
- Downloads are checksum-verified before installation.

Self-update replaces supported packaged installations. Source builds and extracted portable archives cannot be replaced by this command; it reports the limitation and points to the release page instead. See [In-App Updates](./features/in-app-updates.md).
