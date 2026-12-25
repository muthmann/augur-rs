# Documentation

This repository keeps user-facing documentation separate from deeper technical notes. The v3.0 guides cover the expanded replay formats, camera-source plugins, and ABI v7 plugin workflows.

## User Guides

- [Getting started](./getting-started.md): build the workspace; replay `.raw`, `.dat`, `.es`, `.aedat4`, `.csv`, `.bin`, `.npy`, or optional `.h5` / `.hdf5` files; load camera-source plugins; or connect a Prophesee EVK4, or another camera through a plugin (beta), for capture
- [Configuration reference](./configuration.md): TOML structure, field meanings, and hardware-specific limits
- [CLI usage](./cli.md): `devices`, `status`, `record`, `analyze`, `config`, `plugins` (list/check/update), and application `update` commands with all flags and camera-selection examples
- [GUI usage](./gui.md): live and plugin-source preview, unified replay, investigation workspace, runtime settings, ABI v7 Plugin Manager workflows, plugin update controls, and Python event ingress
- [Recording format](./recording.md): `.raw` output, sidecar TOML files, and runtime behavior during capture
- [Performance notes](./performance.md): what the current implementation can say about throughput and reliability, and what still needs benchmarking
- [Efficiency literature review](./performance-literature-review.md): source-backed proposals, current code evidence, and validation experiments
- [Performance implementation results](./performance-results.md): per-task comparisons, regression tests, measured tradeoffs and reproduction commands
- [Release notes](./releases.md): current distribution status, release artifacts, and packaging expectations

## Technical Notes

- [Feature notes](./features/README.md): capability summaries and implementation-oriented behavior notes
- [Architecture decisions](./adr/README.md): long-lived design choices and tradeoffs
- [Plugin repository template](../templates/plugin-repo/README.md): standalone ABI v7 starter plugin, local installation, and checksum-verified GitHub release updates
