use std::{
    cell::{Cell, UnsafeCell},
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet, VecDeque},
    ffi::c_void,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

mod offline;

pub use offline::{
    json_value_to_toml, probe_replay_file, run_offline_analysis, OfflineAnalysisConfig,
    OfflineAnalysisOptions, OfflineAnalysisSummary, OfflinePluginConfig, OfflineProgress,
    ReplayFileProbe, TimestampWindow, TimestampWindower,
};

use augur_core::{
    analysis::{
        AnalysisOutput, AnalysisSeverity as CoreSeverity, AnalysisWarning, MarkerOverlayItem,
        MarkerShape, Overlay,
    },
    pipeline::{LiveEventFrameBatch, LiveEventSource, PreviewFrame},
};
use augur_event_types::{BackpressureBehavior, CursorId, CursorPolicy};
use augur_plugin_api::{
    AnalysisSeverity, ExecutionContext, FfiCdEvent, FfiEventFrame, FfiEventStoreHandle,
    FfiMarkerOverlayItem, FfiOutputCallbacks, FfiPluginContext, FfiPluginControlContext,
    FfiPreviewFrame, FfiSlice, FfiString, HostCommand, HostCommandReply, HostCommandRequest,
    HostDatasetDescriptor, HostDatasetKind, HostViewRegistry, Image2dV1,
    MarkerShape as AbiMarkerShape, PluginActionRequest, PluginCapabilities, PluginControlInbox,
    PluginControlSnapshot, PluginControlVTable, PluginDiscontinuity, PluginEntry, PluginInput,
    PluginServiceOutcome, PluginServiceReply, PluginServiceRequest, PluginVTable, Series1dV1,
    SettingKind, SettingsSchema, StatusEntry, TableDatasetV1, CTX_SENSOR_MONITORING,
    CTX_STREAM_METADATA, PLUGIN_ABI_VERSION, PLUGIN_ENTRY_SYMBOL,
};
use libloading::Library;
use serde::Deserialize;
use serde_json::Value;

pub const PLUGIN_UI_CACHE_INTERVAL: Duration = Duration::from_millis(250);
const MIN_PLAUSIBLE_FUNCTION_POINTER: usize = 4096;
const DEFAULT_EVENT_HISTORY_BUDGET_BYTES: usize = 100 * 1024 * 1024;
const CONTROL_TICK_INTERVAL: Duration = Duration::from_millis(50);

/// Host-published UI snapshot for one managed plugin owned by the worker.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginUiDescriptor {
    pub index: usize,
    pub name: String,
    pub id: Option<String>,
    pub description: String,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePluginActionOutcome {
    pub plugin_index: usize,
    pub plugin_name: String,
    pub request_id: u64,
    pub action_id: String,
    pub result: Result<(), String>,
}

/// A host-view dataset decoded once on the worker thread. Payloads are
/// `Arc`-shared so re-publishing an unchanged dataset with each result is a
/// refcount bump instead of a serialize/clone/parse round-trip on the GUI
/// thread.
#[derive(Debug, Clone, PartialEq)]
pub enum HostDatasetSnapshot {
    Table(Arc<TableDatasetV1>),
    Image2d(Arc<Image2dV1>),
    Series1d(Arc<Series1dV1>),
}

/// Decodes and validates a plugin-provided dataset payload against its
/// descriptor.
pub fn decode_dataset_snapshot(
    descriptor: &HostDatasetDescriptor,
    bytes: &[u8],
) -> Result<HostDatasetSnapshot, String> {
    match &descriptor.kind {
        HostDatasetKind::TableV1(schema) => {
            let dataset = TableDatasetV1::from_bytes(bytes)?;
            dataset.validate_against_schema(schema)?;
            Ok(HostDatasetSnapshot::Table(Arc::new(dataset)))
        }
        HostDatasetKind::Image2dV1 => {
            let dataset = Image2dV1::from_bytes(bytes)?;
            Ok(HostDatasetSnapshot::Image2d(Arc::new(dataset)))
        }
        HostDatasetKind::Series1dV1 => {
            let dataset = Series1dV1::from_bytes(bytes)?;
            Ok(HostDatasetSnapshot::Series1d(Arc::new(dataset)))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveHostDatasetSnapshot {
    pub id: String,
    pub generation: u64,
    /// Decoded dataset (`None` when the plugin returned no data); decode and
    /// schema-validation failures carry the error message.
    pub payload: Option<Result<HostDatasetSnapshot, String>>,
}

/// Worker-side cache that skips fetching, decoding, and re-shipping dataset
/// payloads whose provider generation is unchanged. Generation `0` means
/// "no counter" and is refreshed on every collection pass.
#[derive(Debug, Default)]
pub struct HostSnapshotCache {
    entries: HashMap<(usize, String), CachedHostSnapshot>,
}

#[derive(Debug, Clone)]
struct CachedHostSnapshot {
    generation: u64,
    payload: Option<Result<HostDatasetSnapshot, String>>,
}

/// Content-derived generation for providers that expose no counter. Never
/// returns `0`, which is reserved for "unknown".
fn content_generation(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    match hasher.finish() {
        0 => 1,
        other => other,
    }
}

impl HostSnapshotCache {
    /// Drops all cached payloads. Must be called whenever plugin instances
    /// are reconfigured, reloaded, or reset — a fresh instance may reuse
    /// generation numbers for different data.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns the *effective* generation and payload for `key`.
    ///
    /// A provider counter (`generation != 0`) short-circuits the fetch
    /// entirely. Providers without a counter are still fetched every pass —
    /// their bytes are the only way to tell whether anything changed — but the
    /// bytes are hashed into a stable effective generation, so an unchanged
    /// dataset skips JSON decoding here and, because the generation the GUI
    /// sees no longer flips to `0`, skips re-parsing downstream as well.
    fn resolve(
        &mut self,
        key: (usize, String),
        generation: u64,
        fetch_bytes: impl FnOnce() -> Result<Option<Vec<u8>>, String>,
        decode: impl FnOnce(&[u8]) -> Result<HostDatasetSnapshot, String>,
    ) -> (u64, Option<Result<HostDatasetSnapshot, String>>) {
        if generation != 0 {
            if let Some(cached) = self.entries.get(&key) {
                if cached.generation == generation {
                    return (generation, cached.payload.clone());
                }
            }
        }

        let (effective, payload) = match fetch_bytes() {
            Ok(Some(bytes)) => {
                let effective = if generation != 0 {
                    generation
                } else {
                    content_generation(&bytes)
                };
                if let Some(cached) = self.entries.get(&key) {
                    if cached.generation == effective {
                        return (effective, cached.payload.clone());
                    }
                }
                (effective, Some(decode(&bytes)))
            }
            Ok(None) => (generation, None),
            Err(err) => (generation, Some(Err(err))),
        };
        self.entries.insert(
            key,
            CachedHostSnapshot {
                generation: effective,
                payload: payload.clone(),
            },
        );
        (effective, payload)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LivePluginHostSnapshot {
    pub index: usize,
    pub name: String,
    pub registry: Option<HostViewRegistry>,
    pub datasets: Vec<LiveHostDatasetSnapshot>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LiveAnalysisResult {
    pub epoch: u64,
    pub output: AnalysisOutput,
    pub context_data: HashMap<String, Vec<u8>>,
    pub persistent_data: HashMap<String, Vec<u8>>,
    /// Worker-local monotonic order for host-view snapshots. Analysis and
    /// control results use separate channels, so the GUI must not infer
    /// freshness from receive order.
    pub host_snapshot_sequence: u64,
    pub host_snapshots: Vec<LivePluginHostSnapshot>,
}

#[derive(Debug, Clone)]
pub struct RoutedHostCommandRequest {
    pub source_plugin_id: String,
    pub request: HostCommandRequest,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LivePluginControlStatus {
    pub plugin_id: String,
    pub name: String,
    pub status_entries: Vec<StatusEntry>,
    pub snapshots: Vec<PluginControlSnapshot>,
}

/// Frame-independent worker state sent to the GUI. Host requests are
/// intentionally not executed in `augur-runtime`; the GUI remains the
/// capability arbiter and returns replies through `submit_host_reply`.
#[derive(Debug, Clone)]
pub struct LiveControlResult {
    pub epoch: u64,
    pub execution: ExecutionContext,
    pub ui_descriptors: Vec<PluginUiDescriptor>,
    pub plugins: Vec<LivePluginControlStatus>,
    /// Worker-local monotonic order for `host_snapshots` across both result
    /// channels.
    pub host_snapshot_sequence: u64,
    /// Frame-independent host-view state. Hardware-owning plugins can update
    /// datasets even when no camera preview frames are being analyzed.
    pub host_snapshots: Vec<LivePluginHostSnapshot>,
    pub host_requests: Vec<RoutedHostCommandRequest>,
    pub action_outcomes: Vec<LivePluginActionOutcome>,
    pub warnings: Vec<String>,
    pub event_store_usage_bytes: usize,
    pub event_store_frame_count: usize,
}

/// Queue counters for overload diagnostics. A worker retains at most one pending
/// frame and one unread analysis snapshot; reliable control messages are separate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveAnalysisQueueStats {
    pub pending_frames: usize,
    pub replaced_frames: u64,
    pub pending_results: usize,
    pub replaced_results: u64,
}

#[derive(Default)]
struct WorkerInbox {
    commands: VecDeque<LiveAnalysisCommand>,
    pending_frame: Option<Box<LiveAnalysisJob>>,
    replaced_frames: u64,
    clear_epoch: u64,
    closed: bool,
}

#[derive(Default)]
struct SharedWorkerInbox {
    state: Mutex<WorkerInbox>,
    ready: Condvar,
}

impl SharedWorkerInbox {
    fn send(&self, command: LiveAnalysisCommand) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if state.closed {
            return false;
        }
        match command {
            LiveAnalysisCommand::Analyze(job) => {
                if job.epoch < state.clear_epoch {
                    return true;
                }
                if let Some(pending) = state.pending_frame.as_mut() {
                    if job.epoch < pending.epoch {
                        // Preserve reliable host updates, but let the current
                        // epoch's frame and newer bus entries remain newest.
                        let mut older = job;
                        std::mem::swap(pending, &mut older);
                        pending.coalesce_with(*older);
                    } else {
                        pending.coalesce_with(*job);
                    }
                    state.replaced_frames += 1;
                } else {
                    state.pending_frame = Some(job);
                }
            }
            command => {
                if let LiveAnalysisCommand::ClearPersistent { epoch } = &command {
                    state.clear_epoch = state.clear_epoch.max(*epoch);
                    // Sanitize at admission: updates submitted after this barrier
                    // must survive, while older seeds must never be resurrected.
                    if let Some(job) = state.pending_frame.as_mut() {
                        job.persistent_seed = None;
                        job.persistent_updates.clear();
                    }
                }
                state.commands.push_back(command);
            }
        }
        self.ready.notify_one();
        true
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<LiveAnalysisCommand> {
        let state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        let (mut state, _) = self
            .ready
            .wait_timeout_while(state, timeout, |state| {
                state.commands.is_empty() && state.pending_frame.is_none() && !state.closed
            })
            .unwrap_or_else(|err| err.into_inner());
        // Control messages remain FIFO and cannot wait behind queued frames.
        state
            .commands
            .pop_front()
            .or_else(|| state.pending_frame.take().map(LiveAnalysisCommand::Analyze))
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        state.closed = true;
        state.commands.clear();
        state.pending_frame = None;
        self.ready.notify_all();
    }
}

struct SnapshotState<T> {
    value: Option<T>,
    closed: bool,
    replaced: u64,
}

struct SnapshotMailbox<T> {
    state: Mutex<SnapshotState<T>>,
    ready: Condvar,
}

impl<T> Default for SnapshotMailbox<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(SnapshotState {
                value: None,
                closed: false,
                replaced: 0,
            }),
            ready: Condvar::new(),
        }
    }
}

impl<T> SnapshotMailbox<T> {
    fn publish(&self, mut value: T, merge: impl FnOnce(T, &mut T)) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(previous) = state.value.take() {
            merge(previous, &mut value);
            state.replaced += 1;
        }
        state.value = Some(value);
        self.ready.notify_one();
    }

    fn try_recv(&self) -> Result<T, mpsc::TryRecvError> {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        state.value.take().ok_or(if state.closed {
            mpsc::TryRecvError::Disconnected
        } else {
            mpsc::TryRecvError::Empty
        })
    }

    fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .closed = true;
        self.ready.notify_all();
    }
}

/// Receives the latest completed analysis snapshot. Unread display results are
/// replaced without blocking plugin execution or accumulating frame payloads.
pub struct LiveAnalysisReceiver {
    mailbox: Arc<SnapshotMailbox<LiveAnalysisResult>>,
}

impl LiveAnalysisReceiver {
    pub fn try_recv(&self) -> Result<LiveAnalysisResult, mpsc::TryRecvError> {
        self.mailbox.try_recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<LiveAnalysisResult, mpsc::RecvTimeoutError> {
        let state = self
            .mailbox
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let (mut state, _) = self
            .mailbox
            .ready
            .wait_timeout_while(state, timeout, |state| {
                state.value.is_none() && !state.closed
            })
            .unwrap_or_else(|err| err.into_inner());
        state.value.take().ok_or(if state.closed {
            mpsc::RecvTimeoutError::Disconnected
        } else {
            mpsc::RecvTimeoutError::Timeout
        })
    }
}

#[derive(Default)]
struct WorkerNotifications {
    repaint: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl WorkerNotifications {
    fn notify(&self) {
        let repaint = self
            .repaint
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        if let Some(repaint) = repaint {
            repaint();
        }
    }
}

pub struct LiveAnalysisWorker {
    inbox: Arc<SharedWorkerInbox>,
    results: Arc<SnapshotMailbox<LiveAnalysisResult>>,
    control_results: Arc<SnapshotMailbox<LiveControlResult>>,
    notifications: Arc<WorkerNotifications>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl LiveAnalysisWorker {
    pub fn spawn(plugins_dir: PathBuf, memory_budget_bytes: usize) -> (Self, LiveAnalysisReceiver) {
        let inbox = Arc::new(SharedWorkerInbox::default());
        let results = Arc::new(SnapshotMailbox::default());
        let control_results = Arc::new(SnapshotMailbox::default());
        let notifications = Arc::new(WorkerNotifications::default());
        let stop = Arc::new(AtomicBool::new(false));
        let worker_inbox = Arc::clone(&inbox);
        let worker_results = Arc::clone(&results);
        let worker_control = Arc::clone(&control_results);
        let worker_notifications = Arc::clone(&notifications);
        let worker_stop = Arc::clone(&stop);
        let join = thread::spawn(move || {
            run_live_analysis_worker(
                plugins_dir,
                memory_budget_bytes,
                &worker_inbox,
                &worker_results,
                &worker_control,
                &worker_notifications,
                worker_stop,
            );
            worker_inbox.close();
            worker_results.close();
            worker_control.close();
        });
        let receiver = LiveAnalysisReceiver {
            mailbox: Arc::clone(&results),
        };
        (
            Self {
                inbox,
                results,
                control_results,
                notifications,
                stop,
                join: Some(join),
            },
            receiver,
        )
    }

    /// Called when completed analysis or changed control/dataset state needs
    /// display. Stable service ticks do not request repaint. The host may still
    /// use a separate deadline for its own control-plane work.
    pub fn set_repaint_callback(&self, repaint: Arc<dyn Fn() + Send + Sync>) {
        *self
            .notifications
            .repaint
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(repaint);
        // Publish state that may have arrived before the callback was installed.
        self.notifications.notify();
    }

    pub fn queue_stats(&self) -> LiveAnalysisQueueStats {
        let inbox = self
            .inbox
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let results = self
            .results
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        LiveAnalysisQueueStats {
            pending_frames: usize::from(inbox.pending_frame.is_some()),
            replaced_frames: inbox.replaced_frames,
            pending_results: usize::from(results.value.is_some()),
            replaced_results: results.replaced,
        }
    }

    pub fn set_plugin_enabled(&self, index: usize, enabled: bool, epoch: u64) {
        let _ = self.inbox.send(LiveAnalysisCommand::SetPluginEnabled {
            epoch,
            index,
            enabled,
        });
    }

    pub fn set_plugin_setting(&self, index: usize, key: String, value: Value, epoch: u64) {
        let _ = self.inbox.send(LiveAnalysisCommand::SetPluginSetting {
            epoch,
            index,
            key,
            value,
        });
    }

    pub fn invoke_plugin_action(
        &self,
        index: usize,
        request: PluginActionRequest,
        execution: ExecutionContext,
    ) {
        let _ = self.inbox.send(LiveAnalysisCommand::InvokePluginAction {
            index,
            request,
            execution,
        });
    }

    pub fn scan_plugins(&self, epoch: u64) {
        let _ = self.inbox.send(LiveAnalysisCommand::ScanPlugins { epoch });
    }

    pub fn reload_plugin(&self, index: usize, epoch: u64) {
        let _ = self
            .inbox
            .send(LiveAnalysisCommand::ReloadPlugin { epoch, index });
    }

    pub fn reset_plugin(&self, index: usize, epoch: u64) {
        let _ = self
            .inbox
            .send(LiveAnalysisCommand::ResetPlugin { epoch, index });
    }

    pub fn analyze(&self, job: LiveAnalysisJob) {
        let _ = self.inbox.send(LiveAnalysisCommand::Analyze(Box::new(job)));
    }

    pub fn discontinuity(&self, epoch: u64, reason: PluginDiscontinuity) {
        let _ = self
            .inbox
            .send(LiveAnalysisCommand::Discontinuity { epoch, reason });
    }

    /// Drops every persistent context value held by the worker. Paired with
    /// an epoch bump so results computed against the old bus are discarded.
    pub fn clear_persistent(&self, epoch: u64) {
        let _ = self
            .inbox
            .send(LiveAnalysisCommand::ClearPersistent { epoch });
    }

    pub fn set_memory_budget(&self, memory_budget_bytes: usize) {
        let _ = self
            .inbox
            .send(LiveAnalysisCommand::SetMemoryBudget(memory_budget_bytes));
    }

    pub fn set_control_execution(&self, execution: ExecutionContext) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(0);
        if self.inbox.send(LiveAnalysisCommand::SetControlExecution {
            execution,
            ack: ack_tx,
        }) {
            let _ = ack_rx.recv();
        }
    }

    pub fn submit_host_reply(&self, plugin_id: String, reply: HostCommandReply) {
        let _ = self.inbox.send(LiveAnalysisCommand::HostReply {
            plugin_id,
            reply: Box::new(reply),
        });
    }

    pub fn try_recv_control(&self) -> Result<LiveControlResult, mpsc::TryRecvError> {
        self.control_results.try_recv()
    }
}

impl Drop for LiveAnalysisWorker {
    fn drop(&mut self) {
        // Revoke effects and give plugins one immediate control tick before
        // destroying worker-owned instances.
        self.set_control_execution(ExecutionContext::fail_closed());
        // The flag must be set *before* `Stop` is queued: it is the worker
        // loop's own guard, so storing it after `join()` would make the
        // `while !stop.load(..)` check dead and leave shutdown depending
        // entirely on the `Stop` message being reached.
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.inbox.send(LiveAnalysisCommand::Stop);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[derive(Debug, Clone)]
pub struct LiveAnalysisJob {
    pub epoch: u64,
    pub frame: PreviewFrame,
    /// Where this job runs and whether hardware effects are permitted.
    /// Defaults to fail-closed (replay, no effects); the dispatching host
    /// sets `LiveCapture` + effects for the active live-capture worker only.
    pub execution: ExecutionContext,
    /// Serialized `StreamMetadata` for this frame pass.
    pub stream_metadata_json: Option<Vec<u8>>,
    /// Serialized `SensorMonitoringV1` for this frame, when the host is
    /// streaming from a camera that can measure it. `None` on replay and any
    /// source without a monitoring block.
    pub sensor_monitoring_json: Option<Vec<u8>>,
    /// Full replacement snapshot of the persistent context bus. The GUI sends
    /// one when it owned the bus since the last live job (startup and
    /// paused-scrub → live transitions); otherwise the worker's own map stays
    /// authoritative so plugin-published values are never rolled back by a
    /// stale echo.
    pub persistent_seed: Option<HashMap<String, Vec<u8>>>,
    /// Host-authored upserts (`Some`) and removals (`None`) since the last
    /// dispatched job, applied on top of the worker's persistent map.
    pub persistent_updates: HashMap<String, Option<Vec<u8>>>,
}

impl LiveAnalysisJob {
    /// Folds `next` into `self` when the worker coalesces queued jobs, so
    /// host-authored persistent updates from superseded jobs are not lost.
    fn coalesce_with(&mut self, next: LiveAnalysisJob) {
        let LiveAnalysisJob {
            epoch,
            frame,
            execution,
            stream_metadata_json,
            sensor_monitoring_json,
            persistent_seed,
            persistent_updates,
        } = next;
        self.epoch = epoch;
        self.frame = frame;
        self.execution = execution;
        self.stream_metadata_json = stream_metadata_json;
        self.sensor_monitoring_json = sensor_monitoring_json;
        if persistent_seed.is_some() {
            // A newer full snapshot already contains every older update.
            self.persistent_seed = persistent_seed;
            self.persistent_updates = persistent_updates;
        } else {
            self.persistent_updates.extend(persistent_updates);
        }
    }

    /// Applies this job's persistent-bus seed/updates to the worker map.
    fn apply_persistent_changes(&mut self, persistent_data: &mut HashMap<String, Vec<u8>>) {
        if let Some(seed) = self.persistent_seed.take() {
            *persistent_data = seed;
        }
        for (key, value) in self.persistent_updates.drain() {
            match value {
                Some(value) => {
                    persistent_data.insert(key, value);
                }
                None => {
                    persistent_data.remove(&key);
                }
            }
        }
    }
}

#[derive(Debug)]
enum LiveAnalysisCommand {
    SetPluginEnabled {
        epoch: u64,
        index: usize,
        enabled: bool,
    },
    SetPluginSetting {
        epoch: u64,
        index: usize,
        key: String,
        value: Value,
    },
    InvokePluginAction {
        index: usize,
        request: PluginActionRequest,
        execution: ExecutionContext,
    },
    ScanPlugins {
        epoch: u64,
    },
    ReloadPlugin {
        epoch: u64,
        index: usize,
    },
    ResetPlugin {
        epoch: u64,
        index: usize,
    },
    Discontinuity {
        epoch: u64,
        reason: PluginDiscontinuity,
    },
    ClearPersistent {
        epoch: u64,
    },
    Analyze(Box<LiveAnalysisJob>),
    SetMemoryBudget(usize),
    SetControlExecution {
        execution: ExecutionContext,
        ack: mpsc::SyncSender<()>,
    },
    HostReply {
        plugin_id: String,
        reply: Box<HostCommandReply>,
    },
    Stop,
}

#[derive(Debug, Clone)]
enum PluginEventFrameData {
    Upstream {
        source: LiveEventSource,
        event_range: Range<u64>,
    },
    Inline(Box<[FfiCdEvent]>),
}

#[derive(Debug, Clone)]
struct PluginEventFrame {
    data: PluginEventFrameData,
    window_start_us: u64,
    window_end_us: u64,
    byte_len: usize,
}

#[derive(Debug)]
pub struct PluginEventHistory {
    frames: VecDeque<PluginEventFrame>,
    memory_budget_bytes: usize,
    memory_usage_bytes: usize,
    upstream: Option<LiveEventSource>,
    upstream_cursor: Option<CursorId>,
    /// True when this history registered `upstream_cursor` itself. Borrowed
    /// cursors (e.g. the pipeline controller's) stay registered on detach so
    /// their owner can re-attach without a stale id.
    owns_upstream_cursor: bool,
}

impl Default for PluginEventHistory {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            memory_budget_bytes: DEFAULT_EVENT_HISTORY_BUDGET_BYTES,
            memory_usage_bytes: 0,
            upstream: None,
            upstream_cursor: None,
            owns_upstream_cursor: false,
        }
    }
}

impl PluginEventHistory {
    pub fn attach_upstream(&mut self, source: LiveEventSource, cursor: Option<CursorId>) {
        if self
            .upstream
            .as_ref()
            .is_some_and(|existing| existing.ptr_eq(&source))
        {
            if self.upstream_cursor.is_none() {
                match cursor {
                    Some(cursor) => {
                        self.upstream_cursor = Some(cursor);
                        self.owns_upstream_cursor = false;
                    }
                    None => {
                        self.upstream_cursor = Some(register_plugin_cursor(&source));
                        self.owns_upstream_cursor = true;
                    }
                }
            }
            return;
        }

        let replaces_other_source = self.upstream.is_some();
        self.detach_upstream();
        // Frames retained from the previous source describe a different
        // timeline: their windows carry that session's timestamps (a restarted
        // camera or a re-opened replay starts over), and their `Upstream`
        // payloads point at a ring nobody writes to any more. Keeping them
        // would interleave two timelines in `frames`.
        if replaces_other_source {
            self.clear();
        }
        let owns_cursor = cursor.is_none();
        let cursor = cursor.unwrap_or_else(|| register_plugin_cursor(&source));
        self.upstream = Some(source);
        self.upstream_cursor = Some(cursor);
        self.owns_upstream_cursor = owns_cursor;
    }

    fn attach_upstream_with_backlog(
        &mut self,
        source: LiveEventSource,
        first_event_idx: u64,
    ) -> Result<(), String> {
        self.detach_upstream();
        self.clear();
        let (cursor, batches) = match source.register_cursor_with_backlog(
            "plugin-runtime",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::FailLoud,
            },
            first_event_idx,
        ) {
            Ok(registered) => registered,
            Err(err) => {
                self.attach_upstream(source, None);
                return Err(format!(
                    "plugin retained history fell behind upstream events at startup: {err}"
                ));
            }
        };
        self.upstream = Some(source);
        self.upstream_cursor = Some(cursor);
        self.owns_upstream_cursor = true;
        for batch in batches {
            self.push_upstream_batch(batch);
        }
        Ok(())
    }

    pub fn detach_upstream(&mut self) {
        if let (Some(source), Some(cursor)) = (&self.upstream, self.upstream_cursor) {
            if self.owns_upstream_cursor {
                source.unregister_cursor(cursor);
            }
        }
        self.upstream = None;
        self.upstream_cursor = None;
        self.owns_upstream_cursor = false;
    }

    pub fn sync_from_upstream(&mut self) -> Result<(), String> {
        let (Some(source), Some(cursor)) = (&self.upstream, self.upstream_cursor) else {
            return Ok(());
        };
        let batches = source
            .drain_cursor_frames(cursor)
            .map_err(|err| format!("plugin retained history fell behind upstream events: {err}"))?;
        for batch in batches {
            self.push_upstream_batch(batch);
        }
        Ok(())
    }

    pub fn push_frame(&mut self, frame: &PreviewFrame) {
        let Some(event_count) = frame.event_count() else {
            return;
        };
        if event_count == 0 {
            return;
        }

        let data = match (frame.event_source.as_ref(), frame.event_range.as_ref()) {
            (Some(source), Some(event_range)) => PluginEventFrameData::Upstream {
                source: source.clone(),
                event_range: event_range.clone(),
            },
            (None, None) => {
                let Some(events) = frame.events_snapshot() else {
                    return;
                };
                PluginEventFrameData::Inline(
                    events
                        .iter()
                        .copied()
                        .map(FfiCdEvent::from)
                        .collect::<Box<[FfiCdEvent]>>(),
                )
            }
            _ => {
                eprintln!("inconsistent upstream metadata: event_source and event_range must both be present or both absent");
                return;
            }
        };

        let byte_len = event_count.saturating_mul(std::mem::size_of::<FfiCdEvent>());
        self.push_retained_frame(PluginEventFrame {
            data,
            window_start_us: frame.window_start_us,
            window_end_us: frame.window_end_us,
            byte_len,
        });
    }

    fn push_upstream_batch(&mut self, batch: LiveEventFrameBatch) {
        if batch.events.is_empty() {
            return;
        }
        let byte_len = batch
            .events
            .len()
            .saturating_mul(std::mem::size_of::<FfiCdEvent>());
        self.push_retained_frame(PluginEventFrame {
            data: PluginEventFrameData::Inline(batch.events.into_boxed_slice()),
            window_start_us: batch.window_start_us,
            window_end_us: batch.window_end_us,
            byte_len,
        });
    }

    /// Appends a frame, keeping `frames` ordered by window.
    ///
    /// The ordering is a hard invariant: `frame_range_for_timestamps` binary
    /// searches over it and plugins walk the returned index range as a
    /// timeline. A frame whose window opens before the newest retained one
    /// belongs to a different timeline — a source switch, a backward seek, or
    /// a sensor timestamp reset — so the pre-jump history is dropped instead
    /// of being interleaved with it. Dropping unreachable history silently
    /// matches how the memory budget evicts frames.
    fn push_retained_frame(&mut self, frame: PluginEventFrame) {
        if self.frames.back().is_some_and(|newest| {
            frame.window_start_us < newest.window_start_us
                || frame.window_end_us < newest.window_end_us
        }) {
            self.clear();
        }
        let byte_len = frame.byte_len;
        self.frames.push_back(frame);
        self.memory_usage_bytes = self.memory_usage_bytes.saturating_add(byte_len);
        self.enforce_memory_budget();
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn oldest_timestamp_us(&self) -> Option<u64> {
        self.frames.front().map(|frame| frame.window_start_us)
    }

    pub fn frame_window(&self, index: usize) -> Option<(u64, u64)> {
        let frame = self.frames.get(index)?;
        Some((frame.window_start_us, frame.window_end_us))
    }

    pub fn materialize_frame(&self, index: usize) -> Option<Box<[FfiCdEvent]>> {
        let frame = self.frames.get(index)?;
        match &frame.data {
            PluginEventFrameData::Upstream {
                source,
                event_range,
            } => {
                let events = source.compact_events_for_range(event_range.clone())?;
                Some(events.into_boxed_slice())
            }
            PluginEventFrameData::Inline(events) => Some(events.clone()),
        }
    }

    /// Retained frames are ordered by window (see `push_retained_frame`), so
    /// the bounds can be binary searched. This runs on the plugin FFI callback
    /// path, where a panic would cross an `extern "C"` boundary and abort the
    /// process: the ordering is established on insertion, never asserted here.
    pub fn frame_range_for_timestamps(
        &self,
        start_timestamp_us: u64,
        end_timestamp_us: u64,
    ) -> Option<(usize, usize)> {
        if self.frames.is_empty() || start_timestamp_us > end_timestamp_us {
            return None;
        }

        let start_index = self.first_frame_with_window_end_at_or_after(start_timestamp_us)?;
        let end_index = self.first_frame_with_window_start_after(end_timestamp_us);
        if start_index >= end_index {
            None
        } else {
            Some((start_index, end_index))
        }
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.memory_usage_bytes = 0;
    }

    pub fn set_memory_budget(&mut self, memory_budget_bytes: usize) {
        self.memory_budget_bytes = memory_budget_bytes;
        self.enforce_memory_budget();
    }

    pub fn memory_budget_bytes(&self) -> usize {
        self.memory_budget_bytes
    }

    pub fn memory_usage_bytes(&self) -> usize {
        self.memory_usage_bytes
    }

    fn first_frame_with_window_end_at_or_after(&self, timestamp_us: u64) -> Option<usize> {
        let mut left = 0usize;
        let mut right = self.frames.len();
        while left < right {
            let mid = left + (right - left) / 2;
            if self.frames[mid].window_end_us < timestamp_us {
                left = mid + 1;
            } else {
                right = mid;
            }
        }

        (left < self.frames.len()).then_some(left)
    }

    fn first_frame_with_window_start_after(&self, timestamp_us: u64) -> usize {
        let mut left = 0usize;
        let mut right = self.frames.len();
        while left < right {
            let mid = left + (right - left) / 2;
            if self.frames[mid].window_start_us <= timestamp_us {
                left = mid + 1;
            } else {
                right = mid;
            }
        }

        left
    }

    fn enforce_memory_budget(&mut self) {
        while self.frames.len() > 1 && self.memory_usage_bytes > self.memory_budget_bytes {
            let Some(frame) = self.frames.pop_front() else {
                break;
            };
            self.memory_usage_bytes = self.memory_usage_bytes.saturating_sub(frame.byte_len);
        }
    }
}

impl Drop for PluginEventHistory {
    fn drop(&mut self) {
        self.detach_upstream();
    }
}

fn register_plugin_cursor(source: &LiveEventSource) -> CursorId {
    source.register_cursor(
        "plugin-runtime",
        CursorPolicy::Lossless {
            backpressure: BackpressureBehavior::FailLoud,
        },
    )
}

#[derive(Debug, Clone)]
struct CachedSettingValue {
    fetched_at: Instant,
    value: Option<Value>,
}

#[derive(Debug, Clone)]
struct CachedStatusEntries {
    fetched_at: Instant,
    entries: Vec<StatusEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PluginManifest {
    /// Stable machine identity used for service routing and capability grants.
    /// Plugins that participate in the control plane must declare it.
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub version: String,
    /// Oldest Augur host release this plugin supports. Hosts reject newer
    /// requirements before loading the dynamic library instead of silently
    /// running a plugin without the context or host services it expects.
    #[serde(default)]
    pub min_augur_version: Option<String>,
    pub description: Option<String>,
    pub domain: Option<String>,
    pub library: Option<String>,
    /// Closed host-command verbs this plugin may emit. Declaration is only
    /// the first gate; the GUI applies its own persisted user consent.
    #[serde(default)]
    pub host_commands: Vec<String>,
}

#[derive(Debug, Clone)]
struct PluginSpec {
    entry_dir: PathBuf,
    manifest: Option<PluginManifest>,
    display_name: String,
}

impl PluginSpec {
    fn manifest(&self) -> Result<&PluginManifest, String> {
        self.manifest
            .as_ref()
            .ok_or_else(|| format!("plugin manifest missing for {}", self.entry_dir.display()))
    }
}

pub struct DynPlugin {
    _lib: Library,
    vtable: PluginVTable,
    control_vtable: Option<PluginControlVTable>,
    instance: *mut c_void,
    manifest: PluginManifest,
    cached_name: String,
    cached_description: String,
    cached_schema: SettingsSchema,
    cached_dependencies: Vec<String>,
    input_kind: PluginInput,
    capabilities: PluginCapabilities,
    cached_setting_values: HashMap<String, CachedSettingValue>,
    cached_status_entries: Option<CachedStatusEntries>,
    schema_fetched_at: Option<Instant>,
}

impl DynPlugin {
    fn load(spec: &PluginSpec) -> Result<Self, String> {
        let manifest = spec.manifest()?;
        let library_path = find_library_file(&spec.entry_dir, manifest)?;
        let lib = unsafe { Library::new(&library_path) }
            .map_err(|err| format!("loading {} failed: {err}", library_path.display()))?;
        let entry = unsafe { lib.get::<PluginEntry>(b"augur_plugin_vtable\0") }
            .map_err(|err| format!("loading symbol {PLUGIN_ENTRY_SYMBOL} failed: {err}"))?;
        let vtable = validate_plugin_vtable(unsafe { entry() })?;
        let control_vtable =
            (!vtable.control_vtable.is_null()).then(|| unsafe { *vtable.control_vtable });
        let instance = unsafe { (vtable.create)() };
        if instance.is_null() {
            return Err("plugin create() returned a null instance".into());
        }

        let mut plugin = Self {
            _lib: lib,
            vtable,
            control_vtable,
            instance,
            manifest: manifest.clone(),
            cached_name: String::new(),
            cached_description: String::new(),
            cached_schema: SettingsSchema::default(),
            cached_dependencies: Vec::new(),
            input_kind: PluginInput::FrameOnly,
            capabilities: PluginCapabilities::default(),
            cached_setting_values: HashMap::new(),
            cached_status_entries: None,
            schema_fetched_at: None,
        };
        if let Err(err) = plugin.refresh_cached_metadata() {
            unsafe {
                (plugin.vtable.destroy)(plugin.instance);
            }
            return Err(err);
        }
        Ok(plugin)
    }

    fn refresh_cached_metadata(&mut self) -> Result<(), String> {
        let name = self
            .call_string(self.vtable.name)?
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.manifest.name.clone());
        let description = self
            .call_string(self.vtable.description)?
            .or_else(|| self.manifest.description.clone())
            .unwrap_or_default();
        let schema = self.read_json(self.vtable.settings_schema)?;
        let input_kind = unsafe { (self.vtable.input_kind)(self.instance) };
        let capabilities = unsafe { (self.vtable.capabilities)(self.instance) };
        let dependency_count = unsafe { (self.vtable.num_dependencies)(self.instance) };
        let mut dependencies = Vec::with_capacity(dependency_count);
        for index in 0..dependency_count {
            if let Some(dependency) = self.call_dependency(index)? {
                dependencies.push(dependency);
            }
        }

        self.cached_name = name;
        self.cached_description = description;
        self.cached_schema = schema;
        self.cached_dependencies = dependencies;
        self.input_kind = input_kind;
        self.capabilities = capabilities;
        self.invalidate_ui_cache();
        Ok(())
    }

    fn call_string(
        &self,
        func: unsafe extern "C" fn(*const c_void) -> FfiString,
    ) -> Result<Option<String>, String> {
        let ffi = unsafe { func(self.instance) };
        ffi_string_to_option(ffi, "plugin returned invalid UTF-8")
    }

    fn call_dependency(&self, index: usize) -> Result<Option<String>, String> {
        let ffi = unsafe { (self.vtable.dependency)(self.instance, index) };
        ffi_string_to_option(
            ffi,
            &format!("plugin dependency {index} is not valid UTF-8"),
        )
    }

    fn read_json<T: serde::de::DeserializeOwned>(
        &self,
        func: unsafe extern "C" fn(*const c_void, *mut *const u8, *mut usize),
    ) -> Result<T, String> {
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        unsafe {
            func(self.instance, &mut out_ptr, &mut out_len);
        }
        let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
        serde_json::from_slice(bytes)
            .map_err(|err| format!("plugin returned invalid JSON payload: {err}"))
    }

    pub fn name(&self) -> &str {
        &self.cached_name
    }

    pub fn id(&self) -> Option<&str> {
        self.manifest.id.as_deref()
    }

    pub fn declared_host_commands(&self) -> &[String] {
        &self.manifest.host_commands
    }

    pub fn description(&self) -> &str {
        &self.cached_description
    }

    pub fn input_kind(&self) -> PluginInput {
        self.input_kind
    }

    pub fn capabilities(&self) -> PluginCapabilities {
        self.capabilities
    }

    pub fn has_control_extension(&self) -> bool {
        self.control_vtable.is_some()
    }

    pub fn dependencies(&self) -> &[String] {
        &self.cached_dependencies
    }

    pub fn settings_schema(&self) -> &SettingsSchema {
        &self.cached_schema
    }

    /// Re-reads the settings schema from the plugin at the UI cache cadence.
    /// Plugins may build schemas from live state (e.g. the currently attached
    /// serial ports), so a schema cached only at load time goes stale.
    pub fn refresh_settings_schema_if_stale(&mut self) -> Result<(), String> {
        let now = Instant::now();
        if let Some(fetched_at) = self.schema_fetched_at {
            if now.duration_since(fetched_at) < PLUGIN_UI_CACHE_INTERVAL {
                return Ok(());
            }
        }
        self.schema_fetched_at = Some(now);
        let schema: SettingsSchema = self.read_json(self.vtable.settings_schema)?;
        if schema != self.cached_schema {
            self.cached_schema = schema;
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        unsafe {
            (self.vtable.reset)(self.instance);
        }
        self.invalidate_ui_cache();
    }

    pub fn on_discontinuity(&mut self, reason: PluginDiscontinuity) {
        unsafe {
            (self.vtable.on_discontinuity)(self.instance, reason);
        }
        self.invalidate_ui_cache();
    }

    pub fn on_action(
        &mut self,
        request: &PluginActionRequest,
        execution: &ExecutionContext,
    ) -> Result<(), String> {
        let json = serde_json::to_vec(request)
            .map_err(|err| format!("serializing action request failed: {err}"))?;
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        let ok = unsafe {
            (self.vtable.on_action)(
                self.instance,
                FfiSlice::from_slice(&json),
                execution.as_ffi(),
                &mut out_ptr,
                &mut out_len,
            )
        };
        self.invalidate_ui_cache();
        if ok {
            Ok(())
        } else {
            let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
            let message = String::from_utf8_lossy(bytes).into_owned();
            if message.is_empty() {
                Err(format!("action '{}' failed", request.action_id))
            } else {
                Err(message)
            }
        }
    }

    pub fn get_setting_value(&self, key: &str) -> Result<Option<Value>, String> {
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        let found = unsafe {
            (self.vtable.get_setting)(
                self.instance,
                FfiString::from(key),
                &mut out_ptr,
                &mut out_len,
            )
        };
        if !found {
            return Ok(None);
        }
        let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
        serde_json::from_slice(bytes)
            .map(Some)
            .map_err(|err| format!("plugin setting {key} is not valid JSON: {err}"))
    }

    pub fn get_setting_value_cached(&mut self, key: &str) -> Result<Option<Value>, String> {
        let now = Instant::now();
        if let Some(cached) = self.cached_setting_values.get(key) {
            if now.duration_since(cached.fetched_at) < PLUGIN_UI_CACHE_INTERVAL {
                return Ok(cached.value.clone());
            }
        }

        let value = self.get_setting_value(key)?;
        self.cached_setting_values.insert(
            key.to_owned(),
            CachedSettingValue {
                fetched_at: now,
                value: value.clone(),
            },
        );
        Ok(value)
    }

    pub fn set_setting_value(&mut self, key: &str, value: &Value) -> Result<bool, String> {
        let json = serde_json::to_vec(value)
            .map_err(|err| format!("serializing setting failed: {err}"))?;
        let updated = unsafe {
            (self.vtable.set_setting)(
                self.instance,
                FfiString::from(key),
                FfiSlice::from_slice(&json),
            )
        };
        if updated {
            self.invalidate_ui_cache();
        }
        Ok(updated)
    }

    fn snapshot_setting_values(&mut self) -> HashMap<String, Value> {
        let keys: Vec<String> = self
            .cached_schema
            .sections
            .iter()
            .flat_map(|section| &section.items)
            .filter(|item| !matches!(item.kind, SettingKind::Button { .. }))
            .map(|item| item.key.clone())
            .collect();
        let mut values = HashMap::with_capacity(keys.len());
        for key in keys {
            if let Ok(Some(value)) = self.get_setting_value_cached(&key) {
                values.insert(key, value);
            }
        }
        values
    }

    pub fn status_entries(&self) -> Result<Vec<StatusEntry>, String> {
        self.read_json(self.vtable.status_entries)
    }

    pub fn status_entries_cached(&mut self) -> Result<Vec<StatusEntry>, String> {
        let now = Instant::now();
        if let Some(cached) = &self.cached_status_entries {
            if now.duration_since(cached.fetched_at) < PLUGIN_UI_CACHE_INTERVAL {
                return Ok(cached.entries.clone());
            }
        }

        let entries = self.status_entries()?;
        self.cached_status_entries = Some(CachedStatusEntries {
            fetched_at: now,
            entries: entries.clone(),
        });
        Ok(entries)
    }

    pub fn host_views(&self) -> Result<HostViewRegistry, String> {
        self.read_json(self.vtable.host_views)
    }

    pub fn host_view_dataset(&self, dataset_id: &str) -> Result<Option<Vec<u8>>, String> {
        let bytes = self.call_optional_bytes(|inst, ptr, len| unsafe {
            (self.vtable.host_view_dataset)(inst, FfiString::from(dataset_id), ptr, len)
        });
        Ok(bytes.map(|b| b.to_vec()))
    }

    pub fn host_view_dataset_generation(&self, dataset_id: &str) -> u64 {
        unsafe {
            (self.vtable.host_view_dataset_generation)(self.instance, FfiString::from(dataset_id))
        }
    }

    pub fn invalidate_ui_cache(&mut self) {
        self.cached_setting_values.clear();
        self.cached_status_entries = None;
    }

    fn call_optional_bytes(
        &self,
        call: impl FnOnce(*const c_void, *mut *const u8, *mut usize) -> bool,
    ) -> Option<&[u8]> {
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        if !call(self.instance, &mut out_ptr, &mut out_len) {
            return None;
        }
        Some(unsafe { bytes_from_out_ptr(out_ptr, out_len) })
    }

    pub fn process_frame(
        &mut self,
        frame: &PreviewFrame,
        raw_events: &[FfiCdEvent],
        pass: &AnalysisPassContext<'_>,
        analysis_output: &mut AnalysisOutput,
        context_data: &mut HashMap<String, Vec<u8>>,
        persistent_data: &mut HashMap<String, Vec<u8>>,
    ) {
        let event_store = pass.event_store;
        let history_cache = pass.history_cache;
        let ffi_frame = FfiPreviewFrame {
            width: frame.width,
            height: frame.height,
            pixels: FfiSlice::from_slice(&frame.pixels),
            events: FfiSlice::from_slice(raw_events),
            external_triggers: FfiSlice::from_slice(&frame.external_triggers),
            window_start_us: frame.window_start_us,
            window_end_us: frame.window_end_us,
        };

        let mut output_bridge = OutputBridge {
            output: analysis_output,
        };
        let mut context_bridge = ContextBridge {
            data: context_data,
            persistent_data,
        };
        let store_bridge = EventStoreBridge {
            store: event_store,
            cache: history_cache,
        };
        let mut callbacks = FfiOutputCallbacks {
            ctx: (&mut output_bridge as *mut OutputBridge).cast(),
            add_marker_overlay,
            add_warning,
        };
        let mut plugin_context = FfiPluginContext {
            ctx: (&mut context_bridge as *mut ContextBridge).cast(),
            publish: publish_context_value,
            get: get_context_value,
            publish_persistent: publish_persistent_context_value,
            get_persistent: get_persistent_context_value,
            execution: pass.execution.as_ffi(),
        };
        let ffi_event_store = FfiEventStoreHandle {
            ctx: (&store_bridge as *const EventStoreBridge).cast(),
            frame_count: frame_count_callback,
            frame_at: frame_at_callback,
            frame_range_for_timestamps: frame_range_for_timestamps_callback,
            oldest_timestamp_us: oldest_timestamp_callback,
        };

        unsafe {
            (self.vtable.process_frame)(
                self.instance,
                &ffi_frame,
                &mut callbacks,
                &mut plugin_context,
                &ffi_event_store,
            );
        }
    }

    fn process_control(
        &mut self,
        inbox: &PluginControlInbox,
        execution: &ExecutionContext,
    ) -> Result<ControlEmissions, String> {
        let Some(control) = self.control_vtable.as_ref() else {
            return Ok(ControlEmissions::default());
        };
        let inbox_json = serde_json::to_vec(inbox)
            .map_err(|err| format!("serializing control inbox failed: {err}"))?;
        let mut emissions = ControlEmissions::default();
        let mut bridge = ControlOutputBridge {
            emissions: &mut emissions,
        };
        let mut context = FfiPluginControlContext {
            ctx: (&mut bridge as *mut ControlOutputBridge).cast(),
            inbox_json: FfiSlice::from_slice(&inbox_json),
            execution: execution.as_ffi(),
            emit_service_request,
            emit_host_command,
        };
        unsafe { (control.process_control)(self.instance, &mut context) };
        Ok(emissions)
    }

    fn handle_service_request(
        &mut self,
        request: &PluginServiceRequest,
        execution: &ExecutionContext,
    ) -> Result<PluginServiceReply, String> {
        let Some(control) = self.control_vtable.as_ref() else {
            return Ok(rejected_service_reply(
                request,
                "unsupported_service",
                format!("service '{}' is not supported", request.service),
            ));
        };
        let json = serde_json::to_vec(request)
            .map_err(|err| format!("serializing service request failed: {err}"))?;
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        unsafe {
            (control.handle_service_request)(
                self.instance,
                FfiSlice::from_slice(&json),
                execution.as_ffi(),
                &mut out_ptr,
                &mut out_len,
            );
        }
        let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
        serde_json::from_slice(bytes)
            .map_err(|err| format!("plugin returned invalid service reply: {err}"))
    }

    fn control_snapshots(&self) -> Result<Vec<PluginControlSnapshot>, String> {
        let Some(control) = self.control_vtable.as_ref() else {
            return Ok(Vec::new());
        };
        self.read_json(control.control_snapshots)
    }
}

#[derive(Debug, Default)]
struct ControlEmissions {
    service_requests: Vec<PluginServiceRequest>,
    host_requests: Vec<HostCommandRequest>,
}

struct ControlOutputBridge<'a> {
    emissions: &'a mut ControlEmissions,
}

unsafe extern "C" fn emit_service_request(ctx: *mut c_void, data: FfiSlice<u8>) {
    let Some(bridge) = ctx.cast::<ControlOutputBridge>().as_mut() else {
        return;
    };
    if let Ok(request) = serde_json::from_slice(unsafe { data.as_slice() }) {
        bridge.emissions.service_requests.push(request);
    }
}

unsafe extern "C" fn emit_host_command(ctx: *mut c_void, data: FfiSlice<u8>) {
    let Some(bridge) = ctx.cast::<ControlOutputBridge>().as_mut() else {
        return;
    };
    if let Ok(request) = serde_json::from_slice(unsafe { data.as_slice() }) {
        bridge.emissions.host_requests.push(request);
    }
}

fn validate_plugin_vtable(vtable_ptr: *const PluginVTable) -> Result<PluginVTable, String> {
    if vtable_ptr.is_null() {
        return Err("plugin entry returned a null vtable pointer".into());
    }

    let expected_size = std::mem::size_of::<PluginVTable>();
    let reported_size = unsafe { (*vtable_ptr).vtable_size };
    if reported_size != expected_size {
        return Err(format!(
            "plugin vtable size mismatch (plugin: {reported_size}, host: {expected_size}) — \
             rebuild the plugin against the current augur-plugin-api"
        ));
    }

    let reported_abi = unsafe { (*vtable_ptr).abi_version };
    if reported_abi != PLUGIN_ABI_VERSION {
        return Err(format!(
            "plugin ABI mismatch (plugin: {reported_abi}, host: {PLUGIN_ABI_VERSION}) — \
             rebuild the plugin against the current augur-plugin-api"
        ));
    }

    let vtable = unsafe { *vtable_ptr };
    if !plugin_vtable_looks_plausible(&vtable) {
        return Err(
            "plugin vtable contains invalid function pointers — rebuild the plugin against the \
             current augur-plugin-api"
                .into(),
        );
    }

    if !vtable.control_vtable.is_null() {
        validate_plugin_control_vtable(vtable.control_vtable)?;
    }

    Ok(vtable)
}

fn validate_plugin_control_vtable(vtable_ptr: *const PluginControlVTable) -> Result<(), String> {
    let expected_size = std::mem::size_of::<PluginControlVTable>();
    let reported_size = unsafe { (*vtable_ptr).vtable_size };
    if reported_size != expected_size {
        return Err(format!(
            "plugin control vtable size mismatch (plugin: {reported_size}, host: {expected_size}) — \
             rebuild the plugin against the current augur-plugin-api"
        ));
    }

    let control = unsafe { *vtable_ptr };
    if !plugin_control_vtable_looks_plausible(&control) {
        return Err(
            "plugin control vtable contains invalid function pointers — rebuild the plugin against \
             the current augur-plugin-api"
                .into(),
        );
    }

    Ok(())
}

fn plugin_vtable_looks_plausible(vtable: &PluginVTable) -> bool {
    [
        vtable.create as usize,
        vtable.destroy as usize,
        vtable.name as usize,
        vtable.description as usize,
        vtable.reset as usize,
        vtable.on_discontinuity as usize,
        vtable.input_kind as usize,
        vtable.capabilities as usize,
        vtable.num_dependencies as usize,
        vtable.dependency as usize,
        vtable.process_frame as usize,
        vtable.on_action as usize,
        vtable.settings_schema as usize,
        vtable.get_setting as usize,
        vtable.set_setting as usize,
        vtable.status_entries as usize,
        vtable.host_views as usize,
        vtable.host_view_dataset as usize,
        vtable.host_view_dataset_generation as usize,
    ]
    .into_iter()
    .all(|address| address >= MIN_PLAUSIBLE_FUNCTION_POINTER)
}

fn plugin_control_vtable_looks_plausible(vtable: &PluginControlVTable) -> bool {
    [
        vtable.process_control as usize,
        vtable.handle_service_request as usize,
        vtable.control_snapshots as usize,
    ]
    .into_iter()
    .all(|address| address >= MIN_PLAUSIBLE_FUNCTION_POINTER)
}

impl Drop for DynPlugin {
    fn drop(&mut self) {
        unsafe {
            (self.vtable.destroy)(self.instance);
        }
    }
}

pub struct ManagedPlugin {
    spec: PluginSpec,
    plugin: Option<DynPlugin>,
    load_error: Option<String>,
    enabled: bool,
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

    pub fn enabled(&self) -> bool {
        self.enabled && self.plugin.is_some()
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
        } else {
            "error"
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
    plugins_dir: PathBuf,
    records: Vec<ManagedPlugin>,
}

impl PluginManager {
    pub fn new(plugins_dir: PathBuf) -> Self {
        Self {
            plugins_dir,
            records: Vec::new(),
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

    pub fn scan_and_load(&mut self) -> Result<(), String> {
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
            if !path.is_dir() {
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
        Ok(())
    }

    pub fn reload_plugin(&mut self, index: usize) -> Result<(), String> {
        let Some(record) = self.records.get_mut(index) else {
            return Err(format!("plugin index {index} is out of range"));
        };
        let was_enabled = record.enabled();
        let mut refreshed = load_record(record.spec.entry_dir.clone());
        let result = match &refreshed.load_error {
            Some(err) => Err(err.clone()),
            None => {
                refreshed.enabled = was_enabled && refreshed.plugin.is_some();
                Ok(())
            }
        };
        *record = refreshed;
        result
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

    pub fn ui_descriptors(&mut self, warnings: &mut Vec<String>) -> Vec<PluginUiDescriptor> {
        self.records
            .iter_mut()
            .enumerate()
            .map(|(index, record)| {
                let enabled = record.enabled();
                let name = record.name().to_owned();
                let description = record.description().to_owned();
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
                    )
                };
                PluginUiDescriptor {
                    index,
                    name,
                    id,
                    description,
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

/// Upper bound on retained request/reply dedupe entries, per map. Reached only
/// by a plugin issuing requests continuously for hours; eviction is
/// oldest-first, so a replayed *recent* request is still deduped.
const MAX_RETAINED_CONTROL_REQUESTS: usize = 1024;

#[derive(Default)]
struct ControlPlaneState {
    execution: ExecutionContext,
    service_replies: HashMap<String, Vec<PluginServiceReply>>,
    host_replies: HashMap<String, Vec<HostCommandReply>>,
    service_cache: HashMap<(String, u64), (PluginServiceRequest, PluginServiceReply)>,
    host_requests: HashMap<(String, u64), (HostCommandRequest, Option<HostCommandReply>)>,
    /// Insertion order for `service_cache` / `host_requests`, used to evict
    /// oldest-first once `MAX_RETAINED_CONTROL_REQUESTS` is exceeded.
    service_cache_order: VecDeque<(String, u64)>,
    host_requests_order: VecDeque<(String, u64)>,
}

impl ControlPlaneState {
    /// Drops every request/reply record while keeping `execution`.
    ///
    /// Must be called whenever plugin instances are recreated (reload) or
    /// reset (discontinuity): the dedupe maps are keyed by the plugin's own
    /// `request_id` counter, which restarts at 1 in a fresh instance. Without
    /// this, a recycled id either collides with a stale entry and is rejected
    /// as `request_id_conflict`, or — worse — matches one byte-for-byte and is
    /// answered from `service_cache` while the target plugin is never invoked,
    /// so a repeated `output_off.v1` reports `Accepted` without touching the
    /// device.
    fn reset_requests(&mut self) {
        self.service_replies.clear();
        self.host_replies.clear();
        self.service_cache.clear();
        self.host_requests.clear();
        self.service_cache_order.clear();
        self.host_requests_order.clear();
    }

    /// Retires settled dedupe entries while preserving requests still awaiting
    /// a host reply. Used at a discontinuity, where plugin instances survive
    /// (so an in-flight request is still owned by someone) but may restart
    /// their own request-id counters.
    fn forget_answered_requests(&mut self) {
        self.service_cache.clear();
        self.service_cache_order.clear();
        self.host_requests.retain(|_, (_, reply)| reply.is_none());
        self.host_requests_order
            .retain(|key| self.host_requests.contains_key(key));
    }

    fn cache_service_reply(
        &mut self,
        key: (String, u64),
        request: PluginServiceRequest,
        reply: PluginServiceReply,
    ) {
        if self
            .service_cache
            .insert(key.clone(), (request, reply))
            .is_none()
        {
            self.service_cache_order.push_back(key);
        }
        while self.service_cache_order.len() > MAX_RETAINED_CONTROL_REQUESTS {
            if let Some(oldest) = self.service_cache_order.pop_front() {
                self.service_cache.remove(&oldest);
            }
        }
    }

    fn record_host_request(&mut self, key: (String, u64), request: HostCommandRequest) {
        if self
            .host_requests
            .insert(key.clone(), (request, None))
            .is_none()
        {
            self.host_requests_order.push_back(key);
        }
        if self.host_requests_order.len() <= MAX_RETAINED_CONTROL_REQUESTS {
            return;
        }
        // Evict oldest-first, but never a request still awaiting its host
        // reply — dropping that would strand the plugin with no reply and no
        // timeout. In-flight requests are naturally few (each awaits a host
        // round-trip), so this always makes progress in practice.
        let mut excess = self.host_requests_order.len() - MAX_RETAINED_CONTROL_REQUESTS;
        let mut retained = VecDeque::with_capacity(self.host_requests_order.len());
        while let Some(key) = self.host_requests_order.pop_front() {
            let answered = matches!(self.host_requests.get(&key), Some((_, Some(_))));
            if excess > 0 && answered {
                self.host_requests.remove(&key);
                excess -= 1;
            } else {
                retained.push_back(key);
            }
        }
        self.host_requests_order = retained;
    }

    /// Fills an in-flight request's reply slot, ignoring later replies for the
    /// same id. Write-once matters because a plugin recording is finalized
    /// under its *start* request id when the operator (not the plugin) stopped
    /// it; overwriting would make a duplicate start emission replay
    /// `RecordingFinalized` instead of `RecordingStarted`.
    fn resolve_host_request(&mut self, plugin_id: String, reply: HostCommandReply) {
        let key = (plugin_id.clone(), reply.request_id);
        let Some((_, cached_reply)) = self.host_requests.get_mut(&key) else {
            return;
        };
        if cached_reply.is_none() {
            *cached_reply = Some(reply.clone());
        }
        self.host_replies.entry(plugin_id).or_default().push(reply);
    }

    /// Drops reply inboxes addressed to plugins that no longer exist or are
    /// disabled. Only enabled, id-bearing plugins drain their own inbox, so
    /// without this a disabled plugin's queue is retained for the whole
    /// process lifetime.
    fn prune_inboxes(&mut self, manager: &PluginManager) {
        let live: HashSet<&str> = manager
            .records()
            .iter()
            .filter(|record| record.enabled())
            .filter_map(ManagedPlugin::plugin)
            .filter(|plugin| plugin.has_control_extension())
            .filter_map(DynPlugin::id)
            .collect();
        self.service_replies
            .retain(|plugin_id, _| live.contains(plugin_id.as_str()));
        self.host_replies
            .retain(|plugin_id, _| live.contains(plugin_id.as_str()));
    }
}

fn host_command_verb(command: &HostCommand) -> &'static str {
    match command {
        HostCommand::StartRecording { .. } => "start_recording",
        HostCommand::StopRecording => "stop_recording",
        HostCommand::ApplyCameraConfiguration { .. } => "apply_camera_configuration",
        HostCommand::RestoreCameraConfiguration => "restore_camera_configuration",
    }
}

fn rejected_service_reply(
    request: &PluginServiceRequest,
    code: &str,
    message: String,
) -> PluginServiceReply {
    PluginServiceReply {
        request_id: request.request_id,
        source_plugin_id: request.source_plugin_id.clone(),
        target_plugin_id: request.target_plugin_id.clone(),
        service: request.service.clone(),
        outcome: PluginServiceOutcome::Rejected {
            code: code.into(),
            message,
        },
    }
}

fn collect_control_snapshots(
    manager: &PluginManager,
    warnings: &mut Vec<String>,
) -> Vec<PluginControlSnapshot> {
    let mut snapshots = Vec::new();
    for record in manager.records() {
        if !record.enabled() {
            continue;
        }
        let Some(plugin) = record.plugin() else {
            continue;
        };
        if !plugin.has_control_extension() {
            continue;
        }
        let Some(plugin_id) = plugin.id() else {
            continue;
        };
        match plugin.control_snapshots() {
            Ok(mut published) => {
                for snapshot in &mut published {
                    snapshot.plugin_id = plugin_id.to_owned();
                }
                snapshots.extend(published);
            }
            Err(err) => warnings.push(format!(
                "reading control snapshots from {plugin_id} failed: {err}"
            )),
        }
    }
    snapshots
}

fn tick_control_plane(
    manager: &mut PluginManager,
    state: &mut ControlPlaneState,
    host_snapshot_cache: &mut HostSnapshotCache,
    host_snapshot_sequence: &mut u64,
) -> LiveControlResult {
    let mut warnings = Vec::new();
    let snapshots = collect_control_snapshots(manager, &mut warnings);
    let mut service_requests = Vec::new();
    let mut routed_host_requests = Vec::new();

    for record in manager.records_mut() {
        if !record.enabled() {
            continue;
        }
        let Some(plugin) = record.plugin_mut() else {
            continue;
        };
        if !plugin.has_control_extension() {
            continue;
        }
        let Some(plugin_id) = plugin.id().map(str::to_owned) else {
            continue;
        };
        let inbox = PluginControlInbox {
            service_replies: state.service_replies.remove(&plugin_id).unwrap_or_default(),
            host_replies: state.host_replies.remove(&plugin_id).unwrap_or_default(),
            snapshots: snapshots.clone(),
        };
        match plugin.process_control(&inbox, &state.execution) {
            Ok(mut emissions) => {
                for request in &mut emissions.service_requests {
                    request.source_plugin_id = plugin_id.clone();
                }
                service_requests.extend(emissions.service_requests);
                for request in emissions.host_requests {
                    let verb = host_command_verb(&request.command);
                    if !plugin
                        .declared_host_commands()
                        .iter()
                        .any(|declared| declared == verb)
                    {
                        state
                            .host_replies
                            .entry(plugin_id.clone())
                            .or_default()
                            .push(HostCommandReply {
                                request_id: request.request_id,
                                outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                                    code: "undeclared_host_command".into(),
                                    message: format!(
                                        "plugin manifest does not declare host command '{verb}'"
                                    ),
                                },
                            });
                        continue;
                    }
                    let key = (plugin_id.clone(), request.request_id);
                    if let Some((previous, reply)) = state.host_requests.get(&key) {
                        if previous != &request {
                            state
                                .host_replies
                                .entry(plugin_id.clone())
                                .or_default()
                                .push(HostCommandReply {
                                    request_id: request.request_id,
                                    outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                                        code: "request_id_conflict".into(),
                                        message:
                                            "request id was reused for a different host command"
                                                .into(),
                                    },
                                });
                        } else if let Some(reply) = reply.clone() {
                            state
                                .host_replies
                                .entry(plugin_id.clone())
                                .or_default()
                                .push(reply);
                        }
                        continue;
                    }
                    state.record_host_request(key, request.clone());
                    routed_host_requests.push(RoutedHostCommandRequest {
                        source_plugin_id: plugin_id.clone(),
                        request,
                    });
                }
            }
            Err(err) => warnings.push(format!("control tick for {plugin_id} failed: {err}")),
        }
    }

    for request in service_requests {
        let key = (request.source_plugin_id.clone(), request.request_id);
        let reply = if let Some((previous, reply)) = state.service_cache.get(&key) {
            if previous == &request {
                reply.clone()
            } else {
                rejected_service_reply(
                    &request,
                    "request_id_conflict",
                    "request id was reused for a different service request".into(),
                )
            }
        } else {
            let target = manager
                .records_mut()
                .iter_mut()
                .filter(|record| record.enabled())
                .filter_map(ManagedPlugin::plugin_mut)
                .find(|plugin| plugin.id() == Some(request.target_plugin_id.as_str()));
            let reply = match target {
                Some(target) => target
                    .handle_service_request(&request, &state.execution)
                    .unwrap_or_else(|err| rejected_service_reply(&request, "target_error", err)),
                None => rejected_service_reply(
                    &request,
                    "target_unavailable",
                    format!(
                        "target plugin '{}' is not enabled",
                        request.target_plugin_id
                    ),
                ),
            };
            // Identities are host-owned even when a target returns malformed
            // or spoofed envelope fields.
            let reply = PluginServiceReply {
                request_id: request.request_id,
                source_plugin_id: request.source_plugin_id.clone(),
                target_plugin_id: request.target_plugin_id.clone(),
                service: request.service.clone(),
                outcome: reply.outcome,
            };
            state.cache_service_reply(key, request.clone(), reply.clone());
            reply
        };
        state
            .service_replies
            .entry(request.source_plugin_id.clone())
            .or_default()
            .push(reply);
    }
    state.prune_inboxes(manager);

    let snapshots = collect_control_snapshots(manager, &mut warnings);
    let plugins = manager
        .records()
        .iter()
        .filter(|record| record.enabled())
        .filter_map(|record| {
            let plugin = record.plugin()?;
            let plugin_id = plugin.id()?.to_owned();
            let status_entries = plugin.status_entries().unwrap_or_else(|err| {
                warnings.push(format!("reading status from {plugin_id} failed: {err}"));
                Vec::new()
            });
            Some(LivePluginControlStatus {
                snapshots: snapshots
                    .iter()
                    .filter(|snapshot| snapshot.plugin_id == plugin_id)
                    .cloned()
                    .collect(),
                plugin_id,
                name: plugin.name().to_owned(),
                status_entries,
            })
        })
        .collect();
    let ui_descriptors = manager.ui_descriptors(&mut warnings);

    let (host_snapshot_sequence, host_snapshots) =
        collect_sequenced_live_host_snapshots(manager, host_snapshot_cache, host_snapshot_sequence);
    LiveControlResult {
        epoch: 0,
        execution: state.execution.clone(),
        ui_descriptors,
        plugins,
        host_snapshot_sequence,
        host_snapshots,
        host_requests: routed_host_requests,
        action_outcomes: Vec::new(),
        warnings,
        event_store_usage_bytes: 0,
        event_store_frame_count: 0,
    }
}

fn run_live_analysis_worker(
    plugins_dir: PathBuf,
    memory_budget_bytes: usize,
    inbox: &SharedWorkerInbox,
    results: &SnapshotMailbox<LiveAnalysisResult>,
    control_results: &SnapshotMailbox<LiveControlResult>,
    notifications: &WorkerNotifications,
    stop: Arc<AtomicBool>,
) {
    let state = WorkerState::new(plugins_dir, memory_budget_bytes);
    run_live_analysis_loop(state, inbox, results, control_results, notifications, &stop);
}

fn run_live_analysis_loop(
    mut state: WorkerState,
    inbox: &SharedWorkerInbox,
    results: &SnapshotMailbox<LiveAnalysisResult>,
    control_results: &SnapshotMailbox<LiveControlResult>,
    notifications: &WorkerNotifications,
    stop: &AtomicBool,
) {
    state.publish_control(control_results, notifications);
    let mut last_control_tick = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        // A busy command stream must not defer the real service deadline.
        let wait = CONTROL_TICK_INTERVAL.saturating_sub(last_control_tick.elapsed());
        let command = inbox.recv_timeout(wait);
        let Some(command) = command else {
            state.publish_control(control_results, notifications);
            last_control_tick = Instant::now();
            continue;
        };
        match state.handle_command(
            command,
            control_results,
            notifications,
            &mut last_control_tick,
        ) {
            WorkerStep::Handled => {}
            WorkerStep::Stop => break,
            WorkerStep::Analyze(mut job) => {
                if job.epoch >= state.active_epoch {
                    state.active_epoch = state.active_epoch.max(job.epoch);
                    job.apply_persistent_changes(&mut state.persistent_data);
                    let mut result = process_live_analysis_job(
                        &mut state.manager,
                        &mut state.event_store,
                        &mut state.persistent_data,
                        &mut state.host_snapshot_cache,
                        &mut state.host_snapshot_sequence,
                        &job,
                    );
                    if let Some(warning) = state.load_warning.take() {
                        result.output.warnings.push(AnalysisWarning {
                            source: "plugin-runtime".into(),
                            severity: CoreSeverity::Warning,
                            message: warning,
                        });
                    }
                    results.publish(result, |_, _| {});
                    notifications.notify();
                }
            }
        }
        if last_control_tick.elapsed() >= CONTROL_TICK_INTERVAL {
            state.publish_control(control_results, notifications);
            last_control_tick = Instant::now();
        }
    }
    // Revoke effects and give plugins one last control tick before the
    // worker-owned instances are dropped.
    state.control.execution = ExecutionContext::fail_closed();
    let _ = tick_control_plane(
        &mut state.manager,
        &mut state.control,
        &mut state.host_snapshot_cache,
        &mut state.host_snapshot_sequence,
    );
    state.event_store.detach_upstream();
}

/// Mutable state owned by the live-analysis worker thread.
struct WorkerState {
    manager: PluginManager,
    event_store: PluginEventHistory,
    persistent_data: HashMap<String, Vec<u8>>,
    host_snapshot_cache: HostSnapshotCache,
    host_snapshot_sequence: u64,
    active_epoch: u64,
    control: ControlPlaneState,
    load_warning: Option<String>,
    pending_control_warnings: Vec<String>,
    pending_action_outcomes: Vec<LivePluginActionOutcome>,
    last_control_display: Option<ControlDisplayState>,
}

enum WorkerStep {
    Handled,
    Stop,
    Analyze(Box<LiveAnalysisJob>),
}

#[derive(PartialEq)]
struct ControlDisplayState {
    epoch: u64,
    execution: ExecutionContext,
    ui_descriptors: Vec<PluginUiDescriptor>,
    plugins: Vec<LivePluginControlStatus>,
    host_snapshots: Vec<HostDisplayState>,
    event_store_usage_bytes: usize,
    event_store_frame_count: usize,
}

#[derive(PartialEq)]
struct HostDisplayState {
    index: usize,
    name: String,
    registry: Option<HostViewRegistry>,
    datasets: Vec<DatasetDisplayState>,
    warning: Option<String>,
}

#[derive(PartialEq)]
struct DatasetDisplayState {
    id: String,
    generation: u64,
    status: Option<Result<(), String>>,
}

impl From<&LivePluginHostSnapshot> for HostDisplayState {
    fn from(snapshot: &LivePluginHostSnapshot) -> Self {
        Self {
            index: snapshot.index,
            name: snapshot.name.clone(),
            registry: snapshot.registry.clone(),
            datasets: snapshot
                .datasets
                .iter()
                .map(|dataset| DatasetDisplayState {
                    id: dataset.id.clone(),
                    generation: dataset.generation,
                    status: dataset
                        .payload
                        .as_ref()
                        .map(|payload| payload.as_ref().map(|_| ()).map_err(Clone::clone)),
                })
                .collect(),
            warning: snapshot.warning.clone(),
        }
    }
}

impl WorkerState {
    fn new(plugins_dir: PathBuf, memory_budget_bytes: usize) -> Self {
        let mut manager = PluginManager::new(plugins_dir);
        let load_warning = manager.scan_and_load().err();
        let mut event_store = PluginEventHistory::default();
        event_store.set_memory_budget(memory_budget_bytes);
        Self {
            manager,
            event_store,
            persistent_data: HashMap::new(),
            host_snapshot_cache: HostSnapshotCache::default(),
            host_snapshot_sequence: 0,
            active_epoch: 0,
            control: ControlPlaneState::default(),
            load_warning,
            pending_control_warnings: Vec::new(),
            pending_action_outcomes: Vec::new(),
            last_control_display: None,
        }
    }

    fn publish_control(
        &mut self,
        results: &SnapshotMailbox<LiveControlResult>,
        notifications: &WorkerNotifications,
    ) {
        let mut result = tick_control_plane(
            &mut self.manager,
            &mut self.control,
            &mut self.host_snapshot_cache,
            &mut self.host_snapshot_sequence,
        );
        result.epoch = self.active_epoch;
        result.event_store_usage_bytes = self.event_store.memory_usage_bytes();
        result.event_store_frame_count = self.event_store.frame_count();
        result.warnings.append(&mut self.pending_control_warnings);
        result
            .action_outcomes
            .append(&mut self.pending_action_outcomes);
        let display = ControlDisplayState {
            epoch: result.epoch,
            execution: result.execution.clone(),
            ui_descriptors: result.ui_descriptors.clone(),
            plugins: result.plugins.clone(),
            host_snapshots: result
                .host_snapshots
                .iter()
                .map(HostDisplayState::from)
                .collect(),
            event_store_usage_bytes: result.event_store_usage_bytes,
            event_store_frame_count: result.event_store_frame_count,
        };
        let changed = self.last_control_display.as_ref() != Some(&display);
        self.last_control_display = Some(display);
        let reliable = !result.host_requests.is_empty()
            || !result.warnings.is_empty()
            || !result.action_outcomes.is_empty();
        // Host requests are emitted only once by the dedupe table. Carry them
        // forward when replacing the display portion until the GUI consumes it.
        results.publish(result, merge_control_results);
        if changed || reliable {
            notifications.notify();
        }
    }

    /// Handles one reliable control command or the latest pending frame.
    fn handle_command(
        &mut self,
        command: LiveAnalysisCommand,
        control_results: &SnapshotMailbox<LiveControlResult>,
        notifications: &WorkerNotifications,
        last_control_tick: &mut Instant,
    ) -> WorkerStep {
        let handled = WorkerStep::Handled;
        match command {
            LiveAnalysisCommand::Stop => WorkerStep::Stop,
            LiveAnalysisCommand::Analyze(job) => WorkerStep::Analyze(job),
            LiveAnalysisCommand::SetMemoryBudget(bytes) => {
                self.event_store.set_memory_budget(bytes);
                handled
            }
            LiveAnalysisCommand::SetControlExecution { execution, ack } => {
                self.control.execution = execution;
                self.publish_control(control_results, notifications);
                *last_control_tick = Instant::now();
                let _ = ack.send(());
                handled
            }
            LiveAnalysisCommand::HostReply { plugin_id, reply } => {
                self.control.resolve_host_request(plugin_id, *reply);
                handled
            }
            LiveAnalysisCommand::SetPluginEnabled {
                epoch,
                index,
                enabled,
            } => {
                self.active_epoch = self.active_epoch.max(epoch);
                match self.manager.set_plugin_enabled(index, enabled) {
                    Ok(true) => {
                        self.host_snapshot_cache.clear();
                        self.event_store.clear();
                    }
                    Ok(false) => {}
                    Err(err) => self.pending_control_warnings.push(err),
                }
                self.publish_control(control_results, notifications);
                *last_control_tick = Instant::now();
                handled
            }
            LiveAnalysisCommand::SetPluginSetting {
                epoch,
                index,
                key,
                value,
            } => {
                self.active_epoch = self.active_epoch.max(epoch);
                match self.manager.set_plugin_setting(index, &key, &value) {
                    Ok(true) => {
                        self.host_snapshot_cache.clear();
                        self.event_store.clear();
                    }
                    Ok(false) => {}
                    Err(err) => self.pending_control_warnings.push(err),
                }
                self.publish_control(control_results, notifications);
                *last_control_tick = Instant::now();
                handled
            }
            LiveAnalysisCommand::InvokePluginAction {
                index,
                request,
                execution,
            } => {
                let plugin_name = self
                    .manager
                    .records()
                    .get(index)
                    .map(|record| record.name().to_owned())
                    .unwrap_or_else(|| format!("plugin #{index}"));
                let result = self
                    .manager
                    .invoke_plugin_action(index, &request, &execution);
                self.host_snapshot_cache.clear();
                self.pending_action_outcomes.push(LivePluginActionOutcome {
                    plugin_index: index,
                    plugin_name,
                    request_id: request.request_id,
                    action_id: request.action_id,
                    result,
                });
                self.publish_control(control_results, notifications);
                *last_control_tick = Instant::now();
                handled
            }
            LiveAnalysisCommand::ScanPlugins { epoch } => {
                self.active_epoch = self.active_epoch.max(epoch);
                self.load_warning = self.manager.scan_and_load().err();
                self.host_snapshot_cache.clear();
                self.event_store.clear();
                self.control.reset_requests();
                self.publish_control(control_results, notifications);
                *last_control_tick = Instant::now();
                handled
            }
            LiveAnalysisCommand::ReloadPlugin { epoch, index } => {
                self.active_epoch = self.active_epoch.max(epoch);
                if let Err(err) = self.manager.reload_plugin(index) {
                    self.pending_control_warnings.push(err);
                }
                self.host_snapshot_cache.clear();
                self.event_store.clear();
                self.control.reset_requests();
                self.publish_control(control_results, notifications);
                *last_control_tick = Instant::now();
                handled
            }
            LiveAnalysisCommand::ResetPlugin { epoch, index } => {
                self.active_epoch = self.active_epoch.max(epoch);
                if let Err(err) = self.manager.reset_plugin(index) {
                    self.pending_control_warnings.push(err);
                }
                self.host_snapshot_cache.clear();
                self.event_store.clear();
                self.publish_control(control_results, notifications);
                *last_control_tick = Instant::now();
                handled
            }
            LiveAnalysisCommand::Discontinuity { epoch, reason } => {
                self.active_epoch = self.active_epoch.max(epoch);
                notify_plugins_of_discontinuity(&mut self.manager, reason);
                self.host_snapshot_cache.clear();
                self.event_store.clear();
                // Instances survive a discontinuity but may reset their own
                // counters, so retire settled entries. In-flight requests are
                // kept — dropping one would strand the plugin awaiting it.
                self.control.forget_answered_requests();
                handled
            }
            LiveAnalysisCommand::ClearPersistent { epoch } => {
                self.active_epoch = self.active_epoch.max(epoch);
                self.persistent_data.clear();
                handled
            }
        }
    }
}

fn merge_control_results(mut previous: LiveControlResult, latest: &mut LiveControlResult) {
    previous.host_requests.append(&mut latest.host_requests);
    latest.host_requests = previous.host_requests;
    previous.action_outcomes.append(&mut latest.action_outcomes);
    latest.action_outcomes = previous.action_outcomes;
    previous.warnings.append(&mut latest.warnings);
    latest.warnings = previous.warnings;
}

fn process_live_analysis_job(
    manager: &mut PluginManager,
    event_store: &mut PluginEventHistory,
    persistent_data: &mut HashMap<String, Vec<u8>>,
    host_snapshot_cache: &mut HostSnapshotCache,
    host_snapshot_sequence: &mut u64,
    job: &LiveAnalysisJob,
) -> LiveAnalysisResult {
    let mut output = AnalysisOutput::default();
    let mut context_data = HashMap::new();
    if let Some(json) = &job.stream_metadata_json {
        context_data.insert(CTX_STREAM_METADATA.to_owned(), json.clone());
    }
    if let Some(json) = &job.sensor_monitoring_json {
        context_data.insert(CTX_SENSOR_MONITORING.to_owned(), json.clone());
    }

    let retained_history_needed = manager.records().iter().any(|record| {
        record.enabled()
            && record
                .plugin()
                .is_some_and(|plugin| plugin.capabilities().retained_event_history)
    });
    let raw_events_needed = manager.records().iter().any(|record| {
        record.enabled()
            && record
                .plugin()
                .is_some_and(|plugin| plugin.input_kind() == PluginInput::RawEvents)
    });

    if retained_history_needed {
        if let Some(source) = job.frame.event_source.clone() {
            let new_source = event_store
                .upstream
                .as_ref()
                .is_none_or(|previous| !previous.ptr_eq(&source));
            if let (true, Some(range)) = (new_source, job.frame.event_range.as_ref()) {
                if let Err(err) = event_store.attach_upstream_with_backlog(source, range.start) {
                    output.warnings.push(AnalysisWarning {
                        source: "plugin-runtime".into(),
                        severity: CoreSeverity::Warning,
                        message: err,
                    });
                    notify_plugins_of_discontinuity(manager, PluginDiscontinuity::HistoryEvicted);
                    host_snapshot_cache.clear();
                }
            } else {
                event_store.attach_upstream(source, None);
            }
        }
        if let Err(err) = event_store.sync_from_upstream() {
            output.warnings.push(AnalysisWarning {
                source: "plugin-runtime".into(),
                severity: CoreSeverity::Warning,
                message: err,
            });
            event_store.clear();
            notify_plugins_of_discontinuity(manager, PluginDiscontinuity::HistoryEvicted);
            host_snapshot_cache.clear();
        }
    } else {
        event_store.detach_upstream();
        event_store.clear();
    }

    let raw_events = if raw_events_needed {
        job.frame.compact_events_snapshot().unwrap_or_default()
    } else {
        Vec::new()
    };

    let history_cache = EventHistoryMaterializationCache::default();
    let pass = AnalysisPassContext {
        event_store,
        history_cache: &history_cache,
        execution: &job.execution,
    };
    manager.execute_pass(
        &job.frame,
        &raw_events,
        &pass,
        &mut output,
        &mut context_data,
        persistent_data,
    );

    let (host_snapshot_sequence, host_snapshots) =
        collect_sequenced_live_host_snapshots(manager, host_snapshot_cache, host_snapshot_sequence);
    LiveAnalysisResult {
        epoch: job.epoch,
        output,
        context_data,
        persistent_data: persistent_data.clone(),
        host_snapshot_sequence,
        host_snapshots,
    }
}

/// Delivers a discontinuity to every loaded plugin. Host-managed enablement
/// state stays untouched while plugins reset or update internal state.
fn notify_plugins_of_discontinuity(manager: &mut PluginManager, reason: PluginDiscontinuity) {
    for record in manager.records_mut() {
        let Some(plugin) = record.plugin_mut() else {
            continue;
        };
        plugin.on_discontinuity(reason);
    }
}

fn collect_live_host_snapshots(
    manager: &PluginManager,
    cache: &mut HostSnapshotCache,
) -> Vec<LivePluginHostSnapshot> {
    manager
        .records()
        .iter()
        .enumerate()
        .filter_map(|(index, record)| {
            if !record.enabled() {
                return None;
            }
            let plugin = record.plugin()?;
            let name = plugin.name().to_owned();
            match plugin.host_views() {
                Ok(registry) => {
                    let datasets = registry
                        .datasets
                        .iter()
                        .map(|descriptor| {
                            let (generation, payload) = cache.resolve(
                                (index, descriptor.id.clone()),
                                plugin.host_view_dataset_generation(&descriptor.id),
                                || plugin.host_view_dataset(&descriptor.id),
                                |bytes| decode_dataset_snapshot(descriptor, bytes),
                            );
                            LiveHostDatasetSnapshot {
                                id: descriptor.id.clone(),
                                generation,
                                payload,
                            }
                        })
                        .collect();
                    Some(LivePluginHostSnapshot {
                        index,
                        name,
                        registry: Some(registry),
                        datasets,
                        warning: None,
                    })
                }
                Err(err) => Some(LivePluginHostSnapshot {
                    index,
                    name: name.clone(),
                    registry: None,
                    datasets: Vec::new(),
                    warning: Some(format!("Failed to read host views from {name}: {err}")),
                }),
            }
        })
        .collect()
}

fn collect_sequenced_live_host_snapshots(
    manager: &PluginManager,
    cache: &mut HostSnapshotCache,
    sequence: &mut u64,
) -> (u64, Vec<LivePluginHostSnapshot>) {
    *sequence = sequence.wrapping_add(1).max(1);
    (*sequence, collect_live_host_snapshots(manager, cache))
}

struct OutputBridge<'a> {
    output: &'a mut AnalysisOutput,
}

struct ContextBridge<'a> {
    data: &'a mut HashMap<String, Vec<u8>>,
    persistent_data: &'a mut HashMap<String, Vec<u8>>,
}

/// Caches ring-backed history frames materialized for plugin FFI reads,
/// shared by every plugin call of one analysis pass so N retained-history
/// plugins decode each frame once instead of N times.
///
/// # Safety
/// `!Sync` by construction (`UnsafeCell`); only accessed from
/// `frame_at_callback`, which runs synchronously and non-reentrantly during
/// `process_frame`. Callers must use a fresh cache per analysis pass —
/// frame indexes shift when the history evicts between passes.
#[derive(Default)]
pub struct EventHistoryMaterializationCache {
    frames: UnsafeCell<HashMap<usize, Box<[FfiCdEvent]>>>,
    borrowed_bytes: Cell<u64>,
    copied_bytes: Cell<u64>,
}

impl EventHistoryMaterializationCache {
    /// Call-scoped retained-history traffic, useful for copy-volume profiling.
    pub fn read_stats(&self) -> EventHistoryReadStats {
        EventHistoryReadStats {
            borrowed_bytes: self.borrowed_bytes.get(),
            copied_bytes: self.copied_bytes.get(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventHistoryReadStats {
    pub borrowed_bytes: u64,
    pub copied_bytes: u64,
}

/// Retained-history inputs shared by every plugin call of one analysis pass.
pub struct AnalysisPassContext<'a> {
    pub event_store: &'a PluginEventHistory,
    pub history_cache: &'a EventHistoryMaterializationCache,
    /// Execution mode / effects gate for this pass, delivered to plugins
    /// through `HostContext::execution()`.
    pub execution: &'a ExecutionContext,
}

struct EventStoreBridge<'a> {
    store: &'a PluginEventHistory,
    cache: &'a EventHistoryMaterializationCache,
}

unsafe extern "C" fn add_marker_overlay(
    ctx: *mut c_void,
    markers: FfiSlice<FfiMarkerOverlayItem>,
    dataset_id: FfiString,
    layer_id: FfiString,
    source_label: FfiString,
) {
    let Some(bridge) = ctx.cast::<OutputBridge>().as_mut() else {
        return;
    };
    let Ok(dataset_id) = ffi_string_to_option(dataset_id, "marker overlay dataset_id") else {
        return;
    };
    let Ok(layer_id) = ffi_string_to_option(layer_id, "marker overlay layer_id") else {
        return;
    };
    let Ok(source_label) = ffi_string_to_option(source_label, "marker overlay source_label") else {
        return;
    };

    let markers = markers
        .as_slice()
        .iter()
        .map(|marker| {
            let source_dataset =
                ffi_string_to_option(marker.source_dataset_id, "marker overlay source_dataset_id")
                    .ok()
                    .flatten();
            let source_row_id =
                ffi_string_to_option(marker.source_row_id, "marker overlay source_row_id")
                    .ok()
                    .flatten();
            let source_row = match (source_dataset, source_row_id) {
                (Some(dataset_id), Some(row_id)) => Some((dataset_id, row_id)),
                _ => None,
            };
            MarkerOverlayItem {
                x: marker.x,
                y: marker.y,
                shape: match marker.shape {
                    AbiMarkerShape::Circle => MarkerShape::Circle,
                    AbiMarkerShape::FilledCircle => MarkerShape::FilledCircle,
                    AbiMarkerShape::Square => MarkerShape::Square,
                    AbiMarkerShape::Box => MarkerShape::Box,
                    AbiMarkerShape::Diamond => MarkerShape::Diamond,
                    AbiMarkerShape::Cross => MarkerShape::Cross,
                    AbiMarkerShape::Point => MarkerShape::Point,
                    AbiMarkerShape::Ellipse => MarkerShape::Ellipse,
                },
                size: marker.size,
                color: marker.color.to_rgba(),
                timestamp_us: marker.has_timestamp.then_some(marker.timestamp_us),
                stable_id: ffi_string_to_option(marker.stable_id, "marker overlay stable_id")
                    .ok()
                    .flatten(),
                source_row,
            }
        })
        .collect();
    bridge.output.overlays.push(Overlay::MarkerOverlay {
        markers,
        dataset_id,
        layer_id,
        source_label,
    });
}

unsafe extern "C" fn add_warning(
    ctx: *mut c_void,
    source: FfiString,
    severity: AnalysisSeverity,
    message: FfiString,
) {
    let Some(bridge) = ctx.cast::<OutputBridge>().as_mut() else {
        return;
    };
    let Ok(source) = source.as_str() else {
        return;
    };
    let Ok(message) = message.as_str() else {
        return;
    };
    bridge.output.warnings.push(AnalysisWarning {
        source: source.to_owned(),
        severity: match severity {
            AnalysisSeverity::Info => CoreSeverity::Info,
            AnalysisSeverity::Warning => CoreSeverity::Warning,
            AnalysisSeverity::Error => CoreSeverity::Error,
        },
        message: message.to_owned(),
    });
}

unsafe extern "C" fn publish_context_value(ctx: *mut c_void, key: FfiString, data: FfiSlice<u8>) {
    let Some(bridge) = ctx.cast::<ContextBridge>().as_mut() else {
        return;
    };
    let Ok(key) = key.as_str() else {
        return;
    };
    bridge.data.insert(key.to_owned(), data.as_slice().to_vec());
}

unsafe extern "C" fn publish_persistent_context_value(
    ctx: *mut c_void,
    key: FfiString,
    data: FfiSlice<u8>,
) {
    let Some(bridge) = ctx.cast::<ContextBridge>().as_mut() else {
        return;
    };
    let Ok(key) = key.as_str() else {
        return;
    };
    bridge
        .persistent_data
        .insert(key.to_owned(), data.as_slice().to_vec());
}

unsafe extern "C" fn get_context_value(
    ctx: *mut c_void,
    key: FfiString,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    if out_ptr.is_null() || out_len.is_null() {
        return false;
    }

    let found = (|| {
        let bridge = ctx.cast::<ContextBridge>().as_mut()?;
        let key = key.as_str().ok()?;
        bridge.data.get(key)
    })();

    match found {
        Some(bytes) => {
            *out_ptr = bytes.as_ptr();
            *out_len = bytes.len();
            true
        }
        None => {
            *out_ptr = std::ptr::null();
            *out_len = 0;
            false
        }
    }
}

unsafe extern "C" fn get_persistent_context_value(
    ctx: *mut c_void,
    key: FfiString,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    if out_ptr.is_null() || out_len.is_null() {
        return false;
    }

    let found = (|| {
        let bridge = ctx.cast::<ContextBridge>().as_mut()?;
        let key = key.as_str().ok()?;
        bridge.persistent_data.get(key)
    })();

    match found {
        Some(bytes) => {
            *out_ptr = bytes.as_ptr();
            *out_len = bytes.len();
            true
        }
        None => {
            *out_ptr = std::ptr::null();
            *out_len = 0;
            false
        }
    }
}

unsafe extern "C" fn frame_at_callback(
    ctx: *const c_void,
    index: usize,
    out_frame: *mut FfiEventFrame,
) -> bool {
    let Some(slot) = out_frame.as_mut() else {
        return false;
    };
    let bridge = ctx.cast::<EventStoreBridge>().as_ref();
    let frame = bridge.and_then(|bridge| {
        let (window_start_us, window_end_us) = bridge.store.frame_window(index)?;
        let retained = bridge.store.frames.get(index)?;
        let events = match &retained.data {
            // The store is immutably borrowed throughout the plugin call. Its
            // boxes remain stable until the call returns, even across callbacks.
            PluginEventFrameData::Inline(events) => {
                bridge.cache.borrowed_bytes.set(
                    bridge
                        .cache
                        .borrowed_bytes
                        .get()
                        .saturating_add(retained.byte_len as u64),
                );
                events.as_ref()
            }
            PluginEventFrameData::Upstream { .. } => {
                // SAFETY: callbacks run synchronously, non-reentrantly on the
                // worker thread. Boxes remain stable if the map reallocates.
                let materialized = unsafe { &mut *bridge.cache.frames.get() };
                if let std::collections::hash_map::Entry::Vacant(entry) = materialized.entry(index)
                {
                    let events = bridge.store.materialize_frame(index)?;
                    bridge.cache.copied_bytes.set(
                        bridge
                            .cache
                            .copied_bytes
                            .get()
                            .saturating_add(retained.byte_len as u64),
                    );
                    entry.insert(events);
                }
                materialized.get(&index)?.as_ref()
            }
        };
        Some(FfiEventFrame::from_slice(
            events,
            window_start_us,
            window_end_us,
        ))
    });
    match frame {
        Some(frame) => {
            *slot = frame;
            true
        }
        None => {
            *slot = FfiEventFrame::empty();
            false
        }
    }
}

unsafe extern "C" fn frame_range_for_timestamps_callback(
    ctx: *const c_void,
    start_us: u64,
    end_us: u64,
    out_start: *mut usize,
    out_end: *mut usize,
) -> bool {
    if out_start.is_null() || out_end.is_null() {
        return false;
    }

    let range = ctx
        .cast::<EventStoreBridge>()
        .as_ref()
        .and_then(|bridge| bridge.store.frame_range_for_timestamps(start_us, end_us));

    match range {
        Some((start, end)) => {
            *out_start = start;
            *out_end = end;
            true
        }
        None => {
            *out_start = 0;
            *out_end = 0;
            false
        }
    }
}

unsafe extern "C" fn oldest_timestamp_callback(ctx: *const c_void) -> u64 {
    ctx.cast::<EventStoreBridge>()
        .as_ref()
        .and_then(|bridge| bridge.store.oldest_timestamp_us())
        .unwrap_or(0)
}

unsafe extern "C" fn frame_count_callback(ctx: *const c_void) -> usize {
    ctx.cast::<EventStoreBridge>()
        .as_ref()
        .map(|bridge| bridge.store.frame_count())
        .unwrap_or(0)
}

fn ffi_string_to_option(ffi: FfiString, context: &str) -> Result<Option<String>, String> {
    let text = unsafe { ffi.as_str() }.map_err(|err| format!("{context}: {err}"))?;
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

unsafe fn bytes_from_out_ptr<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(ptr, len)
    }
}

fn load_record(entry_dir: PathBuf) -> ManagedPlugin {
    let display_name = entry_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Unknown Plugin".into());
    let manifest = match read_manifest(&entry_dir) {
        Ok(manifest) => Some(manifest),
        Err(err) => {
            return ManagedPlugin {
                spec: PluginSpec {
                    entry_dir,
                    manifest: None,
                    display_name,
                },
                plugin: None,
                load_error: Some(err),
                enabled: false,
            };
        }
    };

    let spec = PluginSpec {
        entry_dir,
        manifest,
        display_name,
    };
    match DynPlugin::load(&spec) {
        Ok(plugin) => ManagedPlugin {
            spec,
            plugin: Some(plugin),
            load_error: None,
            enabled: false,
        },
        Err(err) => ManagedPlugin {
            spec,
            plugin: None,
            load_error: Some(err),
            enabled: false,
        },
    }
}

fn read_manifest(entry_dir: &Path) -> Result<PluginManifest, String> {
    let manifest_path = entry_dir.join("plugin.toml");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("reading {} failed: {err}", manifest_path.display()))?;
    let manifest: PluginManifest = toml::from_str(&text)
        .map_err(|err| format!("parsing {} failed: {err}", manifest_path.display()))?;
    if let Some(id) = manifest.id.as_deref() {
        validate_plugin_id(id).map_err(|err| format!("{}: {err}", manifest_path.display()))?;
    }
    validate_minimum_augur_version(&manifest, &manifest_path)?;
    Ok(manifest)
}

fn validate_minimum_augur_version(
    manifest: &PluginManifest,
    manifest_path: &Path,
) -> Result<(), String> {
    let Some(required) = manifest.min_augur_version.as_deref() else {
        return Ok(());
    };
    let required = semver::Version::parse(required).map_err(|error| {
        format!(
            "{}: invalid min_augur_version `{required}`: {error}",
            manifest_path.display()
        )
    })?;
    let current = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .expect("the workspace package version must be valid semver");
    if current < required {
        return Err(format!(
            "{} requires Augur {required} or newer, but this host is {current}; update Augur before loading the plugin",
            manifest_path.display()
        ));
    }
    Ok(())
}

fn validate_plugin_id(id: &str) -> Result<(), String> {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return Err("plugin id must not be empty".into());
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "plugin id `{id}` must start with a lowercase ASCII letter or digit"
        ));
    }
    if !chars
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '-' | '_'))
    {
        return Err(format!(
            "plugin id `{id}` may contain only lowercase ASCII letters, digits, `.`, `-`, and `_`"
        ));
    }
    Ok(())
}

fn find_library_file(entry_dir: &Path, manifest: &PluginManifest) -> Result<PathBuf, String> {
    if let Some(library) = manifest.library.as_deref() {
        for candidate in candidate_library_names(library) {
            let path = entry_dir.join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
    }

    let extension = library_extension();
    let mut candidates = Vec::new();
    let entries = fs::read_dir(entry_dir).map_err(|err| {
        format!(
            "reading plugin directory {} failed: {err}",
            entry_dir.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("reading plugin file failed: {err}"))?;
        let is_file = entry.file_type().map(|ft| ft.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some(extension) {
            candidates.push(path);
        }
    }

    match candidates.len() {
        0 => Err(format!(
            "no .{extension} library found in {}",
            entry_dir.display()
        )),
        1 => Ok(candidates.remove(0)),
        _ => Err(format!(
            "multiple .{extension} libraries found in {}; specify `library` in plugin.toml",
            entry_dir.display()
        )),
    }
}

fn candidate_library_names(base: &str) -> Vec<String> {
    let extension = library_extension();
    let mut names = Vec::new();
    if base.ends_with(extension) {
        names.push(base.to_owned());
    } else {
        names.push(format!("{base}.{extension}"));
    }
    if !base.starts_with("lib") {
        names.push(format!("lib{base}.{extension}"));
    }
    names
}

fn library_extension() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    }
}

pub fn default_plugins_dir() -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".augur")
        .join("plugins")
}

fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                Some(PathBuf::from(format!(
                    "{}{}",
                    drive.to_string_lossy(),
                    path.to_string_lossy()
                )))
            })
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

pub fn open_directory(path: &Path) -> Result<(), String> {
    let status = if cfg!(target_os = "macos") {
        Command::new("open").arg(path).status()
    } else if cfg!(target_os = "windows") {
        Command::new("explorer").arg(path).status()
    } else {
        Command::new("xdg-open").arg(path).status()
    }
    .map_err(|err| format!("opening {} failed: {err}", path.display()))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "opening {} failed with status {status}",
            path.display()
        ))
    }
}

pub fn plugin_phase_label(input: PluginInput) -> &'static str {
    match input {
        PluginInput::FrameOnly => "FrameOnly",
        PluginInput::RawEvents => "RawEvents",
        PluginInput::DerivedData => "DerivedData",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use augur_core::pipeline::CdEvent;
    use std::{
        ffi::c_void,
        fs,
        time::{Duration, SystemTime},
    };

    fn event(timestamp: u64, x: u16) -> FfiCdEvent {
        FfiCdEvent::new(x, 0, timestamp, 1)
    }

    fn retained_frame(
        events: &[FfiCdEvent],
        window_start_us: u64,
        window_end_us: u64,
    ) -> PreviewFrame {
        let source = LiveEventSource::default();
        let cd_events: Vec<_> = events
            .iter()
            .copied()
            .map(|event| CdEvent {
                x: event.x,
                y: event.y,
                timestamp: event.timestamp_us(),
                polarity: event.is_on(),
            })
            .collect();
        let event_range = source
            .append_cd_frame(&cd_events, window_start_us, window_end_us)
            .expect("test events fit in default live event source");

        PreviewFrame {
            produced_at: Instant::now(),
            width: 4,
            height: 4,
            pixels: vec![0; 16],
            pixels_on: vec![0; 16],
            pixels_off: vec![0; 16],
            cached_total_histogram: vec![0; 1],
            cached_signed_histogram: vec![0; 1],
            on_count: events.len() as u64,
            off_count: 0,
            events: None,
            event_range: Some(event_range),
            event_source: Some(source),
            external_triggers: Vec::new(),
            window_start_us,
            window_end_us,
        }
    }

    fn empty_preview_frame() -> PreviewFrame {
        PreviewFrame {
            produced_at: Instant::now(),
            width: 4,
            height: 4,
            pixels: vec![0; 16],
            pixels_on: vec![0; 16],
            pixels_off: vec![0; 16],
            cached_total_histogram: vec![0; 1],
            cached_signed_histogram: vec![0; 1],
            on_count: 0,
            off_count: 0,
            events: None,
            event_range: None,
            event_source: None,
            external_triggers: Vec::new(),
            window_start_us: 0,
            window_end_us: 1,
        }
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

    #[test]
    fn event_store_callbacks_expose_retained_history() {
        let mut store = PluginEventHistory::default();
        store.push_frame(&retained_frame(&[event(10, 1), event(20, 2)], 10, 20));
        store.push_frame(&retained_frame(&[event(30, 3)], 30, 30));
        let cache = EventHistoryMaterializationCache::default();
        let bridge = EventStoreBridge {
            store: &store,
            cache: &cache,
        };
        let mut out = FfiEventFrame::empty();

        unsafe {
            frame_at_callback((&bridge as *const EventStoreBridge).cast(), 0, &mut out);
            frame_at_callback((&bridge as *const EventStoreBridge).cast(), 0, &mut out);
        }

        let slice = unsafe { out.as_slice() };
        assert_eq!(slice, &[event(10, 1), event(20, 2)]);
        assert_eq!(
            unsafe { (*cache.frames.get()).len() },
            1,
            "upstream history materializes once per analysis pass"
        );
        assert_eq!(
            unsafe { oldest_timestamp_callback((&bridge as *const EventStoreBridge).cast()) },
            10
        );
        assert_eq!(
            unsafe { frame_count_callback((&bridge as *const EventStoreBridge).cast()) },
            2
        );
    }

    #[test]
    fn range_callback_filters_event_history() {
        let mut store = PluginEventHistory::default();
        store.push_frame(&retained_frame(&[event(10, 1), event(20, 2)], 10, 20));
        store.push_frame(&retained_frame(&[event(30, 3), event(40, 4)], 30, 40));
        let cache = EventHistoryMaterializationCache::default();
        let bridge = EventStoreBridge {
            store: &store,
            cache: &cache,
        };
        let mut out_start = usize::MAX;
        let mut out_end = usize::MAX;

        unsafe {
            frame_range_for_timestamps_callback(
                (&bridge as *const EventStoreBridge).cast(),
                15,
                35,
                &mut out_start,
                &mut out_end,
            );
        }

        assert_eq!((out_start, out_end), (0, 2));
    }

    #[test]
    fn sync_from_upstream_captures_frames_without_preview_delivery() {
        let source = LiveEventSource::default();
        let cursor = source.register_cursor(
            "plugin:test",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::FailLoud,
            },
        );
        let first = [CdEvent {
            timestamp: 10,
            x: 1,
            y: 0,
            polarity: true,
        }];
        let second = [CdEvent {
            timestamp: 20,
            x: 2,
            y: 0,
            polarity: false,
        }];
        source
            .append_cd_frame(&first, 10, 10)
            .expect("first frame fits");
        source
            .append_cd_frame(&second, 20, 20)
            .expect("second frame fits");
        let mut store = PluginEventHistory::default();
        store.attach_upstream(source, Some(cursor));

        store.sync_from_upstream().expect("sync succeeds");

        assert_eq!(store.frame_count(), 2);
        assert_eq!(
            store.materialize_frame(0).as_deref(),
            Some(&[event(10, 1)][..])
        );
        assert_eq!(
            store.materialize_frame(1).as_deref(),
            Some(&[FfiCdEvent::new(2, 0, 20, 0)][..])
        );
    }

    #[test]
    fn synced_upstream_frames_survive_ring_eviction_after_cursor_advance() {
        let source = LiveEventSource::with_capacity(3);
        let cursor = source.register_cursor(
            "plugin:test",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::FailLoud,
            },
        );
        source
            .append_cd_frame(
                &[
                    CdEvent {
                        timestamp: 10,
                        x: 1,
                        y: 0,
                        polarity: true,
                    },
                    CdEvent {
                        timestamp: 20,
                        x: 2,
                        y: 0,
                        polarity: true,
                    },
                ],
                10,
                20,
            )
            .expect("seed frame fits");
        let mut store = PluginEventHistory::default();
        store.attach_upstream(source.clone(), Some(cursor));
        store.sync_from_upstream().expect("sync advances cursor");

        source
            .append_cd_frame(
                &[
                    CdEvent {
                        timestamp: 30,
                        x: 3,
                        y: 0,
                        polarity: true,
                    },
                    CdEvent {
                        timestamp: 40,
                        x: 4,
                        y: 0,
                        polarity: true,
                    },
                ],
                30,
                40,
            )
            .expect("advanced cursor permits eviction");

        assert_eq!(
            store.materialize_frame(0).as_deref(),
            Some(&[event(10, 1), event(20, 2)][..])
        );
    }

    #[test]
    fn missing_manifest_uses_directory_name_for_display() {
        let record = ManagedPlugin {
            spec: PluginSpec {
                entry_dir: PathBuf::from("/tmp/example-plugin"),
                manifest: None,
                display_name: "example-plugin".into(),
            },
            plugin: None,
            load_error: Some("manifest missing".into()),
            enabled: false,
        };

        assert_eq!(record.name(), "example-plugin");
        assert_eq!(record.description(), "");
        assert_eq!(record.domain(), "-");
        assert_eq!(record.version(), "-");
    }

    #[test]
    fn manifest_accepts_stable_control_plane_identity_and_host_capabilities() {
        let plugins_dir = unique_temp_dir("manifest-control-id");
        fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
        fs::write(
            plugins_dir.join("plugin.toml"),
            r#"
id = "example.device"
name = "Example Device"
version = "1.0.0"
min_augur_version = "1.0.0"
host_commands = ["start_recording", "stop_recording"]
"#,
        )
        .expect("manifest is written");

        let manifest = read_manifest(&plugins_dir).expect("manifest is valid");
        assert_eq!(manifest.id.as_deref(), Some("example.device"));
        assert_eq!(manifest.min_augur_version.as_deref(), Some("1.0.0"));
        assert_eq!(
            manifest.host_commands,
            ["start_recording", "stop_recording"]
        );

        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn manifest_rejects_a_newer_host_requirement_before_loading_the_library() {
        let plugins_dir = unique_temp_dir("manifest-newer-host");
        fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
        fs::write(
            plugins_dir.join("plugin.toml"),
            "name = \"Future Plugin\"\nversion = \"1.0.0\"\nmin_augur_version = \"999.0.0\"\n",
        )
        .expect("manifest is written");

        let error = read_manifest(&plugins_dir).expect_err("newer host requirement must fail");
        assert!(error.contains("requires Augur 999.0.0 or newer"), "{error}");
        assert!(error.contains("update Augur"), "{error}");

        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn manifest_rejects_an_invalid_host_requirement() {
        let plugins_dir = unique_temp_dir("manifest-invalid-host-version");
        fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
        fs::write(
            plugins_dir.join("plugin.toml"),
            "name = \"Broken Plugin\"\nversion = \"1.0.0\"\nmin_augur_version = \"current\"\n",
        )
        .expect("manifest is written");

        let error = read_manifest(&plugins_dir).expect_err("invalid semver must fail");
        assert!(
            error.contains("invalid min_augur_version `current`"),
            "{error}"
        );

        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn manifest_rejects_ambiguous_control_plane_identity() {
        let plugins_dir = unique_temp_dir("manifest-invalid-id");
        fs::create_dir_all(&plugins_dir).expect("test plugin directory is created");
        fs::write(
            plugins_dir.join("plugin.toml"),
            "id = \"Example Plugin\"\nname = \"Example Plugin\"\nversion = \"1.0.0\"\n",
        )
        .expect("manifest is written");

        let error = read_manifest(&plugins_dir).expect_err("invalid id must fail");
        assert!(error.contains("must start with a lowercase ASCII letter or digit"));

        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn backward_window_jump_drops_the_pre_jump_timeline() {
        let mut store = PluginEventHistory::default();
        store.push_frame(&retained_frame(&[event(100, 1)], 100, 100));
        store.push_frame(&retained_frame(&[event(200, 2)], 200, 200));

        // A restarted source replays low timestamps without an intervening
        // clear. Interleaving them would break the ordering the range queries
        // binary search over.
        store.push_frame(&retained_frame(&[event(50, 3)], 50, 50));

        assert_eq!(store.frame_count(), 1);
        assert_eq!(store.frame_window(0), Some((50, 50)));
        assert_eq!(store.frame_range_for_timestamps(0, 1_000), Some((0, 1)));
        assert_eq!(
            store.materialize_frame(0).as_deref(),
            Some(&[event(50, 3)][..])
        );
    }

    #[test]
    fn attaching_a_different_upstream_drops_the_previous_timeline() {
        let first = LiveEventSource::default();
        let second = LiveEventSource::default();

        let mut store = PluginEventHistory::default();
        store.attach_upstream(first, None);
        store.push_frame(&retained_frame(&[event(1_000, 1)], 1_000, 1_000));
        assert_eq!(store.frame_count(), 1);

        store.attach_upstream(second, None);

        assert_eq!(store.frame_count(), 0);
        assert_eq!(store.memory_usage_bytes(), 0);
        assert_eq!(store.frame_range_for_timestamps(0, 10_000), None);
    }

    #[test]
    fn clearing_history_on_backward_seek_prevents_pre_seek_ranges_from_surviving() {
        let mut store = PluginEventHistory::default();
        store.push_frame(&retained_frame(&[event(100, 1)], 100, 100));
        store.push_frame(&retained_frame(&[event(200, 2)], 200, 200));

        store.clear();
        store.push_frame(&retained_frame(&[event(50, 3)], 50, 50));
        store.push_frame(&retained_frame(&[event(60, 4)], 60, 60));

        assert_eq!(store.frame_count(), 2);
        assert_eq!(store.frame_range_for_timestamps(0, 1_000), Some((0, 2)));
        assert_eq!(
            store.materialize_frame(0).as_deref(),
            Some(&[event(50, 3)][..])
        );
        assert_eq!(
            store.materialize_frame(1).as_deref(),
            Some(&[event(60, 4)][..])
        );
    }

    #[test]
    fn live_worker_drops_stale_epoch_jobs_but_publishes_current_jobs() {
        let plugins_dir = unique_temp_dir("worker-epochs");
        let (worker, rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);
        worker.discontinuity(2, PluginDiscontinuity::SettingsChanged);
        worker.analyze(LiveAnalysisJob {
            epoch: 1,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: None,
            persistent_updates: HashMap::new(),
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "stale epoch jobs must not publish results"
        );

        worker.analyze(LiveAnalysisJob {
            epoch: 2,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: None,
            persistent_updates: HashMap::new(),
        });
        let result = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("current epoch job should publish a result");
        assert_eq!(result.epoch, 2);

        drop(worker);
        let _ = fs::remove_dir_all(plugins_dir);
    }

    /// Wait for a frame-independent control result instead of assuming one has already been
    /// published.
    ///
    /// The worker ticks the control plane on its own thread every `CONTROL_TICK_INTERVAL`, so
    /// sleeping a fixed multiple of that interval and polling once asserts on scheduler latency
    /// rather than on behaviour: spawning the thread and scanning the plugin directory can
    /// exceed the interval on a loaded CI runner. Polling to a generous deadline still fails if
    /// the tick never happens, without turning runner load into a failure.
    fn await_control_result(worker: &LiveAnalysisWorker) -> LiveControlResult {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match worker.try_recv_control() {
                Ok(result) => return result,
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("worker control channel closed before a periodic result arrived")
                }
                Err(mpsc::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "no periodic control result within 10s of spawning the worker"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    #[test]
    fn live_worker_ticks_control_plane_without_analysis_frames() {
        let plugins_dir = unique_temp_dir("worker-control-tick");
        let (worker, _rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);

        let result = await_control_result(&worker);
        assert_eq!(result.execution, ExecutionContext::fail_closed());
        assert!(
            result.host_snapshot_sequence > 0,
            "frame-independent results carry an ordered host-view snapshot"
        );

        drop(worker);
        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn control_execution_changes_are_acknowledged_before_returning() {
        let plugins_dir = unique_temp_dir("worker-control-revoke");
        let (worker, _rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);
        let live = ExecutionContext {
            mode: augur_plugin_api::ExecutionMode::LiveCapture,
            effects_allowed: true,
            session_id: Some("test".into()),
        };

        worker.set_control_execution(live.clone());
        let mut observed = Vec::new();
        while let Ok(result) = worker.try_recv_control() {
            observed.push(result.execution);
        }
        assert!(observed.contains(&live));

        worker.set_control_execution(ExecutionContext::fail_closed());
        let mut observed = Vec::new();
        while let Ok(result) = worker.try_recv_control() {
            observed.push(result.execution);
        }
        assert!(observed.contains(&ExecutionContext::fail_closed()));

        drop(worker);
        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn clear_persistent_drops_worker_state_and_stale_echoes() {
        let plugins_dir = unique_temp_dir("worker-clear-persistent");
        let (worker, rx) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024 * 1024);

        let mut seed = HashMap::new();
        seed.insert("plugin.state".to_owned(), b"old-source".to_vec());
        worker.analyze(LiveAnalysisJob {
            epoch: 1,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: Some(seed),
            persistent_updates: HashMap::new(),
        });
        let seeded = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("seeded job publishes");
        assert_eq!(
            seeded.persistent_data.get("plugin.state"),
            Some(&b"old-source".to_vec())
        );

        worker.clear_persistent(2);
        worker.analyze(LiveAnalysisJob {
            epoch: 2,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: None,
            persistent_updates: HashMap::new(),
        });
        let cleared = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("post-clear job publishes");
        assert!(
            cleared.persistent_data.is_empty(),
            "cleared persistent bus must not resurrect old-source values"
        );

        drop(worker);
        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn coalesced_jobs_take_the_newest_sensor_monitoring_reading() {
        let mut job = LiveAnalysisJob {
            epoch: 1,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: Some(b"older-reading".to_vec()),
            persistent_seed: None,
            persistent_updates: HashMap::new(),
        };
        job.coalesce_with(LiveAnalysisJob {
            epoch: 2,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: Some(b"newer-reading".to_vec()),
            persistent_seed: None,
            persistent_updates: HashMap::new(),
        });

        assert_eq!(
            job.sensor_monitoring_json.as_deref(),
            Some(b"newer-reading".as_slice()),
            "a coalesced job must carry the freshest measurement, not the one it superseded",
        );

        // A host that stopped reporting (panel closed, camera gone) must clear
        // the value rather than pin the last reading onto every later frame.
        job.coalesce_with(LiveAnalysisJob {
            epoch: 3,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: None,
            persistent_updates: HashMap::new(),
        });
        assert_eq!(job.sensor_monitoring_json, None);
    }

    #[test]
    fn coalesced_jobs_keep_superseded_persistent_updates() {
        let mut job = LiveAnalysisJob {
            epoch: 1,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: None,
            persistent_updates: HashMap::from([("host.queue".to_owned(), Some(b"first".to_vec()))]),
        };
        job.coalesce_with(LiveAnalysisJob {
            epoch: 2,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: None,
            persistent_updates: HashMap::from([("host.other".to_owned(), None)]),
        });

        assert_eq!(job.epoch, 2);
        assert_eq!(
            job.persistent_updates.get("host.queue"),
            Some(&Some(b"first".to_vec())),
            "updates from superseded jobs must survive coalescing"
        );
        assert_eq!(job.persistent_updates.get("host.other"), Some(&None));

        let mut persistent = HashMap::new();
        job.apply_persistent_changes(&mut persistent);
        assert_eq!(persistent.get("host.queue"), Some(&b"first".to_vec()));
        assert!(!persistent.contains_key("host.other"));
    }

    #[test]
    fn seeded_coalesce_replaces_older_seed_and_updates() {
        let mut job = LiveAnalysisJob {
            epoch: 1,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: Some(HashMap::from([("stale".to_owned(), b"a".to_vec())])),
            persistent_updates: HashMap::from([("stale.update".to_owned(), Some(b"b".to_vec()))]),
        };
        job.coalesce_with(LiveAnalysisJob {
            epoch: 2,
            frame: empty_preview_frame(),
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: Some(HashMap::from([("fresh".to_owned(), b"c".to_vec())])),
            persistent_updates: HashMap::new(),
        });

        let mut persistent = HashMap::from([("pre".to_owned(), b"x".to_vec())]);
        job.apply_persistent_changes(&mut persistent);
        assert_eq!(
            persistent,
            HashMap::from([("fresh".to_owned(), b"c".to_vec())]),
            "a newer full seed supersedes older seeds, updates, and worker state"
        );
    }

    fn decoded_series() -> Result<HostDatasetSnapshot, String> {
        Ok(HostDatasetSnapshot::Series1d(Arc::new(
            augur_plugin_api::Series1dV1::default(),
        )))
    }

    #[test]
    fn snapshot_cache_skips_refetch_for_unchanged_nonzero_generations() {
        let mut cache = HostSnapshotCache::default();
        let key = (0usize, "table.demo".to_owned());

        let mut fetches = 0;
        let fetch_once = |cache: &mut HostSnapshotCache, generation: u64, fetches: &mut i32| {
            cache.resolve(
                key.clone(),
                generation,
                || {
                    *fetches += 1;
                    Ok(Some(b"{}".to_vec()))
                },
                |_| decoded_series(),
            )
        };

        fetch_once(&mut cache, 7, &mut fetches);
        fetch_once(&mut cache, 7, &mut fetches);
        assert_eq!(fetches, 1, "unchanged generation must reuse the payload");

        fetch_once(&mut cache, 8, &mut fetches);
        assert_eq!(fetches, 2, "a changed generation must refetch");
    }

    #[test]
    fn snapshot_cache_derives_a_stable_generation_from_content() {
        let mut cache = HostSnapshotCache::default();
        let key = (0usize, "table.genless".to_owned());

        let mut decodes = 0;
        let resolve = |cache: &mut HostSnapshotCache, bytes: &'static [u8], decodes: &mut i32| {
            cache.resolve(
                key.clone(),
                0,
                || Ok(Some(bytes.to_vec())),
                |_| {
                    *decodes += 1;
                    decoded_series()
                },
            )
        };

        let (first, _) = resolve(&mut cache, b"{\"a\":1}", &mut decodes);
        let (second, _) = resolve(&mut cache, b"{\"a\":1}", &mut decodes);
        assert_ne!(
            first, 0,
            "a provider without a counter still reports a nonzero generation"
        );
        assert_eq!(
            first, second,
            "identical bytes must map to the same generation so consumers can cache"
        );
        assert_eq!(decodes, 1, "unchanged bytes must skip the JSON decode");

        let (third, _) = resolve(&mut cache, b"{\"a\":2}", &mut decodes);
        assert_ne!(second, third, "changed bytes must change the generation");
        assert_eq!(decodes, 2, "changed bytes must be decoded");
    }

    #[test]
    fn reset_requests_lets_a_recycled_request_id_reach_the_target_again() {
        let mut state = ControlPlaneState::default();
        let key = ("workflow".to_owned(), 1u64);
        let request = HostCommandRequest {
            request_id: 1,
            command: HostCommand::StopRecording,
        };
        state.record_host_request(key.clone(), request.clone());
        state.resolve_host_request(
            "workflow".to_owned(),
            HostCommandReply {
                request_id: 1,
                outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                    code: "no_plugin_recording".into(),
                    message: String::new(),
                },
            },
        );
        assert!(state.host_requests.contains_key(&key));

        // A reload recreates the plugin, whose counter restarts at 1.
        state.reset_requests();
        assert!(
            !state.host_requests.contains_key(&key),
            "a recycled request id must not alias the previous instance's entry"
        );
    }

    #[test]
    fn host_reply_cache_is_write_once() {
        let mut state = ControlPlaneState::default();
        let key = ("workflow".to_owned(), 1u64);
        state.record_host_request(
            key.clone(),
            HostCommandRequest {
                request_id: 1,
                command: HostCommand::StartRecording {
                    run_id: "run-1".into(),
                    base_path: "/tmp".into(),
                    root_dir: None,
                    metadata: Default::default(),
                },
            },
        );
        let started = HostCommandReply {
            request_id: 1,
            outcome: augur_plugin_api::HostCommandOutcome::RecordingStarted {
                actual_raw_path: "/tmp/run-1.raw".into(),
                started_at: "2026-07-24T00:00:00Z".into(),
            },
        };
        state.resolve_host_request("workflow".to_owned(), started);
        // The operator stopped the run, so finalization is delivered under the
        // *start* id; it must not displace the cached start outcome.
        state.resolve_host_request(
            "workflow".to_owned(),
            HostCommandReply {
                request_id: 1,
                outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                    code: "later".into(),
                    message: String::new(),
                },
            },
        );
        let (_, cached) = &state.host_requests[&key];
        assert!(
            matches!(
                cached,
                Some(HostCommandReply {
                    outcome: augur_plugin_api::HostCommandOutcome::RecordingStarted { .. },
                    ..
                })
            ),
            "the first reply wins so a duplicate emission replays the start outcome"
        );
        assert_eq!(
            state.host_replies["workflow"].len(),
            2,
            "both replies are still delivered to the plugin inbox"
        );
    }

    #[test]
    fn answered_host_requests_are_evicted_but_in_flight_ones_survive() {
        let mut state = ControlPlaneState::default();
        let in_flight = ("workflow".to_owned(), 0u64);
        state.record_host_request(
            in_flight.clone(),
            HostCommandRequest {
                request_id: 0,
                command: HostCommand::StopRecording,
            },
        );
        for request_id in 1..=(MAX_RETAINED_CONTROL_REQUESTS as u64 + 64) {
            let key = ("workflow".to_owned(), request_id);
            state.record_host_request(
                key,
                HostCommandRequest {
                    request_id,
                    command: HostCommand::StopRecording,
                },
            );
            state.resolve_host_request(
                "workflow".to_owned(),
                HostCommandReply {
                    request_id,
                    outcome: augur_plugin_api::HostCommandOutcome::Rejected {
                        code: "no_plugin_recording".into(),
                        message: String::new(),
                    },
                },
            );
        }
        assert!(
            state.host_requests.len() <= MAX_RETAINED_CONTROL_REQUESTS + 1,
            "answered entries must be evicted, got {}",
            state.host_requests.len()
        );
        assert!(
            state.host_requests.contains_key(&in_flight),
            "a request still awaiting its reply must never be evicted"
        );
    }

    #[test]
    fn decode_dataset_snapshot_validates_tables_against_schema() {
        let descriptor = HostDatasetDescriptor {
            id: "table.demo".into(),
            title: "Demo".into(),
            kind: HostDatasetKind::TableV1(augur_plugin_api::TableSchema {
                columns: vec![augur_plugin_api::TableColumn {
                    id: "x".into(),
                    title: "X".into(),
                    value_type: augur_plugin_api::TableValueType::F64,
                }],
                ..Default::default()
            }),
            empty_message: String::new(),
            display: None,
            relations: Vec::new(),
        };

        let valid = serde_json::json!({
            "columns": [{ "column_id": "x", "values": { "value_type": "f64", "values": [1.5] } }]
        });
        let decoded = decode_dataset_snapshot(&descriptor, &serde_json::to_vec(&valid).unwrap())
            .expect("valid table decodes");
        let HostDatasetSnapshot::Table(table) = decoded else {
            panic!("expected table payload");
        };
        assert_eq!(table.row_count(), 1);

        let wrong_type = serde_json::json!({
            "columns": [{ "column_id": "x", "values": { "value_type": "u64", "values": [1] } }]
        });
        let err = decode_dataset_snapshot(&descriptor, &serde_json::to_vec(&wrong_type).unwrap())
            .expect_err("schema mismatch must fail");
        assert!(err.contains("has type"));
    }

    #[test]
    fn detach_keeps_borrowed_cursors_registered() {
        let source = LiveEventSource::default();
        let controller_cursor = source.register_cursor(
            "plugin-runtime",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::FailLoud,
            },
        );

        let mut store = PluginEventHistory::default();
        store.attach_upstream(source.clone(), Some(controller_cursor));
        store.detach_upstream();

        assert!(
            source.drain_cursor_frames(controller_cursor).is_ok(),
            "borrowed controller cursor must survive detach so it can be re-attached"
        );

        store.attach_upstream(source.clone(), None);
        let owned_cursor = store.upstream_cursor.expect("owned cursor registered");
        store.detach_upstream();
        assert!(
            source.drain_cursor_frames(owned_cursor).is_err(),
            "self-registered cursors are unregistered on detach"
        );
    }

    unsafe extern "C" fn stub_create() -> *mut c_void {
        std::ptr::null_mut()
    }

    unsafe extern "C" fn stub_destroy(_: *mut c_void) {}

    unsafe extern "C" fn stub_string(_: *const c_void) -> FfiString {
        FfiString::default()
    }

    unsafe extern "C" fn stub_reset(_: *mut c_void) {}

    unsafe extern "C" fn stub_on_discontinuity(_: *mut c_void, _: PluginDiscontinuity) {}

    unsafe extern "C" fn stub_input_kind(_: *const c_void) -> PluginInput {
        PluginInput::FrameOnly
    }

    unsafe extern "C" fn stub_capabilities(_: *const c_void) -> PluginCapabilities {
        PluginCapabilities::default()
    }

    unsafe extern "C" fn stub_num_dependencies(_: *const c_void) -> usize {
        0
    }

    unsafe extern "C" fn stub_dependency(_: *const c_void, _: usize) -> FfiString {
        FfiString::default()
    }

    unsafe extern "C" fn stub_process_frame(
        _: *mut c_void,
        _: *const FfiPreviewFrame,
        _: *mut FfiOutputCallbacks,
        _: *mut FfiPluginContext,
        _: *const FfiEventStoreHandle,
    ) {
    }

    unsafe extern "C" fn stub_on_action(
        _: *mut c_void,
        _: FfiSlice<u8>,
        _: augur_plugin_api::FfiExecutionContext,
        _: *mut *const u8,
        _: *mut usize,
    ) -> bool {
        true
    }

    unsafe extern "C" fn stub_json(_: *const c_void, _: *mut *const u8, _: *mut usize) {}

    unsafe extern "C" fn stub_get_setting(
        _: *const c_void,
        _: FfiString,
        _: *mut *const u8,
        _: *mut usize,
    ) -> bool {
        false
    }

    unsafe extern "C" fn stub_set_setting(_: *mut c_void, _: FfiString, _: FfiSlice<u8>) -> bool {
        false
    }

    unsafe extern "C" fn stub_host_view_dataset(
        _: *const c_void,
        _: FfiString,
        _: *mut *const u8,
        _: *mut usize,
    ) -> bool {
        false
    }

    unsafe extern "C" fn stub_host_view_dataset_generation(_: *const c_void, _: FfiString) -> u64 {
        0
    }

    pub(super) fn test_vtable() -> PluginVTable {
        PluginVTable {
            vtable_size: std::mem::size_of::<PluginVTable>(),
            abi_version: PLUGIN_ABI_VERSION,
            create: stub_create,
            destroy: stub_destroy,
            name: stub_string,
            description: stub_string,
            reset: stub_reset,
            on_discontinuity: stub_on_discontinuity,
            input_kind: stub_input_kind,
            capabilities: stub_capabilities,
            num_dependencies: stub_num_dependencies,
            dependency: stub_dependency,
            process_frame: stub_process_frame,
            on_action: stub_on_action,
            settings_schema: stub_json,
            get_setting: stub_get_setting,
            set_setting: stub_set_setting,
            status_entries: stub_json,
            host_views: stub_json,
            host_view_dataset: stub_host_view_dataset,
            host_view_dataset_generation: stub_host_view_dataset_generation,
            control_vtable: std::ptr::null(),
        }
    }

    #[test]
    fn validate_plugin_vtable_rejects_abi_mismatches() {
        let mut vtable = test_vtable();
        vtable.abi_version = PLUGIN_ABI_VERSION - 1;

        let err = match validate_plugin_vtable(&vtable) {
            Ok(_) => panic!("abi mismatch should fail"),
            Err(err) => err,
        };
        assert!(err.contains("plugin ABI mismatch"));
    }

    #[test]
    fn validate_plugin_vtable_rejects_invalid_function_pointers() {
        let mut vtable = test_vtable();
        vtable.create =
            unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> *mut c_void>(0xa0) };

        let err = match validate_plugin_vtable(&vtable) {
            Ok(_) => panic!("obviously invalid function pointer should fail"),
            Err(err) => err,
        };
        assert!(err.contains("invalid function pointers"));
    }

    fn analysis_job(epoch: u64, timestamp_us: u64) -> LiveAnalysisJob {
        let mut frame = empty_preview_frame();
        frame.window_start_us = timestamp_us;
        frame.window_end_us = timestamp_us + 1;
        LiveAnalysisJob {
            epoch,
            frame,
            execution: ExecutionContext::fail_closed(),
            stream_metadata_json: None,
            sensor_monitoring_json: None,
            persistent_seed: None,
            persistent_updates: HashMap::new(),
        }
    }

    #[test]
    fn admission_bounds_pending_frames_and_preserves_clear_barriers() {
        let inbox = SharedWorkerInbox::default();
        for index in 0..1_000 {
            let mut job = analysis_job(1, index);
            job.persistent_updates
                .insert(format!("key{index}"), Some(index.to_le_bytes().to_vec()));
            assert!(inbox.send(LiveAnalysisCommand::Analyze(Box::new(job))));
        }
        {
            let state = inbox.state.lock().unwrap();
            assert_eq!(state.replaced_frames, 999);
            assert!(state.commands.is_empty());
            assert_eq!(
                state.pending_frame.as_ref().unwrap().frame.window_start_us,
                999
            );
            assert_eq!(
                state
                    .pending_frame
                    .as_ref()
                    .unwrap()
                    .persistent_updates
                    .len(),
                1_000
            );
        }
        inbox.send(LiveAnalysisCommand::ClearPersistent { epoch: 2 });
        let mut fresh = analysis_job(2, 1_000);
        fresh
            .persistent_updates
            .insert("after_clear".into(), Some(b"new".to_vec()));
        inbox.send(LiveAnalysisCommand::Analyze(Box::new(fresh)));
        // A delayed stale producer cannot replace the newest epoch/frame.
        inbox.send(LiveAnalysisCommand::Analyze(Box::new(analysis_job(
            1, 9_999,
        ))));
        assert!(matches!(
            inbox.recv_timeout(Duration::ZERO),
            Some(LiveAnalysisCommand::ClearPersistent { epoch: 2 })
        ));
        let Some(LiveAnalysisCommand::Analyze(mut job)) = inbox.recv_timeout(Duration::ZERO) else {
            panic!("newest frame is pending")
        };
        let mut persistent = HashMap::new();
        job.apply_persistent_changes(&mut persistent);
        assert_eq!(job.epoch, 2);
        assert_eq!(job.frame.window_start_us, 1_000);
        assert_eq!(
            persistent,
            HashMap::from([("after_clear".to_owned(), b"new".to_vec())])
        );
        inbox.close();
        assert!(
            !inbox.send(LiveAnalysisCommand::Analyze(Box::new(analysis_job(
                2, 2_000
            ))))
        );
    }

    #[test]
    fn replacing_control_display_preserves_host_requests_across_epochs() {
        let mailbox = SnapshotMailbox::default();
        for epoch in 1..=100 {
            mailbox.publish(
                LiveControlResult {
                    epoch,
                    execution: ExecutionContext::fail_closed(),
                    ui_descriptors: Vec::new(),
                    plugins: Vec::new(),
                    host_snapshot_sequence: epoch,
                    host_snapshots: Vec::new(),
                    host_requests: vec![RoutedHostCommandRequest {
                        source_plugin_id: "fixture".into(),
                        request: HostCommandRequest {
                            request_id: epoch,
                            command: HostCommand::StopRecording,
                        },
                    }],
                    action_outcomes: Vec::new(),
                    warnings: vec![format!("warning{epoch}")],
                    event_store_usage_bytes: 0,
                    event_store_frame_count: 0,
                },
                merge_control_results,
            );
        }
        let result = mailbox.try_recv().unwrap();
        assert_eq!(result.epoch, 100);
        assert_eq!(
            result
                .host_requests
                .iter()
                .map(|request| request.request.request_id)
                .collect::<Vec<_>>(),
            (1..=100).collect::<Vec<_>>()
        );
        assert_eq!(result.warnings.len(), 100);
        assert!(matches!(mailbox.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(mailbox.state.lock().unwrap().replaced, 99);
    }

    #[test]
    fn inline_history_ffi_borrows_stable_segments_across_plugins_and_passes() {
        let mut store = PluginEventHistory::default();
        store.push_upstream_batch(LiveEventFrameBatch {
            events: vec![event(10, 1), event(20, 2)],
            event_range: 0..2,
            window_start_us: 10,
            window_end_us: 20,
        });
        let PluginEventFrameData::Inline(events) = &store.frames[0].data else {
            panic!("inline batch")
        };
        let expected = events.as_ptr();
        for _pass in 0..3 {
            let cache = EventHistoryMaterializationCache::default();
            let bridge = EventStoreBridge {
                store: &store,
                cache: &cache,
            };
            let mut out = FfiEventFrame::empty();
            for _plugin in 0..4 {
                // SAFETY: the bridge and immutable store outlive all descriptors.
                assert!(unsafe {
                    frame_at_callback((&bridge as *const EventStoreBridge).cast(), 0, &mut out)
                });
                let actual = unsafe { out.as_slice() };
                assert_eq!(actual.as_ptr(), expected);
                assert_eq!(actual, &[event(10, 1), event(20, 2)]);
            }
            assert_eq!(
                cache.read_stats(),
                EventHistoryReadStats {
                    borrowed_bytes: (8 * std::mem::size_of::<FfiCdEvent>()) as u64,
                    copied_bytes: 0
                }
            );
            assert!(unsafe { &*cache.frames.get() }.is_empty());
        }
        // Eviction and reset occur only after every call-scoped descriptor expires.
        store.set_memory_budget(1);
        store.push_upstream_batch(LiveEventFrameBatch {
            events: vec![event(30, 3)],
            event_range: 2..3,
            window_start_us: 30,
            window_end_us: 30,
        });
        assert_eq!(store.frame_count(), 1);
        assert_eq!(store.oldest_timestamp_us(), Some(30));
        store.clear();
        assert_eq!(store.frame_count(), 0);
    }

    #[test]
    fn stable_control_service_ticks_do_not_request_repaint() {
        let plugins_dir = unique_temp_dir("worker-notifications");
        let mut state = WorkerState::new(plugins_dir.clone(), 1024);
        let mailbox = SnapshotMailbox::default();
        let notifications = WorkerNotifications::default();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let callback_count = Arc::clone(&count);
        *notifications.repaint.lock().unwrap() = Some(Arc::new(move || {
            callback_count.fetch_add(1, Ordering::Relaxed);
        }));
        for _ in 0..20 {
            state.publish_control(&mailbox, &notifications);
        }
        assert_eq!(count.load(Ordering::Relaxed), 1);
        state.active_epoch = 1;
        state.publish_control(&mailbox, &notifications);
        assert_eq!(count.load(Ordering::Relaxed), 2);
        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    fn analysis_results_are_replaced_without_blocking_a_paused_consumer() {
        let plugins_dir = unique_temp_dir("worker-results-bound");
        let (worker, receiver) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024);
        for index in 0..20 {
            worker.analyze(analysis_job(1, index));
            let deadline = Instant::now() + Duration::from_secs(2);
            while worker.queue_stats().pending_frames != 0 {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(result) = receiver.try_recv() {
                if !result.output.warnings.is_empty() || worker.queue_stats().replaced_results > 0 {
                    break;
                }
                if result.epoch == 1 {
                    // Any published result proves non-blocking slot replacement.
                }
            }
            if worker.queue_stats().replaced_results > 0 && receiver.try_recv().is_ok() {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(worker.queue_stats().replaced_results > 0);
        drop(worker);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    #[ignore = "release measurement; run with --release --ignored --nocapture"]
    fn performance_history_borrow_comparison() {
        use std::hint::black_box;
        let mut store = PluginEventHistory::default();
        for frame in 0..50_u64 {
            store.push_upstream_batch(LiveEventFrameBatch {
                events: (0..10_000)
                    .map(|index| event(frame * 10_000 + index, index as u16))
                    .collect(),
                event_range: frame * 10_000..(frame + 1) * 10_000,
                window_start_us: frame * 10_000,
                window_end_us: (frame + 1) * 10_000 - 1,
            });
        }
        let passes = 30;
        let copied = (store.memory_usage_bytes() * passes) as u64;
        let before = Instant::now();
        for _ in 0..passes {
            for index in 0..store.frame_count() {
                black_box(store.materialize_frame(index).unwrap());
            }
        }
        let clone_time = before.elapsed();
        let before = Instant::now();
        let mut total = EventHistoryReadStats::default();
        for _ in 0..passes {
            let cache = EventHistoryMaterializationCache::default();
            let bridge = EventStoreBridge {
                store: &store,
                cache: &cache,
            };
            for index in 0..store.frame_count() {
                let mut out = FfiEventFrame::empty();
                unsafe {
                    assert!(frame_at_callback(
                        (&bridge as *const EventStoreBridge).cast(),
                        index,
                        &mut out
                    ));
                }
                black_box(unsafe { out.as_slice() });
            }
            total.borrowed_bytes += cache.read_stats().borrowed_bytes;
            total.copied_bytes += cache.read_stats().copied_bytes;
        }
        let borrow_time = before.elapsed();
        assert_eq!(total.copied_bytes, 0);
        assert_eq!(total.borrowed_bytes, copied);
        eprintln!("history clone={clone_time:?} borrow={borrow_time:?} baseline_copied_bytes={copied} optimized_copied_bytes={} passes={passes} events=500000", total.copied_bytes);
    }

    struct SlowPluginFixture {
        entered: mpsc::Sender<()>,
        gate: Arc<(Mutex<bool>, Condvar)>,
        seen: Arc<Mutex<Vec<(u64, usize)>>>,
        first_call: bool,
    }

    unsafe extern "C" fn slow_fixture_process(
        instance: *mut c_void,
        frame: *const FfiPreviewFrame,
        _: *mut FfiOutputCallbacks,
        _: *mut FfiPluginContext,
        history: *const FfiEventStoreHandle,
    ) {
        // SAFETY: the test owns this instance until the worker drops the plugin.
        let fixture = unsafe { &mut *instance.cast::<SlowPluginFixture>() };
        let frame = unsafe { &*frame };
        let history = unsafe { &*history };
        let count = unsafe { (history.frame_count)(history.ctx) };
        fixture
            .seen
            .lock()
            .unwrap()
            .push((frame.window_start_us, count));
        if !fixture.first_call {
            fixture.first_call = true;
            let _ = fixture.entered.send(());
            let (gate, ready) = &*fixture.gate;
            let guard = gate.lock().unwrap();
            drop(ready.wait_while(guard, |released| !*released).unwrap());
        }
    }

    unsafe extern "C" fn slow_fixture_destroy(instance: *mut c_void) {
        // SAFETY: the fixture was allocated with Box::into_raw exactly once.
        drop(unsafe { Box::from_raw(instance.cast::<SlowPluginFixture>()) });
    }

    pub(super) fn test_fixture_plugin(
        name: &str,
        instance: *mut c_void,
        vtable: PluginVTable,
        input_kind: PluginInput,
        capabilities: PluginCapabilities,
    ) -> ManagedPlugin {
        #[cfg(unix)]
        let library = libloading::os::unix::Library::this().into();
        #[cfg(windows)]
        let library = libloading::os::windows::Library::this().unwrap().into();
        let manifest = PluginManifest {
            id: None,
            name: name.into(),
            version: "1.0.0".into(),
            min_augur_version: None,
            description: None,
            domain: None,
            library: None,
            host_commands: Vec::new(),
        };
        ManagedPlugin {
            spec: PluginSpec {
                entry_dir: PathBuf::new(),
                manifest: Some(manifest.clone()),
                display_name: manifest.name.clone(),
            },
            load_error: None,
            enabled: false,
            plugin: Some(DynPlugin {
                _lib: library,
                vtable,
                control_vtable: None,
                instance,
                manifest,
                cached_name: name.into(),
                cached_description: String::new(),
                cached_schema: SettingsSchema::default(),
                cached_dependencies: Vec::new(),
                input_kind,
                capabilities,
                cached_setting_values: HashMap::new(),
                cached_status_entries: None,
                schema_fetched_at: None,
            }),
        }
    }

    fn slow_fixture_plugin(fixture: SlowPluginFixture) -> ManagedPlugin {
        let mut vtable = test_vtable();
        vtable.process_frame = slow_fixture_process;
        vtable.destroy = slow_fixture_destroy;
        let mut record = test_fixture_plugin(
            "slow-fixture",
            Box::into_raw(Box::new(fixture)).cast(),
            vtable,
            PluginInput::FrameOnly,
            PluginCapabilities {
                retained_event_history: true,
            },
        );
        record.set_enabled(true);
        record
    }

    #[test]
    fn slow_plugin_bounds_backlog_keeps_history_and_acknowledges_control() {
        let plugins_dir = unique_temp_dir("slow-plugin");
        let inbox = Arc::new(SharedWorkerInbox::default());
        let results = Arc::new(SnapshotMailbox::default());
        let control = Arc::new(SnapshotMailbox::default());
        let (entered_tx, entered_rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fixture = SlowPluginFixture {
            entered: entered_tx,
            gate: Arc::clone(&gate),
            seen: Arc::clone(&seen),
            first_call: false,
        };
        let worker_inbox = Arc::clone(&inbox);
        let worker_results = Arc::clone(&results);
        let worker_control = Arc::clone(&control);
        let join = thread::spawn(move || {
            let mut state = WorkerState::new(plugins_dir, 1024 * 1024);
            state.manager.records.push(slow_fixture_plugin(fixture));
            run_live_analysis_loop(
                state,
                &worker_inbox,
                &worker_results,
                &worker_control,
                &WorkerNotifications::default(),
                &AtomicBool::new(false),
            );
        });
        let mut first = analysis_job(1, 0);
        first.frame = retained_frame(&[event(0, 1)], 0, 0);
        let source = first.frame.event_source.clone().unwrap();
        for timestamp in 1..=10 {
            source
                .append_cd_frame(
                    &[CdEvent {
                        x: 1,
                        y: 0,
                        timestamp,
                        polarity: true,
                    }],
                    timestamp,
                    timestamp,
                )
                .unwrap();
        }
        inbox.send(LiveAnalysisCommand::Analyze(Box::new(first)));
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for timestamp in 11..=110 {
            let range = source
                .append_cd_frame(
                    &[CdEvent {
                        x: 1,
                        y: 0,
                        timestamp,
                        polarity: true,
                    }],
                    timestamp,
                    timestamp,
                )
                .unwrap();
            let mut job = analysis_job(1, timestamp);
            job.frame.event_source = Some(source.clone());
            job.frame.event_range = Some(range);
            job.persistent_updates
                .insert(format!("update{timestamp}"), Some(vec![1]));
            inbox.send(LiveAnalysisCommand::Analyze(Box::new(job)));
        }
        {
            let pending = inbox.state.lock().unwrap();
            assert!(pending.pending_frame.is_some());
            assert_eq!(pending.replaced_frames, 99);
            assert_eq!(
                pending
                    .pending_frame
                    .as_ref()
                    .unwrap()
                    .persistent_updates
                    .len(),
                100
            );
        }
        let (ack_tx, ack_rx) = mpsc::sync_channel(0);
        inbox.send(LiveAnalysisCommand::SetControlExecution {
            execution: ExecutionContext::fail_closed(),
            ack: ack_tx,
        });
        let started = Instant::now();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_one();
        ack_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        let receiver = LiveAnalysisReceiver {
            mailbox: Arc::clone(&results),
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let latest = loop {
            let result = receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if result.persistent_data.len() == 100 {
                break result;
            }
        };
        assert_eq!(latest.persistent_data.len(), 100);
        assert_eq!(&*seen.lock().unwrap(), &[(0, 11), (110, 111)]);
        inbox.send(LiveAnalysisCommand::Stop);
        join.join().unwrap();
    }

    #[test]
    fn epoch_controls_preserve_updates_until_an_explicit_clear_or_seed() {
        for command in [
            LiveAnalysisCommand::SetPluginEnabled {
                epoch: 2,
                index: 0,
                enabled: false,
            },
            LiveAnalysisCommand::ScanPlugins { epoch: 2 },
            LiveAnalysisCommand::Discontinuity {
                epoch: 2,
                reason: PluginDiscontinuity::SettingsChanged,
            },
        ] {
            let inbox = SharedWorkerInbox::default();
            let mut old = analysis_job(1, 1);
            old.persistent_updates
                .insert("before".into(), Some(vec![1]));
            inbox.send(LiveAnalysisCommand::Analyze(Box::new(old)));
            inbox.send(command);
            inbox.send(LiveAnalysisCommand::Analyze(Box::new(analysis_job(2, 2))));
            assert!(!matches!(
                inbox.recv_timeout(Duration::ZERO),
                Some(LiveAnalysisCommand::Analyze(_))
            ));
            let Some(LiveAnalysisCommand::Analyze(job)) = inbox.recv_timeout(Duration::ZERO) else {
                panic!("latest job")
            };
            assert_eq!(job.epoch, 2);
            assert!(job.persistent_updates.contains_key("before"));
        }
    }

    #[test]
    #[ignore = "60 second idle/process-CPU measurement; run alone with --release --ignored --nocapture"]
    fn performance_idle_worker_notifications() {
        let plugins_dir = unique_temp_dir("idle-worker");
        let (worker, receiver) = LiveAnalysisWorker::spawn(plugins_dir.clone(), 1024);
        let notifications = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&notifications);
        worker.set_repaint_callback(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        await_control_result(&worker);
        let baseline = notifications.load(Ordering::Relaxed);
        let process = || {
            Command::new("ps")
                .args(["-o", "time=,rss=", "-p", &std::process::id().to_string()])
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .unwrap_or_default()
        };
        let before_cpu_rss = process();
        let started = Instant::now();
        thread::sleep(Duration::from_secs(60));
        let idle_duration = started.elapsed();
        let after_cpu_rss = process();
        assert_eq!(notifications.load(Ordering::Relaxed), baseline);
        let control = worker.try_recv_control().unwrap();
        let update_started = Instant::now();
        worker.analyze(analysis_job(1, 1));
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        let update_latency = update_started.elapsed();
        let stop_started = Instant::now();
        drop(worker);
        let stop_latency = stop_started.elapsed();
        eprintln!("idle_worker elapsed={idle_duration:?} initial_notifications={baseline} idle_repaints=0 service_ticks={} update_latency={update_latency:?} stop_latency={stop_latency:?} before_cpu_time_rss={before_cpu_rss:?} after_cpu_time_rss={after_cpu_rss:?} baseline_gui_poll_checks=1200", control.host_snapshot_sequence);
        let _ = fs::remove_dir_all(plugins_dir);
    }

    #[test]
    #[ignore = "release backlog/RSS comparison; AUGUR_ANALYSIS_BACKLOG_MODE=unbounded or slot"]
    fn performance_backlog_admission() {
        let mode = std::env::var("AUGUR_ANALYSIS_BACKLOG_MODE").unwrap_or_else(|_| "slot".into());
        assert!(matches!(mode.as_str(), "unbounded" | "slot"));
        let (sender, receiver) = mpsc::channel();
        let inbox = SharedWorkerInbox::default();
        let mut admission_us = Vec::new();
        let mut frame_bytes = 0;
        for index in 0..64 {
            let mut job = analysis_job(1, index);
            job.frame = augur_core::pipeline::accumulate_compact_frame(
                &[],
                &[],
                1280,
                720,
                index,
                index + 1,
                false,
            );
            // Touch the pages so the separate-process RSS probe includes them.
            job.frame.pixels.fill(1);
            job.frame.pixels_on.fill(1);
            job.frame.pixels_off.fill(1);
            frame_bytes =
                (job.frame.pixels.len() + job.frame.pixels_on.len() + job.frame.pixels_off.len())
                    * std::mem::size_of::<u16>()
                    + (job.frame.cached_total_histogram.len()
                        + job.frame.cached_signed_histogram.len())
                        * std::mem::size_of::<u64>();
            let started = Instant::now();
            if mode == "unbounded" {
                sender.send(job).unwrap();
            } else {
                assert!(inbox.send(LiveAnalysisCommand::Analyze(Box::new(job))));
            }
            admission_us.push(started.elapsed().as_secs_f64() * 1e6);
        }
        thread::sleep(Duration::from_millis(20));
        let (pending, replaced, oldest_age_ms) = if mode == "unbounded" {
            let oldest = receiver.try_recv().unwrap();
            let age = oldest.frame.produced_at.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(oldest.frame.window_start_us, 0);
            (64, 0, age)
        } else {
            let state = inbox.state.lock().unwrap();
            let latest = state.pending_frame.as_ref().unwrap();
            assert_eq!(latest.frame.window_start_us, 63);
            (
                1,
                state.replaced_frames,
                latest.frame.produced_at.elapsed().as_secs_f64() * 1000.0,
            )
        };
        admission_us.sort_by(f64::total_cmp);
        eprintln!("analysis_backlog mode={mode} submitted=64 pending={pending} replaced={replaced} pending_payload_bytes={} oldest_age_ms={oldest_age_ms:.3} admission_median_us={:.3} admission_p95_us={:.3}", frame_bytes * pending, admission_us[32], admission_us[60]);
    }

    struct OrderFixture {
        name: &'static str,
        deps: &'static [&'static str],
        log: Arc<Mutex<Vec<(&'static str, usize)>>>,
        discontinuities: Arc<Mutex<Vec<PluginDiscontinuity>>>,
        action_log: Arc<Mutex<Vec<String>>>,
        action_error: Option<&'static str>,
    }

    unsafe extern "C" fn order_fixture_name(instance: *const c_void) -> FfiString {
        let fixture = unsafe { &*instance.cast::<OrderFixture>() };
        FfiString::from(fixture.name)
    }

    unsafe extern "C" fn order_fixture_num_deps(instance: *const c_void) -> usize {
        let fixture = unsafe { &*instance.cast::<OrderFixture>() };
        fixture.deps.len()
    }

    unsafe extern "C" fn order_fixture_dep(instance: *const c_void, index: usize) -> FfiString {
        let fixture = unsafe { &*instance.cast::<OrderFixture>() };
        fixture
            .deps
            .get(index)
            .copied()
            .map(FfiString::from)
            .unwrap_or_default()
    }

    unsafe extern "C" fn order_fixture_process(
        instance: *mut c_void,
        frame: *const FfiPreviewFrame,
        _: *mut FfiOutputCallbacks,
        _: *mut FfiPluginContext,
        _: *const FfiEventStoreHandle,
    ) {
        let fixture = unsafe { &*instance.cast::<OrderFixture>() };
        let frame = unsafe { &*frame };
        let events_len = unsafe { frame.events.as_slice() }.len();
        fixture.log.lock().unwrap().push((fixture.name, events_len));
    }

    unsafe extern "C" fn order_fixture_discontinuity(
        instance: *mut c_void,
        reason: PluginDiscontinuity,
    ) {
        let fixture = unsafe { &*instance.cast::<OrderFixture>() };
        fixture.discontinuities.lock().unwrap().push(reason);
    }

    unsafe extern "C" fn order_fixture_on_action(
        instance: *mut c_void,
        request_json: FfiSlice<u8>,
        _: augur_plugin_api::FfiExecutionContext,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        let fixture = unsafe { &mut *instance.cast::<OrderFixture>() };
        let req: PluginActionRequest =
            serde_json::from_slice(unsafe { request_json.as_slice() }).unwrap();
        fixture.action_log.lock().unwrap().push(req.action_id);
        if let Some(msg) = fixture.action_error {
            unsafe {
                *out_ptr = msg.as_ptr();
                *out_len = msg.len();
            }
            false
        } else {
            unsafe {
                *out_ptr = std::ptr::null();
                *out_len = 0;
            }
            true
        }
    }

    unsafe extern "C" fn order_fixture_destroy(instance: *mut c_void) {
        drop(unsafe { Box::from_raw(instance.cast::<OrderFixture>()) });
    }

    type DagRecordTuple = (
        ManagedPlugin,
        Arc<Mutex<Vec<PluginDiscontinuity>>>,
        Arc<Mutex<Vec<String>>>,
    );

    fn make_dag_record(
        id: Option<&str>,
        name: &'static str,
        input_kind: PluginInput,
        deps: &'static [&'static str],
        log: Arc<Mutex<Vec<(&'static str, usize)>>>,
        enabled: bool,
    ) -> DagRecordTuple {
        let discontinuities = Arc::new(Mutex::new(Vec::new()));
        let action_log = Arc::new(Mutex::new(Vec::new()));
        let fixture = Box::new(OrderFixture {
            name,
            deps,
            log,
            discontinuities: Arc::clone(&discontinuities),
            action_log: Arc::clone(&action_log),
            action_error: None,
        });
        let mut vtable = test_vtable();
        vtable.name = order_fixture_name;
        vtable.num_dependencies = order_fixture_num_deps;
        vtable.dependency = order_fixture_dep;
        vtable.process_frame = order_fixture_process;
        vtable.on_discontinuity = order_fixture_discontinuity;
        vtable.on_action = order_fixture_on_action;
        vtable.destroy = order_fixture_destroy;
        let mut record = test_fixture_plugin(
            name,
            Box::into_raw(fixture).cast(),
            vtable,
            input_kind,
            Default::default(),
        );
        record.spec.manifest.as_mut().unwrap().id = id.map(str::to_owned);
        if let Some(plugin) = record.plugin_mut() {
            plugin.manifest.id = id.map(str::to_owned);
            plugin.cached_dependencies = deps.iter().map(|s| (*s).to_owned()).collect();
        }
        record.set_enabled(enabled);
        (record, discontinuities, action_log)
    }

    #[test]
    fn host_managed_enable_toggle_delivers_disabled_discontinuity_once() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (mut record, discontinuities, _) = make_dag_record(
            Some("test.toggle"),
            "Toggle",
            PluginInput::FrameOnly,
            &[],
            log,
            false,
        );
        assert!(!record.enabled());
        assert!(!record.set_enabled(false));
        assert!(discontinuities.lock().unwrap().is_empty());

        assert!(record.set_enabled(true));
        assert!(record.enabled());
        assert!(discontinuities.lock().unwrap().is_empty());

        assert!(record.set_enabled(false));
        assert!(!record.enabled());
        assert_eq!(
            *discontinuities.lock().unwrap(),
            vec![PluginDiscontinuity::Disabled]
        );
    }

    #[test]
    fn execute_pass_respects_dag_dependencies_and_raw_event_gating() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut manager = PluginManager::new(unique_temp_dir("dag-order"));
        // Plugin "consumer" is FrameOnly but depends on "producer" which is RawEvents,
        // so DAG ordering must run producer before consumer regardless of phase rank.
        let (consumer, _, _) = make_dag_record(
            Some("org.test.consumer"),
            "A-Consumer",
            PluginInput::FrameOnly,
            &["org.test.producer"],
            Arc::clone(&log),
            true,
        );
        let (producer, _, _) = make_dag_record(
            Some("org.test.producer"),
            "Z-Producer",
            PluginInput::RawEvents,
            &[],
            Arc::clone(&log),
            true,
        );
        manager.records.push(consumer);
        manager.records.push(producer);

        let frame = empty_preview_frame();
        let history = PluginEventHistory::default();
        let cache = EventHistoryMaterializationCache::default();
        let execution = ExecutionContext::fail_closed();
        let pass = AnalysisPassContext {
            event_store: &history,
            history_cache: &cache,
            execution: &execution,
        };
        let mut output = AnalysisOutput::default();
        let mut context = HashMap::new();
        let mut persistent = HashMap::new();
        manager.execute_pass(
            &frame,
            &[event(1, 2), event(2, 3)],
            &pass,
            &mut output,
            &mut context,
            &mut persistent,
        );

        assert!(output.warnings.is_empty());
        assert_eq!(
            *log.lock().unwrap(),
            vec![("Z-Producer", 2), ("A-Consumer", 0)]
        );
    }

    #[test]
    fn resolve_execution_order_warns_on_missing_disabled_and_cyclic_dependencies() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut manager = PluginManager::new(unique_temp_dir("dag-warnings"));
        let (disabled_dep, _, _) = make_dag_record(
            Some("dep.off"),
            "DisabledDep",
            PluginInput::FrameOnly,
            &[],
            Arc::clone(&log),
            false,
        );
        let (alpha, _, _) = make_dag_record(
            Some("cycle.a"),
            "Alpha",
            PluginInput::FrameOnly,
            &["cycle.b", "dep.off", "missing.id"],
            Arc::clone(&log),
            true,
        );
        let (beta, _, _) = make_dag_record(
            Some("cycle.b"),
            "Beta",
            PluginInput::FrameOnly,
            &["cycle.a"],
            Arc::clone(&log),
            true,
        );
        manager.records.push(disabled_dep);
        manager.records.push(alpha);
        manager.records.push(beta);

        let (order, warnings) = manager.resolve_execution_order();
        assert_eq!(order, vec![1, 2]);
        let messages: Vec<&str> = warnings.iter().map(|w| w.message.as_str()).collect();
        assert!(messages.iter().any(|m| m.contains("is disabled")));
        assert!(messages.iter().any(|m| m.contains("is not loaded")));
        assert!(messages.iter().any(|m| m.contains("dependency cycle")));
    }

    #[test]
    fn invoke_plugin_action_and_control_vtable_validation_work() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (mut record, _, action_log) = make_dag_record(
            Some("org.test.action"),
            "ActionPlugin",
            PluginInput::FrameOnly,
            &[],
            log,
            true,
        );
        let request = PluginActionRequest {
            request_id: 7,
            action_id: "export".into(),
            scope: augur_plugin_api::ActionScopePayload::Plugin,
            params: serde_json::Value::Null,
        };
        record
            .plugin_mut()
            .unwrap()
            .on_action(&request, &ExecutionContext::fail_closed())
            .expect("action succeeds");
        assert_eq!(*action_log.lock().unwrap(), vec!["export".to_owned()]);

        let control = PluginControlVTable {
            vtable_size: std::mem::size_of::<PluginControlVTable>() - 1,
            process_control: stub_process_control,
            handle_service_request: stub_handle_service_request,
            control_snapshots: stub_json,
        };
        let mut vtable = test_vtable();
        vtable.control_vtable = &control;
        let err = match validate_plugin_vtable(&vtable) {
            Ok(_) => panic!("control vtable size mismatch should fail"),
            Err(err) => err,
        };
        assert!(err.contains("control vtable size mismatch"), "{err}");
    }

    unsafe extern "C" fn stub_process_control(_: *mut c_void, _: *mut FfiPluginControlContext) {}

    unsafe extern "C" fn stub_handle_service_request(
        _: *mut c_void,
        _: FfiSlice<u8>,
        _: augur_plugin_api::FfiExecutionContext,
        _: *mut *const u8,
        _: *mut usize,
    ) {
    }
}
