# Clickable 2D Overlays and Row Inspection

## Summary

Plugin marker overlays carry an optional `source_row = (dataset_id, row_id)`
that the host uses as the authoritative selection key on click. When a user
clicks a marker backed by a dataset row, the host selects that row, emphasizes
its contributing events across the 2D and 3D views, and auto-seeks to the row's
anchor timestamp. Every plugin uses the same row-selection pipeline.

The summary card uses declarative display metadata: a column flagged as
`headline` becomes its heading whenever a row is selected. A plugin can use
this for a result label, status, or explanation without host-specific UI.

## Plugin Contract

Additive fields on `FfiMarkerOverlayItem`:

- `source_dataset_id: FfiString` — optional (`FfiString::empty()` means "fall
  back"). The dataset whose row backs this marker.
- `source_row_id: FfiString` — optional. The row id within that dataset.

Bridged to `MarkerOverlayItem::source_row: Option<(String, String)>` in
`augur-core`. When both FFI strings are non-empty the pair is propagated;
otherwise the host falls back to `(overlay.dataset_id, marker.stable_id)` — so
plugins that have not opted in keep working.

## Host Behavior

- `pick_overlay_candidate` (`augur-gui/src/viewer_widget/canvas.rs`) prefers
  `marker.source_row` over the layer's dataset id when building the
  `StableRowKey`. Cross-dataset links are expressible without the marker
  layer and the source row needing to share a dataset id.
- Row selection flows through the shared path
  (`App::handle_viewer_output` → `set_single_selection` +
  `maybe_auto_seek_to_row`), so clicking a linked marker seeks the replay
  to its row's anchor timestamp and dims non-contributing events in the 3D
  cloud.
- Rows that carry `provenance` with `span_start_column`/`span_end_column` remain
  visible while scrubbing within their declared span, without a per-frame
  marker cache.

## Code References

| Path | Role |
| --- | --- |
| `augur-plugin-api/src/ffi.rs` | `FfiMarkerOverlayItem::{source_dataset_id, source_row_id}` |
| `augur-core/src/analysis.rs` | `MarkerOverlayItem::source_row` |
| `augur-runtime/src/lib.rs` | FFI → `MarkerOverlayItem::source_row` bridge in `add_marker_overlay` |
| `augur-gui/src/viewer_widget/canvas.rs` | `pick_overlay_candidate` precedence, regression test `overlay_picker_prefers_explicit_source_row_over_layer_dataset_id` |

## Related

- [Investigation Table Trustworthiness](./investigation-table-trustworthiness.md)
- [Investigation Workspace](./investigation-workspace.md)
- ADR 017: Declarative TableV1 Provenance and Display Metadata
