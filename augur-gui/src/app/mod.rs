mod camera_selection;
mod camera_session;
mod capture_replay;
mod host_view_dock;
mod investigation_panel;
mod plugin_analysis;
#[cfg(test)]
mod tests;
mod ui_shell;

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use augur_core::{
    analysis::{AnalysisOutput, AnalysisWarning, Overlay},
    camera::{CameraCapabilities, CameraDriverRegistry, DeviceInfo},
    config::{CameraConfig, GlobalSettingsConfig},
    io::{OpenedReplaySession, ReplaySourceHandle},
    pipeline::{PipelineController, PipelineStatsSnapshot, PreviewFrame},
    replay::{ReplayControls, ReplayFileInfo},
};
use augur_event_types::ExternalTriggerEvent;
use augur_plugin_api::{
    ActionScopePayload, ExecutionContext, SensorMonitoringV1, SettingsSchema, StreamMetadata,
};
use augur_runtime::{
    default_plugins_dir, LiveAnalysisReceiver, LiveAnalysisWorker, LivePluginControlStatus,
    LivePluginHostSnapshot, PluginUiDescriptor,
};

use crate::{
    analysis_runs::AnalysisRunsState,
    export_dialog::ExportDialog,
    host_views::{HostViewRenderState, ResolvedHostView, ResolvedHostViewRegistry},
    inspection_3d::{Investigation3dRenderer, Investigation3dScene},
    investigation::{Investigation2dPoint, InvestigationLayout, InvestigationState},
    preview_perf::PreviewPerfStats,
    preview_renderer::{PreviewDisplayTexture, PreviewRenderer},
    python_ingress::PythonIngressServer,
    render_backend::ActiveRendererInfo,
    statistics::{RecordingReport, Statistics},
    viewer_tools::PixelScale,
    viewer_widget::{AppMode, PluginPictures, ViewerOutput, ViewerReplayState, ViewerState},
};

pub(crate) use camera_session::remember_local_time_zone;
use camera_session::{
    default_camera_registry, format_timestamp_now, sensor_bias_readback_v1,
    CameraConfigurationSession, PendingCameraConfiguration, PluginRecordingFinalizeTask,
    PluginRecordingSession,
};
use capture_replay::{derived_replay_preview_interval_ms, ReplayFrameSnapshot};
use host_view_dock::{HostDatasetCacheEntry, HostViewWindowChannels};

pub(super) const SETTINGS_PANEL_WIDTH: f32 = 256.0;
pub(super) const ANALYSIS_PANEL_WIDTH: f32 = 300.0;
pub(super) const EVENT_STORE_MEBIBYTE: usize = 1024 * 1024;
pub(crate) const PANEL_ROUNDING: f32 = 6.0;
// Not `augur_gui.theme_preference`: older versions stored the theme they had
// detected at the first start there, as if the user had chosen it.
pub(super) const UI_THEME_STORAGE_KEY: &str = "augur_gui.theme";
pub(super) const DOCK_HEIGHT_STORAGE_KEY: &str = "augur_gui.dock_height";
pub(super) const DOCK_OPEN_STORAGE_KEY: &str = "augur_gui.dock_open";
pub(super) const DOCK_TABS_STORAGE_KEY: &str = "augur_gui.dock_tabs";
pub(super) const DOCK_ACTIVE_STORAGE_KEY: &str = "augur_gui.dock_active";
pub(super) const ENABLED_PLUGINS_STORAGE_KEY: &str = "augur_gui.enabled_plugins";
pub(super) const PLUGIN_PICKER_SEEN_STORAGE_KEY: &str = "augur_gui.plugin_picker_seen";
pub(super) const KNOWN_PLUGINS_STORAGE_KEY: &str = "augur_gui.known_plugins";
pub(super) const NEW_PLUGINS_STORAGE_KEY: &str = "augur_gui.new_plugins";
pub(super) const DOCK_DEFAULTS_SEEDED_STORAGE_KEY: &str = "augur_gui.dock_defaults_seeded";
pub(super) const DOCK_DEFAULT_HEIGHT: f32 = 220.0;
pub(super) const DOCK_MIN_HEIGHT: f32 = 120.0;
pub(super) const DOCK_MAX_SCREEN_FRACTION: f32 = 0.45;
/// Space reserved on the right of the dock tab strip for its controls
/// (pop out / maximize / collapse), so tabs can never push them out of view.
pub(super) const DOCK_CONTROLS_WIDTH: f32 = 92.0;
/// Lower bound for the scrollable tab strip on very narrow layouts.
pub(super) const DOCK_MIN_TAB_STRIP_WIDTH: f32 = 80.0;
pub(super) const REPLAY_FRAME_HISTORY_CAPACITY: usize = 8;
/// Poll cadence for plugin datasets that update from their own threads
/// (serial readers, mocks) while no camera/replay stream drives repaints.
pub(super) const HOST_VIEW_LIVE_POLL_INTERVAL: Duration = Duration::from_millis(50);
pub(super) const RAW_EVENTS_ON_LAYER_ID: &str = "host.raw_events.on";
pub(super) const RAW_EVENTS_OFF_LAYER_ID: &str = "host.raw_events.off";
pub(super) const RAW_EVENTS_ON_COLOR: [u8; 4] = crate::theme::RAW_EVENT_ON_RGBA;
pub(super) const RAW_EVENTS_OFF_COLOR: [u8; 4] = crate::theme::RAW_EVENT_OFF_RGBA;

pub(super) fn short_source_label(path_or_label: &str) -> String {
    if path_or_label.starts_with("Python:") {
        return path_or_label.to_owned();
    }
    PathBuf::from(path_or_label)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path_or_label.to_owned())
}

/// Where recordings go until the user picks a place.
///
/// A start from a terminal uses the current folder. A double-clicked app has
/// the root of the file system as its current folder, which is not writable.
pub(super) fn default_recording_dir(cwd: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    match (cwd, home) {
        (Some(cwd), _) if cwd.parent().is_some() => cwd,
        (_, Some(home)) => home.join("AugurRS"),
        (Some(cwd), None) => cwd,
        (None, None) => PathBuf::from("."),
    }
}

pub(super) fn camera_source_label(info: &DeviceInfo) -> String {
    // Not `info.compatible`: that is the raw list of driver match strings.
    info.model.clone()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum UiThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl UiThemePreference {
    pub(super) const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    /// The pinned theme, or `None` to follow the desktop.
    pub(super) fn theme_mode(self) -> Option<crate::theme::ThemeMode> {
        match self {
            Self::System => None,
            Self::Light => Some(crate::theme::ThemeMode::Light),
            Self::Dark => Some(crate::theme::ThemeMode::Dark),
        }
    }
}

pub(super) fn process_interval_for_layout(
    layout: InvestigationLayout,
    preview_interval_ms: u64,
    point_cloud_interval_ms: u64,
) -> Duration {
    match layout {
        InvestigationLayout::Preview2dOnly => Duration::from_millis(preview_interval_ms),
        InvestigationLayout::Split2d3d => {
            Duration::from_millis(preview_interval_ms.min(point_cloud_interval_ms))
        }
        InvestigationLayout::Inspection3dOnly => Duration::from_millis(point_cloud_interval_ms),
    }
}

pub(super) fn viewport_stream_active(mode: AppMode, replay: ViewerReplayState) -> bool {
    matches!(mode, AppMode::Previewing | AppMode::Recording)
        || (mode == AppMode::Replaying
            && replay.active
            && ((!replay.paused && !replay.finished) || replay.stepping))
}

pub(super) fn child_viewport_repaint_after(
    stream_active: bool,
    replay_open_task_active: bool,
    process_interval: Duration,
    preview_interval_ms: u64,
) -> Option<Duration> {
    let mut repaint_after =
        replay_open_task_active.then_some(Duration::from_millis(preview_interval_ms));
    if stream_active {
        repaint_after = Some(
            repaint_after
                .map(|existing| existing.min(process_interval))
                .unwrap_or(process_interval),
        );
    }
    repaint_after
}

pub(super) fn request_root_repaint(ctx: &egui::Context) {
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

pub(super) fn mib_to_bytes(mib: u64) -> usize {
    mib.saturating_mul(EVENT_STORE_MEBIBYTE as u64)
        .min(usize::MAX as u64) as usize
}

pub(super) fn interval_ms_to_hz(interval_ms: u64) -> f64 {
    1000.0 / interval_ms.max(1) as f64
}

pub(super) fn hz_to_interval_ms(hz: f64, hz_range: std::ops::RangeInclusive<f64>) -> u64 {
    let hz = hz.clamp(*hz_range.start(), *hz_range.end());
    (1000.0 / hz).round().max(1.0) as u64
}

#[derive(Debug, Clone)]
pub(super) struct SavedLiveState {
    pub(super) config: CameraConfig,
    pub(super) mask_file: String,
    pub(super) active_driver_id: Option<String>,
    pub(super) selected_device_id: Option<String>,
    pub(super) active_source_is_virtual: bool,
    pub(super) active_source_decoded_recording: bool,
    pub(super) camera_info: Option<DeviceInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NaturalEofAnalysis {
    /// The final displayed frame was dispatched under this fresh epoch. Older
    /// worker results cannot complete natural EOF finalization.
    AwaitingResult(u64),
    /// That exact worker result has been applied and may remain visible in
    /// Idle; no reset/epoch bump follows it.
    Applied,
}

pub(super) struct ReplayOpenTask {
    pub(super) path: PathBuf,
    pub(super) saved_live_state: SavedLiveState,
    pub(super) rx: mpsc::Receiver<Result<OpenedReplaySession, String>>,
    pub(super) _cancel: ReplayOpenCancel,
}

pub(super) struct ReplayOpenCancel(Arc<AtomicBool>);

impl Drop for ReplayOpenCancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub(super) struct TiffStackExportTask {
    pub(super) output_path: PathBuf,
    pub(super) rx: mpsc::Receiver<Result<usize, String>>,
}

pub(super) struct PopupSharedData {
    pub(super) viewer: ViewerState,
    pub(super) investigation_renderer: Investigation3dRenderer,
    pub(super) investigation_points_2d: Vec<Investigation2dPoint>,
    pub(super) investigation_scene_3d: Arc<Investigation3dScene>,
    pub(super) texture: Option<PreviewDisplayTexture>,
    pub(super) plugin_pictures: PluginPictures,
    pub(super) frame: Option<PreviewFrame>,
    pub(super) time_surface_hover_value: Option<u8>,
    pub(super) overlays: Vec<Overlay>,
    pub(super) camera_info: Option<DeviceInfo>,
    pub(super) virtual_sources: Vec<(String, String)>,
    pub(super) last_recording: Option<RecordingReport>,
    pub(super) pixel_scale: PixelScale,
    pub(super) config: CameraConfig,
    pub(super) mode: AppMode,
    pub(super) settings_locked: bool,
    pub(super) pipeline_stats: Option<PipelineStatsSnapshot>,
    pub(super) replay: ViewerReplayState,
    pub(super) analysis_warnings: Vec<AnalysisWarning>,
    pub(super) analysis_notice: Option<String>,
    pub(super) config_dirty: bool,
    pub(super) acq_dirty: bool,
    pub(super) replay_open_task_active: bool,
    pub(super) replay_notice: Option<String>,
    pub(super) last_error: Option<String>,
    pub(super) external_streaming: bool,
    pub(super) external_streaming_label: String,
    pub(super) preview_interval_ms: u64,
    pub(super) point_cloud_interval_ms: u64,
    pub(super) close_requested: bool,
    pub(super) output: Option<ViewerOutput>,
}

impl Default for PopupSharedData {
    fn default() -> Self {
        let global_defaults = GlobalSettingsConfig::default();
        Self {
            viewer: ViewerState::default(),
            investigation_renderer: Investigation3dRenderer::Disabled,
            investigation_points_2d: Vec::new(),
            investigation_scene_3d: Arc::default(),
            texture: None,
            plugin_pictures: PluginPictures::default(),
            frame: None,
            time_surface_hover_value: None,
            overlays: Vec::new(),
            camera_info: None,
            virtual_sources: Vec::new(),
            last_recording: None,
            pixel_scale: PixelScale::default(),
            config: CameraConfig::default(),
            mode: AppMode::Idle,
            settings_locked: false,
            pipeline_stats: None,
            replay: ViewerReplayState::default(),
            analysis_warnings: Vec::new(),
            analysis_notice: None,
            config_dirty: false,
            acq_dirty: false,
            replay_open_task_active: false,
            replay_notice: None,
            last_error: None,
            external_streaming: false,
            external_streaming_label: String::new(),
            preview_interval_ms: global_defaults.preview_interval_ms,
            point_cloud_interval_ms: global_defaults.point_cloud_interval_ms,
            close_requested: false,
            output: None,
        }
    }
}

/// Which producer's plugin host-view snapshots the workspace currently shows:
/// the live worker's approximate preview or a finished analysis run's exact
/// results. `None` means no plugin output at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RuntimeSnapshotSource {
    Worker,
    Run(u64),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct InvestigationSceneCacheKey {
    pub(super) investigation: InvestigationState,
    pub(super) raw_history: (u64, u32, usize),
    pub(super) frame: Option<(u16, u16, u64, u64)>,
    pub(super) sensor: (u16, u16),
    pub(super) views: Vec<ResolvedHostView>,
    pub(super) datasets: Vec<(crate::host_views::ResolvedHostDataset, u64)>,
}

pub struct CameraApp {
    pub(super) config: CameraConfig,
    pub(super) output_path: String,
    pub(super) always_timestamp: bool,
    pub(super) replay_path: Option<String>,
    pub(super) mode: AppMode,
    pub(super) controller: Option<PipelineController>,
    pub(super) texture: Option<PreviewDisplayTexture>,
    pub(super) preview_renderer: PreviewRenderer,
    pub(super) investigation_renderer: Investigation3dRenderer,
    pub(super) investigation_scene_cache:
        Option<(InvestigationSceneCacheKey, Arc<Investigation3dScene>)>,
    pub(super) preview_perf: PreviewPerfStats,
    pub(super) renderer_info: ActiveRendererInfo,
    pub(super) preview_renderer_notice: Option<String>,
    pub(super) latest_frame: Option<PreviewFrame>,
    pub(super) pending_preview_frame: Option<PreviewFrame>,
    /// Natural live EOF is complete only after the final dispatched worker
    /// result is visible. Explicit Stop/error never enters this state.
    pub(super) natural_eof_analysis: Option<NaturalEofAnalysis>,
    /// EXT_TRIGGER edges from preview frames that were drained but never
    /// processed (drain-to-newest and the process-interval throttle drop whole
    /// frames). Carried into the next processed frame so plugins that consume
    /// trigger edges see every edge, not just the survivors'.
    pub(super) carried_external_triggers: Vec<ExternalTriggerEvent>,
    /// How many accumulation windows the preview pipeline delivered, and how
    /// many of those actually reached the plugins. Live analysis is
    /// best-effort by design (ADR 025): drain-to-newest and the process
    /// throttle skip whole windows. Counting both makes the resulting gaps in
    /// live plugin series an explicit number instead of an invisible one.
    pub(super) live_analysis_windows_seen: u64,
    pub(super) live_analysis_windows_dispatched: u64,
    pub(super) last_preview_process_at: Option<Instant>,
    pub(super) replay_controls: Option<ReplayControls>,
    pub(super) replay_file_info: Option<ReplayFileInfo>,
    pub(super) replay_source: Option<ReplaySourceHandle>,
    pub(super) replay_paused: bool,
    pub(super) replay_finished: bool,
    pub(super) replay_pause_after_seek_frame: bool,
    pub(super) replay_pause_after_seek_target_timestamp_us: Option<u64>,
    pub(super) replay_acq_reopen_pending: bool,
    pub(super) replay_pending_fraction: Option<f32>,
    replay_frame_history: VecDeque<ReplayFrameSnapshot>,
    pub(super) replay_history_cursor: Option<usize>,
    pub(super) replay_speed: f32,
    pub(super) replay_notice: Option<String>,
    pub(super) replay_open_task: Option<ReplayOpenTask>,
    pub(super) saved_live_state: Option<SavedLiveState>,
    pub(super) plugins_dir: PathBuf,
    pub(super) plugin_camera_sources: Vec<augur_runtime::PluginCameraSourceSummary>,
    pub(super) plugin_ui_descriptors: Vec<PluginUiDescriptor>,
    /// The initial worker catalog legitimately predates the GUI's analysis
    /// epoch. Once one catalog has been applied, later stale snapshots must
    /// not roll the Plugin Manager back.
    pub(super) plugin_registry_catalog_received: bool,
    pub(super) plugin_context_data: HashMap<String, Vec<u8>>,
    pub(super) persistent_context_data: HashMap<String, Vec<u8>>,
    /// Host-authored persistent-bus upserts/removals not yet shipped to the
    /// live worker. Drained into the next `LiveAnalysisJob`.
    pub(super) pending_persistent_updates: HashMap<String, Option<Vec<u8>>>,
    /// Bumped whenever new analysis data may have arrived (worker result or
    /// offline summary). Drives refetching of host datasets whose providers
    /// do not maintain generation counters.
    pub(super) host_dataset_refresh_seq: u64,
    pub(super) event_store_budget_bytes: usize,
    pub(super) event_store_usage_bytes: usize,
    pub(super) event_store_frame_count: usize,
    pub(super) analysis_epoch: Arc<AtomicU64>,
    pub(super) live_analysis_worker: LiveAnalysisWorker,
    pub(super) live_analysis_rx: LiveAnalysisReceiver,
    pub(super) live_control_execution: ExecutionContext,
    pub(super) live_control_status: HashMap<String, LivePluginControlStatus>,
    plugin_recording_session: Option<PluginRecordingSession>,
    plugin_recording_finalize_task: Option<PluginRecordingFinalizeTask>,
    camera_configuration_session: Option<CameraConfigurationSession>,
    pending_camera_configuration: Option<PendingCameraConfiguration>,
    pub(super) live_host_snapshots: Vec<LivePluginHostSnapshot>,
    pub(super) plugin_pictures: PluginPictures,
    /// Since when the chosen plugin picture is missing.
    pub(super) plugin_picture_missing_since: Option<Instant>,
    /// Highest worker host-view sequence applied from either the analysis or
    /// control result channel.
    pub(super) live_host_snapshot_sequence: u64,
    pub(super) runtime_snapshot_source: Option<RuntimeSnapshotSource>,
    pub(super) cached_stream_metadata: Option<StreamMetadata>,
    pub(super) cached_stream_metadata_json: Vec<u8>,
    pub(super) nm_per_pixel: f64,
    /// See [`GlobalSettingsConfig::pixel_scale_calibrated`]: whether anyone has
    /// confirmed `nm_per_pixel` for this optical setup.
    pub(super) pixel_scale_calibrated: bool,
    pub(super) sensor_width: u16,
    pub(super) sensor_height: u16,
    /// Where the running recording is actually being written. Timestamping and
    /// collision avoidance rename the target, so the configured path in
    /// `output_path` is a *request*, not the answer.
    pub(super) active_recording_path: Option<PathBuf>,
    pub(super) analysis_output: AnalysisOutput,
    pub(super) analysis_notice: Option<String>,
    pub(super) acq_time_ms: u64,
    pub(super) preview_interval_ms: u64,
    pub(super) point_cloud_interval_ms: u64,
    pub(super) disk_writer_buffer_mib: u64,
    pub(super) acq_dirty: bool,
    pub(super) config_dirty: bool,
    pub(super) viewer: ViewerState,
    pub(super) theme_preference: UiThemePreference,
    pub(super) popup_open: bool,
    pub(super) help_window: crate::help::HelpWindow,
    pub(super) lock_settings_while_recording: bool,
    pub(super) record_sensor_telemetry: bool,
    pub(super) profile_name: String,
    pub(super) settings_panel_open: bool,
    pub(super) analysis_panel_open: bool,
    /// The recording finished last, for replaying it with one click.
    pub(super) last_recording: Option<RecordingReport>,
    /// Whether the notices line below the analysis panel is expanded.
    pub(super) notices_open: bool,
    pub(super) plugins_window_open: bool,
    pub(super) mask_x: u16,
    pub(super) mask_y: u16,
    pub(super) mask_file: String,
    pub(super) last_error: Option<String>,
    pub(super) camera_registry: CameraDriverRegistry,
    pub(super) camera_capabilities: CameraCapabilities,
    pub(super) active_driver_id: Option<String>,
    /// Device the user picked in the Camera menu. `None` opens the driver's
    /// first camera.
    pub(super) selected_device_id: Option<String>,
    pub(super) camera_devices: camera_selection::CameraDeviceList,
    /// Camera model `config` belongs to. `None` for a configuration loaded
    /// from a file that does not name its camera.
    pub(super) config_camera: Option<camera_selection::CameraModelKey>,
    pub(super) remembered_camera_settings: Vec<camera_selection::RememberedCameraSettings>,
    /// Provenance captured from the driver and stream that were actually
    /// opened. A catalog refresh must not rewrite an active session's origin.
    pub(super) active_source_is_virtual: bool,
    pub(super) active_source_decoded_recording: bool,
    pub(super) camera_info: Option<DeviceInfo>,
    pub(super) camera_status: String,
    pub(super) popup_shared: Arc<Mutex<PopupSharedData>>,
    pub(super) export_dialog: ExportDialog,
    pub(super) export_task: Option<TiffStackExportTask>,
    pub(super) analysis_runs: AnalysisRunsState,
    pub(super) python_ingress: Option<PythonIngressServer>,
    pub(super) python_stream_name: Option<String>,
    pub(super) host_view_registry: ResolvedHostViewRegistry,
    pub(super) host_view_registry_dirty: bool,
    pub(super) host_view_window_open: HashMap<String, bool>,
    /// Frame payloads shared with the popped-out host-view windows. Kept alive
    /// across frames so requests raised inside a deferred viewport survive
    /// until the app can consume them.
    host_view_window_channels: HostViewWindowChannels,
    /// Last dataset generation pushed to each open host-view window, so the
    /// deferred viewport can be woken exactly when its data changes.
    pub(super) host_view_window_seen_generation: HashMap<String, u64>,
    /// Datasets whose displayed snapshot is pinned for inspection/export.
    /// Acquisition keeps running; unfreezing jumps back to live data.
    pub(super) host_view_frozen_datasets: HashSet<String>,
    /// Global freeze: pins every host-view dataset snapshot at once for a
    /// consistent cross-plugin cut.
    pub(super) host_views_frozen_all: bool,
    pub(super) host_view_render_state: HashMap<String, HostViewRenderState>,
    host_view_dataset_cache: HashMap<String, HostDatasetCacheEntry>,
    pub(super) host_view_resolution_warnings: Vec<String>,
    /// IDs of host views currently embedded in the bottom dock (in tab order).
    pub(super) dock_tabs: Vec<String>,
    /// Currently visible dock tab.
    pub(super) dock_active: Option<String>,
    /// Whether the dock area is shown when it has tabs.
    pub(super) dock_open: bool,
    /// Drag-resizable dock height in points.
    pub(super) dock_height: f32,
    /// Height to force onto the dock panel for one frame. egui owns the panel
    /// height once it has been shown, so programmatic resizes (maximize /
    /// restore) have to be pushed through the panel's height range.
    pub(super) dock_height_request: Option<f32>,
    /// Height to restore when the maximize toggle is switched back off.
    pub(super) dock_height_before_maximize: Option<f32>,
    /// Set once the default tab set has been seeded (or the user has touched
    /// the dock). Without it every registry refresh would resurrect tabs the
    /// user closed — and any analysis parameter change refreshes the registry.
    pub(super) dock_defaults_seeded: bool,
    /// Owl brand mark texture (loaded once at startup); `None` if the asset
    /// could not be read.
    pub(super) brand_logo: Option<egui::TextureHandle>,
    pub(super) next_action_request_id: u64,
    pub(super) action_modal: Option<ActionModalState>,
    pub(super) apply_settings_confirm_open: bool,
    /// The window was asked to close while a recording runs.
    pub(super) close_confirm_open: bool,
    /// The window closes as soon as the drive has confirmed the recording.
    pub(super) close_when_stored: bool,
    pub(super) statistics: Statistics,
    pub(super) toast_queue: crate::toast::ToastQueue,
    pub(super) updates: crate::updates::Updates,
    pub(super) plugin_updates: crate::updates::PluginUpdates,
    pub(super) plugin_picker: crate::plugin_picker::PluginPicker,
    /// Keys of plugins to switch on once they are loaded: those that were on in
    /// the last session and those just installed. See [`plugin_key`].
    pub(super) plugins_to_enable: BTreeSet<String>,
    /// A plugin was installed and is loaded as soon as nothing is running.
    pub(super) plugin_rescan_pending: bool,
    /// Store the interface choices in this frame. The regular save only runs on
    /// a clean exit or while the interface is repainting.
    pub(super) ui_choices_changed: bool,
}

#[derive(Debug, Clone)]
pub(super) struct ActionModalState {
    pub(super) plugin_index: usize,
    pub(super) action_id: String,
    pub(super) title: String,
    pub(super) scope: ActionScopePayload,
    pub(super) schema: Option<SettingsSchema>,
    pub(super) params: serde_json::Value,
}

impl CameraApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::new_with_plugins_dir(cc, default_plugins_dir(), true)
    }

    pub(super) fn new_with_plugins_dir(
        cc: &eframe::CreationContext<'_>,
        plugins_dir: PathBuf,
        automatic_update_check: bool,
    ) -> Self {
        cc.egui_ctx.set_fonts(crate::theme::font_definitions());
        let theme_preference: UiThemePreference = cc
            .storage
            .and_then(|storage| storage.get_string(UI_THEME_STORAGE_KEY))
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default();
        crate::theme::apply_mode(&cc.egui_ctx, theme_preference.theme_mode());

        // Load the owl brand mark once. Falls back to None if the asset is
        // missing — the menubar wordmark still renders without it.
        let logo_texture = load_brand_logo(&cc.egui_ctx);

        // Restore persisted dock layout (size + collapsed state).
        let dock_height = cc
            .storage
            .and_then(|s| s.get_string(DOCK_HEIGHT_STORAGE_KEY))
            .and_then(|s| s.parse::<f32>().ok())
            .map(|h| h.max(DOCK_MIN_HEIGHT))
            .unwrap_or(DOCK_DEFAULT_HEIGHT);
        let dock_open = cc
            .storage
            .and_then(|s| s.get_string(DOCK_OPEN_STORAGE_KEY))
            .map(|s| s != "false")
            .unwrap_or(true);
        // Restore the dock tab set so views the user closed stay closed across
        // restarts. Ids whose provider is absent simply do not render.
        let dock_tabs: Vec<String> = cc
            .storage
            .and_then(|s| s.get_string(DOCK_TABS_STORAGE_KEY))
            .map(|s| {
                s.split('\n')
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let dock_active = cc
            .storage
            .and_then(|s| s.get_string(DOCK_ACTIVE_STORAGE_KEY))
            .filter(|id| dock_tabs.iter().any(|tab| tab == id));
        let dock_defaults_seeded = cc
            .storage
            .and_then(|s| s.get_string(DOCK_DEFAULTS_SEEDED_STORAGE_KEY))
            .map(|s| s == "true")
            .unwrap_or(false);

        // Plugins keep their on/off state across restarts. They are switched on
        // as soon as the worker reports them loaded.
        let plugins_to_enable: BTreeSet<String> = cc
            .storage
            .and_then(|s| s.get_string(ENABLED_PLUGINS_STORAGE_KEY))
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        let stored_ids = |key| -> Option<BTreeSet<String>> {
            let ids = cc.storage?.get_string(key)?;
            Some(ids.lines().map(str::to_owned).collect())
        };
        let picker_memory = crate::plugin_picker::PickerMemory {
            // Automated runs count as seen, so no window covers the interface.
            seen: !automatic_update_check
                || cc
                    .storage
                    .and_then(|s| s.get_string(PLUGIN_PICKER_SEEN_STORAGE_KEY))
                    .is_some_and(|s| s == "true"),
            known: stored_ids(KNOWN_PLUGINS_STORAGE_KEY),
            unseen: stored_ids(NEW_PLUGINS_STORAGE_KEY).unwrap_or_default(),
        };

        let camera_registry = default_camera_registry();
        let camera_capabilities = camera_registry.default_capabilities();
        let default_config = CameraConfig::for_capabilities(&camera_capabilities);
        let global_defaults = default_config.global.clone();
        let record_sensor_telemetry = global_defaults.record_sensor_telemetry;
        let event_store_budget_bytes = mib_to_bytes(global_defaults.event_store_budget_mib);
        let (live_analysis_worker, live_analysis_rx) =
            LiveAnalysisWorker::spawn(plugins_dir.clone(), event_store_budget_bytes);
        let repaint = cc.egui_ctx.clone();
        live_analysis_worker.set_repaint_callback(Arc::new(move || repaint.request_repaint()));
        let renderer_info = ActiveRendererInfo::from_creation_context(cc);
        let (preview_renderer, preview_renderer_notice) = PreviewRenderer::new(cc);
        let investigation_renderer = Investigation3dRenderer::new(cc);
        eprintln!(
            "Augur renderer requested={} active={} backend={} adapter={} preview={}",
            renderer_info.requested.label(),
            renderer_info.active_renderer,
            renderer_info.backend,
            renderer_info.adapter,
            preview_renderer.label(),
        );

        let mut app = Self {
            config: default_config,
            output_path: default_recording_dir(std::env::current_dir().ok(), dirs::home_dir())
                .join(format!("output_{}.raw", format_timestamp_now()))
                .display()
                .to_string(),
            always_timestamp: false,
            replay_path: None,
            mode: AppMode::Idle,
            controller: None,
            texture: None,
            preview_renderer,
            investigation_renderer,
            investigation_scene_cache: None,
            preview_perf: PreviewPerfStats::default(),
            renderer_info,
            preview_renderer_notice,
            latest_frame: None,
            pending_preview_frame: None,
            natural_eof_analysis: None,
            carried_external_triggers: Vec::new(),
            live_analysis_windows_seen: 0,
            live_analysis_windows_dispatched: 0,
            last_preview_process_at: None,
            replay_controls: None,
            replay_file_info: None,
            replay_source: None,
            replay_paused: false,
            replay_finished: false,
            replay_pause_after_seek_frame: false,
            replay_pause_after_seek_target_timestamp_us: None,
            replay_acq_reopen_pending: false,
            replay_pending_fraction: None,
            replay_frame_history: VecDeque::with_capacity(REPLAY_FRAME_HISTORY_CAPACITY),
            replay_history_cursor: None,
            replay_speed: 1.0,
            replay_notice: None,
            replay_open_task: None,
            saved_live_state: None,
            plugins_dir,
            plugin_camera_sources: Vec::new(),
            plugin_ui_descriptors: Vec::new(),
            plugin_registry_catalog_received: false,
            plugin_context_data: HashMap::new(),
            persistent_context_data: HashMap::new(),
            pending_persistent_updates: HashMap::new(),
            host_dataset_refresh_seq: 1,
            event_store_budget_bytes,
            event_store_usage_bytes: 0,
            event_store_frame_count: 0,
            analysis_epoch: Arc::new(AtomicU64::new(1)),
            live_analysis_worker,
            live_analysis_rx,
            live_control_execution: ExecutionContext::fail_closed(),
            live_control_status: HashMap::new(),
            plugin_recording_session: None,
            plugin_recording_finalize_task: None,
            camera_configuration_session: None,
            pending_camera_configuration: None,
            live_host_snapshots: Vec::new(),
            plugin_pictures: PluginPictures::default(),
            plugin_picture_missing_since: None,
            live_host_snapshot_sequence: 0,
            runtime_snapshot_source: None,
            cached_stream_metadata: None,
            cached_stream_metadata_json: Vec::new(),
            nm_per_pixel: global_defaults.nm_per_pixel,
            pixel_scale_calibrated: global_defaults.pixel_scale_calibrated,
            sensor_width: global_defaults.sensor_width,
            sensor_height: global_defaults.sensor_height,
            active_recording_path: None,
            analysis_output: AnalysisOutput::default(),
            analysis_notice: None,
            acq_time_ms: global_defaults.acq_time_ms,
            preview_interval_ms: global_defaults.preview_interval_ms,
            point_cloud_interval_ms: global_defaults.point_cloud_interval_ms,
            disk_writer_buffer_mib: global_defaults.disk_writer_buffer_mib,
            acq_dirty: false,
            config_dirty: false,
            viewer: ViewerState::default(),
            theme_preference,
            popup_open: false,
            help_window: crate::help::HelpWindow::default(),
            lock_settings_while_recording: true,
            record_sensor_telemetry,
            profile_name: String::new(),
            settings_panel_open: true,
            analysis_panel_open: true,
            last_recording: None,
            notices_open: false,
            plugins_window_open: false,
            mask_x: 0,
            mask_y: 0,
            mask_file: String::new(),
            last_error: None,
            config_camera: camera_registry.default_driver_id().map(|driver_id| {
                camera_selection::CameraModelKey {
                    driver_id: driver_id.to_owned(),
                    model: None,
                }
            }),
            remembered_camera_settings: Vec::new(),
            camera_registry,
            camera_capabilities,
            active_driver_id: None,
            selected_device_id: None,
            camera_devices: Default::default(),
            active_source_is_virtual: false,
            active_source_decoded_recording: false,
            camera_info: None,
            camera_status: "Camera not probed yet.".into(),
            popup_shared: Arc::new(Mutex::new(PopupSharedData::default())),
            export_dialog: ExportDialog::default(),
            export_task: None,
            analysis_runs: AnalysisRunsState::default(),
            python_ingress: None,
            python_stream_name: None,
            host_view_registry: ResolvedHostViewRegistry::default(),
            host_view_registry_dirty: true,
            host_view_window_open: HashMap::new(),
            host_view_window_channels: HostViewWindowChannels::default(),
            host_view_window_seen_generation: HashMap::new(),
            host_view_frozen_datasets: HashSet::new(),
            host_views_frozen_all: false,
            host_view_render_state: HashMap::new(),
            host_view_dataset_cache: HashMap::new(),
            host_view_resolution_warnings: Vec::new(),
            dock_tabs,
            dock_active,
            dock_open,
            dock_height,
            dock_height_request: None,
            dock_height_before_maximize: None,
            dock_defaults_seeded,
            brand_logo: logo_texture,
            next_action_request_id: 1,
            action_modal: None,
            apply_settings_confirm_open: false,
            close_confirm_open: false,
            close_when_stored: false,
            statistics: Statistics::default(),
            toast_queue: crate::toast::ToastQueue::default(),
            updates: crate::updates::Updates::new(),
            plugin_updates: crate::updates::PluginUpdates::new(),
            plugin_picker: crate::plugin_picker::PluginPicker::new(picker_memory),
            plugins_to_enable,
            plugin_rescan_pending: false,
            ui_choices_changed: false,
        };
        // Runs on a background thread, at most once a day, and only if the user
        // has not turned it off. Never blocks startup.
        if automatic_update_check && app.updates.start_automatic_check() {
            app.plugin_picker.look_for_new_plugins(&cc.egui_ctx);
        }
        if !app.investigation_renderer.is_wgpu() {
            app.viewer.investigation.layout = InvestigationLayout::Preview2dOnly;
        }
        app.sync_config_global_from_runtime();
        app.sync_live_control_execution();
        app.refresh_host_view_registry();
        app
    }

    pub(super) fn event_store_budget_mib(&self) -> u64 {
        (self.event_store_budget_bytes / EVENT_STORE_MEBIBYTE).max(1) as u64
    }

    pub(super) fn apply_theme_to_ctx(&self, ctx: &egui::Context) {
        crate::theme::apply_mode(ctx, self.theme_preference.theme_mode());
    }

    pub(super) fn set_theme_preference(
        &mut self,
        ctx: &egui::Context,
        theme_preference: UiThemePreference,
    ) {
        if self.theme_preference != theme_preference {
            self.theme_preference = theme_preference;
            self.ui_choices_changed = true;
            self.apply_theme_to_ctx(ctx);
            ctx.request_repaint();
        }
    }

    pub(super) fn sync_config_global_from_runtime(&mut self) {
        self.config.global = GlobalSettingsConfig {
            nm_per_pixel: self.nm_per_pixel,
            pixel_scale_calibrated: self.pixel_scale_calibrated,
            sensor_width: self.sensor_width,
            sensor_height: self.sensor_height,
            acq_time_ms: self.acq_time_ms,
            event_store_budget_mib: self.event_store_budget_mib(),
            preview_interval_ms: self.preview_interval_ms,
            point_cloud_interval_ms: self.point_cloud_interval_ms,
            disk_writer_buffer_mib: self.disk_writer_buffer_mib,
            record_sensor_telemetry: self.record_sensor_telemetry,
        };
    }

    pub(super) fn published_acq_time_ms(&self) -> u64 {
        if matches!(self.mode, AppMode::Previewing | AppMode::Recording) {
            self.controller
                .as_ref()
                .map(|controller| controller.acq_time_us.load(Ordering::Relaxed) / 1_000)
                .unwrap_or(self.acq_time_ms)
        } else {
            self.acq_time_ms
        }
    }

    pub(super) fn current_stream_metadata(&self) -> StreamMetadata {
        let mut active_filters = Vec::new();
        if self.config.digital_filter.stc_enabled {
            active_filters.push("stc".to_owned());
        }
        if self.config.digital_filter.trail_enabled {
            active_filters.push("trail".to_owned());
        }
        let (driver_id, source_is_virtual) = if self.mode == AppMode::Replaying {
            // Replay/offline previews describe the recording, never the live
            // camera that happened to be selected before the file was opened.
            // Legacy recordings have no provenance and retain the established
            // empty/false unknown representation. Python replay metadata is
            // intentionally empty here as well.
            (
                self.replay_file_info
                    .as_ref()
                    .and_then(|info| info.metadata.driver_id.clone())
                    .unwrap_or_default(),
                self.replay_file_info
                    .as_ref()
                    .and_then(|info| info.metadata.source_is_virtual)
                    .unwrap_or(false),
            )
        } else {
            (
                self.active_driver_id.clone().unwrap_or_default(),
                self.active_source_is_virtual,
            )
        };
        StreamMetadata {
            sensor_width: self.sensor_width,
            sensor_height: self.sensor_height,
            driver_id,
            source_is_virtual,
            pixel_pitch_nm: self.nm_per_pixel,
            pixel_scale_calibrated: self.pixel_scale_calibrated,
            acq_time_ms: self.published_acq_time_ms(),
            event_store_budget_bytes: self.event_store_budget_bytes,
            record_sensor_telemetry: self.record_sensor_telemetry,
            roi: augur_plugin_api::RoiV1 {
                x: self.config.roi.x,
                y: self.config.roi.y,
                width: self.config.roi.width,
                height: self.config.roi.height,
            },
            masked_pixels: self.config.pixel_mask.masked_pixels.clone(),
            active_filters,
        }
    }

    pub(super) fn cached_stream_metadata_json(&mut self) -> Option<Vec<u8>> {
        let metadata = self.current_stream_metadata();
        if self.cached_stream_metadata.as_ref() != Some(&metadata) {
            self.cached_stream_metadata_json = serde_json::to_vec(&metadata).ok()?;
            self.cached_stream_metadata = Some(metadata);
        }
        Some(self.cached_stream_metadata_json.clone())
    }

    /// Serializes the latest sensor readback for the plugin context bus.
    ///
    /// Not cached like stream metadata: every reading is a distinct
    /// measurement, and a plugin logging illumination or die temperature needs
    /// the changes, not a deduplicated value.
    pub(super) fn sensor_monitoring_json(&self) -> Option<Vec<u8>> {
        let snapshot = self.controller.as_ref()?.sensor_monitoring()?;
        let biases = snapshot
            .values
            .biases
            .as_ref()
            .map(|readback| sensor_bias_readback_v1(readback, &self.camera_capabilities));
        serde_json::to_vec(&SensorMonitoringV1 {
            pixel_dead_time_us: snapshot.values.pixel_dead_time_us,
            illumination_lux: snapshot.values.illumination_lux,
            temperature_c: snapshot.values.temperature_c,
            bias_codes: biases,
            age_s: snapshot.age_s,
        })
        .ok()
    }

    pub(super) fn effective_preview_interval_ms(&self) -> u64 {
        if self.mode == AppMode::Replaying {
            derived_replay_preview_interval_ms(self.acq_time_ms, self.replay_speed)
        } else {
            self.preview_interval_ms
        }
    }

    pub(super) fn apply_global_config(&mut self, global: &GlobalSettingsConfig) {
        let global = global.clone().normalized();
        self.nm_per_pixel = global.nm_per_pixel;
        self.pixel_scale_calibrated = global.pixel_scale_calibrated;
        self.sensor_width = global.sensor_width;
        self.sensor_height = global.sensor_height;
        self.acq_time_ms = global.acq_time_ms;
        self.preview_interval_ms = global.preview_interval_ms;
        self.point_cloud_interval_ms = global.point_cloud_interval_ms;
        self.disk_writer_buffer_mib = global.disk_writer_buffer_mib;
        self.record_sensor_telemetry = global.record_sensor_telemetry;
        self.event_store_budget_bytes = mib_to_bytes(global.event_store_budget_mib);
        self.live_analysis_worker
            .set_memory_budget(self.event_store_budget_bytes);
        self.sync_config_global_from_runtime();
    }

    pub(super) fn with_active_viewer<R>(&self, f: impl FnOnce(&ViewerState) -> R) -> R {
        if self.popup_open {
            let data = self.popup_shared.lock().unwrap();
            f(&data.viewer)
        } else {
            f(&self.viewer)
        }
    }

    pub(super) fn with_active_viewer_mut<R>(&mut self, f: impl FnOnce(&mut ViewerState) -> R) -> R {
        if self.popup_open {
            let mut data = self.popup_shared.lock().unwrap();
            f(&mut data.viewer)
        } else {
            f(&mut self.viewer)
        }
    }

    pub(super) fn active_investigation_layout(&self) -> InvestigationLayout {
        self.with_active_viewer(|viewer| viewer.investigation.layout)
    }

    pub(super) fn menubar_status_text(&self) -> String {
        match self.mode {
            AppMode::Idle => "Idle".to_owned(),
            AppMode::Previewing => {
                let source = self
                    .camera_info
                    .as_ref()
                    .map(camera_source_label)
                    .unwrap_or_else(|| "camera".to_owned());
                format!("Live preview \u{00B7} {source}")
            }
            AppMode::Recording => {
                if let Some(session) = &self.plugin_recording_session {
                    let target = session
                        .raw_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| session.run_id.clone());
                    return format!(
                        "Recording · {target} · controlled by {}",
                        session.source_plugin_id
                    );
                }
                let target = recording_target_name(self.active_recording_path.as_deref());
                format!("Recording \u{00B7} {target}")
            }
            AppMode::Replaying => {
                let source = self
                    .replay_path
                    .as_deref()
                    .map(short_source_label)
                    .unwrap_or_else(|| "replay".to_owned());
                if self.replay_finished {
                    format!("Replay finished \u{00B7} {source}")
                } else {
                    format!("Replay \u{00B7} {source}")
                }
            }
        }
    }

    pub(super) fn set_active_investigation_layout(
        &mut self,
        ctx: &egui::Context,
        layout: InvestigationLayout,
    ) {
        let layout = if self.investigation_renderer.is_wgpu() {
            layout
        } else {
            InvestigationLayout::Preview2dOnly
        };
        self.with_active_viewer_mut(|viewer| {
            viewer.investigation.layout = layout;
            viewer.workspace.clear_selection();
        });
        if layout.shows_2d() {
            self.refresh_preview_texture_from_latest_frame(ctx);
        }
    }
}

impl CameraApp {
    /// The scale every physical readout is derived from, carried together with
    /// whether it has been confirmed for this setup.
    pub(super) fn pixel_scale(&self) -> PixelScale {
        PixelScale {
            nm_per_pixel: self.nm_per_pixel,
            calibrated: self.pixel_scale_calibrated,
        }
    }
}

/// Load the bundled owl brand mark from `assets/logo.png`. Returns `None`
/// if the asset is missing or fails to decode — the menubar wordmark
/// still renders in that case.
pub(super) fn load_brand_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let bytes: &[u8] = include_bytes!("../../../assets/logo.png");
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = image.dimensions();
    let pixels = image.into_raw();
    let color_image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &pixels);
    Some(ctx.load_texture(
        "augur.brand.logo",
        color_image,
        egui::TextureOptions::LINEAR,
    ))
}

pub(super) fn shortcut_hint(ui: &mut egui::Ui, key: &str, label: &str) {
    let palette = crate::theme::palette_for_visuals(ui.visuals());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let key_frame = egui::Frame::NONE
            .fill(palette.bg_2)
            .stroke(egui::Stroke::new(1.0, palette.line))
            .corner_radius(crate::theme::radius::R_1)
            .inner_margin(egui::Margin::symmetric(4, 1));
        key_frame.show(ui, |ui| {
            ui.label(
                egui::RichText::new(key)
                    .monospace()
                    .size(11.0)
                    .color(palette.fg_1),
            );
        });
        ui.label(egui::RichText::new(label).size(11.0).color(palette.fg_2));
    });
}

/// Notice-list row: severity glyph + wrapped message, the whole line sized
/// to the available width so long messages wrap inside the panel instead
/// of pushing the panel wider. Matches the design's `.notice-row`.
pub(super) fn notice_row(ui: &mut egui::Ui, glyph: &str, color: egui::Color32, message: &str) {
    let row_width = ui.available_width();
    ui.allocate_ui_with_layout(
        egui::vec2(row_width, 0.0),
        egui::Layout::left_to_right(egui::Align::TOP),
        |ui| {
            ui.spacing_mut().item_spacing.x = crate::theme::sp::SP_1;
            ui.label(egui::RichText::new(glyph).color(color));
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.colored_label(color, message);
        },
    );
}

pub(super) fn sanitize_file_stem(title: &str) -> String {
    let mut stem = String::with_capacity(title.len());
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            stem.push(ch.to_ascii_lowercase());
        } else if !stem.ends_with('_') {
            stem.push('_');
        }
    }

    let stem = stem.trim_matches('_').to_owned();
    if stem.is_empty() {
        "host_view".into()
    } else {
        stem
    }
}

/// Record whether `rect` is under the pointer, for the next frame to read.
///
/// The probe is evaluated *before* `data_mut` is called, and that ordering is
/// the whole point of this helper. `Context::data_mut` holds the context's
/// `RwLock` for the duration of its closure, and `rect_contains_pointer` reads
/// `Context::memory`, which takes the same lock. `parking_lot` locks are not
/// reentrant, so probing from inside the closure deadlocks the UI thread
/// outright — the window simply stops repainting.
pub(super) fn store_hover_state(ui: &egui::Ui, id: egui::Id, rect: egui::Rect) {
    let hovered = ui.rect_contains_pointer(rect);
    ui.ctx().data_mut(|data| data.insert_temp(id, hovered));
}

/// The file name to show for a running recording.
///
/// Derived from the path the pipeline actually opened, never from the
/// configured request: `validated_output_path` inserts a timestamp and dodges
/// collisions, so naming the request would point people at a file that does
/// not exist.
pub(super) fn recording_target_name(active_recording_path: Option<&Path>) -> String {
    active_recording_path
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "recording".to_owned())
}

pub(crate) fn ensure_extension(mut path: PathBuf, extension: &str) -> PathBuf {
    if path.extension().is_none() {
        path.set_extension(extension);
    }
    path
}

impl Drop for CameraApp {
    fn drop(&mut self) {
        self.stop_pipeline();
    }
}
