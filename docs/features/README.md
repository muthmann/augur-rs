# Technical Notes

These notes capture feature-level behavior and implementation constraints useful for maintainers and advanced users.

## Plugin Ecosystem

This repository defines the generic plugin API, runtime loader, host-side analysis UI, and
built-in viewer tools. Plugin implementations and their
application-specific documentation are maintained independently of the host.

See the [Plugin Authoring Guide](./plugin-authoring-guide.md) for the ABI v7 interface spec, [Dynamic Plugin Loading](./dynamic-plugins.md) for the install/reload workflow, and [Manifest-Driven Plugin Auto-Update](./plugin-auto-update.md) for GitHub release assets, checksum verification, private repositories, and GUI/CLI updates. The standalone [plugin repository template](../../templates/plugin-repo/README.md) includes an ABI v7 starter and release workflow.

---

## Index

- [AugurRS SDK Overview](./augur-sdk.md) — crate map, camera access, pipeline threads, and runtime guarantees
- [Recording Completeness](./recording-completeness.md) — how recordings avoid gaps, what is in the file after a crash, a power cut, or a full drive, stall accounting in the GUI/CLI/sidecar, and live-analysis coverage (ADR 030, ADR 044)
- [Performance Safeguards](./performance-safeguards.md) — capture-path fail-fast setup, stop-time drain behavior, preview throttling, generation-aware host caching, and UI-side load shedding
- [WGPU Preview Rendering](./wgpu-preview-rendering.md) — dual-backend startup, shader-driven preview textures, shared overlay painting, and preview perf telemetry
- [Global Settings Menu and Replay Pacing](./global-settings-menu.md) — top-bar settings controls, hover/reference guidance, persisted `[global]` config, plugin `StreamMetadata`, replay-editable acquisition time, and speed-change replay resets
- [Pixel Scale Calibration](./pixel-scale-calibration.md) — sample-plane scale versus raw sensor pitch, the `pixel_scale_calibrated` claim, and the `(uncal.)` marking on every derived µm readout
- [Replay Timing Model](./replay-timing-model.md) — timestamp-driven replay pacing, auto-derived replay display cadence, and preview-frame load shedding
- [TIFF Stack Export](./tiff-stack-export.md) — File-menu batch export of replay accumulations to multi-page 16-bit TIFF with time-window and ROI controls
- [Release Distribution](./release-distribution.md) — per-platform installers (DMG, AppImage, NSIS), universal macOS binaries, checksums, and how a tagged release is actually built
- [In-App Updates](./in-app-updates.md) — `Help ▸ Check for updates…` and `augur update`: throttled background check, mandatory checksum verification, and the per-platform apply mechanics
- [Local Desktop Install](./local-desktop-install.md) — one-command macOS source install plus current release expectations on Linux and Windows
- [HDF5 File Support](./hdf5-file-support.md) — native HDF5 build requirements, ECF plugin installation, runtime environment setup
- [Rich Recording Metadata](./rich-recording-metadata.md) — self-describing EVT3 headers, metadata sidecars, and replay provenance
- [Replay](./raw-replay.md) — `.raw` plus decoded-event replay, seekable transport controls, persisted EOF state
- [RAW Decoder Boundary](./raw-decoding.md) — public decoder dependency, summary sinks, compact delivery and native timestamp ownership
- [External Triggers & Execution Context](./external-triggers.md) — trigger input, edge counter, delivery to plugins through live/replay/offline paths, and the fail-closed ABI v7 plugin execution context
- [Absolute Setting Values](./absolute-setting-values.md) — sensor-reported refractory period, illumination, die temperature and bias codes, including calculation provenance, reliability limits, recommended logging cadence, and measurement interactions
- [Sensor Telemetry Companion Recording](./sensor-telemetry-recording.md) — opt-in CSV persistence, selective 1.5/0.2-Hz register polling, RAW-byteoffset time correlation, and direct Capture controls
- [Camera Configuration Profiles](./camera-configuration-profiles.md) — host-owned named camera/global profiles, atomic versioned persistence, plugin apply/readback sessions, immutable recording provenance, and confirmed restore
- [Python Event Ingress](./python-event-ingress.md) — loopback transport and the host-owned `augur_events` client for publishing NumPy event arrays into the preview pipeline
- [Theme-Aware GUI Status Colors](./theme-aware-gui-status-colors.md) — theme-adaptive warning/error labels plus contrast-safe success/info colors
- [Design System](./design-system.md) — color, spacing, and radius tokens, shared `theme` helpers, and the layout rules every surface follows
- [Collapsible GUI Panels](./collapsible-panels.md) — menu-bar toggles, resizing, and scrolling of the settings and analysis panels
- [Interactive Preview Workbench](./interactive-preview-workbench.md) — shared 2D/3D preview state, idle launch shortcuts, ROI drag tool, zoom/crop, popup enlarge, point cloud
- [Investigation Workspace](./investigation-workspace.md) — host-owned 2D/3D layouts, linked selection, stable row identities, generic layer styling, and popup/shared inspection state
- [Investigation Dataflow And Memory Model](./investigation-dataflow-and-memory-model.md) — end-to-end ownership, upstream raw-event source, 2D/3D render data flow, replay seeking interactions, and plugin boundaries
- [Investigation Thread And Execution Model](./investigation-thread-and-execution-model.md) — OS thread inventory, channel/atomic map, where calculations vs rendering vs plugins actually run, and hot-path bottlenecks
- [Analysis Execution Model](./analysis-execution-model.md) — `augur-runtime`, live analysis worker, deterministic offline pipeline, ABI v7 single-instance lifecycle, and raw-event hot-path gates
- [Plugin Service Control Plane](./plugin-service-control-plane.md) — optional ABI v7 control vtable, worker-owned semantic peer services, no-frame control ticks, and capability-declared recording receipts
- [Analysis Runs](./analysis-runs.md) — deterministic range-based runs as the primary analysis workflow: run dialog, runs panel, provenance badge, CLI range flags
- [Investigation Table Trustworthiness](./investigation-table-trustworthiness.md) — declarative TableV1 provenance/display metadata, summary card, paginated TableWindow, auto-seek on row selection
- [Clickable 2D Overlays And Row Inspection](./investigation-clickable-overlays.md) — marker `source_row`, linked row selection, metadata-driven inspector, cross-span persistence
- [Plugin Actions](./investigation-action-requests.md) — plugin-declared buttons for the plugin, a dataset, a row, or a group, with a host-rendered parameter dialog
- [Viewer Tools And ImageJ Bridge](./viewer-tools-and-imagej.md) — host-owned histogram/colormap/measurement/annotation/scale-bar tools, shared LUTs, and the ImageJ Bridge plugin
- [Reusable Viewer Widget](./reusable-viewer-widget.md) — one shared central viewer component for the main window and popup host
- [Viewer Toolbar And Status Layout](./viewer-toolbar-and-status-layout.md) — consistent toolbar/display-strip/footer structure across the 2D and 3D viewers
- [Plugin Catalog And First Start](./plugin-catalog.md) — choosing and installing plugins, and what the GUI remembers between starts
- [Camera Plugins](./camera-plugins.md) — connecting further event cameras: raw or decoded streams, loss counts, camera-specific settings, and which settings belong to which camera
- [Plugin Authoring Guide](./plugin-authoring-guide.md) — ABI v7 single worker-owned instances, unified marker overlays/actions, DAG dependencies, binary datasets, `StreamMetadata`, and the optional control vtable
- [Host View Registry](./host-view-registry.md) — generic dataset/view descriptors, precedence rules, host-rendered tables, plots, and images
- [Dynamic Plugin Loading](./dynamic-plugins.md) — ABI v7 plugin directory layout, manifest expectations, single-instance ownership, and Plugin Manager workflow
- [Manifest-Driven Plugin Auto-Update](./plugin-auto-update.md) — `[update]` manifest configuration, platform release assets, mandatory `SHA256SUMS`, private GitHub repositories, safe GUI unload/reload, and `augur plugins` CLI flows
- [Output File Timestamps](./output-file-timestamps.md) — overwrite protection and automatic timestamp suffixes for recordings
- [In-App Help](./in-app-help.md) — the guides compiled into the application, `?` buttons, advice next to error messages, and plugin help (ADR 043)
- [Statistics Window](./statistics-window.md) — what the application says about recordings, preview, and drive, and where the values come from
- [Session Log and Crash Visibility](./session-log-and-crash-visibility.md) — append-only session log with a panic hook and a breadcrumb that detects unclean exits; the activity line identifies the active run (ADR 034)
- [UI Feedback Tickets](./ui-feedback-tickets.md) — `just dev-gui` development launcher that turns a click on any GUI element into a local ticket with its source line
