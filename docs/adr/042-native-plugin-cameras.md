# ADR 042: Plugin Cameras Match The Built-in Camera

- **Status:** Accepted
- **Date:** 2026-12-24

## Context

A camera plugin could deliver decoded events only. Compared with the built-in
EVK4 this left four gaps:

- Recordings were `.es` or `.dat`. The camera's own data was gone, and trigger
  edges were dropped without a word, because neither format stores them.
- A driver could not report packets it lost, so a recording with gaps looked
  complete.
- Settings were limited to biases, ROI, pixel mask, digital filters, and
  triggers. An exposure time or a readout rate had no place.
- The GUI listed drivers, not cameras, and carried the settings of one camera
  over to the next. Bias values mean something different on every model.

## Decision

1. **A camera declares its stream format** in
   `CameraSourceCapabilitiesV1::stream_format`, per device if needed. With
   `evt3`, the session fills host buffers through `read_packet`, and the host
   runs the same pipeline as for the EVK4: bytes go to `.raw` unchanged and a
   copy is decoded for the preview. `decoded` stays the default.
2. **A driver reports lost packets** through `loss`. The count appears in the
   GUI, in the output of `augur record`, and in the sidecar. A driver without a
   count returns `None`, and the sidecar field stays absent. It is never shown
   as zero.
3. **Trigger edges that a file cannot store are counted.** GUI and CLI say so
   before a recording starts and state the number afterwards.
4. **Cameras declare further settings** as switch, integer, or choice in
   `extra_parameters`. The host draws them, checks the values, and stores them in
   profiles, snapshots, and sidecars. It does not interpret them.
5. **Settings belong to a camera model.** Opening another model puts the current
   settings aside and loads that model's own, or its defaults. Display timing
   and buffer sizes stay. A pixel-scale calibration does not carry over.
6. **The plugin ABI version stays 7.** Only `PluginSourceVTable` grew. The host
   checks its size separately, so plugins without a camera keep loading as they
   are, and an older camera plugin is refused with a request to rebuild it.

The host opens a raw session for reading and control at the same time: reads run
on the stream thread, settings and monitoring on the control thread. Both take
turns on the session, so a settings change waits for one read of at most 50 ms.

## Alternatives

- **Raise the ABI version.** This would lock out every installed plugin for a
  change that concerns camera plugins only.
- **Accept the shorter table of older camera plugins.** The host would need a
  second code path and a guess about missing functions. The project keeps one
  layout (ADR 040), and no camera plugin has been released yet.
- **Let the plugin write the recording itself.** Header, sidecar, stall
  accounting, and overwrite protection would exist twice.
- **Add dedicated fields for exposure, readout rate, and so on.** Every camera
  would need a new host release.

## Consequences

- Camera plugins must be rebuilt. `CameraSourceCapabilitiesV1` and
  `CameraConfigurationSnapshotV1` have new fields, so code that lists all fields
  needs `..generic_unknown(width, height)` or `parameters`.
- A plugin built before this change drops `parameters` from a snapshot it sends
  back. The host then keeps the current values.
- Extra settings have no readback. The host knows that the plugin accepted them,
  not what the sensor uses.
- Raw recording covers EVT 3.0. Cameras with another wire format, such as
  iniVation's, still record decoded events without triggers.
- The per-model settings last until AugurRS is closed. Named profiles keep them
  permanently.
