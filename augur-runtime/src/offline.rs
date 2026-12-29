use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use augur_core::{
    analysis::AnalysisWarning,
    io::{EventFormatRegistry, EventReader},
    pipeline::accumulate_compact_analysis_frame,
    replay::{RawReplayReadStats, ReplayFileInfo},
};
use augur_event_types::{CompactEvent, ExternalTriggerEvent, FetchError};
use augur_plugin_api::{
    ExecutionContext, ExecutionMode, HostDatasetKind, Image2dV1, RgbImage2dV1, Series1dV1,
    StreamMetadata, TableColumnValues, TableDatasetV1, TableSchema, CTX_STREAM_METADATA,
};
use image::{ImageFormat, RgbaImage};
use serde::Deserialize;

use crate::{
    collect_live_host_snapshots, AnalysisPassContext, EventHistoryMaterializationCache,
    HostSnapshotCache, LivePluginHostSnapshot, PluginEventHistory, PluginManager,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimestampWindow {
    pub start_us: u64,
    pub end_us: u64,
}

#[derive(Debug, Clone)]
pub struct TimestampWindower {
    next_start_us: u64,
    acq_time_us: u64,
    last_end_exclusive_us: u64,
    finished: bool,
}

impl TimestampWindower {
    pub fn new(t_start_us: u64, acq_time_us: u64, last_event_ts_us: u64) -> Self {
        Self {
            next_start_us: t_start_us,
            acq_time_us: acq_time_us.max(1),
            last_end_exclusive_us: last_event_ts_us.saturating_add(1),
            finished: false,
        }
    }
}

impl Iterator for TimestampWindower {
    type Item = TimestampWindow;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished || self.next_start_us >= self.last_end_exclusive_us {
            return None;
        }
        let start_us = self.next_start_us;
        let regular_end = start_us.saturating_add(self.acq_time_us);
        let end_us = regular_end.min(self.last_end_exclusive_us);
        self.next_start_us = regular_end;
        if end_us >= self.last_end_exclusive_us {
            self.finished = true;
        }
        Some(TimestampWindow { start_us, end_us })
    }
}

#[derive(Debug, Clone, Default)]
pub struct OfflineAnalysisConfig {
    pub t_start_us: Option<u64>,
    /// Exclusive end of the analyzed range: windows cover `[t_start, t_end)`.
    pub t_end_us: Option<u64>,
    pub acq_time_us: Option<u64>,
    pub acq_time_ms: Option<u64>,
    pub plugins: BTreeMap<String, OfflinePluginConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OfflinePluginConfig {
    pub enabled: Option<bool>,
    #[serde(default)]
    pub settings: BTreeMap<String, toml::Value>,
    #[serde(flatten)]
    pub inline_settings: BTreeMap<String, toml::Value>,
}

impl OfflineAnalysisConfig {
    pub fn from_toml_file(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|err| format!("reading {} failed: {err}", path.display()))?;
        toml::from_str(&text).map_err(|err| {
            format!(
                "offline analysis config {} is invalid: {err}",
                path.display()
            )
        })
    }

    fn acq_time_us_or_default(&self, default_ms: u64) -> u64 {
        self.acq_time_us
            .or_else(|| self.acq_time_ms.map(|ms| ms.saturating_mul(1_000)))
            .unwrap_or_else(|| default_ms.max(1).saturating_mul(1_000))
            .max(1)
    }
}

impl<'de> Deserialize<'de> for OfflineAnalysisConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawConfig {
            #[serde(default)]
            t_start_us: Option<u64>,
            #[serde(default)]
            t_end_us: Option<u64>,
            #[serde(default)]
            acq_time_us: Option<u64>,
            #[serde(default)]
            acq_time_ms: Option<u64>,
            #[serde(default)]
            plugins: BTreeMap<String, OfflinePluginConfig>,
        }

        let raw = RawConfig::deserialize(deserializer)?;
        Ok(Self {
            t_start_us: raw.t_start_us,
            t_end_us: raw.t_end_us,
            acq_time_us: raw.acq_time_us,
            acq_time_ms: raw.acq_time_ms,
            plugins: raw.plugins,
        })
    }
}

#[derive(Debug, Clone)]
pub struct OfflineAnalysisOptions {
    pub input_path: PathBuf,
    pub output_dir: PathBuf,
    pub plugins_dir: Option<PathBuf>,
    pub config: OfflineAnalysisConfig,
    pub stop: Option<Arc<AtomicBool>>,
    /// Optional identifier (e.g. analysis-run name) exposed to plugins via
    /// `ExecutionContext::session_id`.
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflineProgress {
    pub processed_windows: u64,
    pub total_windows: u64,
    pub window_start_us: u64,
    pub window_end_us: u64,
}

#[derive(Debug, Clone)]
pub struct OfflineAnalysisSummary {
    pub processed_windows: u64,
    pub exported_files: Vec<PathBuf>,
    pub host_snapshots: Vec<LivePluginHostSnapshot>,
    /// Dependency-graph warnings retained for the caller. They are resolved
    /// once after applying plugin enablement, rather than repeated per window.
    pub warnings: Vec<AnalysisWarning>,
    /// RAW payload traversal; excludes metadata probing and plugin range requests.
    pub raw_read_stats: Option<RawReplayReadStats>,
}

struct OfflineInput {
    reader: Box<dyn EventReader>,
}

impl OfflineInput {
    fn open(path: &Path) -> Result<Self, String> {
        Self::open_with_stop(path, None)
    }

    fn open_with_stop(path: &Path, stop: Option<&AtomicBool>) -> Result<Self, String> {
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err("offline analysis cancelled".into());
        }
        let reader = EventFormatRegistry::default_registry()
            .open_reader(path, stop)
            .map_err(|err| format!("opening replay failed: {err}"))?;
        if reader.event_count() == Some(0) {
            return Err("decoded replay contains no events".into());
        }
        Ok(Self { reader })
    }

    fn info(&self) -> &ReplayFileInfo {
        self.reader.info()
    }

    fn first_event_ts_us(&self) -> u64 {
        self.reader.first_event_ts_us()
    }

    fn last_event_ts_us(&self) -> u64 {
        self.reader.last_event_ts_us()
    }

    fn fetch_half_open(
        &mut self,
        start_us: u64,
        end_us: u64,
        stop: Option<&AtomicBool>,
    ) -> Result<(Vec<CompactEvent>, Vec<ExternalTriggerEvent>), String> {
        if start_us >= end_us {
            return Ok((Vec::new(), Vec::new()));
        }
        match self.reader.fetch_half_open(start_us, end_us, stop) {
            Ok(chunk) => {
                let events = chunk
                    .events
                    .into_iter()
                    .filter(|event| {
                        let ts = event.timestamp_us();
                        ts >= start_us && ts < end_us
                    })
                    .collect();
                let triggers = chunk
                    .triggers
                    .into_iter()
                    .filter(|trigger| {
                        trigger.timestamp_us >= start_us && trigger.timestamp_us < end_us
                    })
                    .collect();
                Ok((events, triggers))
            }
            Err(FetchError::OutOfTimeline) => Ok((Vec::new(), Vec::new())),
            Err(err) => Err(format!("fetching [{start_us}, {end_us}) failed: {err}")),
        }
    }

    fn raw_read_stats(&self) -> Option<RawReplayReadStats> {
        self.reader.raw_read_stats()
    }
}

/// Timeline metadata for a replay file, used to offer range selection
/// before an analysis run without keeping the file open.
#[derive(Debug, Clone)]
pub struct ReplayFileProbe {
    pub info: ReplayFileInfo,
    pub first_event_ts_us: u64,
    pub last_event_ts_us: u64,
}

pub fn probe_replay_file(path: &Path) -> Result<ReplayFileProbe, String> {
    let input = OfflineInput::open(path)?;
    Ok(ReplayFileProbe {
        first_event_ts_us: input.first_event_ts_us(),
        last_event_ts_us: input.last_event_ts_us(),
        info: input.info().clone(),
    })
}

pub fn run_offline_analysis(
    options: OfflineAnalysisOptions,
    progress: impl FnMut(OfflineProgress),
) -> Result<OfflineAnalysisSummary, String> {
    let plugins_dir = options.plugins_dir.clone();
    run_offline_analysis_with_plugin_manager(options, progress, move || {
        let mut manager =
            PluginManager::new(plugins_dir.unwrap_or_else(crate::default_plugins_dir));
        manager.scan_and_load()?;
        Ok(manager)
    })
}

fn run_offline_analysis_with_plugin_manager(
    options: OfflineAnalysisOptions,
    mut progress: impl FnMut(OfflineProgress),
    create_plugin_manager: impl FnOnce() -> Result<PluginManager, String>,
) -> Result<OfflineAnalysisSummary, String> {
    let mut input = OfflineInput::open_with_stop(&options.input_path, options.stop.as_deref())?;
    let info = input.info().clone();
    let acq_time_us = options.config.acq_time_us_or_default(1);
    let t_start_us = options
        .config
        .t_start_us
        .unwrap_or_else(|| input.first_event_ts_us());
    // Clamp the analyzed range to a configured exclusive end: the last
    // window may not reach past `t_end_us`, matching half-open semantics.
    let last_event_ts_us = match options.config.t_end_us {
        Some(t_end_us) => {
            if t_end_us <= t_start_us {
                return Err(format!(
                    "analysis range [{t_start_us}, {t_end_us}) us is empty; \
                     t_end_us must be greater than t_start_us"
                ));
            }
            input.last_event_ts_us().min(t_end_us - 1)
        }
        None => input.last_event_ts_us(),
    };
    let total_windows =
        TimestampWindower::new(t_start_us, acq_time_us, last_event_ts_us).count() as u64;

    let mut plugin_manager = create_plugin_manager()?;
    validate_configured_offline_plugins(&plugin_manager, &options.config)?;
    apply_offline_plugin_config(&mut plugin_manager, &options.config)?;
    for record in plugin_manager.records_mut() {
        if let Some(plugin) = record.plugin_mut() {
            plugin.reset();
        }
    }
    // Dependency declarations and enablement are fixed for the run. Validate
    // once so missing, disabled, and cyclic dependencies remain visible in the
    // summary without multiplying the same warning across analysis windows.
    let (_, warnings) = plugin_manager.resolve_execution_order();

    let retained_history_needed = plugin_manager.records().iter().any(|record| {
        record.enabled()
            && record
                .plugin()
                .is_some_and(|plugin| plugin.capabilities().retained_event_history)
    });

    let mut event_store = PluginEventHistory::default();
    let mut context_data = HashMap::<String, Vec<u8>>::new();
    let mut persistent_context_data = HashMap::<String, Vec<u8>>::new();
    let mut processed_windows = 0_u64;

    for window in TimestampWindower::new(t_start_us, acq_time_us, last_event_ts_us) {
        if options
            .stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed))
        {
            return Err("offline analysis cancelled".into());
        }

        let (events, triggers) =
            input.fetch_half_open(window.start_us, window.end_us, options.stop.as_deref())?;
        let frame = accumulate_compact_analysis_frame(
            &events,
            &triggers,
            info.width,
            info.height,
            window.start_us,
            window.end_us,
            retained_history_needed,
        );
        let raw_events = events;
        if retained_history_needed {
            event_store.push_frame(&frame);
        } else {
            event_store.clear();
        }

        context_data.clear();
        publish_stream_metadata(
            &mut context_data,
            StreamMetadata {
                sensor_width: info.width,
                sensor_height: info.height,
                driver_id: info.metadata.driver_id.clone().unwrap_or_default(),
                source_is_virtual: info.metadata.source_is_virtual.unwrap_or(false),
                pixel_pitch_nm: info.metadata.pixel_pitch_nm.unwrap_or(1.0),
                pixel_scale_calibrated: info.metadata.pixel_pitch_nm.is_some(),
                acq_time_ms: acq_time_us.div_ceil(1_000),
                event_store_budget_bytes: event_store.memory_budget_bytes(),
                record_sensor_telemetry: false,
                roi: Default::default(),
                masked_pixels: Vec::new(),
                active_filters: Vec::new(),
            },
        )?;

        let mut analysis_output = augur_core::analysis::AnalysisOutput::default();
        let history_cache = EventHistoryMaterializationCache::default();
        let execution = ExecutionContext {
            mode: ExecutionMode::OfflineAnalysis,
            effects_allowed: false,
            session_id: options.session_id.clone(),
        };
        let pass = AnalysisPassContext {
            event_store: &event_store,
            history_cache: &history_cache,
            execution: &execution,
        };
        plugin_manager.execute_pass(
            &frame,
            &raw_events,
            &pass,
            &mut analysis_output,
            &mut context_data,
            &mut persistent_context_data,
        );

        processed_windows = processed_windows.saturating_add(1);
        progress(OfflineProgress {
            processed_windows,
            total_windows,
            window_start_us: window.start_us,
            window_end_us: window.end_us,
        });
    }

    let host_snapshots =
        collect_live_host_snapshots(&plugin_manager, &mut HostSnapshotCache::default());
    let record = run_record(
        &options,
        &plugin_manager,
        (t_start_us, last_event_ts_us.saturating_add(1)),
        acq_time_us,
        processed_windows,
        &warnings,
    )?;
    export_outputs(
        &mut plugin_manager,
        &options.output_dir,
        &record,
        options.stop.as_ref(),
    )
    .map(|exported_files| OfflineAnalysisSummary {
        processed_windows,
        exported_files,
        host_snapshots,
        warnings,
        raw_read_stats: input.raw_read_stats(),
    })
}

/// Name of the file in every output folder that says how the results came about.
pub const RUN_RECORD_FILE: &str = "analysis.toml";

/// The configuration of a finished run, with everything that was a default
/// spelled out: `augur analyze <input> --config analysis.toml` repeats it. The
/// `[run]` table is for people and ignored when the file is read again.
fn run_record(
    options: &OfflineAnalysisOptions,
    plugin_manager: &PluginManager,
    (start_us, end_us): (u64, u64),
    acq_time_us: u64,
    processed_windows: u64,
    warnings: &[AnalysisWarning],
) -> Result<String, String> {
    let integer = |value: u64| {
        i64::try_from(value)
            .map(toml::Value::Integer)
            .map_err(|_| format!("{value} is too large for {RUN_RECORD_FILE}"))
    };
    let mut plugins = toml::Table::new();
    let mut versions = toml::Table::new();
    for record in plugin_manager.records() {
        let id = record.plugin().and_then(|plugin| plugin.id());
        let settings = id
            .and_then(|id| options.config.plugins.get(id))
            .or_else(|| options.config.plugins.get(record.name()))
            .filter(|_| record.enabled())
            .map(OfflinePluginConfig::setting_values)
            .unwrap_or_default();
        let mut entry = toml::Table::new();
        entry.insert("enabled".into(), record.enabled().into());
        if !settings.is_empty() {
            entry.insert(
                "settings".into(),
                toml::Value::Table(settings.into_iter().collect()),
            );
        }
        plugins.insert(record.name().to_owned(), entry.into());
        if record.enabled() {
            versions.insert(record.name().to_owned(), record.version().into());
        }
    }

    let input =
        fs::canonicalize(&options.input_path).unwrap_or_else(|_| options.input_path.clone());
    let mut run = toml::Table::new();
    run.insert("input".into(), input.display().to_string().into());
    if let Some(name) = &options.session_id {
        run.insert("name".into(), name.clone().into());
    }
    run.insert("augur_version".into(), env!("CARGO_PKG_VERSION").into());
    run.insert("windows".into(), integer(processed_windows)?);
    run.insert("plugin_versions".into(), versions.into());
    if !warnings.is_empty() {
        let warnings = warnings
            .iter()
            .map(|warning| format!("{}: {}", warning.source, warning.message).into())
            .collect();
        run.insert("warnings".into(), toml::Value::Array(warnings));
    }

    let mut document = toml::Table::new();
    document.insert("t_start_us".into(), integer(start_us)?);
    document.insert("t_end_us".into(), integer(end_us)?);
    document.insert("acq_time_us".into(), integer(acq_time_us)?);
    document.insert("run".into(), run.into());
    document.insert("plugins".into(), plugins.into());
    let text = toml::to_string_pretty(&document)
        .map_err(|err| format!("describing the analysis failed: {err}"))?;
    Ok(format!(
        "# How the results in this folder were computed. Repeat the analysis with:\n\
         #   augur analyze <recording> --config {RUN_RECORD_FILE} --out <new folder>\n\n{text}"
    ))
}

fn apply_offline_plugin_config(
    plugin_manager: &mut PluginManager,
    config: &OfflineAnalysisConfig,
) -> Result<(), String> {
    for record in plugin_manager.records_mut() {
        let plugin_id = record
            .plugin()
            .and_then(|plugin| plugin.id())
            .map(str::to_owned);
        let plugin_config = plugin_id
            .as_deref()
            .and_then(|id| config.plugins.get(id))
            .or_else(|| config.plugins.get(record.name()))
            .cloned();
        let Some(plugin_config) = plugin_config else {
            continue;
        };
        if let Some(enabled) = plugin_config.enabled {
            record.set_enabled(enabled);
        }
        let Some(plugin) = record.plugin_mut() else {
            continue;
        };
        for (key, value) in plugin_config.setting_values() {
            plugin.set_setting_value(&key, &toml_value_to_json(value)?)?;
        }
    }
    Ok(())
}

fn validate_configured_offline_plugins(
    plugin_manager: &PluginManager,
    config: &OfflineAnalysisConfig,
) -> Result<(), String> {
    for (name, plugin_config) in &config.plugins {
        if plugin_config.enabled == Some(false) {
            continue;
        }
        let Some(record) = plugin_manager.records().iter().find(|record| {
            record.name() == name
                || record
                    .plugin()
                    .and_then(|plugin| plugin.id())
                    .is_some_and(|id| id == name)
        }) else {
            return Err(format!(
                "offline analysis requires enabled plugin '{name}', but it was not found"
            ));
        };
        if let Some(error) = record.load_error() {
            return Err(format!(
                "offline analysis requires enabled plugin '{name}', but it failed to load: {error}"
            ));
        }
        if record.plugin().is_none() {
            return Err(format!(
                "offline analysis requires enabled plugin '{name}', but it is unavailable"
            ));
        }
    }
    Ok(())
}

impl OfflinePluginConfig {
    fn setting_values(&self) -> BTreeMap<String, toml::Value> {
        let mut values = self.inline_settings.clone();
        values.extend(self.settings.clone());
        values
    }
}

fn publish_stream_metadata(
    context_data: &mut HashMap<String, Vec<u8>>,
    metadata: StreamMetadata,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(&metadata)
        .map_err(|err| format!("serializing stream metadata failed: {err}"))?;
    context_data.insert(CTX_STREAM_METADATA.to_owned(), bytes);
    Ok(())
}

fn export_outputs(
    plugin_manager: &mut PluginManager,
    output_dir: &Path,
    record: &str,
    stop: Option<&Arc<AtomicBool>>,
) -> Result<Vec<PathBuf>, String> {
    if output_dir.exists() {
        return Err(format!(
            "output directory {} already exists; choose a new directory",
            output_dir.display()
        ));
    }
    let parent = output_dir.parent().unwrap_or_else(|| Path::new("."));
    let stem = output_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("analysis-output");
    let tmp_dir = parent.join(format!("{stem}.tmp-{}", std::process::id()));
    if tmp_dir.exists() {
        fs::remove_dir_all(&tmp_dir)
            .map_err(|err| format!("removing stale {} failed: {err}", tmp_dir.display()))?;
    }
    fs::create_dir_all(&tmp_dir)
        .map_err(|err| format!("creating {} failed: {err}", tmp_dir.display()))?;

    let export_result = fs::write(tmp_dir.join(RUN_RECORD_FILE), record)
        .map_err(|err| format!("writing {RUN_RECORD_FILE} failed: {err}"))
        .and_then(|()| export_outputs_to_tmp(plugin_manager, &tmp_dir, stop));
    match export_result {
        Ok(exported_files) => {
            fs::rename(&tmp_dir, output_dir).map_err(|err| {
                format!(
                    "moving {} to {} failed: {err}",
                    tmp_dir.display(),
                    output_dir.display()
                )
            })?;
            Ok(exported_files
                .into_iter()
                .map(|path| output_dir.join(path.file_name().unwrap_or_default()))
                .collect())
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&tmp_dir);
            Err(err)
        }
    }
}

fn export_outputs_to_tmp(
    plugin_manager: &mut PluginManager,
    output_dir: &Path,
    stop: Option<&Arc<AtomicBool>>,
) -> Result<Vec<PathBuf>, String> {
    let mut exported = Vec::new();
    for record in plugin_manager.records_mut() {
        if !record.enabled() {
            continue;
        }
        let Some(plugin) = record.plugin_mut() else {
            continue;
        };
        let registry = plugin.host_views()?;
        for descriptor in registry.datasets {
            if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return Err("offline analysis cancelled".into());
            }
            let Some(bytes) = plugin.host_view_dataset(&descriptor.id)? else {
                continue;
            };
            let plugin_slug = slugify(plugin.name());
            let dataset_slug = slugify(&descriptor.id);
            let path = match &descriptor.kind {
                HostDatasetKind::TableV1(schema) => {
                    let dataset = TableDatasetV1::from_bytes(&bytes).map_err(|err| {
                        format!("table dataset {} is invalid: {err}", descriptor.id)
                    })?;
                    dataset.validate_against_schema(schema)?;
                    let path = output_dir.join(format!("{plugin_slug}__{dataset_slug}.csv"));
                    export_table_csv_to_path(&path, schema, &dataset)?;
                    path
                }
                HostDatasetKind::Image2dV1 => {
                    let dataset = Image2dV1::from_bytes(&bytes).map_err(|err| {
                        format!("image dataset {} is invalid: {err}", descriptor.id)
                    })?;
                    let path = output_dir.join(format!("{plugin_slug}__{dataset_slug}.png"));
                    export_image_to_path(&path, &dataset)?;
                    path
                }
                HostDatasetKind::RgbImage2dV1 => {
                    let dataset = RgbImage2dV1::from_bytes(&bytes).map_err(|err| {
                        format!("RGB image dataset {} is invalid: {err}", descriptor.id)
                    })?;
                    let path = output_dir.join(format!("{plugin_slug}__{dataset_slug}.png"));
                    export_rgb_image_to_path(&path, &dataset)?;
                    path
                }
                HostDatasetKind::Series1dV1 => {
                    let dataset = Series1dV1::from_bytes(&bytes).map_err(|err| {
                        format!("series dataset {} is invalid: {err}", descriptor.id)
                    })?;
                    let path = output_dir.join(format!("{plugin_slug}__{dataset_slug}.json"));
                    let file = File::create(&path)
                        .map_err(|err| format!("creating {} failed: {err}", path.display()))?;
                    serde_json::to_writer_pretty(file, &dataset)
                        .map_err(|err| format!("writing {} failed: {err}", path.display()))?;
                    path
                }
            };
            exported.push(path);
        }
    }
    Ok(exported)
}

pub fn export_table_csv_to_path(
    path: &Path,
    schema: &TableSchema,
    dataset: &TableDatasetV1,
) -> Result<(), String> {
    let file =
        File::create(path).map_err(|err| format!("creating {} failed: {err}", path.display()))?;
    let mut writer = BufWriter::new(file);
    for (index, column) in schema.columns.iter().enumerate() {
        if index > 0 {
            writer.write_all(b",").map_err(|err| err.to_string())?;
        }
        write_csv_cell(&mut writer, &column.title).map_err(|err| err.to_string())?;
    }
    writer.write_all(b"\n").map_err(|err| err.to_string())?;

    for row in 0..dataset.row_count() {
        for (index, column) in schema.columns.iter().enumerate() {
            if index > 0 {
                writer.write_all(b",").map_err(|err| err.to_string())?;
            }
            let value = dataset
                .column(&column.id)
                .and_then(|column| table_cell_value(&column.values, row))
                .unwrap_or_default();
            write_csv_cell(&mut writer, &value).map_err(|err| err.to_string())?;
        }
        writer.write_all(b"\n").map_err(|err| err.to_string())?;
    }
    writer
        .flush()
        .map_err(|err| format!("writing {} failed: {err}", path.display()))
}

pub fn export_image_to_path(path: &Path, image: &Image2dV1) -> Result<(), String> {
    image.validate()?;
    let rgba = image_to_rgba(image)?;
    rgba.save_with_format(path, image_format_for(path)?)
        .map_err(|err| format!("saving {} failed: {err}", path.display()))
}

/// Writes the plugin's colours unchanged, without contrast or colour map.
pub fn export_rgb_image_to_path(path: &Path, image: &RgbImage2dV1) -> Result<(), String> {
    image.validate()?;
    image::save_buffer_with_format(
        path,
        &image.pixels,
        image.width,
        image.height,
        image::ColorType::Rgb8,
        image_format_for(path)?,
    )
    .map_err(|err| format!("saving {} failed: {err}", path.display()))
}

fn image_format_for(path: &Path) -> Result<ImageFormat, String> {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Ok(ImageFormat::Png),
        Some("tif") | Some("tiff") => Ok(ImageFormat::Tiff),
        _ => Err("image export path must end in .png, .tif, or .tiff".into()),
    }
}

fn image_to_rgba(image: &Image2dV1) -> Result<RgbaImage, String> {
    let finite_values: Vec<f32> = image
        .pixels
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    let min = finite_values
        .iter()
        .copied()
        .reduce(f32::min)
        .unwrap_or(0.0);
    let max = finite_values
        .iter()
        .copied()
        .reduce(f32::max)
        .unwrap_or(min);
    let scale = if max > min { 255.0 / (max - min) } else { 0.0 };
    let mut bytes = Vec::with_capacity(image.pixels.len() * 4);
    for value in &image.pixels {
        let gray = if value.is_finite() {
            ((*value - min) * scale).clamp(0.0, 255.0) as u8
        } else {
            0
        };
        bytes.extend_from_slice(&[gray, gray, gray, 255]);
    }
    RgbaImage::from_raw(image.width, image.height, bytes)
        .ok_or_else(|| "failed to build RGBA export image".to_owned())
}

fn table_cell_value(values: &TableColumnValues, row: usize) -> Option<String> {
    match values {
        TableColumnValues::U64(values) => values.get(row).map(ToString::to_string),
        TableColumnValues::I64(values) => values.get(row).map(ToString::to_string),
        TableColumnValues::F64(values) => values.get(row).map(ToString::to_string),
        TableColumnValues::String(values) => values.get(row).cloned(),
        TableColumnValues::Bool(values) => values.get(row).map(ToString::to_string),
    }
}

fn write_csv_cell(mut writer: impl Write, value: &str) -> std::io::Result<()> {
    let needs_quotes = value.contains([',', '"', '\n', '\r']);
    if !needs_quotes {
        return writer.write_all(value.as_bytes());
    }
    writer.write_all(b"\"")?;
    for (index, part) in value.split('"').enumerate() {
        if index > 0 {
            writer.write_all(b"\"\"")?;
        }
        writer.write_all(part.as_bytes())?;
    }
    writer.write_all(b"\"")
}

/// Inverse of `toml_value_to_json`, used by hosts that snapshot live JSON
/// plugin settings into an `OfflineAnalysisConfig`. JSON nulls have no TOML
/// representation and are skipped.
pub fn json_value_to_toml(value: &serde_json::Value) -> Option<toml::Value> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(value) => Some(toml::Value::Boolean(*value)),
        serde_json::Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Some(toml::Value::Integer(value))
            } else {
                value.as_f64().map(toml::Value::Float)
            }
        }
        serde_json::Value::String(value) => Some(toml::Value::String(value.clone())),
        serde_json::Value::Array(values) => Some(toml::Value::Array(
            values.iter().filter_map(json_value_to_toml).collect(),
        )),
        serde_json::Value::Object(map) => {
            let mut table = toml::value::Table::new();
            for (key, value) in map {
                if let Some(value) = json_value_to_toml(value) {
                    table.insert(key.clone(), value);
                }
            }
            Some(toml::Value::Table(table))
        }
    }
}

fn toml_value_to_json(value: toml::Value) -> Result<serde_json::Value, String> {
    let json = match value {
        toml::Value::String(value) => serde_json::Value::String(value),
        toml::Value::Integer(value) => serde_json::Value::Number(value.into()),
        toml::Value::Float(value) => serde_json::Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or_else(|| "TOML float value is not finite".to_owned())?,
        toml::Value::Boolean(value) => serde_json::Value::Bool(value),
        toml::Value::Datetime(value) => serde_json::Value::String(value.to_string()),
        toml::Value::Array(values) => serde_json::Value::Array(
            values
                .into_iter()
                .map(toml_value_to_json)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        toml::Value::Table(values) => {
            let mut map = serde_json::Map::new();
            for (key, value) in values {
                map.insert(key, toml_value_to_json(value)?);
            }
            serde_json::Value::Object(map)
        }
    };
    Ok(json)
}

fn slugify(value: &str) -> String {
    let slug: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if slug.trim_matches('_').is_empty() {
        "output".to_owned()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use augur_core::replay::RawFileCamera;
    use augur_event_types::EventSource;
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{atomic::AtomicBool, Arc, Mutex},
        time::SystemTime,
    };

    fn write_raw_fixture(path: &Path) {
        let mut body =
            b"% format EVT3;width=16;height=16\n% geometry 16x16\n% evt 3.0\n% end\n".to_vec();
        for timestamp in [10u16, 10, 12, 15, 15, 19, 20, 25] {
            for word in [0x8000, 0x6000 | timestamp, 1, 0x2801, 0xa001] {
                body.extend_from_slice(&word.to_le_bytes());
            }
        }
        fs::write(path, body).unwrap();
    }

    #[test]
    fn raw_offline_input_matches_expected_nonzero_half_open_windows() {
        let root = unique_temp_dir("offline-raw-forward");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("events.raw");
        write_raw_fixture(&path);
        let mut input = OfflineInput::open(&path).unwrap();
        for (start, end, expected) in [
            (12, 15, vec![12]),
            (15, 18, vec![15, 15]),
            (18, 20, vec![19]),
        ] {
            let (events, triggers) = input.fetch_half_open(start, end, None).unwrap();
            assert_eq!(
                events
                    .iter()
                    .map(|event| event.timestamp_us())
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                triggers
                    .iter()
                    .map(|trigger| trigger.timestamp_us)
                    .collect::<Vec<_>>(),
                expected
            );
        }
        assert_eq!(
            input.raw_read_stats().unwrap().decoded_bytes,
            input.info().data_len()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn raw_offline_analysis_clamps_configured_end_and_reports_single_traversal() {
        let root = unique_temp_dir("offline-raw-analysis");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("events.raw");
        write_raw_fixture(&path);
        let payload_len = RawFileCamera::open(&path).unwrap().2.data_len();
        let plugins = root.join("plugins");
        fs::create_dir(&plugins).unwrap();
        let mut windows = Vec::new();
        let summary = run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: path,
                output_dir: root.join("out"),
                plugins_dir: Some(plugins),
                config: OfflineAnalysisConfig {
                    t_start_us: Some(12),
                    t_end_us: Some(20),
                    acq_time_us: Some(3),
                    ..Default::default()
                },
                stop: None,
                session_id: None,
            },
            |progress| windows.push((progress.window_start_us, progress.window_end_us)),
        )
        .unwrap();
        assert_eq!(windows, [(12, 15), (15, 18), (18, 20)]);
        assert_eq!(summary.processed_windows, 3);
        assert_eq!(summary.raw_read_stats.unwrap().decoded_bytes, payload_len);
        assert!(summary.exported_files.is_empty());

        // The folder says how to repeat the run, also without other results.
        let record = OfflineAnalysisConfig::from_toml_file(&root.join("out/analysis.toml"));
        let record = record.unwrap();
        assert_eq!(
            (record.t_start_us, record.t_end_us, record.acq_time_us),
            (Some(12), Some(20), Some(3))
        );
        fs::remove_dir_all(root).unwrap();
    }

    struct ExportProbe {
        registry: Vec<u8>,
        dataset: Vec<u8>,
        series: Series1dV1,
    }

    unsafe extern "C" fn export_probe_process(
        instance: *mut std::ffi::c_void,
        frame: *const augur_plugin_api::FfiPreviewFrame,
        _: *mut augur_plugin_api::FfiOutputCallbacks,
        _: *mut augur_plugin_api::FfiPluginContext,
        _: *const augur_plugin_api::FfiEventStoreHandle,
    ) {
        use augur_plugin_api::Series1dPoint;
        // SAFETY: this fixture and the frame's slices remain owned by the host
        // throughout this synchronous callback. No descriptor is retained.
        let (probe, frame) = unsafe { (&mut *instance.cast::<ExportProbe>(), &*frame) };
        probe.series.lines[0].points.push(Series1dPoint {
            x: frame.window_start_us as f64,
            y: frame.window_end_us as f64,
        });
        for event in unsafe { frame.events.as_slice() } {
            probe.series.lines[1].points.push(Series1dPoint {
                x: event.timestamp_us() as f64,
                y: ((u64::from(event.x) << 17)
                    | (u64::from(event.y) << 1)
                    | u64::from(event.polarity)) as f64,
            });
        }
        for trigger in unsafe { frame.external_triggers.as_slice() } {
            probe.series.lines[2].points.push(Series1dPoint {
                x: trigger.timestamp_us as f64,
                y: f64::from(trigger.id) * 2.0 + f64::from(trigger.level),
            });
        }
        let total: u64 = unsafe { frame.pixels.as_slice() }
            .iter()
            .map(|&value| u64::from(value))
            .sum();
        probe.series.lines[3].points.push(Series1dPoint {
            x: frame.window_start_us as f64,
            y: total as f64,
        });
        probe.dataset = serde_json::to_vec(&probe.series).unwrap();
    }

    unsafe extern "C" fn empty_host_views(
        _: *const std::ffi::c_void,
        ptr: *mut *const u8,
        len: *mut usize,
    ) {
        const JSON: &[u8] = br#"{"datasets":[],"views":[]}"#;
        unsafe {
            *ptr = JSON.as_ptr();
            *len = JSON.len();
        }
    }

    struct StreamMetadataProbe {
        seen: Arc<Mutex<Vec<StreamMetadata>>>,
    }

    unsafe extern "C" fn stream_metadata_probe_process(
        instance: *mut std::ffi::c_void,
        _: *const augur_plugin_api::FfiPreviewFrame,
        _: *mut augur_plugin_api::FfiOutputCallbacks,
        context: *mut augur_plugin_api::FfiPluginContext,
        _: *const augur_plugin_api::FfiEventStoreHandle,
    ) {
        let probe = unsafe { &*instance.cast::<StreamMetadataProbe>() };
        let metadata = augur_plugin_api::HostContext::new(unsafe { &mut *context })
            .stream_metadata()
            .expect("offline pass publishes stream metadata");
        probe.seen.lock().unwrap().push(metadata);
    }

    unsafe extern "C" fn stream_metadata_probe_destroy(instance: *mut std::ffi::c_void) {
        drop(unsafe { Box::from_raw(instance.cast::<StreamMetadataProbe>()) });
    }

    fn stream_metadata_probe(seen: Arc<Mutex<Vec<StreamMetadata>>>) -> crate::ManagedPlugin {
        let mut vtable = crate::tests::test_vtable();
        vtable.process_frame = stream_metadata_probe_process;
        vtable.destroy = stream_metadata_probe_destroy;
        vtable.host_views = empty_host_views;
        let mut record = crate::tests::test_fixture_plugin(
            "stream-metadata-probe",
            Box::into_raw(Box::new(StreamMetadataProbe { seen })).cast(),
            vtable,
            augur_plugin_api::PluginInput::FrameOnly,
            Default::default(),
        );
        record.set_enabled(true);
        record
    }

    #[test]
    fn offline_stream_metadata_uses_recorded_provenance_or_legacy_unknowns() {
        use augur_core::{
            config::CameraConfig,
            metadata::{RecordingMetadata, RecordingSidecar},
        };

        let root = unique_temp_dir("offline-stream-provenance");
        fs::create_dir_all(&root).unwrap();
        for (label, provenance) in [
            ("virtual", Some(("recorded.virtual", true))),
            ("legacy", None),
        ] {
            let input = root.join(format!("{label}.csv"));
            fs::write(&input, "%geometry:8,8\n1,1,1,10\n").unwrap();
            if let Some((driver_id, source_is_virtual)) = provenance {
                RecordingSidecar::new(
                    CameraConfig::default(),
                    RecordingMetadata::default()
                        .with_driver_provenance(driver_id, source_is_virtual),
                )
                .save_to_path(input.with_extension("toml"))
                .expect("recorded provenance sidecar");
            }

            let seen = Arc::new(Mutex::new(Vec::new()));
            let mut manager = PluginManager::new(root.join("plugins"));
            manager
                .records
                .push(stream_metadata_probe(Arc::clone(&seen)));
            let summary = run_offline_analysis_with_plugin_manager(
                OfflineAnalysisOptions {
                    input_path: input,
                    output_dir: root.join(format!("out-{label}")),
                    plugins_dir: None,
                    config: OfflineAnalysisConfig::default(),
                    stop: None,
                    session_id: None,
                },
                |_| {},
                move || Ok(manager),
            )
            .expect("offline metadata probe run");
            assert_eq!(summary.processed_windows, 1);
            assert!(summary.warnings.is_empty());

            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            if let Some((driver_id, source_is_virtual)) = provenance {
                assert_eq!(seen[0].driver_id, driver_id);
                assert_eq!(seen[0].source_is_virtual, source_is_virtual);
            } else {
                assert_eq!(seen[0].driver_id, "");
                assert!(!seen[0].source_is_virtual);
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    unsafe extern "C" fn export_probe_registry(
        instance: *const std::ffi::c_void,
        ptr: *mut *const u8,
        len: *mut usize,
    ) {
        // SAFETY: the fixture owns these bytes until its single destruction.
        let probe = unsafe { &*instance.cast::<ExportProbe>() };
        unsafe {
            *ptr = probe.registry.as_ptr();
            *len = probe.registry.len();
        }
    }

    unsafe extern "C" fn export_probe_dataset(
        instance: *const std::ffi::c_void,
        _: augur_plugin_api::FfiString,
        ptr: *mut *const u8,
        len: *mut usize,
    ) -> bool {
        // SAFETY: the host copies the bytes before the next mutable plugin call.
        let probe = unsafe { &*instance.cast::<ExportProbe>() };
        unsafe {
            *ptr = probe.dataset.as_ptr();
            *len = probe.dataset.len();
        }
        true
    }

    unsafe extern "C" fn export_probe_destroy(instance: *mut std::ffi::c_void) {
        // SAFETY: the fixture was allocated once below and destroyed once by DynPlugin.
        drop(unsafe { Box::from_raw(instance.cast::<ExportProbe>()) });
    }

    fn export_probe() -> crate::ManagedPlugin {
        use augur_plugin_api::{
            HostDatasetDescriptor, HostViewRegistry, PluginInput, Series1dLine,
        };
        let registry = HostViewRegistry {
            datasets: vec![HostDatasetDescriptor {
                id: "probe".into(),
                kind: HostDatasetKind::Series1dV1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let probe = ExportProbe {
            registry: serde_json::to_vec(&registry).unwrap(),
            dataset: Vec::new(),
            series: Series1dV1 {
                lines: ["windows", "events", "triggers", "total_pixels"]
                    .into_iter()
                    .map(|name| Series1dLine {
                        name: name.into(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
        };
        let mut vtable = crate::tests::test_vtable();
        vtable.process_frame = export_probe_process;
        vtable.destroy = export_probe_destroy;
        vtable.host_views = export_probe_registry;
        vtable.host_view_dataset = export_probe_dataset;
        let mut record = crate::tests::test_fixture_plugin(
            "export-probe",
            Box::into_raw(Box::new(probe)).cast(),
            vtable,
            PluginInput::RawEvents,
            Default::default(),
        );
        record.set_enabled(true);
        record
    }

    #[test]
    fn rgb_images_are_exported_with_the_plugins_colours() {
        let root = unique_temp_dir("rgb-image-export");
        fs::create_dir_all(&root).unwrap();
        let image = RgbImage2dV1::new(2, 1, vec![10, 20, 30, 200, 100, 0]).unwrap();
        let path = root.join("picture.png");
        export_rgb_image_to_path(&path, &image).unwrap();
        let read = image::open(&path).unwrap().to_rgb8();
        assert_eq!(read.dimensions(), (2, 1));
        assert_eq!(read.into_raw(), image.pixels);
        assert!(export_rgb_image_to_path(&root.join("picture.bmp"), &image).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn forward_raw_and_headless_frames_produce_byte_identical_plugin_exports() {
        use augur_core::{pipeline::accumulate_compact_frame, replay::RawReplayEventSource};
        let root = unique_temp_dir("raw-plugin-export-parity");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("events.raw");
        write_raw_fixture(&path);
        let info = RawFileCamera::open(&path).unwrap().2;
        let reference = RawReplayEventSource::new(&path, info.clone());
        let mut forward = OfflineInput::open(&path).unwrap();
        let mut exports = Vec::new();
        for optimized in [false, true] {
            let mut manager = PluginManager::new(root.join("plugins"));
            manager.records.push(export_probe());
            let mut context = HashMap::new();
            let mut persistent = HashMap::new();
            let mut output = augur_core::analysis::AnalysisOutput::default();
            let history = PluginEventHistory::default();
            let execution = ExecutionContext {
                mode: ExecutionMode::OfflineAnalysis,
                effects_allowed: false,
                session_id: None,
            };
            for window in TimestampWindower::new(11, 3, 25) {
                let (events, triggers) = if optimized {
                    forward
                        .fetch_half_open(window.start_us, window.end_us, None)
                        .unwrap()
                } else {
                    match reference.fetch_range(window.start_us, window.end_us - 1) {
                        Ok(chunk) => (chunk.events, chunk.triggers),
                        Err(FetchError::OutOfTimeline) => (Vec::new(), Vec::new()),
                        Err(error) => panic!("{error}"),
                    }
                };
                let accumulator = if optimized {
                    accumulate_compact_analysis_frame
                } else {
                    accumulate_compact_frame
                };
                let frame = accumulator(
                    &events,
                    &triggers,
                    info.width,
                    info.height,
                    window.start_us,
                    window.end_us,
                    false,
                );
                let cache = EventHistoryMaterializationCache::default();
                let pass = AnalysisPassContext {
                    event_store: &history,
                    history_cache: &cache,
                    execution: &execution,
                };
                manager.records[0].plugin_mut().unwrap().process_frame(
                    &frame,
                    &events,
                    &pass,
                    &mut output,
                    &mut context,
                    &mut persistent,
                );
            }
            let paths = export_outputs(
                &mut manager,
                &root.join(if optimized { "forward" } else { "reference" }),
                "",
                None,
            )
            .unwrap();
            assert_eq!(paths.len(), 1);
            exports.push(fs::read(&paths[0]).unwrap());
        }
        assert_eq!(exports[0], exports[1]);
        let data: Series1dV1 = serde_json::from_slice(&exports[1]).unwrap();
        assert_eq!(data.lines[0].points.len(), 5);
        assert_eq!(data.lines[1].points.len(), 6);
        assert_eq!(data.lines[2].points.len(), 6);
        assert_eq!(
            data.lines[3]
                .points
                .iter()
                .map(|point| point.y)
                .sum::<f64>(),
            6.0
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn windower_emits_half_open_partial_tail() {
        let windows: Vec<_> = TimestampWindower::new(10, 5, 21).collect();
        assert_eq!(
            windows,
            vec![
                TimestampWindow {
                    start_us: 10,
                    end_us: 15
                },
                TimestampWindow {
                    start_us: 15,
                    end_us: 20
                },
                TimestampWindow {
                    start_us: 20,
                    end_us: 22
                }
            ]
        );
    }

    #[test]
    fn offline_analysis_clamps_windows_to_configured_end() {
        let root = unique_temp_dir("offline-range");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(
            &input,
            "%geometry:8,8\n1,1,1,10\n2,1,0,11\n3,1,1,15\n4,2,1,25\n",
        )
        .expect("write csv replay");
        let plugins_dir = root.join("plugins");
        fs::create_dir_all(&plugins_dir).expect("plugins dir");

        let mut windows = Vec::new();
        let summary = run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: input,
                output_dir: root.join("out"),
                plugins_dir: Some(plugins_dir),
                config: OfflineAnalysisConfig {
                    t_start_us: Some(10),
                    t_end_us: Some(20),
                    acq_time_us: Some(5),
                    ..OfflineAnalysisConfig::default()
                },
                stop: None,
                session_id: None,
            },
            |progress| windows.push((progress.window_start_us, progress.window_end_us)),
        )
        .expect("offline run");

        assert_eq!(summary.processed_windows, 2);
        assert_eq!(windows, vec![(10, 15), (15, 20)]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn offline_summary_retains_one_missing_dependency_warning_across_windows() {
        let root = unique_temp_dir("offline-dependency-warnings");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(&input, "%geometry:8,8\n1,1,1,10\n2,1,0,11\n3,1,1,12\n")
            .expect("write csv replay");

        let mut vtable = crate::tests::test_vtable();
        vtable.host_views = empty_host_views;
        let mut record = crate::tests::test_fixture_plugin(
            "dependency-consumer",
            std::ptr::null_mut(),
            vtable,
            augur_plugin_api::PluginInput::FrameOnly,
            Default::default(),
        );
        record.spec.manifest.as_mut().unwrap().id = Some("consumer".into());
        let plugin = record.plugin_mut().unwrap();
        plugin.manifest.id = Some("consumer".into());
        plugin.cached_dependencies = vec!["missing.dependency".into()];
        record.set_enabled(true);
        let mut manager = PluginManager::new(root.join("plugins"));
        manager.records.push(record);

        let summary = run_offline_analysis_with_plugin_manager(
            OfflineAnalysisOptions {
                input_path: input,
                output_dir: root.join("out"),
                plugins_dir: None,
                config: OfflineAnalysisConfig {
                    acq_time_us: Some(1),
                    ..Default::default()
                },
                stop: None,
                session_id: None,
            },
            |_| {},
            move || Ok(manager),
        )
        .expect("dependency warnings do not reject offline analysis");

        assert!(summary.processed_windows > 1);
        assert_eq!(summary.warnings.len(), 1);
        assert!(summary.warnings[0].message.contains("missing.dependency"));
        assert!(summary.warnings[0].message.contains("not loaded"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn offline_analysis_rejects_empty_range() {
        let root = unique_temp_dir("offline-empty-range");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(&input, "%geometry:8,8\n1,1,1,10\n").expect("write csv replay");
        let plugins_dir = root.join("plugins");
        fs::create_dir_all(&plugins_dir).expect("plugins dir");

        let err = run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: input,
                output_dir: root.join("out"),
                plugins_dir: Some(plugins_dir),
                config: OfflineAnalysisConfig {
                    t_start_us: Some(20),
                    t_end_us: Some(20),
                    ..OfflineAnalysisConfig::default()
                },
                stop: None,
                session_id: None,
            },
            |_| {},
        )
        .expect_err("empty range must be rejected");
        assert!(err.contains("range"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn offline_analysis_rejects_a_missing_enabled_plugin() {
        let root = unique_temp_dir("offline-missing-plugin");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(&input, "%geometry:8,8\n1,1,1,10\n").expect("write csv replay");
        let plugins_dir = root.join("plugins");
        fs::create_dir_all(&plugins_dir).expect("plugins dir");
        let mut plugins = BTreeMap::new();
        plugins.insert(
            "required-analysis".to_owned(),
            OfflinePluginConfig {
                enabled: Some(true),
                ..OfflinePluginConfig::default()
            },
        );

        let error = run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: input,
                output_dir: root.join("out"),
                plugins_dir: Some(plugins_dir),
                config: OfflineAnalysisConfig {
                    plugins,
                    ..OfflineAnalysisConfig::default()
                },
                stop: None,
                session_id: None,
            },
            |_| {},
        )
        .expect_err("a missing enabled plugin must fail closed");

        assert!(
            error.contains("required-analysis"),
            "unexpected error: {error}"
        );
        assert!(error.contains("not found"), "unexpected error: {error}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn offline_analysis_allows_a_missing_explicitly_disabled_plugin() {
        let root = unique_temp_dir("offline-disabled-plugin");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(&input, "%geometry:8,8\n1,1,1,10\n").expect("write csv replay");
        let plugins_dir = root.join("plugins");
        fs::create_dir_all(&plugins_dir).expect("plugins dir");
        let mut plugins = BTreeMap::new();
        plugins.insert(
            "disabled-analysis".to_owned(),
            OfflinePluginConfig {
                enabled: Some(false),
                ..OfflinePluginConfig::default()
            },
        );

        run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: input,
                output_dir: root.join("out"),
                plugins_dir: Some(plugins_dir),
                config: OfflineAnalysisConfig {
                    plugins,
                    ..OfflineAnalysisConfig::default()
                },
                stop: None,
                session_id: None,
            },
            |_| {},
        )
        .expect("an explicitly disabled plugin is optional");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn offline_analysis_rejects_an_enabled_plugin_that_failed_to_load() {
        let root = unique_temp_dir("offline-load-failure");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(&input, "%geometry:8,8\n1,1,1,10\n").expect("write csv replay");
        let plugins_dir = root.join("plugins");
        let broken_dir = plugins_dir.join("broken");
        fs::create_dir_all(&broken_dir).expect("broken plugin directory");
        fs::write(
            broken_dir.join("plugin.toml"),
            r#"
id = "broken.plugin"
name = "Broken Plugin"
version = "1.0.0"
description = "Missing library fixture"
domain = "test"
library = "missing_library"
"#,
        )
        .expect("broken manifest");
        let mut plugins = BTreeMap::new();
        plugins.insert(
            "Broken Plugin".to_owned(),
            OfflinePluginConfig {
                enabled: Some(true),
                ..OfflinePluginConfig::default()
            },
        );

        let error = run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: input,
                output_dir: root.join("out"),
                plugins_dir: Some(plugins_dir),
                config: OfflineAnalysisConfig {
                    plugins,
                    ..OfflineAnalysisConfig::default()
                },
                stop: None,
                session_id: None,
            },
            |_| {},
        )
        .expect_err("a required load failure must fail closed");

        assert!(error.contains("Broken Plugin"), "unexpected error: {error}");
        assert!(
            error.contains("failed to load"),
            "unexpected error: {error}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn probe_reports_event_timeline_bounds() {
        let root = unique_temp_dir("offline-probe");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(&input, "%geometry:8,8\n1,1,1,10\n2,1,0,11\n3,1,1,15\n")
            .expect("write csv replay");

        let probe = probe_replay_file(&input).expect("probe");
        assert_eq!(probe.first_event_ts_us, 10);
        assert_eq!(probe.last_event_ts_us, 15);
        assert_eq!(probe.info.width, 8);
        assert_eq!(probe.info.height, 8);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn toml_plugin_config_supports_inline_and_nested_settings() {
        let config: OfflineAnalysisConfig = toml::from_str(
            r#"
            acq_time_ms = 2
            t_end_us = 42

            [plugins.demo]
            enabled = true
            threshold = 1.5

            [plugins.demo.settings]
            mode = "fast"
            "#,
        )
        .expect("config");
        let settings = config.plugins["demo"].setting_values();
        assert_eq!(config.acq_time_us_or_default(1), 2_000);
        assert_eq!(config.t_end_us, Some(42));
        assert_eq!(settings["threshold"].as_float(), Some(1.5));
        assert_eq!(settings["mode"].as_str(), Some("fast"));
    }

    #[test]
    fn offline_analysis_repeated_runs_are_byte_identical_without_plugins() {
        let root = unique_temp_dir("offline-determinism");
        fs::create_dir_all(&root).expect("temp root");
        let input = root.join("events.csv");
        fs::write(&input, "%geometry:8,8\n1,1,1,10\n2,1,0,11\n3,1,1,15\n")
            .expect("write csv replay");

        let plugins_dir = root.join("plugins");
        fs::create_dir_all(&plugins_dir).expect("plugins dir");
        let first_out = root.join("out-a");
        let second_out = root.join("out-b");
        let config = OfflineAnalysisConfig {
            t_start_us: Some(10),
            acq_time_us: Some(3),
            ..OfflineAnalysisConfig::default()
        };

        let first = run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: input.clone(),
                output_dir: first_out.clone(),
                plugins_dir: Some(plugins_dir.clone()),
                config: config.clone(),
                stop: Some(Arc::new(AtomicBool::new(false))),
                session_id: None,
            },
            |_| {},
        )
        .expect("first offline run");
        let second = run_offline_analysis(
            OfflineAnalysisOptions {
                input_path: input,
                output_dir: second_out.clone(),
                plugins_dir: Some(plugins_dir),
                config,
                stop: Some(Arc::new(AtomicBool::new(false))),
                session_id: None,
            },
            |_| {},
        )
        .expect("second offline run");

        assert_eq!(first.processed_windows, second.processed_windows);
        assert_eq!(dir_fingerprint(&first_out), dir_fingerprint(&second_out));
        let _ = fs::remove_dir_all(root);
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "augur-runtime-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    fn dir_fingerprint(path: &Path) -> Vec<(String, Vec<u8>)> {
        let mut entries = Vec::new();
        collect_dir_fingerprint(path, path, &mut entries);
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        entries
    }

    fn collect_dir_fingerprint(root: &Path, path: &Path, entries: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(path).expect("read output dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                collect_dir_fingerprint(root, &path, entries);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .expect("entry should live under root")
                    .to_string_lossy()
                    .into_owned();
                entries.push((relative, fs::read(path).expect("read output file")));
            }
        }
    }
}
