mod camera_source;
mod control_plane;
mod datasets;
mod event_history;
mod loader;
mod manager;
mod manifest;
mod offline;
#[cfg(test)]
mod tests;
mod worker;

pub use camera_source::{
    camera_parameters_from_api, camera_parameters_to_api, PluginCameraBatchReader,
    PluginCameraDriver, PluginCameraSourceSummary,
};
pub use control_plane::{LivePluginControlStatus, RoutedHostCommandRequest};
pub use datasets::{
    decode_dataset_snapshot, HostDatasetSnapshot, HostSnapshotCache, LiveHostDatasetSnapshot,
    LivePluginHostSnapshot,
};
pub use event_history::{
    AnalysisPassContext, EventHistoryMaterializationCache, EventHistoryReadStats,
    PluginEventHistory,
};
pub use loader::{DynPlugin, PLUGIN_UI_CACHE_INTERVAL};
pub use manager::{camera_drivers, ManagedPlugin, PluginManager, PluginUiDescriptor};
pub use manifest::{
    default_plugins_dir, open_directory, plugin_phase_label, PluginManifest, PluginUpdateConfig,
};
pub use offline::{
    json_value_to_toml, probe_replay_file, run_offline_analysis, OfflineAnalysisConfig,
    OfflineAnalysisOptions, OfflineAnalysisSummary, OfflinePluginConfig, OfflineProgress,
    ReplayFileProbe, TimestampWindow, TimestampWindower,
};
pub use worker::{
    LiveAnalysisJob, LiveAnalysisQueueStats, LiveAnalysisReceiver, LiveAnalysisResult,
    LiveAnalysisWorker, LiveControlResult, LivePluginActionOutcome,
};

pub(crate) use worker::collect_live_host_snapshots;
