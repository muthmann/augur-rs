use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use augur_core::analysis::{AnalysisOutput, AnalysisSeverity as CoreSeverity, AnalysisWarning};
use augur_core::pipeline::PreviewFrame;
use augur_plugin_api::{
    ExecutionContext, FfiCdEvent, PluginActionRequest, PluginCapabilities, PluginDiscontinuity,
    PluginInput, SettingsSchema, StatusEntry,
};
use serde_json::Value;

use crate::{
    camera_source::{
        capabilities_from_api, device_from_api, PluginCameraDriver, PluginCameraSourceSummary,
    },
    event_history::AnalysisPassContext,
    loader::DynPlugin,
    manifest::{
        default_plugins_dir, find_library_file, load_record, open_directory, plugin_phase_label,
        PluginSpec, PluginUpdateConfig,
    },
};

/// Host-published UI snapshot for one managed plugin owned by the worker.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginUiDescriptor {
    pub index: usize,
    pub entry_dir: PathBuf,
    pub update: Option<PluginUpdateConfig>,
    pub name: String,
    pub id: Option<String>,
    pub description: String,
    /// Markdown from the manifest: how to use the plugin.
    pub help: Option<String>,
    pub domain: String,
    pub version: String,
    pub phase_label: &'static str,
    pub status_label: &'static str,
    pub load_error: Option<String>,
    pub enabled: bool,
    pub input_kind: PluginInput,
    pub capabilities: PluginCapabilities,
    pub dependencies: Vec<String>,
    pub declared_host_commands: Vec<String>,
    pub settings_schema: SettingsSchema,
    pub setting_values: HashMap<String, Value>,
    pub status_entries: Vec<StatusEntry>,
    pub has_control_extension: bool,
    pub has_source_extension: bool,
}

pub struct ManagedPlugin {
    pub(crate) spec: PluginSpec,
    pub(crate) plugin: Option<DynPlugin>,
    pub(crate) load_error: Option<String>,
    pub(crate) enabled: bool,
}

impl ManagedPlugin {
    pub fn plugin(&self) -> Option<&DynPlugin> {
        self.plugin.as_ref()
    }

    pub fn plugin_mut(&mut self) -> Option<&mut DynPlugin> {
        self.plugin.as_mut()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Whether the manifest announces a camera, also when loading failed.
    pub fn provides_camera_source(&self) -> bool {
        self.spec
            .manifest
            .as_ref()
            .is_some_and(|manifest| manifest.provides_camera_source)
    }

    pub fn enabled(&self) -> bool {
        self.enabled && self.plugin.is_some()
    }

    pub fn entry_dir(&self) -> &Path {
        &self.spec.entry_dir
    }

    pub fn update_config(&self) -> Option<&PluginUpdateConfig> {
        self.spec
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.update.as_ref())
    }

    pub fn library_file_name(&self) -> Option<String> {
        let manifest = self.spec.manifest.as_ref()?;
        find_library_file(&self.spec.entry_dir, manifest)
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
    }

    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.plugin.is_none() {
            let changed = self.enabled;
            self.enabled = false;
            return changed;
        }
        if self.enabled == enabled {
            return false;
        }
        self.enabled = enabled;
        if let Some(plugin) = self.plugin.as_mut() {
            if enabled {
                plugin.invalidate_ui_cache();
            } else {
                plugin.on_discontinuity(PluginDiscontinuity::Disabled);
            }
        }
        true
    }

    pub fn name(&self) -> &str {
        self.plugin
            .as_ref()
            .map(|plugin| plugin.name())
            .or_else(|| {
                self.spec
                    .manifest
                    .as_ref()
                    .map(|manifest| manifest.name.as_str())
            })
            .unwrap_or(&self.spec.display_name)
    }

    pub fn description(&self) -> &str {
        self.plugin
            .as_ref()
            .map(|plugin| plugin.description())
            .or_else(|| {
                self.spec
                    .manifest
                    .as_ref()
                    .and_then(|manifest| manifest.description.as_deref())
            })
            .unwrap_or("")
    }

    pub fn domain(&self) -> &str {
        self.spec
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.domain.as_deref())
            .unwrap_or("-")
    }

    pub fn version(&self) -> &str {
        self.spec
            .manifest
            .as_ref()
            .map(|manifest| manifest.version.as_str())
            .unwrap_or("-")
    }

    pub fn status_label(&self) -> &'static str {
        if self.plugin.is_some() {
            "loaded"
        } else if self.load_error.is_some() {
            "error"
        } else {
            "unloaded"
        }
    }

    pub fn phase_label(&self) -> &'static str {
        self.plugin
            .as_ref()
            .map(|plugin| plugin_phase_label(plugin.input_kind()))
            .unwrap_or("-")
    }
}

pub struct PluginManager {
    pub(crate) plugins_dir: PathBuf,
    pub(crate) records: Vec<ManagedPlugin>,
    pub(crate) source_generation: u64,
}

impl PluginManager {
    pub fn new(plugins_dir: PathBuf) -> Self {
        Self {
            plugins_dir,
            records: Vec::new(),
            source_generation: 0,
        }
    }

    pub fn new_default() -> Self {
        Self::new(default_plugins_dir())
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    pub fn records(&self) -> &[ManagedPlugin] {
        &self.records
    }

    pub fn records_mut(&mut self) -> &mut [ManagedPlugin] {
        &mut self.records
    }

    fn advance_source_generation(&mut self) {
        self.source_generation = self
            .source_generation
            .checked_add(1)
            .expect("camera source generation exhausted");
    }

    pub fn scan_and_load(&mut self) -> Result<(), String> {
        if let Some((index, count)) = self
            .records
            .iter()
            .enumerate()
            .filter_map(|(index, record)| {
                let count = record.plugin.as_ref()?.active_source_sessions();
                (count > 0).then_some((index, count))
            })
            .next()
        {
            return Err(format!(
                "cannot rescan plugins while plugin index {index} has {count} active camera source session(s)"
            ));
        }
        fs::create_dir_all(&self.plugins_dir)
            .map_err(|err| format!("creating plugin directory failed: {err}"))?;

        let previously_enabled: HashSet<PathBuf> = self
            .records
            .iter()
            .filter(|record| record.enabled())
            .map(|record| record.spec.entry_dir.clone())
            .collect();

        let mut records = Vec::new();
        let entries = fs::read_dir(&self.plugins_dir)
            .map_err(|err| format!("reading plugin directory failed: {err}"))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("reading plugin entry failed: {err}"))?;
            let path = entry.path();
            // Hidden folders are not plugins, for example one being installed.
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            if hidden || !path.is_dir() {
                continue;
            }
            records.push(load_record(path));
        }

        let mut id_counts = HashMap::new();
        for id in records
            .iter()
            .filter_map(|record| record.plugin.as_ref().and_then(DynPlugin::id))
        {
            *id_counts.entry(id.to_owned()).or_insert(0_usize) += 1;
        }
        for record in &mut records {
            let duplicate_id = record
                .plugin
                .as_ref()
                .and_then(DynPlugin::id)
                .filter(|id| id_counts.get(*id).copied().unwrap_or_default() > 1)
                .map(str::to_owned);
            if let Some(id) = duplicate_id {
                record.plugin = None;
                record.enabled = false;
                record.load_error = Some(format!(
                    "duplicate stable plugin id `{id}`; every control-plane participant must have a unique manifest id"
                ));
            } else if record.plugin.is_some() && previously_enabled.contains(&record.spec.entry_dir)
            {
                record.enabled = true;
            }
        }
        records.sort_by_key(|record| record.name().to_ascii_lowercase());
        self.records = records;
        self.advance_source_generation();
        Ok(())
    }

    pub fn reload_plugin(&mut self, index: usize) -> Result<(), String> {
        self.reload_plugin_using(index, load_record)
    }

    /// Reload an uninstalled update and restore its pre-update enabled state.
    /// The state is applied only after the replacement loads successfully.
    pub fn reload_plugin_with_enabled(
        &mut self,
        index: usize,
        enabled: bool,
    ) -> Result<(), String> {
        self.reload_plugin_using_with_enabled(index, Some(enabled), load_record)
    }

    pub(crate) fn reload_plugin_using(
        &mut self,
        index: usize,
        load: impl FnOnce(PathBuf) -> ManagedPlugin,
    ) -> Result<(), String> {
        self.reload_plugin_using_with_enabled(index, None, load)
    }

    pub(crate) fn reload_plugin_using_with_enabled(
        &mut self,
        index: usize,
        enabled_after_reload: Option<bool>,
        load: impl FnOnce(PathBuf) -> ManagedPlugin,
    ) -> Result<(), String> {
        let Some(record) = self.records.get_mut(index) else {
            return Err(format!("plugin index {index} is out of range"));
        };
        if let Some(plugin) = record.plugin.as_ref() {
            let active = plugin.active_source_sessions();
            if active > 0 {
                return Err(format!(
                    "cannot reload plugin '{}' while {active} camera source session(s) are open",
                    plugin.name()
                ));
            }
        }
        let was_enabled = enabled_after_reload.unwrap_or_else(|| record.enabled());
        let mut refreshed = load(record.spec.entry_dir.clone());
        let result = match &refreshed.load_error {
            Some(err) => Err(err.clone()),
            None => {
                refreshed.enabled = was_enabled && refreshed.plugin.is_some();
                Ok(())
            }
        };
        *record = refreshed;
        // A failed load still replaces the old record with its load-error
        // state, so stale source summaries must be invalidated in either case.
        self.advance_source_generation();
        result
    }

    pub fn unload_plugin(&mut self, index: usize) -> Result<(), String> {
        let Some(record) = self.records.get_mut(index) else {
            return Err(format!("plugin index {index} is out of range"));
        };
        if let Some(plugin) = record.plugin.as_ref() {
            let active = plugin.active_source_sessions();
            if active > 0 {
                return Err(format!(
                    "cannot unload plugin '{}' while {active} camera source session(s) are open",
                    plugin.name()
                ));
            }
        }
        let changed = record.plugin.is_some() || record.enabled || record.load_error.is_some();
        if record.enabled() {
            record.set_enabled(false);
        }
        record.plugin = None;
        record.enabled = false;
        record.load_error = None;
        if changed {
            self.advance_source_generation();
        }
        Ok(())
    }

    pub fn set_plugin_enabled(&mut self, index: usize, enabled: bool) -> Result<bool, String> {
        let Some(record) = self.records.get_mut(index) else {
            return Err(format!("plugin index {index} is out of range"));
        };
        if enabled && record.plugin.is_none() {
            return Err(format!("plugin '{}' is not loaded", record.name()));
        }
        Ok(record.set_enabled(enabled))
    }

    pub fn set_plugin_setting(
        &mut self,
        index: usize,
        key: &str,
        value: &Value,
    ) -> Result<bool, String> {
        let Some(record) = self.records.get_mut(index) else {
            return Err(format!("plugin index {index} is out of range"));
        };
        let plugin_name = record.name().to_owned();
        let Some(plugin) = record.plugin_mut() else {
            return Err(format!("plugin '{plugin_name}' is not loaded"));
        };
        let updated = plugin.set_setting_value(key, value)?;
        if updated {
            plugin.on_discontinuity(PluginDiscontinuity::SettingsChanged);
        }
        Ok(updated)
    }

    pub fn invoke_plugin_action(
        &mut self,
        index: usize,
        request: &PluginActionRequest,
        execution: &ExecutionContext,
    ) -> Result<(), String> {
        let Some(record) = self.records.get_mut(index) else {
            return Err(format!("plugin index {index} is out of range"));
        };
        let plugin_name = record.name().to_owned();
        let Some(plugin) = record.plugin_mut() else {
            return Err(format!("plugin '{plugin_name}' is not loaded"));
        };
        plugin.on_action(request, execution)
    }

    pub fn reset_plugin(&mut self, index: usize) -> Result<(), String> {
        let Some(record) = self.records.get_mut(index) else {
            return Err(format!("plugin index {index} is out of range"));
        };
        let plugin_name = record.name().to_owned();
        let Some(plugin) = record.plugin_mut() else {
            return Err(format!("plugin '{plugin_name}' is not loaded"));
        };
        plugin.reset();
        Ok(())
    }

    pub fn camera_source_summaries(
        &self,
        warnings: &mut Vec<String>,
    ) -> Vec<PluginCameraSourceSummary> {
        let mut summaries = Vec::new();
        let mut driver_owners = HashMap::<String, String>::new();
        let mut duplicate_driver_ids = HashSet::new();
        for (plugin_index, record) in self.records.iter().enumerate() {
            let Some(plugin) = record.plugin.as_ref() else {
                continue;
            };
            if !plugin.has_source_extension() {
                continue;
            }
            let plugin_name = plugin.name().to_owned();
            let summary: Result<PluginCameraSourceSummary, String> = (|| {
                let descriptor = plugin.source_descriptor()?;
                if descriptor.driver_id.trim().is_empty() {
                    return Err("camera source driver ID must not be empty".into());
                }
                let capabilities = capabilities_from_api(&plugin.source_capabilities()?);
                let devices = plugin
                    .source_devices()?
                    .iter()
                    .map(|device| {
                        device_from_api(
                            &descriptor.driver_id,
                            &descriptor.display_name,
                            &capabilities,
                            device,
                        )
                    })
                    .collect();
                Ok(PluginCameraSourceSummary {
                    plugin_index,
                    source_generation: self.source_generation,
                    plugin_id: plugin.id().map(str::to_owned),
                    plugin_name: plugin_name.clone(),
                    is_virtual: descriptor.is_virtual,
                    descriptor,
                    capabilities,
                    devices,
                })
            })();
            match summary {
                Ok(summary) => {
                    let driver_id = summary.driver_id().to_owned();
                    if let Some(first_owner) = driver_owners.get(&driver_id) {
                        duplicate_driver_ids.insert(driver_id.clone());
                        warnings.push(format!(
                            "camera sources '{first_owner}' and '{plugin_name}' declare duplicate driver ID '{driver_id}'; every source with this ID is ignored until the IDs are unique"
                        ));
                    } else {
                        driver_owners.insert(driver_id, plugin_name.clone());
                    }
                    summaries.push(summary);
                }
                Err(err) => warnings.push(format!(
                    "reading camera source metadata from {plugin_name} failed: {err}"
                )),
            }
        }
        // Never leave the first duplicate available while hiding later ones:
        // selecting by driver ID must not silently choose an arbitrary plugin.
        summaries.retain(|summary| !duplicate_driver_ids.contains(summary.driver_id()));
        summaries
    }

    pub fn ui_descriptors(&mut self, warnings: &mut Vec<String>) -> Vec<PluginUiDescriptor> {
        self.records
            .iter_mut()
            .enumerate()
            .map(|(index, record)| {
                let enabled = record.enabled();
                let entry_dir = record.spec.entry_dir.clone();
                let update = record.update_config().cloned();
                let name = record.name().to_owned();
                let description = record.description().to_owned();
                let help = record
                    .spec
                    .manifest
                    .as_ref()
                    .and_then(|manifest| manifest.help.clone())
                    .filter(|text| !text.trim().is_empty());
                let domain = record.domain().to_owned();
                let version = record.version().to_owned();
                let phase_label = record.phase_label();
                let status_label = record.status_label();
                let load_error = record.load_error().map(str::to_owned);
                let (
                    id,
                    input_kind,
                    capabilities,
                    dependencies,
                    declared_host_commands,
                    settings_schema,
                    setting_values,
                    status_entries,
                    has_control_extension,
                    has_source_extension,
                ) = if let Some(plugin) = record.plugin_mut() {
                    if let Err(err) = plugin.refresh_settings_schema_if_stale() {
                        warnings.push(format!("reading schema from {name} failed: {err}"));
                    }
                    let id = plugin.id().map(str::to_owned);
                    let input_kind = plugin.input_kind();
                    let capabilities = plugin.capabilities();
                    let dependencies = plugin.dependencies().to_vec();
                    let declared_host_commands = plugin.declared_host_commands().to_vec();
                    let settings_schema = plugin.settings_schema().clone();
                    let setting_values = plugin.snapshot_setting_values();
                    let status_entries = match plugin.status_entries_cached() {
                        Ok(entries) => entries,
                        Err(err) => {
                            warnings.push(format!("reading status from {name} failed: {err}"));
                            Vec::new()
                        }
                    };
                    let has_control_extension = plugin.has_control_extension();
                    let has_source_extension = plugin.has_source_extension();
                    (
                        id,
                        input_kind,
                        capabilities,
                        dependencies,
                        declared_host_commands,
                        settings_schema,
                        setting_values,
                        status_entries,
                        has_control_extension,
                        has_source_extension,
                    )
                } else {
                    (
                        record.spec.manifest.as_ref().and_then(|m| m.id.clone()),
                        PluginInput::FrameOnly,
                        PluginCapabilities::default(),
                        Vec::new(),
                        record
                            .spec
                            .manifest
                            .as_ref()
                            .map(|m| m.host_commands.clone())
                            .unwrap_or_default(),
                        SettingsSchema::default(),
                        HashMap::new(),
                        Vec::new(),
                        false,
                        record
                            .spec
                            .manifest
                            .as_ref()
                            .is_some_and(|manifest| manifest.provides_camera_source),
                    )
                };
                PluginUiDescriptor {
                    index,
                    entry_dir,
                    update,
                    name,
                    id,
                    description,
                    help,
                    domain,
                    version,
                    phase_label,
                    status_label,
                    load_error,
                    enabled,
                    input_kind,
                    capabilities,
                    dependencies,
                    declared_host_commands,
                    settings_schema,
                    setting_values,
                    status_entries,
                    has_control_extension,
                    has_source_extension,
                }
            })
            .collect()
    }

    /// Computes deterministic execution order for enabled plugins using Kahn
    /// topological sorting over `Plugin::dependencies()` (manifest IDs),
    /// ordered by `(phase_rank, record_index)`. Missing/disabled dependencies
    /// and dependency cycles produce warnings.
    pub fn resolve_execution_order(&self) -> (Vec<usize>, Vec<AnalysisWarning>) {
        let len = self.records.len();
        let mut warnings = Vec::new();
        let mut enabled_indices = Vec::new();
        let mut phase_rank = vec![0_u8; len];
        let mut loaded_ids: HashMap<&str, usize> = HashMap::new();

        for (index, record) in self.records.iter().enumerate() {
            let Some(plugin) = record.plugin() else {
                continue;
            };
            if let Some(id) = plugin.id() {
                loaded_ids.insert(id, index);
            }
            if record.enabled() {
                enabled_indices.push(index);
                phase_rank[index] = match plugin.input_kind() {
                    PluginInput::FrameOnly => 0,
                    PluginInput::RawEvents => 1,
                    PluginInput::DerivedData => 2,
                };
            }
        }

        let mut dependents = vec![Vec::<usize>::new(); len];
        let mut in_degree = vec![0_usize; len];
        for &record_idx in &enabled_indices {
            let plugin = self.records[record_idx]
                .plugin()
                .expect("enabled record has plugin");
            let mut seen_deps = HashSet::new();
            for dep_id in plugin.dependencies() {
                if !seen_deps.insert(dep_id.as_str()) {
                    continue;
                }
                match loaded_ids.get(dep_id.as_str()).copied() {
                    None => warnings.push(AnalysisWarning {
                        source: "plugin-runtime".into(),
                        severity: CoreSeverity::Warning,
                        message: format!(
                            "plugin '{}' depends on '{}', which is not loaded",
                            plugin.name(),
                            dep_id
                        ),
                    }),
                    Some(dep_idx) if !self.records[dep_idx].enabled() => {
                        warnings.push(AnalysisWarning {
                            source: "plugin-runtime".into(),
                            severity: CoreSeverity::Warning,
                            message: format!(
                                "plugin '{}' depends on '{}', which is disabled",
                                plugin.name(),
                                dep_id
                            ),
                        })
                    }
                    Some(dep_idx) if dep_idx == record_idx => {
                        warnings.push(AnalysisWarning {
                            source: "plugin-runtime".into(),
                            severity: CoreSeverity::Warning,
                            message: format!(
                                "plugin '{}' declares a dependency cycle on itself ('{}')",
                                plugin.name(),
                                dep_id
                            ),
                        });
                    }
                    Some(dep_idx) => {
                        dependents[dep_idx].push(record_idx);
                        in_degree[record_idx] += 1;
                    }
                }
            }
        }

        let mut ready = BinaryHeap::new();
        for &record_idx in &enabled_indices {
            if in_degree[record_idx] == 0 {
                ready.push(Reverse((phase_rank[record_idx], record_idx)));
            }
        }

        let mut ordered = Vec::with_capacity(enabled_indices.len());
        let mut visited = vec![false; len];
        while let Some(Reverse((_, u))) = ready.pop() {
            visited[u] = true;
            ordered.push(u);
            for &v in &dependents[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    ready.push(Reverse((phase_rank[v], v)));
                }
            }
        }

        if ordered.len() < enabled_indices.len() {
            let mut remaining: Vec<usize> = enabled_indices
                .into_iter()
                .filter(|&idx| !visited[idx])
                .collect();
            remaining.sort_by_key(|&idx| (phase_rank[idx], idx));
            let cycle_names: Vec<&str> = remaining
                .iter()
                .map(|&idx| self.records[idx].name())
                .collect();
            warnings.push(AnalysisWarning {
                source: "plugin-runtime".into(),
                severity: CoreSeverity::Warning,
                message: format!(
                    "plugin dependency cycle detected involving {}; falling back to phase order",
                    cycle_names.join(", ")
                ),
            });
            ordered.extend(remaining);
        }

        (ordered, warnings)
    }

    pub fn execute_pass(
        &mut self,
        frame: &PreviewFrame,
        raw_events: &[FfiCdEvent],
        pass: &AnalysisPassContext<'_>,
        output: &mut AnalysisOutput,
        context_data: &mut HashMap<String, Vec<u8>>,
        persistent_data: &mut HashMap<String, Vec<u8>>,
    ) {
        let (order, mut warnings) = self.resolve_execution_order();
        output.warnings.append(&mut warnings);
        for record_idx in order {
            let Some(plugin) = self.records[record_idx].plugin_mut() else {
                continue;
            };
            // Only RawEvents plugins receive the current frame's raw events —
            // declaring an input kind decides visibility cleanly across live
            // and offline execution.
            let events = if plugin.input_kind() == PluginInput::RawEvents {
                raw_events
            } else {
                &[]
            };
            plugin.process_frame(frame, events, pass, output, context_data, persistent_data);
        }
    }

    pub fn open_plugins_dir(&self) -> Result<(), String> {
        fs::create_dir_all(&self.plugins_dir)
            .map_err(|err| format!("creating plugin directory failed: {err}"))?;
        open_directory(&self.plugins_dir)
    }
}

pub fn camera_drivers(
    manager: Arc<Mutex<PluginManager>>,
) -> Vec<Box<dyn augur_core::camera::CameraDriver>> {
    let summaries = {
        let Ok(manager) = manager.lock() else {
            return Vec::new();
        };
        let mut warnings = Vec::new();
        manager.camera_source_summaries(&mut warnings)
    };
    summaries
        .into_iter()
        .map(|summary| {
            Box::new(PluginCameraDriver::direct(summary, Arc::clone(&manager)))
                as Box<dyn augur_core::camera::CameraDriver>
        })
        .collect()
}

/// Delivers a discontinuity to every loaded plugin. Host-managed enablement
/// state stays untouched while plugins reset or update internal state.
pub(crate) fn notify_plugins_of_discontinuity(
    manager: &mut PluginManager,
    reason: PluginDiscontinuity,
) {
    for record in manager.records_mut() {
        let Some(plugin) = record.plugin_mut() else {
            continue;
        };
        plugin.on_discontinuity(reason);
    }
}
