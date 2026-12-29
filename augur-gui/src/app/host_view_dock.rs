use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use augur_plugin_api::{
    ActionScopePayload, HostActionScope, HostDatasetKind, HostViewKind, Series1dV1, SettingsSchema,
    TableColumnValues, TableDatasetV1,
};
use augur_runtime::{LiveHostDatasetSnapshot, LivePluginHostSnapshot};

use crate::{
    host_views::{
        export_image_to_path, export_table_csv_to_path, render_density2d_view,
        render_density_window_viewport, render_image2d_view, render_image_window_viewport,
        render_line_series_view, render_linked_table_view, render_scatter2d_view,
        render_scatter_window_viewport, render_series_window_viewport, render_summary_card,
        render_table_window_viewport, reset_provider_for_dataset, resolve_host_view_registry,
        rgb_image_note, DensityWindowViewportData, HostDatasetSnapshot, HostRegistryContribution,
        HostViewImageFormat, HostViewProviderKey, HostViewRenderState, HostViewUiActions,
        HostWindowFrameData, ImageDatasetRef, ImageWindowViewportData, LinkedTableViewOptions,
        ResolvedHostView, Scatter2dViewOptions, ScatterWindowViewportData,
        SeriesWindowViewportData, SummaryCardOptions, TableCellFormatOptions,
        TableWindowViewportData,
    },
    investigation::{filtered_row_indices, stable_row_id_value, StableRowKey},
    viewer_widget::{PluginPicture, PluginPictureChoice},
};

use super::*;

/// How long the last plugin picture stays while a new one is on its way.
const PLUGIN_PICTURE_GRACE: Duration = Duration::from_millis(1_000);

pub(super) type CachedHostDataset = Result<Option<HostDatasetSnapshot>, String>;

#[derive(Debug, Clone)]
pub(super) struct HostDatasetCacheEntry {
    /// Generation reported by the providing plugin; 0 means the provider
    /// does not maintain generation counters.
    pub(super) provider_generation: u64,
    /// Host-side cache/render key: the provider generation when nonzero,
    /// otherwise the refresh sequence of the analysis pass that produced the
    /// snapshot — so gen-less providers still refresh on new data instead of
    /// freezing on their first snapshot.
    pub(super) effective_generation: u64,
    pub(super) snapshot: CachedHostDataset,
}

/// Long-lived payload cells for popped-out host-view windows, keyed by view id.
///
/// Deferred viewports render *after* the parent frame that registered them, so
/// the cell a window writes its requests into must outlive that frame —
/// otherwise "close", "export", "freeze" and friends are dropped on the floor
/// (see [`publish_window_frame`]).
#[derive(Default)]
pub(super) struct HostViewWindowChannels {
    pub(super) table: HashMap<String, Arc<Mutex<TableWindowViewportData>>>,
    pub(super) density: HashMap<String, Arc<Mutex<DensityWindowViewportData>>>,
    pub(super) image: HashMap<String, Arc<Mutex<ImageWindowViewportData>>>,
    pub(super) scatter: HashMap<String, Arc<Mutex<ScatterWindowViewportData>>>,
    pub(super) series: HashMap<String, Arc<Mutex<SeriesWindowViewportData>>>,
}

impl HostViewWindowChannels {
    /// Drop cells for views that no longer exist or whose window was closed.
    pub(super) fn retain_open(&mut self, is_open: impl Fn(&str) -> bool) {
        self.table.retain(|id, _| is_open(id));
        self.density.retain(|id, _| is_open(id));
        self.image.retain(|id, _| is_open(id));
        self.scatter.retain(|id, _| is_open(id));
        self.series.retain(|id, _| is_open(id));
    }
}

/// Close out one pass of a deferred host-view window: record an OS close
/// request and wake the root viewport whenever the window left something for
/// the app to consume, since only the app services these requests and it may
/// otherwise sit idle (which is what made pop-out windows unclosable).
pub(super) fn finish_host_window_pass<T: HostWindowFrameData>(
    ctx: &egui::Context,
    shared: &Arc<Mutex<T>>,
) {
    let close_requested = ctx.input(|i| i.viewport().close_requested());
    let mut has_pending = close_requested;
    if let Ok(mut data) = shared.lock() {
        if close_requested {
            data.request_close();
        }
        has_pending |= data.has_pending_requests();
    }
    if has_pending {
        request_root_repaint(ctx);
    }
}

/// Largest dock height allowed for a window of this height.
pub(super) fn dock_max_height(screen_height: f32) -> f32 {
    (screen_height * DOCK_MAX_SCREEN_FRACTION).max(DOCK_MIN_HEIGHT)
}

/// Width granted to the scrollable dock tab strip, always leaving room for the
/// dock controls so a long tab list can neither hide them nor spill out of the
/// panel and over the side panels.
pub(super) fn dock_tab_strip_width(available_width: f32) -> f32 {
    (available_width - DOCK_CONTROLS_WIDTH).max(DOCK_MIN_TAB_STRIP_WIDTH)
}

/// Whether the dock should adopt the default tab set.
///
/// This may only happen once. Every analysis parameter change re-resolves the
/// host-view registry, so seeding on each refresh would resurrect the tabs the
/// user just closed.
pub(super) fn should_seed_default_dock_tabs(
    seeded: bool,
    tabs: &[String],
    active: Option<&str>,
) -> bool {
    !seeded && tabs.is_empty() && active.is_none()
}

/// Confine a panel's contents to the panel itself.
///
/// egui hands every panel a screen-wide clip rect, so anything that overflows
/// the panel keeps painting over its neighbours — a long dock tab strip would
/// draw straight across the analysis side panel.
pub(super) fn clip_to_panel(ui: &mut egui::Ui) {
    let clip = ui.clip_rect().intersect(ui.max_rect());
    ui.set_clip_rect(clip);
}

/// Publish this frame's payload into the view's long-lived cell, preserving any
/// request the window raised since the last parent frame, and hand back the
/// cell so the viewport callback can keep writing into it.
pub(super) fn publish_window_frame<T: HostWindowFrameData>(
    channels: &mut HashMap<String, Arc<Mutex<T>>>,
    view_id: &str,
    mut next: T,
) -> Arc<Mutex<T>> {
    if let Some(existing) = channels.get(view_id) {
        if let Ok(mut data) = existing.lock() {
            next.carry_pending_requests_from(&data);
            *data = next;
        }
        return Arc::clone(existing);
    }
    let cell = Arc::new(Mutex::new(next));
    channels.insert(view_id.to_owned(), Arc::clone(&cell));
    cell
}

/// Extract a table reference from a cached dataset entry.
/// Returns `Ok(Some(table))` if data is available, `Ok(None)` if absent, or
/// `Err(message)` if loading failed.
pub(super) fn cached_table(
    entry: Option<&HostDatasetCacheEntry>,
) -> Result<Option<&TableDatasetV1>, &str> {
    match entry {
        Some(HostDatasetCacheEntry {
            snapshot: Ok(Some(HostDatasetSnapshot::Table(table))),
            ..
        }) => Ok(Some(table.as_ref())),
        Some(HostDatasetCacheEntry {
            snapshot: Ok(None), ..
        })
        | None => Ok(None),
        Some(HostDatasetCacheEntry {
            snapshot: Err(err), ..
        }) => Err(err.as_str()),
        Some(HostDatasetCacheEntry {
            snapshot:
                Ok(Some(
                    HostDatasetSnapshot::Image2d(_)
                    | HostDatasetSnapshot::Series1d(_)
                    | HostDatasetSnapshot::RgbImage2d(_),
                )),
            ..
        }) => Err("cached dataset is not a table dataset"),
    }
}

pub(super) fn cached_image(
    entry: Option<&HostDatasetCacheEntry>,
) -> Result<Option<ImageDatasetRef<'_>>, &str> {
    match entry {
        Some(HostDatasetCacheEntry {
            snapshot: Ok(Some(HostDatasetSnapshot::Image2d(image))),
            ..
        }) => Ok(Some(ImageDatasetRef::Scalar(image))),
        Some(HostDatasetCacheEntry {
            snapshot: Ok(Some(HostDatasetSnapshot::RgbImage2d(image))),
            ..
        }) => Ok(Some(ImageDatasetRef::Rgb(image))),
        Some(HostDatasetCacheEntry {
            snapshot: Ok(None), ..
        })
        | None => Ok(None),
        Some(HostDatasetCacheEntry {
            snapshot: Err(err), ..
        }) => Err(err.as_str()),
        Some(HostDatasetCacheEntry {
            snapshot: Ok(Some(HostDatasetSnapshot::Table(_) | HostDatasetSnapshot::Series1d(_))),
            ..
        }) => Err("cached dataset is not an image dataset"),
    }
}

pub(super) fn cached_series(
    entry: Option<&HostDatasetCacheEntry>,
) -> Result<Option<&Series1dV1>, &str> {
    match entry {
        Some(HostDatasetCacheEntry {
            snapshot: Ok(Some(HostDatasetSnapshot::Series1d(series))),
            ..
        }) => Ok(Some(series.as_ref())),
        Some(HostDatasetCacheEntry {
            snapshot: Ok(None), ..
        })
        | None => Ok(None),
        Some(HostDatasetCacheEntry {
            snapshot: Err(err), ..
        }) => Err(err.as_str()),
        Some(HostDatasetCacheEntry {
            snapshot:
                Ok(Some(
                    HostDatasetSnapshot::Table(_)
                    | HostDatasetSnapshot::Image2d(_)
                    | HostDatasetSnapshot::RgbImage2d(_),
                )),
            ..
        }) => Err("cached dataset is not a line-series dataset"),
    }
}

/// Short uppercase tag for a host view kind ("TABLE", "DENSITY", etc.).
/// Used by the dock tab strip to telegraph the rendering kind without
/// reading the title.
pub(super) fn host_view_kind_tag(kind: &augur_plugin_api::HostViewKind) -> &'static str {
    use augur_plugin_api::HostViewKind;
    match kind {
        HostViewKind::CompactTable => "compact",
        HostViewKind::TableWindow => "table",
        HostViewKind::Density2dFromTable { .. } => "density",
        HostViewKind::Scatter2dFromTable { .. } => "scatter 2d",
        HostViewKind::Scatter3dFromTable { .. } => "scatter 3d",
        HostViewKind::ImageWindow => "image",
        HostViewKind::LineSeriesWindow => "line",
    }
}

pub(super) fn host_view_kind_is_dockable(kind: &augur_plugin_api::HostViewKind) -> bool {
    use augur_plugin_api::HostViewKind;
    !matches!(
        kind,
        HostViewKind::CompactTable | HostViewKind::Scatter3dFromTable { .. }
    )
}

/// One host-view chip, added straight to `ui`.
///
/// Straight to `ui` on purpose — do NOT wrap the button in `ui.push_id` or any
/// other scope. A scope closes with `advance_cursor_after_rect`, which moves
/// the cursor without consulting the wrapping layout, so chips inside a scope
/// never move down to the next line and the row keeps growing to the right.
/// The analysis panel's scroll area has horizontal scrolling off with
/// `auto_shrink[0] = false`, so it expands to that width; `Panel::right` then
/// clamps its own rect to `max_size` by moving its left edge right, hands the
/// freed space to the central panel, and the viewer — drawn after the panels —
/// paints over the panel's left edge. A plugin with three long view titles
/// can lose about a third of its controls that way.
pub(super) fn host_view_chip(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    palette: &crate::theme::Palette,
) -> egui::Response {
    let text = egui::RichText::new(label).monospace().size(11.0);
    if active {
        ui.add(
            egui::Button::new(text.color(palette.ink))
                .fill(palette.accent_weak)
                .stroke(egui::Stroke::new(1.0, palette.ink)),
        )
    } else {
        ui.add(
            egui::Button::new(text)
                .fill(palette.bg_1)
                .stroke(egui::Stroke::new(1.0, palette.line)),
        )
    }
}

pub(super) fn short_host_view_chip_title(title: &str) -> String {
    const MAX_CHARS: usize = 22;
    let compact = title.trim().replace(" Table", "").replace(" 3D", "");
    if compact.chars().count() <= MAX_CHARS {
        return compact;
    }
    let mut truncated: String = compact.chars().take(MAX_CHARS.saturating_sub(3)).collect();
    truncated.push_str("...");
    truncated
}

/// Map a host view kind to a phosphor glyph used in plugin "view chips".
pub(super) fn host_view_kind_icon(kind: &augur_plugin_api::HostViewKind) -> &'static str {
    use augur_plugin_api::HostViewKind;
    use egui_phosphor::regular as ph;
    match kind {
        HostViewKind::CompactTable | HostViewKind::TableWindow => ph::TABLE,
        HostViewKind::Density2dFromTable { .. } => ph::IMAGE_SQUARE,
        HostViewKind::Scatter2dFromTable { .. } | HostViewKind::Scatter3dFromTable { .. } => {
            ph::CHART_SCATTER
        }
        HostViewKind::ImageWindow => ph::IMAGE,
        HostViewKind::LineSeriesWindow => ph::CHART_LINE,
    }
}

/// True when two worker snapshot sets describe the same host-view
/// registries (providers, descriptors, warnings) — dataset payloads are
/// deliberately ignored, they invalidate through generations instead.
pub(super) fn live_snapshot_registries_equal(
    previous: &[LivePluginHostSnapshot],
    next: &[LivePluginHostSnapshot],
) -> bool {
    previous.len() == next.len()
        && previous.iter().zip(next.iter()).all(|(left, right)| {
            left.index == right.index
                && left.name == right.name
                && left.registry == right.registry
                && left.warning == right.warning
        })
}

/// Compares only dataset identity and generation. The worker derives a
/// content hash for providers that expose no counter, so equal generations
/// mean equal payloads and the GUI can keep its decoded cache.
pub(super) fn live_snapshot_generations_equal(
    previous: &[LivePluginHostSnapshot],
    next: &[LivePluginHostSnapshot],
) -> bool {
    previous.len() == next.len()
        && previous.iter().zip(next.iter()).all(|(left, right)| {
            left.datasets.len() == right.datasets.len()
                && left
                    .datasets
                    .iter()
                    .zip(right.datasets.iter())
                    .all(|(left, right)| left.id == right.id && left.generation == right.generation)
        })
}

pub(super) fn is_newer_host_snapshot_sequence(current: u64, incoming: u64) -> bool {
    incoming > current
}

pub(super) fn seed_default_params(schema: &SettingsSchema) -> serde_json::Value {
    use augur_plugin_api::SettingKind;

    let mut map = serde_json::Map::new();
    for section in &schema.sections {
        for item in &section.items {
            let default = match &item.kind {
                SettingKind::Bool { default } => serde_json::json!(*default),
                SettingKind::F64Slider { default, .. } | SettingKind::F64Drag { default, .. } => {
                    serde_json::json!(*default)
                }
                SettingKind::I64Slider { default, .. } | SettingKind::I64Drag { default, .. } => {
                    serde_json::json!(*default)
                }
                SettingKind::Enum { default, .. } => serde_json::json!(*default as u64),
                SettingKind::Text { default } | SettingKind::Path { default, .. } => {
                    serde_json::json!(default.clone())
                }
                // Buttons are momentary triggers, not persisted state.
                SettingKind::Button { .. } => continue,
            };
            map.insert(item.key.clone(), default);
        }
    }
    serde_json::Value::Object(map)
}

pub(super) fn render_action_modal_schema(
    ui: &mut egui::Ui,
    schema: &SettingsSchema,
    params: &mut serde_json::Value,
) {
    use augur_plugin_api::SettingKind;
    use serde_json::json;

    let object = match params.as_object_mut() {
        Some(object) => object,
        None => {
            *params = serde_json::Value::Object(serde_json::Map::new());
            params.as_object_mut().unwrap()
        }
    };

    for section in &schema.sections {
        egui::CollapsingHeader::new(&section.label)
            .default_open(section.default_open)
            .show(ui, |ui| {
                if let Some(description) = &section.description {
                    ui.weak(description);
                }
                for item in &section.items {
                    match &item.kind {
                        SettingKind::Bool { default } => {
                            let mut value = object
                                .get(&item.key)
                                .and_then(|v| v.as_bool())
                                .unwrap_or(*default);
                            if ui.checkbox(&mut value, &item.label).changed() {
                                object.insert(item.key.clone(), json!(value));
                            }
                        }
                        SettingKind::F64Slider {
                            min,
                            max,
                            default,
                            suffix,
                        } => {
                            let mut value = object
                                .get(&item.key)
                                .and_then(|v| v.as_f64())
                                .unwrap_or(*default);
                            let mut slider =
                                egui::Slider::new(&mut value, *min..=*max).text(&item.label);
                            if let Some(suffix) = suffix {
                                slider = slider.suffix(suffix);
                            }
                            if ui.add(slider).changed() {
                                object.insert(item.key.clone(), json!(value));
                            }
                        }
                        SettingKind::I64Slider {
                            min,
                            max,
                            default,
                            suffix,
                        } => {
                            let mut value = object
                                .get(&item.key)
                                .and_then(|v| v.as_i64())
                                .unwrap_or(*default);
                            let mut slider =
                                egui::Slider::new(&mut value, *min..=*max).text(&item.label);
                            if let Some(suffix) = suffix {
                                slider = slider.suffix(suffix);
                            }
                            if ui.add(slider).changed() {
                                object.insert(item.key.clone(), json!(value));
                            }
                        }
                        SettingKind::F64Drag {
                            min,
                            max,
                            speed,
                            default,
                        } => {
                            let mut value = object
                                .get(&item.key)
                                .and_then(|v| v.as_f64())
                                .unwrap_or(*default);
                            let old = value;
                            ui.horizontal(|ui| {
                                ui.label(&item.label);
                                ui.add(
                                    egui::DragValue::new(&mut value)
                                        .range(*min..=*max)
                                        .speed(*speed),
                                );
                            });
                            if value != old {
                                object.insert(item.key.clone(), json!(value));
                            }
                        }
                        SettingKind::I64Drag { min, max, default } => {
                            let mut value = object
                                .get(&item.key)
                                .and_then(|v| v.as_i64())
                                .unwrap_or(*default);
                            let old = value;
                            ui.horizontal(|ui| {
                                ui.label(&item.label);
                                ui.add(egui::DragValue::new(&mut value).range(*min..=*max));
                            });
                            if value != old {
                                object.insert(item.key.clone(), json!(value));
                            }
                        }
                        SettingKind::Enum { variants, default } => {
                            let mut value = object
                                .get(&item.key)
                                .and_then(|v| v.as_u64())
                                .and_then(|v| usize::try_from(v).ok())
                                .unwrap_or(*default);
                            let old = value;
                            ui.horizontal_wrapped(|ui| {
                                ui.label(&item.label);
                                for (index, variant) in variants.iter().enumerate() {
                                    ui.radio_value(&mut value, index, variant);
                                }
                            });
                            if value != old {
                                object.insert(item.key.clone(), json!(value as u64));
                            }
                        }
                        SettingKind::Text { default } => {
                            let mut value = object
                                .get(&item.key)
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_else(|| default.clone());
                            let changed = ui
                                .horizontal(|ui| {
                                    ui.label(&item.label);
                                    ui.text_edit_singleline(&mut value).changed()
                                })
                                .inner;
                            if changed {
                                object.insert(item.key.clone(), json!(value));
                            }
                        }
                        SettingKind::Path { dialog, default } => {
                            let value = object
                                .get(&item.key)
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_else(|| default.clone());
                            ui.horizontal(|ui| {
                                ui.label(&item.label);
                                let shown = if value.is_empty() {
                                    "(not set)"
                                } else {
                                    &value
                                };
                                ui.label(egui::RichText::new(shown).monospace().small());
                                if ui.button("Browse…").clicked() {
                                    let file_dialog = rfd::FileDialog::new();
                                    let selection = match dialog {
                                        augur_plugin_api::PathDialogKind::OpenFile => {
                                            file_dialog.pick_file()
                                        }
                                        augur_plugin_api::PathDialogKind::SaveFile => {
                                            file_dialog.save_file()
                                        }
                                        augur_plugin_api::PathDialogKind::Directory => {
                                            file_dialog.pick_folder()
                                        }
                                    };
                                    if let Some(path) = selection {
                                        object.insert(
                                            item.key.clone(),
                                            json!(path.display().to_string()),
                                        );
                                    }
                                }
                            });
                        }
                        // Momentary triggers make no sense as captured
                        // parameters of a modal; skip them.
                        SettingKind::Button { .. } => {}
                    }
                }
            });
    }
}

impl CameraApp {
    pub(super) fn mark_host_view_datasets_stale(&mut self) {
        for state in self.host_view_render_state.values_mut() {
            state.mark_dirty();
        }
    }

    pub(super) fn clear_host_view_dataset_cache(&mut self) {
        self.host_view_dataset_cache.clear();
        self.mark_host_view_datasets_stale();
    }

    pub(super) fn refresh_host_view_registry_if_dirty(&mut self) {
        if !self.host_view_registry_dirty {
            return;
        }
        self.refresh_host_view_registry();
    }

    pub(super) fn refresh_host_view_registry(&mut self) {
        self.host_view_registry_dirty = false;
        let mut contributions = Vec::new();
        let mut warnings = Vec::new();

        for snapshot in &self.live_host_snapshots {
            if let Some(registry) = snapshot.registry.clone() {
                contributions.push(HostRegistryContribution {
                    provider: HostViewProviderKey::Runtime(snapshot.index),
                    provider_name: snapshot.name.clone(),
                    registry,
                });
            }
            if let Some(warning) = &snapshot.warning {
                warnings.push(warning.clone());
            }
        }

        let resolved = resolve_host_view_registry(contributions);
        warnings.extend(resolved.warnings().iter().cloned());
        if warnings != self.host_view_resolution_warnings {
            for warning in &warnings {
                eprintln!("host view registry warning: {warning}");
                self.toast_queue
                    .push(warning.clone(), crate::toast::ToastTone::Warn);
            }
            self.host_view_resolution_warnings = warnings;
        }

        self.host_view_window_open
            .retain(|view_id, _| resolved.view(view_id).is_some());
        self.host_view_render_state
            .retain(|view_id, _| resolved.view(view_id).is_some());
        self.host_view_dataset_cache
            .retain(|dataset_id, _| resolved.dataset(dataset_id).is_some());
        self.host_view_registry = resolved;
        self.ensure_default_dock_tabs();
    }

    /// Seed the dock with the first few window views the very first time a
    /// registry with dockable views appears. This must happen **once**: every
    /// analysis parameter change re-resolves the registry, and re-seeding there
    /// would resurrect tabs the user deliberately closed.
    pub(super) fn ensure_default_dock_tabs(&mut self) {
        if !should_seed_default_dock_tabs(
            self.dock_defaults_seeded,
            &self.dock_tabs,
            self.dock_active.as_deref(),
        ) {
            self.dock_defaults_seeded = true;
            return;
        }
        let default_tabs: Vec<String> = self
            .host_view_registry
            .window_views()
            .filter(|view| host_view_kind_is_dockable(&view.descriptor.kind))
            .take(3)
            .map(|view| view.descriptor.id.clone())
            .collect();
        if default_tabs.is_empty() {
            // No dockable views yet (plugins still loading) — try again on the
            // next refresh rather than burning the one-shot seed.
            return;
        }
        self.dock_tabs = default_tabs;
        self.dock_active = self.dock_tabs.first().cloned();
        self.dock_open = true;
        self.dock_defaults_seeded = true;
    }

    pub(super) fn load_host_view_dataset_snapshot(&self, dataset_id: &str) -> CachedHostDataset {
        let Some(dataset) = self.host_view_registry.dataset(dataset_id) else {
            return Err(format!("unknown host dataset {dataset_id}"));
        };

        match dataset.provider {
            HostViewProviderKey::Runtime(index) => {
                let Some(snapshot) = self.live_host_dataset_snapshot(index, dataset_id) else {
                    return Err(format!(
                        "runtime provider index {index} has no dataset {dataset_id}"
                    ));
                };
                // Live datasets arrive pre-decoded on the worker thread;
                // consuming them here is an Arc clone, not a parse round-trip.
                match &snapshot.payload {
                    Some(Ok(payload)) => Ok(Some(payload.clone())),
                    Some(Err(err)) => Err(err.clone()),
                    None => Ok(None),
                }
            }
        }
    }

    pub(super) fn live_host_dataset_snapshot(
        &self,
        provider_index: usize,
        dataset_id: &str,
    ) -> Option<&LiveHostDatasetSnapshot> {
        self.live_host_snapshots
            .iter()
            .find(|snapshot| snapshot.index == provider_index)
            .and_then(|snapshot| {
                snapshot
                    .datasets
                    .iter()
                    .find(|dataset| dataset.id == dataset_id)
            })
    }

    pub(super) fn current_host_view_dataset_generation(
        &self,
        dataset_id: &str,
    ) -> Result<u64, String> {
        let Some(dataset) = self.host_view_registry.dataset(dataset_id) else {
            return Err(format!("unknown host dataset {dataset_id}"));
        };

        match dataset.provider {
            HostViewProviderKey::Runtime(index) => self
                .live_host_dataset_snapshot(index, dataset_id)
                .map(|snapshot| snapshot.generation)
                .ok_or_else(|| {
                    format!("runtime provider index {index} has no dataset {dataset_id}")
                }),
        }
    }

    pub(super) fn host_view_dataset_frozen(&self, dataset_id: &str) -> bool {
        self.host_views_frozen_all || self.host_view_frozen_datasets.contains(dataset_id)
    }

    pub(super) fn toggle_host_view_dataset_frozen(&mut self, dataset_id: &str) {
        if !self.host_view_frozen_datasets.remove(dataset_id) {
            self.host_view_frozen_datasets.insert(dataset_id.to_owned());
        }
    }

    pub(super) fn ensure_host_view_dataset_cached(&mut self, dataset_id: &str) {
        // A frozen dataset keeps its pinned snapshot (views, tables, and CSV
        // export all read this cache). A frozen dataset that was never
        // loaded still loads once so a freshly opened view shows data.
        if self.host_view_dataset_frozen(dataset_id)
            && self.host_view_dataset_cache.contains_key(dataset_id)
        {
            return;
        }
        let refresh_seq = self.host_dataset_refresh_seq;
        let provider_generation = match self.current_host_view_dataset_generation(dataset_id) {
            Ok(generation) => generation,
            Err(err) => {
                self.host_view_dataset_cache.insert(
                    dataset_id.to_owned(),
                    HostDatasetCacheEntry {
                        provider_generation: 0,
                        effective_generation: refresh_seq,
                        snapshot: Err(err),
                    },
                );
                return;
            }
        };

        let fresh = self
            .host_view_dataset_cache
            .get(dataset_id)
            .is_some_and(|entry| {
                if provider_generation != 0 {
                    entry.provider_generation == provider_generation
                } else {
                    // No provider counter: reload once per analysis pass.
                    entry.effective_generation == refresh_seq
                }
            });
        if fresh {
            return;
        }
        self.host_view_dataset_cache.insert(
            dataset_id.to_owned(),
            HostDatasetCacheEntry {
                provider_generation,
                effective_generation: if provider_generation != 0 {
                    provider_generation
                } else {
                    refresh_seq
                },
                snapshot: self.load_host_view_dataset_snapshot(dataset_id),
            },
        );
    }

    /// Collects the pictures plugins offer for the main preview and uploads the
    /// chosen one.
    pub(super) fn update_plugin_pictures(&mut self, ctx: &egui::Context) {
        let chosen = self.with_active_viewer(|viewer| viewer.plugin_picture.clone());
        let choices: Vec<PluginPictureChoice> = self
            .host_view_registry
            .preview_views()
            .map(|view| PluginPictureChoice {
                view_id: view.descriptor.id.clone(),
                title: view.descriptor.title.clone(),
                plugin: view.provider_name.clone(),
            })
            .collect();
        let picture = chosen
            .as_deref()
            .map(|view_id| self.render_plugin_picture(ctx, view_id));
        let problem = match picture {
            None => {
                self.plugin_pictures = PluginPictures {
                    choices,
                    ..PluginPictures::default()
                };
                self.plugin_picture_missing_since = None;
                return;
            }
            Some(Ok(picture)) => {
                self.plugin_pictures = PluginPictures {
                    choices,
                    shown: Some(picture),
                    problem: None,
                };
                self.plugin_picture_missing_since = None;
                return;
            }
            Some(Err(problem)) => problem,
        };

        // Every settings change clears the plugin results until the next pass.
        // Falling back at once would flash the host's image each time.
        let since = *self
            .plugin_picture_missing_since
            .get_or_insert_with(Instant::now);
        let keeps_last = self
            .plugin_pictures
            .shown
            .as_ref()
            .is_some_and(|picture| Some(picture.view_id.as_str()) == chosen.as_deref())
            && since.elapsed() < PLUGIN_PICTURE_GRACE;
        if keeps_last {
            ctx.request_repaint_after(PLUGIN_PICTURE_GRACE);
            return;
        }
        self.plugin_pictures = PluginPictures {
            choices,
            shown: None,
            problem: Some(problem),
        };
    }

    fn render_plugin_picture(
        &mut self,
        ctx: &egui::Context,
        view_id: &str,
    ) -> Result<PluginPicture, String> {
        let dataset_id = self
            .host_view_registry
            .preview_views()
            .find(|view| view.descriptor.id == view_id)
            .map(|view| view.descriptor.dataset_id.clone())
            .ok_or("The plugin that draws this image is off.")?;
        self.ensure_host_view_dataset_cached(&dataset_id);
        let entry = self.host_view_dataset_cache.get(&dataset_id);
        let generation = entry.map_or(0, |entry| entry.effective_generation);
        let Some(image @ ImageDatasetRef::Rgb(rgb)) = cached_image(entry)? else {
            return Err("The plugin has not sent an image yet.".into());
        };
        let state = self
            .host_view_render_state
            .entry(view_id.to_owned())
            .or_default()
            .image_state();
        state.render_if_needed(ctx, Some(image), generation)?;
        let texture = state
            .texture()
            .cloned()
            .ok_or("The image could not be uploaded.")?;
        Ok(PluginPicture {
            view_id: view_id.to_owned(),
            texture,
            size: rgb.size(),
            time_span_us: rgb.time_span_us,
        })
    }

    pub(super) fn export_host_view_csv(&mut self, view: &ResolvedHostView) {
        let Some(dataset) = self
            .host_view_registry
            .dataset(&view.descriptor.dataset_id)
            .cloned()
        else {
            self.last_error = Some(format!(
                "dataset {} is no longer available",
                view.descriptor.dataset_id
            ));
            return;
        };
        let HostDatasetKind::TableV1(schema) = &dataset.descriptor.kind else {
            self.last_error = Some(format!(
                "{} is not a tabular dataset and cannot be exported as CSV",
                dataset.descriptor.title
            ));
            return;
        };

        self.ensure_host_view_dataset_cached(&view.descriptor.dataset_id);
        let table = match cached_table(
            self.host_view_dataset_cache
                .get(&view.descriptor.dataset_id),
        ) {
            Ok(Some(table)) => table,
            Ok(None) => {
                self.last_error = Some("no dataset is available to export".into());
                return;
            }
            Err(err) => {
                self.last_error = Some(err.to_owned());
                return;
            }
        };

        let default_name = format!("{}.csv", sanitize_file_stem(&view.descriptor.title));
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .add_filter("CSV", &["csv"])
            .save_file()
        else {
            return;
        };

        match export_table_csv_to_path(&path, schema, table) {
            Ok(()) => self.last_error = None,
            Err(err) => self.last_error = Some(err),
        }
    }

    pub(super) fn export_host_view_image(
        &mut self,
        view: &ResolvedHostView,
        format: HostViewImageFormat,
    ) {
        let image = match self.host_view_render_state.get(&view.descriptor.id) {
            Some(HostViewRenderState::Density2d(state)) => state.image(),
            Some(HostViewRenderState::Image2d(state)) => state.image(),
            _ => None,
        };
        let Some(image) = image else {
            self.last_error = Some("no host view image is available to export".into());
            return;
        };

        let default_name = format!(
            "{}.{}",
            sanitize_file_stem(&view.descriptor.title),
            format.extension()
        );
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .add_filter("PNG", &["png"])
            .add_filter("TIFF", &["tif", "tiff"])
            .save_file()
        else {
            return;
        };

        match export_image_to_path(&path, image) {
            Ok(()) => self.last_error = None,
            Err(err) => self.last_error = Some(err),
        }
    }

    pub(super) fn clear_host_view_provider(&mut self, dataset_id: &str) {
        let Some(dataset) = self.host_view_registry.dataset(dataset_id).cloned() else {
            return;
        };

        reset_provider_for_dataset(&dataset, |index| {
            self.reset_plugin(index);
        });
    }

    /// Resolve the concrete [`ActionScopePayload`] for a declared scope
    /// against the currently selected rows. Returns `None` if the selection
    /// does not satisfy the scope (button should be disabled).
    pub(super) fn resolve_action_scope_payload(
        &self,
        scope: &HostActionScope,
    ) -> Option<ActionScopePayload> {
        let selected: Vec<StableRowKey> = self.with_active_viewer(|viewer| {
            viewer.investigation.selected_rows.iter().cloned().collect()
        });
        match scope {
            HostActionScope::Plugin => Some(ActionScopePayload::Plugin),
            HostActionScope::Dataset { dataset_id } => Some(ActionScopePayload::Dataset {
                dataset_id: dataset_id.clone(),
            }),
            HostActionScope::Row { dataset_id } => {
                let matches: Vec<_> = selected
                    .iter()
                    .filter(|key| key.dataset_id == *dataset_id)
                    .collect();
                if matches.len() == 1 {
                    Some(ActionScopePayload::Row {
                        dataset_id: dataset_id.clone(),
                        row_id: matches[0].row_id.clone(),
                    })
                } else {
                    None
                }
            }
            HostActionScope::Group {
                dataset_id,
                group_column,
            } => {
                let matches: Vec<_> = selected
                    .iter()
                    .filter(|key| key.dataset_id == *dataset_id)
                    .collect();
                if matches.is_empty() {
                    return None;
                }
                let resolved = self.host_view_registry.dataset(dataset_id)?;
                let schema = resolved.descriptor.kind.table_schema()?;
                let row_id_column = schema.row_id_column.as_deref()?;
                let entry = self.host_view_dataset_cache.get(dataset_id)?;
                let table = cached_table(Some(entry)).ok()??;
                let id_col = table.column(row_id_column)?;
                let group_col = table.column(group_column)?;
                let mut group_value: Option<String> = None;
                let mut row_ids = Vec::with_capacity(matches.len());
                for key in &matches {
                    let mut found_row: Option<usize> = None;
                    for row in 0..table.row_count() {
                        if stable_row_id_value(&id_col.values, row).as_deref()
                            == Some(key.row_id.as_str())
                        {
                            found_row = Some(row);
                            break;
                        }
                    }
                    let row = found_row?;
                    let value = match &group_col.values {
                        TableColumnValues::U64(v) => v.get(row)?.to_string(),
                        TableColumnValues::I64(v) => v.get(row)?.to_string(),
                        TableColumnValues::F64(v) => v.get(row)?.to_string(),
                        TableColumnValues::String(v) => v.get(row)?.clone(),
                        TableColumnValues::Bool(v) => v.get(row)?.to_string(),
                    };
                    match &group_value {
                        Some(existing) if existing != &value => return None,
                        Some(_) => {}
                        None => group_value = Some(value),
                    }
                    row_ids.push(key.row_id.clone());
                }
                group_value.map(|value| ActionScopePayload::Group {
                    dataset_id: dataset_id.clone(),
                    group_column: group_column.clone(),
                    group_value: value,
                    row_ids,
                })
            }
        }
    }

    pub(super) fn open_action_modal(
        &mut self,
        plugin_index: usize,
        action_id: &str,
        title: &str,
        scope: ActionScopePayload,
        schema: Option<SettingsSchema>,
    ) {
        let params = schema
            .as_ref()
            .map(seed_default_params)
            .unwrap_or(serde_json::Value::Null);
        self.action_modal = Some(ActionModalState {
            plugin_index,
            action_id: action_id.to_owned(),
            title: title.to_owned(),
            scope,
            schema,
            params,
        });
    }

    pub(super) fn render_action_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.action_modal.as_ref().cloned() else {
            return;
        };
        let mut open = true;
        let mut apply = false;
        let mut cancel = false;
        let mut updated_params = modal.params.clone();
        crate::theme::window(ctx, &modal.title)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label("Configure this action, then Apply to run it.");
                ui.separator();
                if let Some(schema) = &modal.schema {
                    render_action_modal_schema(ui, schema, &mut updated_params);
                } else {
                    ui.label("No parameters — the plugin will use defaults.");
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if let Some(modal) = self.action_modal.as_mut() {
            modal.params = updated_params;
        }
        if apply {
            if let Some(modal) = self.action_modal.take() {
                self.invoke_plugin_action(
                    modal.plugin_index,
                    modal.action_id,
                    modal.scope,
                    modal.params,
                );
            }
        } else if cancel || !open {
            self.action_modal = None;
        }
    }

    pub(super) fn handle_host_view_actions(
        &mut self,
        view: &ResolvedHostView,
        actions: HostViewUiActions,
    ) {
        if actions.clear_requested {
            self.clear_host_view_provider(&view.descriptor.dataset_id);
        }
        if actions.export_csv {
            self.export_host_view_csv(view);
        }
        if let Some(format) = actions.export_image {
            self.export_host_view_image(view, format);
        }
    }

    pub(super) fn render_host_view_content(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        view: &ResolvedHostView,
    ) {
        let Some(dataset) = self
            .host_view_registry
            .dataset(&view.descriptor.dataset_id)
            .cloned()
        else {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Dataset {} is unavailable.", view.descriptor.dataset_id),
            );
            return;
        };

        self.ensure_host_view_dataset_cached(&view.descriptor.dataset_id);
        let cache_entry = self
            .host_view_dataset_cache
            .get(&view.descriptor.dataset_id);
        let dataset_generation = cache_entry
            .map(|entry| entry.effective_generation)
            .unwrap_or(0);

        match (&view.descriptor.kind, &dataset.descriptor.kind) {
            (HostViewKind::CompactTable, HostDatasetKind::TableV1(schema)) => {
                let selected_row = self
                    .with_active_viewer(|viewer| viewer.investigation.primary_selection().cloned());
                let replay_origin_us = self
                    .replay_file_info
                    .as_ref()
                    .map(|info| info.first_timestamp_us);
                let output = match cached_table(cache_entry) {
                    Ok(table) => render_summary_card(
                        ui,
                        schema,
                        table,
                        &dataset.descriptor.empty_message,
                        SummaryCardOptions {
                            dataset_id: &view.descriptor.dataset_id,
                            generation: dataset_generation,
                            selected_row: selected_row.as_ref(),
                            format: TableCellFormatOptions { replay_origin_us },
                            allow_export: true,
                        },
                    ),
                    Err(err) => {
                        ui.colored_label(ui.visuals().error_fg_color, err);
                        Default::default()
                    }
                };
                if output.open_full_table {
                    if let Some(table_view_id) = self
                        .host_view_registry
                        .window_views()
                        .find(|v| {
                            v.descriptor.dataset_id == view.descriptor.dataset_id
                                && matches!(v.descriptor.kind, HostViewKind::TableWindow)
                        })
                        .map(|v| v.descriptor.id.clone())
                    {
                        self.host_view_window_open.insert(table_view_id, true);
                    }
                }
                self.handle_host_view_actions(view, output.actions);
            }
            (HostViewKind::TableWindow, HostDatasetKind::TableV1(schema)) => {
                let table_state = self.with_active_viewer(|viewer| {
                    viewer
                        .investigation
                        .table_views
                        .get(&view.descriptor.dataset_id)
                        .cloned()
                        .unwrap_or_default()
                });
                let selected_row = self
                    .with_active_viewer(|viewer| viewer.investigation.primary_selection().cloned());
                let hovered_row =
                    self.with_active_viewer(|viewer| viewer.investigation.hovered_row.clone());
                let output = match cached_table(cache_entry) {
                    Ok(table) => {
                        let filtered_rows = table
                            .map(|table| {
                                self.with_active_viewer(|viewer| {
                                    filtered_row_indices(
                                        &viewer.investigation,
                                        &view.descriptor.dataset_id,
                                        schema,
                                        table,
                                    )
                                })
                            })
                            .unwrap_or_default();
                        render_linked_table_view(
                            ui,
                            schema,
                            table,
                            &table_state,
                            &dataset.descriptor.empty_message,
                            LinkedTableViewOptions {
                                dataset_id: &view.descriptor.dataset_id,
                                generation: dataset_generation,
                                rows: &filtered_rows,
                                selected_row: selected_row.as_ref(),
                                hovered_row: hovered_row.as_ref(),
                                allow_export: true,
                                allow_clear: false,
                                format: TableCellFormatOptions {
                                    replay_origin_us: self
                                        .replay_file_info
                                        .as_ref()
                                        .map(|info| info.first_timestamp_us),
                                },
                            },
                        )
                    }
                    Err(err) => {
                        ui.colored_label(ui.visuals().error_fg_color, err);
                        Default::default()
                    }
                };
                if let Some(selected_row) = output.selected_row {
                    self.with_active_viewer_mut(|viewer| {
                        viewer
                            .investigation
                            .set_single_selection(selected_row.clone());
                    });
                    self.maybe_auto_seek_to_row(&selected_row);
                }
                if let Some(sort_column) = output.sort_column {
                    self.with_active_viewer_mut(|viewer| {
                        viewer
                            .investigation
                            .table_view_state_mut(&view.descriptor.dataset_id)
                            .toggle_sort(&sort_column);
                    });
                }
                if let Some(page_size) = output.page_size {
                    self.with_active_viewer_mut(|viewer| {
                        let state = viewer
                            .investigation
                            .table_view_state_mut(&view.descriptor.dataset_id);
                        state.page_size = page_size;
                        state.page_index = 0;
                    });
                }
                if let Some(page_index) = output.page_index {
                    self.with_active_viewer_mut(|viewer| {
                        viewer
                            .investigation
                            .table_view_state_mut(&view.descriptor.dataset_id)
                            .page_index = page_index;
                    });
                }
                self.handle_host_view_actions(view, output.actions);
            }
            (
                HostViewKind::Density2dFromTable { x_column, y_column },
                HostDatasetKind::TableV1(schema),
            ) => {
                let actions = {
                    let state = self
                        .host_view_render_state
                        .entry(view.descriptor.id.clone())
                        .or_default()
                        .density_state();
                    let table = match cached_table(cache_entry) {
                        Ok(table) => table,
                        Err(err) => {
                            ui.colored_label(ui.visuals().error_fg_color, err);
                            return;
                        }
                    };

                    if let Err(err) = state.render_if_needed(
                        ctx,
                        schema,
                        table,
                        dataset_generation,
                        x_column,
                        y_column,
                    ) {
                        ui.colored_label(ui.visuals().error_fg_color, err);
                        return;
                    }

                    render_density2d_view(
                        ui,
                        &view.descriptor.id,
                        state,
                        table,
                        &dataset.descriptor.empty_message,
                        true,
                    )
                };
                self.handle_host_view_actions(view, actions);
            }
            (
                HostViewKind::Scatter2dFromTable { x_column, y_column },
                HostDatasetKind::TableV1(schema),
            ) => {
                let actions = match cached_table(cache_entry) {
                    Ok(table) => render_scatter2d_view(
                        ui,
                        schema,
                        table,
                        &dataset.descriptor.empty_message,
                        Scatter2dViewOptions {
                            view_id: &view.descriptor.id,
                            x_column,
                            y_column,
                            allow_clear: true,
                        },
                    ),
                    Err(err) => {
                        ui.colored_label(ui.visuals().error_fg_color, err);
                        HostViewUiActions::default()
                    }
                };
                self.handle_host_view_actions(view, actions);
            }
            (
                HostViewKind::ImageWindow,
                HostDatasetKind::Image2dV1 | HostDatasetKind::RgbImage2dV1,
            ) => {
                let actions = {
                    let state = self
                        .host_view_render_state
                        .entry(view.descriptor.id.clone())
                        .or_default()
                        .image_state();
                    let image = match cached_image(cache_entry) {
                        Ok(image) => image,
                        Err(err) => {
                            ui.colored_label(ui.visuals().error_fg_color, err);
                            return;
                        }
                    };
                    if let Err(err) = state.render_if_needed(ctx, image, dataset_generation) {
                        ui.colored_label(ui.visuals().error_fg_color, err);
                        return;
                    }
                    render_image2d_view(
                        ui,
                        &view.descriptor.id,
                        state,
                        image,
                        dataset.descriptor.kind == HostDatasetKind::RgbImage2dV1,
                        &dataset.descriptor.empty_message,
                        true,
                    )
                };
                self.handle_host_view_actions(view, actions);
            }
            (HostViewKind::LineSeriesWindow, HostDatasetKind::Series1dV1) => {
                match cached_series(cache_entry) {
                    Ok(series) => {
                        render_line_series_view(
                            ui,
                            &view.descriptor.id,
                            series,
                            &dataset.descriptor.empty_message,
                        );
                    }
                    Err(err) => {
                        ui.colored_label(ui.visuals().error_fg_color, err);
                    }
                }
            }
            _ => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!(
                        "View {} does not match dataset {}.",
                        view.descriptor.id, dataset.descriptor.id
                    ),
                );
            }
        }
    }

    /// Add a host view to the dock (or focus it if already present).
    /// Drops stale tab IDs whose view no longer exists in the registry.
    pub(super) fn dock_open_view(&mut self, view_id: &str) {
        let Some(view) = self.host_view_registry.view(view_id) else {
            return;
        };
        if !host_view_kind_is_dockable(&view.descriptor.kind) {
            return;
        }
        if !self.dock_tabs.iter().any(|id| id == view_id) {
            self.dock_tabs.push(view_id.to_owned());
        }
        self.dock_active = Some(view_id.to_owned());
        self.dock_open = true;
        self.dock_defaults_seeded = true;
    }

    /// Remove a tab from the dock; if the active tab was closed, fall back
    /// to the previous tab. Closing is an explicit user choice, so the default
    /// tab set is never seeded again afterwards.
    pub(super) fn dock_close_view(&mut self, view_id: &str) {
        self.dock_defaults_seeded = true;
        let prev_index = self.dock_tabs.iter().position(|id| id == view_id);
        self.dock_tabs.retain(|id| id != view_id);
        if self.dock_active.as_deref() == Some(view_id) {
            self.dock_active = prev_index
                .and_then(|i| {
                    let next = i
                        .saturating_sub(1)
                        .min(self.dock_tabs.len().saturating_sub(1));
                    self.dock_tabs.get(next).cloned()
                })
                .or_else(|| self.dock_tabs.last().cloned());
        }
    }

    pub(super) fn dock_contains(&self, view_id: &str) -> bool {
        self.dock_tabs.iter().any(|id| id == view_id)
    }

    /// Whether a docked view id currently resolves to a dockable host view.
    pub(super) fn dock_tab_is_renderable(&self, view_id: &str) -> bool {
        self.host_view_registry
            .view(view_id)
            .is_some_and(|view| host_view_kind_is_dockable(&view.descriptor.kind))
    }

    /// Render the bottom multi-view dock — a tab strip plus the active
    /// tab's body. Only renders while at least one tab resolves to a live host
    /// view and the dock is not collapsed.
    pub(super) fn render_host_view_dock(&mut self, ui: &mut egui::Ui) {
        let ctx = &ui.ctx().clone();
        // `dock_tabs` records what the user wants docked, so tabs are never
        // dropped here: an epoch bump or a plugin reload empties the registry
        // for a few frames, and pruning would silently retire those views for
        // good (defaults are seeded only once). Unresolved ids simply do not
        // render until their provider is back.
        let visible_tabs: Vec<String> = self
            .dock_tabs
            .iter()
            .filter(|id| self.dock_tab_is_renderable(id))
            .cloned()
            .collect();
        if visible_tabs.is_empty() {
            return;
        }
        // Same for the active tab: keep the user's choice, but fall back to a
        // renderable tab while that view is away.
        let active_tab: Option<String> = self
            .dock_active
            .clone()
            .filter(|id| self.dock_tab_is_renderable(id))
            .or_else(|| visible_tabs.first().cloned());

        if !self.dock_open {
            // Collapsed: render a thin strip with tab names so the user can
            // see what's docked at a glance.
            egui::Panel::bottom("host_view_dock_collapsed")
                .resizable(false)
                .show(ui, |ui| {
                    clip_to_panel(ui);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_2;
                        if ui
                            .small_button(egui_phosphor::regular::CARET_UP)
                            .on_hover_text("Expand host-view dock")
                            .clicked()
                        {
                            self.dock_open = true;
                        }
                        ui.label(egui::RichText::new("Dock collapsed").size(11.0));
                        let names: Vec<String> = visible_tabs
                            .iter()
                            .filter_map(|id| {
                                self.host_view_registry
                                    .view(id)
                                    .map(|v| v.descriptor.title.clone())
                            })
                            .collect();
                        if !names.is_empty() {
                            ui.label(
                                egui::RichText::new(format!(
                                    "\u{00B7} {}",
                                    names.join(" \u{00B7} ")
                                ))
                                .monospace()
                                .size(11.0)
                                .color(ui.visuals().weak_text_color()),
                            );
                        }
                    });
                });
            return;
        }

        let dock_max_height = dock_max_height(ctx.viewport_rect().height());
        let dock_height = self.dock_height.clamp(DOCK_MIN_HEIGHT, dock_max_height);
        let mut new_height = None;
        let mut panel = egui::Panel::bottom("host_view_dock")
            .resizable(true)
            .min_size(DOCK_MIN_HEIGHT)
            .default_size(dock_height);
        if let Some(requested) = self.dock_height_request.take() {
            // egui keeps the panel height in its own `PanelState` once the
            // panel has been shown, so `default_height` no longer bites and a
            // programmatic resize has to go through the height range.
            let forced = requested.clamp(DOCK_MIN_HEIGHT, dock_max_height);
            panel = panel.size_range(forced..=forced);
        }
        let panel_response = panel.show(ui, |ui| {
            clip_to_panel(ui);
            new_height = Some(ui.available_size().y + 0.0);
            // Resizer handle: centered 28×2 px bar at the top edge.
            let palette = crate::theme::palette_for_visuals(ui.visuals());
            let handle_rect = egui::Rect::from_center_size(
                egui::pos2(
                    ui.available_rect_before_wrap().center().x,
                    ui.cursor().top() + 3.0,
                ),
                egui::vec2(28.0, 2.0),
            );
            ui.painter()
                .rect_filled(handle_rect, 1.0, palette.line_strong);
            ui.add_space(4.0);
            self.render_dock_tab_strip(ui, &visible_tabs, active_tab.as_deref());
            ui.separator();
            let active_view: Option<ResolvedHostView> = active_tab
                .as_ref()
                .and_then(|id| self.host_view_registry.view(id).cloned());
            if let Some(view) = active_view {
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.render_host_view_content(ctx, ui, &view);
                    });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.weak("No active dock tab.");
                });
            }
        });
        if let Some(height) = new_height {
            // Track the user-resized height between frames.
            let _ = panel_response;
            self.dock_height = height.clamp(DOCK_MIN_HEIGHT, dock_max_height);
        }
    }

    /// Tab strip atop the host-view dock. Each tab carries an icon, kind
    /// tag, title, and close button. A "collapse" affordance on the right
    /// hides the dock body so the central viewport can reclaim the space.
    pub(super) fn render_dock_tab_strip(
        &mut self,
        ui: &mut egui::Ui,
        visible_tabs: &[String],
        active: Option<&str>,
    ) {
        let palette = crate::theme::palette_for_visuals(ui.visuals());
        let mut activate: Option<String> = None;
        let mut close: Option<String> = None;
        let mut popout: Option<String> = None;
        let mut collapse_dock = false;
        let mut maximize_dock = false;

        let is_maximized = self.dock_is_maximized(ui.ctx());

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_1;
            // The dock controls are reserved first: a long tab strip used to
            // push them out of the panel (and egui clips panels to the whole
            // screen, so the overflow painted over the side panels).
            let tabs_width = dock_tab_strip_width(ui.available_width());
            egui::ScrollArea::horizontal()
                .id_salt("host_view_dock_tab_strip")
                .max_width(tabs_width)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_1;
                        self.render_dock_tabs(
                            ui,
                            &palette,
                            visible_tabs,
                            active,
                            &mut activate,
                            &mut close,
                        );
                    });
                });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button(egui_phosphor::regular::CARET_DOWN)
                    .on_hover_text("Collapse host-view dock")
                    .clicked()
                {
                    collapse_dock = true;
                }
                let maximize_icon = if is_maximized {
                    egui_phosphor::regular::ARROWS_IN
                } else {
                    egui_phosphor::regular::ARROWS_OUT
                };
                if ui
                    .small_button(maximize_icon)
                    .on_hover_text(if is_maximized {
                        "Restore host-view dock height"
                    } else {
                        "Maximize host-view dock"
                    })
                    .clicked()
                {
                    maximize_dock = true;
                }
                if let Some(active_id) = active {
                    if ui
                        .small_button(egui_phosphor::regular::ARROW_SQUARE_OUT)
                        .on_hover_text("Pop out active tab to OS window")
                        .clicked()
                    {
                        popout = Some(active_id.to_owned());
                    }
                }
            });
        });

        if let Some(id) = activate {
            self.dock_active = Some(id);
            self.dock_defaults_seeded = true;
        }
        if let Some(id) = close {
            self.dock_close_view(&id);
        }
        if let Some(id) = popout {
            self.dock_close_view(&id);
            self.host_view_window_open.insert(id, true);
        }
        if collapse_dock {
            self.dock_open = false;
        }
        if maximize_dock {
            self.toggle_dock_maximized(ui.ctx());
        }
    }

    /// True while the dock fills its maximum share of the window.
    pub(super) fn dock_is_maximized(&self, ctx: &egui::Context) -> bool {
        self.dock_height >= dock_max_height(ctx.viewport_rect().height()) - 1.0
    }

    /// Maximize the dock, or restore the height it had before maximizing.
    pub(super) fn toggle_dock_maximized(&mut self, ctx: &egui::Context) {
        let max = dock_max_height(ctx.viewport_rect().height());
        if self.dock_is_maximized(ctx) {
            let restored = self
                .dock_height_before_maximize
                .take()
                .unwrap_or(DOCK_DEFAULT_HEIGHT);
            self.dock_height_request = Some(restored);
        } else {
            self.dock_height_before_maximize = Some(self.dock_height);
            self.dock_height_request = Some(max);
        }
    }

    /// The tabs themselves, laid out left to right inside the scrollable strip.
    pub(super) fn render_dock_tabs(
        &self,
        ui: &mut egui::Ui,
        palette: &crate::theme::Palette,
        visible_tabs: &[String],
        active: Option<&str>,
        activate: &mut Option<String>,
        close: &mut Option<String>,
    ) {
        for id in visible_tabs {
            let Some(view) = self.host_view_registry.view(id) else {
                continue;
            };
            let tab_id = &view.descriptor.id;
            let tab_title = &view.descriptor.title;
            let tab_kind = &view.descriptor.kind;
            let tab_dataset_id = &view.descriptor.dataset_id;
            let tab_plugin_tag = self.provider_plugin_tag(view.provider);
            let is_active = active == Some(tab_id.as_str());
            let hover_id = ui.id().with(("dock_tab_hovered", tab_id));
            let tab_hovered = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(hover_id))
                .unwrap_or(false);
            let label_color = if is_active {
                palette.fg_0
            } else {
                palette.fg_2
            };
            let bg = if is_active {
                palette.bg_1
            } else {
                palette.bg_2
            };
            let tab_frame = egui::Frame::NONE
                .fill(bg)
                .corner_radius(egui::CornerRadius {
                    nw: crate::theme::radius::R_2,
                    ne: crate::theme::radius::R_2,
                    sw: 0,
                    se: 0,
                })
                .inner_margin(egui::Margin::symmetric(
                    crate::theme::sp::SP_2 as i8,
                    crate::theme::sp::SP_1 as i8,
                ));
            let tab_response = tab_frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_1;
                    let icon = host_view_kind_icon(tab_kind);
                    let kind_tag = host_view_kind_tag(tab_kind);
                    let label = format!("{icon}  {}", tab_title);
                    let tooltip = format!("{} \u{00B7} {}", kind_tag, tab_dataset_id);
                    // No kind chip: the leading glyph already encodes the kind
                    // and the tag stays in the tooltip. Dropping it keeps tabs
                    // narrow enough that several fit before the strip scrolls.
                    let response = ui
                        .add(
                            egui::Label::new(egui::RichText::new(&label).color(label_color))
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(&tooltip);
                    if response.clicked() {
                        *activate = Some(tab_id.clone());
                    }
                    if let Some(plugin) = tab_plugin_tag {
                        ui.label(
                            egui::RichText::new(format!("\u{00B7} {plugin}"))
                                .monospace()
                                .size(11.0)
                                .color(palette.fg_3),
                        );
                    }
                    // Close affordance only where it is actionable: the active
                    // tab, or the one the pointer is over. The slot is always
                    // reserved so revealing it never reflows the strip.
                    let close_size =
                        egui::vec2(ui.spacing().icon_width, ui.spacing().interact_size.y);
                    if is_active || tab_hovered {
                        if ui
                            .add_sized(close_size, egui::Button::new(egui_phosphor::regular::X))
                            .on_hover_text("Close tab")
                            .clicked()
                        {
                            *close = Some(tab_id.clone());
                        }
                    } else {
                        ui.allocate_space(close_size);
                    }
                });
            });
            let tab_rect = tab_response.response.rect;
            // Recorded for the next frame: the close button has to be laid out
            // before the finished tab rect exists to hit-test against.
            store_hover_state(ui, hover_id, tab_rect);
            // Active tab accent: 2px bottom ink line.
            if is_active {
                let accent_rect = egui::Rect::from_min_size(
                    egui::pos2(tab_rect.left(), tab_rect.bottom() - 2.0),
                    egui::vec2(tab_rect.width(), 2.0),
                );
                ui.painter().rect_filled(accent_rect, 0.0, palette.ink);
            }
        }
    }

    pub(super) fn provider_plugin_tag(&self, provider: HostViewProviderKey) -> Option<String> {
        match provider {
            HostViewProviderKey::Runtime(idx) => self
                .live_host_snapshots
                .iter()
                .find(|snapshot| snapshot.index == idx)
                .map(|snapshot| snapshot.name.clone())
                .or_else(|| {
                    self.plugin_ui_descriptors
                        .get(idx)
                        .map(|descriptor| descriptor.name.clone())
                }),
        }
    }

    /// Render a horizontal row of "view chips" for every window-placement
    /// host view this plugin exposes. Each chip is a one-click affordance
    /// to open the corresponding deferred viewport (the OS window for that
    /// view). The active chip flips style when its window is open.
    pub(super) fn render_provider_view_chips(
        &mut self,
        ui: &mut egui::Ui,
        provider: HostViewProviderKey,
    ) {
        let chips: Vec<(String, String, augur_plugin_api::HostViewKind)> = self
            .host_view_registry
            .window_views_for_provider(provider)
            .filter(|view| host_view_kind_is_dockable(&view.descriptor.kind))
            .map(|view| {
                (
                    view.descriptor.id.clone(),
                    view.descriptor.title.clone(),
                    view.descriptor.kind.clone(),
                )
            })
            .collect();
        if chips.is_empty() {
            return;
        }
        let palette = crate::theme::palette_for_visuals(ui.visuals());
        // `wrap_row`, not `horizontal_wrapped`: the analysis panel turns text
        // wrapping on for its whole subtree, which would make a chip that does
        // not fit on the current line break its label per character instead of
        // moving down to the next line.
        crate::theme::wrap_row(ui, |ui| {
            ui.spacing_mut().item_spacing =
                egui::vec2(crate::theme::sp::SP_1, crate::theme::sp::SP_1);
            for (id, title, kind) in chips {
                let in_dock = self.dock_contains(&id);
                let in_window = *self.host_view_window_open.get(&id).unwrap_or(&false);
                let active = in_dock || in_window;
                let icon = host_view_kind_icon(&kind);
                let label_title = short_host_view_chip_title(&title);
                let label = format!("{icon}  {label_title}");
                let response =
                    host_view_chip(ui, &label, active, &palette).on_hover_text(if in_dock {
                        "Docked · right-click toggles window"
                    } else if in_window {
                        "Open in window · click docks here"
                    } else {
                        "Click: dock here · Right-click: open in window"
                    });
                let response = response.on_hover_text(&title);
                if response.clicked() {
                    self.dock_open_view(&id);
                }
                if response.secondary_clicked() {
                    let next = !in_window;
                    self.host_view_window_open.insert(id, next);
                }
            }
        });
    }

    pub(super) fn render_provider_host_views(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        provider: HostViewProviderKey,
    ) {
        let views: Vec<ResolvedHostView> = self
            .host_view_registry
            .panel_views_for_provider(provider)
            .cloned()
            .collect();
        if views.is_empty() {
            return;
        }

        let count = views.len().to_string();
        crate::theme::collapse(
            ui,
            ("provider_host_views", provider),
            "Host Views",
            false,
            Some(&count),
            |ui| {
                for (index, view) in views.iter().enumerate() {
                    ui.push_id((&view.descriptor.id, index), |ui| {
                        ui.label(egui::RichText::new(&view.descriptor.title).strong());
                        self.render_host_view_content(ctx, ui, view);
                        if index + 1 < views.len() {
                            ui.separator();
                        }
                    });
                }
            },
        );
    }

    pub(super) fn render_host_view_windows(&mut self, ctx: &egui::Context) {
        // Closed windows keep no payload: their cells hold dataset snapshots
        // and textures that would otherwise stay resident.
        let open_windows = &self.host_view_window_open;
        self.host_view_window_channels
            .retain_open(|view_id| open_windows.get(view_id).copied().unwrap_or(false));

        let views: Vec<ResolvedHostView> =
            self.host_view_registry.window_views().cloned().collect();
        for view in views {
            if !host_view_kind_is_dockable(&view.descriptor.kind) {
                self.host_view_window_open
                    .insert(view.descriptor.id.clone(), false);
                continue;
            }
            if !self
                .host_view_window_open
                .get(&view.descriptor.id)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }

            let Some(dataset) = self
                .host_view_registry
                .dataset(&view.descriptor.dataset_id)
                .cloned()
            else {
                self.host_view_window_open
                    .insert(view.descriptor.id.clone(), false);
                continue;
            };

            self.ensure_host_view_dataset_cached(&view.descriptor.dataset_id);
            let cache_entry = self
                .host_view_dataset_cache
                .get(&view.descriptor.dataset_id)
                .cloned();
            let viewport_id =
                egui::ViewportId::from_hash_of(("host_view_window", &view.descriptor.id));
            let title = format!("{} — AugurRS", view.descriptor.title);

            // Deferred viewports only repaint on their own input events;
            // wake the window whenever its dataset actually changed so live
            // plots keep animating while the cursor rests.
            let effective_generation = cache_entry
                .as_ref()
                .map(|entry| entry.effective_generation)
                .unwrap_or(0);
            let seen = self
                .host_view_window_seen_generation
                .insert(view.descriptor.id.clone(), effective_generation);
            if seen != Some(effective_generation) {
                ctx.request_repaint_of(viewport_id);
            }

            match (&view.descriptor.kind, &dataset.descriptor.kind) {
                (HostViewKind::TableWindow, HostDatasetKind::TableV1(schema)) => {
                    let (table_arc, error_message, generation) = match &cache_entry {
                        Some(HostDatasetCacheEntry {
                            snapshot: Ok(Some(HostDatasetSnapshot::Table(table))),
                            effective_generation,
                            ..
                        }) => (Some(Arc::clone(table)), None, *effective_generation),
                        Some(HostDatasetCacheEntry {
                            snapshot: Err(err),
                            effective_generation,
                            ..
                        }) => (None, Some(err.clone()), *effective_generation),
                        _ => (None, None, 0),
                    };
                    let (filtered_rows, table_state, selected_row, hovered_row) = self
                        .with_active_viewer(|viewer| {
                            let filtered_rows = table_arc
                                .as_deref()
                                .map(|table| {
                                    filtered_row_indices(
                                        &viewer.investigation,
                                        &view.descriptor.dataset_id,
                                        schema,
                                        table,
                                    )
                                })
                                .unwrap_or_default();
                            (
                                filtered_rows,
                                viewer
                                    .investigation
                                    .table_views
                                    .get(&view.descriptor.dataset_id)
                                    .cloned()
                                    .unwrap_or_default(),
                                viewer.investigation.primary_selection().cloned(),
                                viewer.investigation.hovered_row.clone(),
                            )
                        });
                    let frame_data = TableWindowViewportData {
                        dataset_id: view.descriptor.dataset_id.clone(),
                        generation,
                        schema: Arc::new(schema.clone()),
                        dataset: table_arc,
                        filtered_rows: Arc::new(filtered_rows),
                        table_state,
                        selected_row,
                        hovered_row,
                        empty_message: dataset.descriptor.empty_message.clone(),
                        error_message,
                        close_requested: false,
                        export_csv_requested: false,
                        selected_row_requested: None,
                        sort_column_requested: None,
                        page_size_requested: None,
                        page_index_requested: None,
                        replay_origin_us: self
                            .replay_file_info
                            .as_ref()
                            .map(|info| info.first_timestamp_us),
                        frozen: self.host_view_dataset_frozen(&view.descriptor.dataset_id),
                        freeze_toggle_requested: false,
                    };
                    let shared = publish_window_frame(
                        &mut self.host_view_window_channels.table,
                        &view.descriptor.id,
                        frame_data,
                    );
                    let shared_for_viewport = Arc::clone(&shared);
                    let window_title = title.clone();
                    ctx.show_viewport_deferred(
                        viewport_id,
                        egui::ViewportBuilder::default()
                            .with_title(&window_title)
                            .with_inner_size([1100.0, 760.0]),
                        move |ui, class| {
                            let ctx = &ui.ctx().clone();
                            match class {
                                egui::viewport::ViewportClass::Deferred => {
                                    egui::CentralPanel::default().show(ui, |ui| {
                                        render_table_window_viewport(ui, &shared_for_viewport);
                                    });
                                    finish_host_window_pass(ctx, &shared_for_viewport);
                                }
                                egui::viewport::ViewportClass::EmbeddedWindow => {
                                    let mut open = true;
                                    crate::theme::window(ctx, &window_title)
                                        .open(&mut open)
                                        .default_size([1100.0, 760.0])
                                        .show(ctx, |ui| {
                                            render_table_window_viewport(ui, &shared_for_viewport);
                                        });
                                    if !open {
                                        if let Ok(mut data) = shared_for_viewport.lock() {
                                            data.close_requested = true;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        },
                    );

                    let (
                        close,
                        export_csv,
                        freeze_toggle,
                        selected_row,
                        sort_column,
                        page_size,
                        page_index,
                    ) = {
                        let Ok(mut data) = shared.lock() else {
                            continue;
                        };
                        let result = (
                            data.close_requested,
                            data.export_csv_requested,
                            data.freeze_toggle_requested,
                            data.selected_row_requested.take(),
                            data.sort_column_requested.take(),
                            data.page_size_requested.take(),
                            data.page_index_requested.take(),
                        );
                        data.close_requested = false;
                        data.export_csv_requested = false;
                        data.freeze_toggle_requested = false;
                        result
                    };
                    if close {
                        self.host_view_window_open
                            .insert(view.descriptor.id.clone(), false);
                    }
                    if export_csv {
                        self.export_host_view_csv(&view);
                    }
                    if freeze_toggle {
                        self.toggle_host_view_dataset_frozen(&view.descriptor.dataset_id);
                    }
                    if let Some(selected_row) = selected_row {
                        self.with_active_viewer_mut(|viewer| {
                            viewer
                                .investigation
                                .set_single_selection(selected_row.clone());
                        });
                        self.maybe_auto_seek_to_row(&selected_row);
                    }
                    if let Some(sort_column) = sort_column {
                        self.with_active_viewer_mut(|viewer| {
                            viewer
                                .investigation
                                .table_view_state_mut(&view.descriptor.dataset_id)
                                .toggle_sort(&sort_column);
                        });
                    }
                    if let Some(page_size) = page_size {
                        self.with_active_viewer_mut(|viewer| {
                            let state = viewer
                                .investigation
                                .table_view_state_mut(&view.descriptor.dataset_id);
                            state.page_size = page_size;
                            state.page_index = 0;
                        });
                    }
                    if let Some(page_index) = page_index {
                        self.with_active_viewer_mut(|viewer| {
                            viewer
                                .investigation
                                .table_view_state_mut(&view.descriptor.dataset_id)
                                .page_index = page_index;
                        });
                    }
                }
                (
                    HostViewKind::Density2dFromTable { x_column, y_column },
                    HostDatasetKind::TableV1(schema),
                ) => {
                    let (settings, texture, rendered_size, total_rows, error_message) = {
                        let state = self
                            .host_view_render_state
                            .entry(view.descriptor.id.clone())
                            .or_default()
                            .density_state();
                        let dataset_generation = cache_entry
                            .as_ref()
                            .map(|entry| entry.effective_generation)
                            .unwrap_or(0);

                        let table_result = cached_table(cache_entry.as_ref());
                        let table = table_result.as_ref().ok().and_then(|table| *table);
                        let render_result = match table_result {
                            Ok(table) => state.render_if_needed(
                                ctx,
                                schema,
                                table,
                                dataset_generation,
                                x_column,
                                y_column,
                            ),
                            Err(err) => Err(err.to_owned()),
                        };
                        let error_message = match (&cache_entry, render_result) {
                            (
                                Some(HostDatasetCacheEntry {
                                    snapshot: Err(err), ..
                                }),
                                _,
                            ) => Some(err.clone()),
                            (_, Err(err)) => Some(err),
                            _ => None,
                        };

                        let total_rows = table.map(|table| table.row_count()).unwrap_or(0);
                        (
                            state.settings(),
                            state.texture().cloned(),
                            state.rendered_size(),
                            total_rows,
                            error_message,
                        )
                    };

                    let frame_data = DensityWindowViewportData {
                        texture,
                        total_rows,
                        rendered_width: rendered_size[0],
                        rendered_height: rendered_size[1],
                        settings,
                        empty_message: dataset.descriptor.empty_message.clone(),
                        error_message,
                        close_requested: false,
                        export_csv_requested: false,
                        export_image_requested: None,
                        clear_requested: false,
                        frozen: self.host_view_dataset_frozen(&view.descriptor.dataset_id),
                        freeze_toggle_requested: false,
                    };
                    let shared = publish_window_frame(
                        &mut self.host_view_window_channels.density,
                        &view.descriptor.id,
                        frame_data,
                    );
                    let shared_for_viewport = Arc::clone(&shared);
                    let view_id = view.descriptor.id.clone();
                    let window_title = title.clone();
                    ctx.show_viewport_deferred(
                        viewport_id,
                        egui::ViewportBuilder::default()
                            .with_title(&window_title)
                            .with_inner_size([1200.0, 860.0]),
                        move |ui, class| {
                            let ctx = &ui.ctx().clone();
                            match class {
                                egui::viewport::ViewportClass::Deferred => {
                                    egui::CentralPanel::default().show(ui, |ui| {
                                        render_density_window_viewport(
                                            ui,
                                            &view_id,
                                            &shared_for_viewport,
                                        );
                                    });
                                    finish_host_window_pass(ctx, &shared_for_viewport);
                                }
                                egui::viewport::ViewportClass::EmbeddedWindow => {
                                    let mut open = true;
                                    crate::theme::window(ctx, &window_title)
                                        .open(&mut open)
                                        .default_size([1100.0, 760.0])
                                        .show(ctx, |ui| {
                                            render_density_window_viewport(
                                                ui,
                                                &view_id,
                                                &shared_for_viewport,
                                            );
                                        });
                                    if !open {
                                        if let Ok(mut data) = shared_for_viewport.lock() {
                                            data.close_requested = true;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        },
                    );

                    let (next_settings, close, clear, export_csv, export_image, freeze_toggle) = {
                        let Ok(mut data) = shared.lock() else {
                            continue;
                        };
                        let result = (
                            data.settings,
                            data.close_requested,
                            data.clear_requested,
                            data.export_csv_requested,
                            data.export_image_requested.take(),
                            data.freeze_toggle_requested,
                        );
                        data.close_requested = false;
                        data.export_csv_requested = false;
                        data.clear_requested = false;
                        data.freeze_toggle_requested = false;
                        result
                    };
                    if freeze_toggle {
                        self.toggle_host_view_dataset_frozen(&view.descriptor.dataset_id);
                    }

                    self.host_view_render_state
                        .entry(view.descriptor.id.clone())
                        .or_default()
                        .density_state()
                        .set_settings(next_settings);

                    if close {
                        self.host_view_window_open
                            .insert(view.descriptor.id.clone(), false);
                    }
                    if clear {
                        self.clear_host_view_provider(&view.descriptor.dataset_id);
                    }
                    if export_csv {
                        self.export_host_view_csv(&view);
                    }
                    if let Some(format) = export_image {
                        self.export_host_view_image(&view, format);
                    }
                }
                (
                    HostViewKind::Scatter2dFromTable { x_column, y_column },
                    HostDatasetKind::TableV1(schema),
                ) => {
                    let (table_arc, error_message) = match &cache_entry {
                        Some(HostDatasetCacheEntry {
                            snapshot: Ok(Some(HostDatasetSnapshot::Table(table))),
                            ..
                        }) => (Some(Arc::clone(table)), None),
                        Some(HostDatasetCacheEntry {
                            snapshot: Err(err), ..
                        }) => (None, Some(err.clone())),
                        _ => (None, None),
                    };
                    let frame_data = ScatterWindowViewportData {
                        schema: schema.clone(),
                        dataset: table_arc,
                        x_column: x_column.clone(),
                        y_column: y_column.clone(),
                        empty_message: dataset.descriptor.empty_message.clone(),
                        error_message,
                        close_requested: false,
                        export_csv_requested: false,
                        clear_requested: false,
                        frozen: self.host_view_dataset_frozen(&view.descriptor.dataset_id),
                        freeze_toggle_requested: false,
                    };
                    let shared = publish_window_frame(
                        &mut self.host_view_window_channels.scatter,
                        &view.descriptor.id,
                        frame_data,
                    );
                    let shared_for_viewport = Arc::clone(&shared);
                    let view_id = view.descriptor.id.clone();
                    let window_title = title.clone();
                    ctx.show_viewport_deferred(
                        viewport_id,
                        egui::ViewportBuilder::default()
                            .with_title(&window_title)
                            .with_inner_size([1100.0, 760.0]),
                        move |ui, class| {
                            let ctx = &ui.ctx().clone();
                            match class {
                                egui::viewport::ViewportClass::Deferred => {
                                    egui::CentralPanel::default().show(ui, |ui| {
                                        render_scatter_window_viewport(
                                            ui,
                                            &view_id,
                                            &shared_for_viewport,
                                        );
                                    });
                                    finish_host_window_pass(ctx, &shared_for_viewport);
                                }
                                egui::viewport::ViewportClass::EmbeddedWindow => {
                                    let mut open = true;
                                    crate::theme::window(ctx, &window_title)
                                        .open(&mut open)
                                        .default_size([1100.0, 760.0])
                                        .show(ctx, |ui| {
                                            render_scatter_window_viewport(
                                                ui,
                                                &view_id,
                                                &shared_for_viewport,
                                            );
                                        });
                                    if !open {
                                        if let Ok(mut data) = shared_for_viewport.lock() {
                                            data.close_requested = true;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        },
                    );

                    let (close, clear, export_csv, freeze_toggle) = {
                        let Ok(mut data) = shared.lock() else {
                            continue;
                        };
                        let result = (
                            data.close_requested,
                            data.clear_requested,
                            data.export_csv_requested,
                            data.freeze_toggle_requested,
                        );
                        data.close_requested = false;
                        data.clear_requested = false;
                        data.export_csv_requested = false;
                        data.freeze_toggle_requested = false;
                        result
                    };
                    if close {
                        self.host_view_window_open
                            .insert(view.descriptor.id.clone(), false);
                    }
                    if clear {
                        self.clear_host_view_provider(&view.descriptor.dataset_id);
                    }
                    if export_csv {
                        self.export_host_view_csv(&view);
                    }
                    if freeze_toggle {
                        self.toggle_host_view_dataset_frozen(&view.descriptor.dataset_id);
                    }
                }
                (
                    HostViewKind::ImageWindow,
                    HostDatasetKind::Image2dV1 | HostDatasetKind::RgbImage2dV1,
                ) => {
                    let (settings, texture, rendered_size, rgb_note, error_message) = {
                        let state = self
                            .host_view_render_state
                            .entry(view.descriptor.id.clone())
                            .or_default()
                            .image_state();
                        let dataset_generation = cache_entry
                            .as_ref()
                            .map(|entry| entry.effective_generation)
                            .unwrap_or(0);
                        let image_result = cached_image(cache_entry.as_ref());
                        let rgb_note = (dataset.descriptor.kind == HostDatasetKind::RgbImage2dV1)
                            .then(|| {
                                rgb_image_note(match image_result {
                                    Ok(Some(ImageDatasetRef::Rgb(image))) => image.time_span_us,
                                    _ => None,
                                })
                            });
                        let render_result = match image_result {
                            Ok(image) => state.render_if_needed(ctx, image, dataset_generation),
                            Err(err) => Err(err.to_owned()),
                        };
                        let error_message = match (&cache_entry, render_result) {
                            (
                                Some(HostDatasetCacheEntry {
                                    snapshot: Err(err), ..
                                }),
                                _,
                            ) => Some(err.clone()),
                            (_, Err(err)) => Some(err),
                            _ => None,
                        };
                        (
                            state.settings(),
                            state.texture().cloned(),
                            state.rendered_size(),
                            rgb_note,
                            error_message,
                        )
                    };

                    let frame_data = ImageWindowViewportData {
                        texture,
                        rendered_width: rendered_size[0],
                        rendered_height: rendered_size[1],
                        rgb_note,
                        settings,
                        empty_message: dataset.descriptor.empty_message.clone(),
                        error_message,
                        close_requested: false,
                        export_image_requested: None,
                        clear_requested: false,
                        frozen: self.host_view_dataset_frozen(&view.descriptor.dataset_id),
                        freeze_toggle_requested: false,
                    };
                    let shared = publish_window_frame(
                        &mut self.host_view_window_channels.image,
                        &view.descriptor.id,
                        frame_data,
                    );
                    let shared_for_viewport = Arc::clone(&shared);
                    let view_id = view.descriptor.id.clone();
                    let window_title = title.clone();
                    ctx.show_viewport_deferred(
                        viewport_id,
                        egui::ViewportBuilder::default()
                            .with_title(&window_title)
                            .with_inner_size([1100.0, 760.0]),
                        move |ui, class| {
                            let ctx = &ui.ctx().clone();
                            match class {
                                egui::viewport::ViewportClass::Deferred => {
                                    egui::CentralPanel::default().show(ui, |ui| {
                                        render_image_window_viewport(
                                            ui,
                                            &view_id,
                                            &shared_for_viewport,
                                        );
                                    });
                                    finish_host_window_pass(ctx, &shared_for_viewport);
                                }
                                egui::viewport::ViewportClass::EmbeddedWindow => {
                                    let mut open = true;
                                    crate::theme::window(ctx, &window_title)
                                        .open(&mut open)
                                        .default_size([1100.0, 760.0])
                                        .show(ctx, |ui| {
                                            render_image_window_viewport(
                                                ui,
                                                &view_id,
                                                &shared_for_viewport,
                                            );
                                        });
                                    if !open {
                                        if let Ok(mut data) = shared_for_viewport.lock() {
                                            data.close_requested = true;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        },
                    );

                    let (next_settings, close, clear, export_image, freeze_toggle) = {
                        let Ok(mut data) = shared.lock() else {
                            continue;
                        };
                        let result = (
                            data.settings,
                            data.close_requested,
                            data.clear_requested,
                            data.export_image_requested.take(),
                            data.freeze_toggle_requested,
                        );
                        data.close_requested = false;
                        data.clear_requested = false;
                        data.freeze_toggle_requested = false;
                        result
                    };

                    self.host_view_render_state
                        .entry(view.descriptor.id.clone())
                        .or_default()
                        .image_state()
                        .set_settings(next_settings);

                    if close {
                        self.host_view_window_open
                            .insert(view.descriptor.id.clone(), false);
                    }
                    if clear {
                        self.clear_host_view_provider(&view.descriptor.dataset_id);
                    }
                    if let Some(format) = export_image {
                        self.export_host_view_image(&view, format);
                    }
                    if freeze_toggle {
                        self.toggle_host_view_dataset_frozen(&view.descriptor.dataset_id);
                    }
                }
                (HostViewKind::LineSeriesWindow, HostDatasetKind::Series1dV1) => {
                    let (series_arc, error_message) = match &cache_entry {
                        Some(HostDatasetCacheEntry {
                            snapshot: Ok(Some(HostDatasetSnapshot::Series1d(series))),
                            ..
                        }) => (Some(Arc::clone(series)), None),
                        Some(HostDatasetCacheEntry {
                            snapshot: Err(err), ..
                        }) => (None, Some(err.clone())),
                        _ => (None, None),
                    };
                    let frame_data = SeriesWindowViewportData {
                        dataset: series_arc,
                        empty_message: dataset.descriptor.empty_message.clone(),
                        error_message,
                        close_requested: false,
                        frozen: self.host_view_dataset_frozen(&view.descriptor.dataset_id),
                        freeze_toggle_requested: false,
                        export_png_requested: false,
                        screenshot: None,
                    };
                    let shared = publish_window_frame(
                        &mut self.host_view_window_channels.series,
                        &view.descriptor.id,
                        frame_data,
                    );
                    let shared_for_viewport = Arc::clone(&shared);
                    let view_id = view.descriptor.id.clone();
                    let window_title = title.clone();
                    ctx.show_viewport_deferred(
                        viewport_id,
                        egui::ViewportBuilder::default()
                            .with_title(&window_title)
                            .with_inner_size([1100.0, 760.0]),
                        move |ui, class| {
                            let ctx = &ui.ctx().clone();
                            match class {
                                egui::viewport::ViewportClass::Deferred => {
                                    egui::CentralPanel::default().show(ui, |ui| {
                                        render_series_window_viewport(
                                            ui,
                                            &view_id,
                                            &shared_for_viewport,
                                        );
                                    });
                                    // Screenshots requested for PNG export
                                    // arrive as input events on THIS viewport.
                                    let screenshot = ctx.input(|i| {
                                        i.events.iter().find_map(|event| match event {
                                            egui::Event::Screenshot { image, .. } => {
                                                Some(image.clone())
                                            }
                                            _ => None,
                                        })
                                    });
                                    if let Some(image) = screenshot {
                                        if let Ok(mut data) = shared_for_viewport.lock() {
                                            data.screenshot = Some(image);
                                        }
                                    }
                                    finish_host_window_pass(ctx, &shared_for_viewport);
                                }
                                egui::viewport::ViewportClass::EmbeddedWindow => {
                                    let mut open = true;
                                    crate::theme::window(ctx, &window_title)
                                        .open(&mut open)
                                        .default_size([1100.0, 760.0])
                                        .show(ctx, |ui| {
                                            render_series_window_viewport(
                                                ui,
                                                &view_id,
                                                &shared_for_viewport,
                                            );
                                        });
                                    if !open {
                                        if let Ok(mut data) = shared_for_viewport.lock() {
                                            data.close_requested = true;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        },
                    );

                    let (close, freeze_toggle, export_png, screenshot) = {
                        let Ok(mut data) = shared.lock() else {
                            continue;
                        };
                        let result = (
                            data.close_requested,
                            data.freeze_toggle_requested,
                            data.export_png_requested,
                            data.screenshot.take(),
                        );
                        data.close_requested = false;
                        data.freeze_toggle_requested = false;
                        data.export_png_requested = false;
                        result
                    };
                    if close {
                        self.host_view_window_open
                            .insert(view.descriptor.id.clone(), false);
                    }
                    if freeze_toggle {
                        self.toggle_host_view_dataset_frozen(&view.descriptor.dataset_id);
                    }
                    if export_png {
                        ctx.send_viewport_cmd_to(
                            viewport_id,
                            egui::ViewportCommand::Screenshot(Default::default()),
                        );
                        ctx.request_repaint_of(viewport_id);
                    }
                    if let Some(image) = screenshot {
                        self.save_series_window_png(&view, &image);
                    }
                }
                _ => {}
            }
        }
    }

    /// Writes a captured series-window screenshot to a user-chosen PNG path.
    pub(super) fn save_series_window_png(
        &mut self,
        view: &ResolvedHostView,
        image: &egui::ColorImage,
    ) {
        let default_name = format!(
            "{}.png",
            view.descriptor.title.to_lowercase().replace(' ', "_")
        );
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .add_filter("PNG image", &["png"])
            .save_file()
        else {
            return;
        };
        if let Err(err) = crate::host_views::export_image_to_path(&path, image) {
            self.last_error = Some(err);
        } else {
            self.toast_queue.push(
                format!("Saved {}", path.display()),
                crate::toast::ToastTone::Info,
            );
        }
    }
}
