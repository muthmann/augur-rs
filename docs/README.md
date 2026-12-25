# Documentation

Guides for using AugurRS come first, technical notes for working on it below.

## User Guides

- [Getting started](./getting-started.md): install, open a recording, connect a camera
- [Troubleshooting](./troubleshooting.md): camera, image, recording, file, and plugin problems
- [Configuration reference](./configuration.md): TOML sections, field meanings, limits, and environment variables
- [CLI usage](./cli.md): `devices`, `status`, `record`, `analyze`, `config`, `plugins`, and `update` commands with their options
- [GUI usage](./gui.md): the whole desktop app, including all keyboard shortcuts
- [Recording format](./recording.md): output formats, sidecar files, and behavior during capture
- [Performance notes](./performance.md): what the current implementation can say about throughput and reliability, and what still needs benchmarking
- [Efficiency literature review](./performance-literature-review.md): source-backed proposals, current code evidence, and validation experiments
- [Performance implementation results](./performance-results.md): per-task comparisons, regression tests, measured tradeoffs and reproduction commands
- [Releases and installation](./releases.md): downloads, first start, and updates

## Technical Notes

- [Feature notes](./features/README.md): capability summaries and implementation-oriented behavior notes
- [Architecture decisions](./adr/README.md): long-lived design choices and tradeoffs
- [Plugin repository template](../templates/plugin-repo/README.md): standalone ABI v7 starter plugin, local installation, and checksum-verified GitHub release updates
