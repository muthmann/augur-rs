# ADR 040: v3.0 Generic Neuromorphic Architecture & Ecosystem Alignment

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

An architectural audit of `augur-rs` identified four structural impediments to establishing AugurRS as a general-purpose, vendor- and domain-neutral workbench for the Open Neuromorphic ecosystem:

1. **Domain & single-plugin leakage:** Core workspace artifacts (`augur-plugin-types` for SMLM fluorescence localization), built-in external tools (`external_tools/imagej.rs` + `AugurBridge_.jar`), and host-UI/API special cases (`" Candidate Events"` title rewrite, private XOR `candidate_event_id` event-linking, SMLM `Cluster` row smuggling, oscilloscope `Vpp` readouts, and microscopy-biased `nm_per_pixel` clamping / default scale bars) tie a supposedly generic host to microscopy workflows.
2. **Vendor & format coupling:** `augur-core` directly embeds `evt3` decoding, IMX636's 5 bias registers, STC/Trail mutual exclusion, EVK4 `TRIG_IN` channel 0, and `1280×720` defaults, while CLI and GUI directly instantiate `Evk4Camera` and duplicate file-extension dispatch across four sites. Decoded replay re-encodes events into a synthetic 14-byte format solely to feed a byte-stream decoder.
3. **Plugin ABI v6 & runtime sprawl:** Dual-instantiating plugins (`UiMirror` + `LiveWorker`) forces `PluginRuntimeRole`, whole-state snapshots that reset accumulating plugins on any UI tweak, and a monotonic-counter hack for buttons. Four separate action/command channels, four data-publishing mechanisms, three overlay callbacks with three divergent shape enums, unenforced `dependencies()`, unused `event_store.rs`, JSON serialization of large numeric arrays, and an inline 1,500-line lab control plane bloat the API and host.
4. **Monoliths & test organization:** Fourteen files over 1,000 lines hold 71.5% of the repository (`app.rs` at ~15k lines, `pipeline.rs` at ~5.6k lines, `augur-runtime/src/lib.rs` at ~5k lines), with zero crate-level `tests/` integration suites.

## Decision

Execute a staged v3.0 refactoring across six milestones:

1. **M1 — Hygiene & Domain Purge:**
   - Remove `augur-plugin-types` from the host workspace; domain payload crates belong exclusively in external plugin repositories (updating [ADR 012](./012-generic-plugin-boundary-and-companion-types.md)).
   - Strip single-plugin and microscopy-specific host behavior (`short_host_view_chip_title` special case, private `candidate_event_id` hash traversal, `"Vpp"` labeling, `Density2dFromTable` nanometer bin clamp, `1..10_000 nm/px` clamp, default-on scale bar, and hardcoded `µm` formatting).
   - Remove unused dependencies (`rustfft`, `libloading` in `augur-gui`), delete `plugin_loader.rs`, flatten single-file `analysis/mod.rs`, and move raw benchmark JSON dumps to `docs/benchmarks/`.

2. **M2 — Format-Agnostic I/O & Unified Replay:**
   - Unify `CdEvent` onto `augur_event_types::CompactEvent` with `SensorGeometry` and `EventBatch`.
   - Introduce `EventFileFormat`, `EventReader`, `EventWriter`, and a central `EventFormatRegistry`, eliminating the four duplicate extension switches and the 14-byte decoded-replay re-encoding inversion while sharing one `ReplayPacer`.
   - Fix `augur_events` Python ingress compatibility with Open Neuromorphic libraries (`faery`, `tonic`, `expelliarmus`): accept structured NumPy `ndarray`s, 3-tuple `sensor_size`, and signed `{-1, +1}` polarities (`p > 0`).

3. **M3 — Vendor-Agnostic Camera & Capability Controls:**
   - Introduce `CameraDriver`, `CameraDevice`, dual-path `CameraStream` (`NativePackets` vs. `DecodedBatches`), optional capability sub-traits (`RoiControl`, `PixelMaskControl`, `ExternalTriggerControl`, `SensorMonitoringControl`), and declarative `CameraParameterSchema`.
   - Move all IMX636 biases, DEM slot caps, STC/Trail rules, and `1280×720` defaults out of `augur-core`, `augur-cli`, and `augur-gui` into `augur-prophesee`.

4. **M4 — Clean Breaking Plugin ABI v7 (`v3.0`) & External ImageJ Plugin:**
   - Single runtime-owned plugin instance (remove `UiMirror`, `PluginRuntimeRole`, and `LivePluginStateSnapshot`), host-managed `enabled`, single unified overlay API + `MarkerShape`, unified `Plugin::on_action`, DAG-ordered `dependencies` by stable plugin ID, binary framing for bulk `Image2d`/`Table` datasets, and domain-neutral `StreamMetadata`.
   - Isolate peer service RPC and automation host commands behind an optional, vendor-agnostic control extension vtable so vision plugins require zero control-plane boilerplate.
   - Extract the built-in ImageJ/Fiji bridge (`external_tools/imagej.rs` + `augur-gui/imagej-plugin/`) out of `augur-gui` into an independent external plugin targeting ABI v7.

5. **M5 — Monolith Decomposition & Test Layout:**
   - Decompose `app.rs`, `pipeline.rs`, `augur-runtime/src/lib.rs`, `preview_renderer.rs` (with standalone `.wgsl` shader files), `viewer_widget.rs`, `host_views.rs`, `inspection_3d.rs`, and `augur-plugin-api/src/context.rs` into focused modules.
   - Expose a library target in `augur-gui` (`src/lib.rs`) to remove `#[path]` benchmark hacks, consolidate shared export helpers, and move bulk unit/integration tests into `tests/` directories.

6. **M6 — Open Neuromorphic Standards Integration & v3.0 Release:**
   - Implement `.aedat4`, `.es` (Event Stream), standard columnar HDF5 (`events/{t,x,y,p}`), and `.dat` behind `EventFormatRegistry`, and validate `CameraDriver` with a second hardware or streaming backend.
   - Refresh front-door docs for a general neuromorphic audience, release `v3.0.0`, and join the Open Neuromorphic Collaboration Network.

## Consequences

- **Breaking changes (intentional):** `augur-plugin-types` is removed from this workspace; Plugin ABI v7 breaks v6 plugins (requiring rebuilds against `v3.0`); `augur-core` camera and replay Rust APIs change to capability-typed and format-registered traits.
- **Sequencing:** `external_tools/imagej.rs` remains temporarily in `augur-gui` through M1–M3 and is extracted cleanly onto ABI v7 in M4 to avoid building it twice and to validate ABI v7 end-to-end.
- **Compatibility:** Existing EVK4 `.raw` recordings, sidecars, and TOML configurations remain supported via format probing and profile migration.
