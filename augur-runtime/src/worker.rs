use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use augur_core::{
    analysis::{AnalysisOutput, AnalysisSeverity as CoreSeverity, AnalysisWarning},
    camera::{CameraDriver, OpenedCamera},
    pipeline::PreviewFrame,
};
use augur_plugin_api::{
    ExecutionContext, HostCommandReply, HostViewRegistry, PluginActionRequest, PluginDiscontinuity,
    PluginInput, CTX_SENSOR_MONITORING, CTX_STREAM_METADATA,
};
use serde_json::Value;

use crate::{
    camera_source::{
        open_camera_source_from_manager, PluginCameraDriver, PluginCameraSourceSummary,
    },
    control_plane::{
        tick_control_plane, ControlPlaneState, LivePluginControlStatus, RoutedHostCommandRequest,
    },
    datasets::{
        decode_dataset_snapshot, HostSnapshotCache, LiveHostDatasetSnapshot, LivePluginHostSnapshot,
    },
    event_history::{AnalysisPassContext, EventHistoryMaterializationCache, PluginEventHistory},
    manager::{notify_plugins_of_discontinuity, PluginManager, PluginUiDescriptor},
};

pub(crate) const CONTROL_TICK_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePluginActionOutcome {
    pub plugin_index: usize,
    pub plugin_name: String,
    pub request_id: u64,
    pub action_id: String,
    pub result: Result<(), String>,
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

/// Frame-independent worker state sent to the GUI. Host requests are
/// intentionally not executed in `augur-runtime`; the GUI remains the
/// capability arbiter and returns replies through `submit_host_reply`.
#[derive(Debug, Clone)]
pub struct LiveControlResult {
    pub epoch: u64,
    pub execution: ExecutionContext,
    pub ui_descriptors: Vec<PluginUiDescriptor>,
    pub plugins: Vec<LivePluginControlStatus>,
    pub camera_sources: Vec<PluginCameraSourceSummary>,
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
pub(crate) struct WorkerInbox {
    pub(crate) commands: VecDeque<LiveAnalysisCommand>,
    pub(crate) pending_frame: Option<Box<LiveAnalysisJob>>,
    pub(crate) replaced_frames: u64,
    pub(crate) clear_epoch: u64,
    pub(crate) closed: bool,
}

#[derive(Default)]
pub(crate) struct SharedWorkerInbox {
    pub(crate) state: Mutex<WorkerInbox>,
    pub(crate) ready: Condvar,
}

impl SharedWorkerInbox {
    pub(crate) fn send(&self, command: LiveAnalysisCommand) -> bool {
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

    pub(crate) fn recv_timeout(&self, timeout: Duration) -> Option<LiveAnalysisCommand> {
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

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        state.closed = true;
        state.commands.clear();
        state.pending_frame = None;
        self.ready.notify_all();
    }
}

pub(crate) struct SnapshotState<T> {
    pub(crate) value: Option<T>,
    pub(crate) closed: bool,
    pub(crate) replaced: u64,
}

pub(crate) struct SnapshotMailbox<T> {
    pub(crate) state: Mutex<SnapshotState<T>>,
    pub(crate) ready: Condvar,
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
    pub(crate) fn publish(&self, mut value: T, merge: impl FnOnce(T, &mut T)) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(previous) = state.value.take() {
            merge(previous, &mut value);
            state.replaced += 1;
        }
        state.value = Some(value);
        self.ready.notify_one();
    }

    pub(crate) fn try_recv(&self) -> Result<T, mpsc::TryRecvError> {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        state.value.take().ok_or(if state.closed {
            mpsc::TryRecvError::Disconnected
        } else {
            mpsc::TryRecvError::Empty
        })
    }

    pub(crate) fn close(&self) {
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
    pub(crate) mailbox: Arc<SnapshotMailbox<LiveAnalysisResult>>,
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
pub(crate) struct WorkerNotifications {
    pub(crate) repaint: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl WorkerNotifications {
    pub(crate) fn notify(&self) {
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

    #[cfg(test)]
    pub(crate) fn from_inbox_for_test(inbox: Arc<SharedWorkerInbox>, join: JoinHandle<()>) -> Self {
        Self {
            inbox,
            results: Arc::new(SnapshotMailbox::default()),
            control_results: Arc::new(SnapshotMailbox::default()),
            notifications: Arc::new(WorkerNotifications::default()),
            stop: Arc::new(AtomicBool::new(false)),
            join: Some(join),
        }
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
        let _ = self.inbox.send(LiveAnalysisCommand::ReloadPlugin {
            epoch,
            index,
            enabled_after_reload: None,
            result: None,
        });
    }

    /// Reload after an update, restoring enablement and acknowledging the
    /// actual worker outcome without blocking the caller.
    pub fn reload_plugin_with_result(
        &self,
        index: usize,
        enabled_after_reload: bool,
        epoch: u64,
        result: mpsc::Sender<Result<(), String>>,
    ) {
        let command = LiveAnalysisCommand::ReloadPlugin {
            epoch,
            index,
            enabled_after_reload: Some(enabled_after_reload),
            result: Some(result.clone()),
        };
        if !self.inbox.send(command) {
            let _ = result.send(Err(
                "the analysis worker is stopped, so the updated plugin was not reloaded".into(),
            ));
        }
    }

    /// Best-effort recovery after a failed file replacement. Errors retain the
    /// ordinary control-warning path because the update itself already failed.
    pub fn reload_plugin_restoring_enabled(
        &self,
        index: usize,
        enabled_after_reload: bool,
        epoch: u64,
    ) {
        let _ = self.inbox.send(LiveAnalysisCommand::ReloadPlugin {
            epoch,
            index,
            enabled_after_reload: Some(enabled_after_reload),
            result: None,
        });
    }

    pub fn unload_plugin(&self, index: usize, epoch: u64) {
        let _ = self.inbox.send(LiveAnalysisCommand::UnloadPlugin {
            epoch,
            index,
            result: None,
        });
    }

    /// Unload for an update and explicitly report success or failure. Sending
    /// the command is not itself confirmation that the library was released.
    pub fn unload_plugin_with_result(
        &self,
        index: usize,
        epoch: u64,
        result: mpsc::Sender<Result<(), String>>,
    ) {
        let command = LiveAnalysisCommand::UnloadPlugin {
            epoch,
            index,
            result: Some(result.clone()),
        };
        if !self.inbox.send(command) {
            let _ = result.send(Err(
                "the analysis worker is stopped, so the plugin was not unloaded".into(),
            ));
        }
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

    pub fn make_camera_driver(&self, summary: &PluginCameraSourceSummary) -> Box<dyn CameraDriver> {
        Box::new(PluginCameraDriver::worker(summary, Arc::clone(&self.inbox)))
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
    pub(crate) fn coalesce_with(&mut self, next: LiveAnalysisJob) {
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
    pub(crate) fn apply_persistent_changes(
        &mut self,
        persistent_data: &mut HashMap<String, Vec<u8>>,
    ) {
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

pub(crate) enum LiveAnalysisCommand {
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
        enabled_after_reload: Option<bool>,
        result: Option<mpsc::Sender<Result<(), String>>>,
    },
    UnloadPlugin {
        epoch: u64,
        index: usize,
        result: Option<mpsc::Sender<Result<(), String>>>,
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
    OpenCameraSource {
        plugin_index: usize,
        expected_source_generation: u64,
        expected_plugin_id: Option<String>,
        expected_driver_id: String,
        device_id: Option<String>,
        reply_tx: mpsc::SyncSender<augur_core::Result<OpenedCamera>>,
    },
    Stop,
}

pub(crate) fn run_live_analysis_worker(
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

pub(crate) fn run_live_analysis_loop(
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
pub(crate) struct WorkerState {
    pub(crate) manager: PluginManager,
    pub(crate) event_store: PluginEventHistory,
    pub(crate) persistent_data: HashMap<String, Vec<u8>>,
    pub(crate) host_snapshot_cache: HostSnapshotCache,
    pub(crate) host_snapshot_sequence: u64,
    pub(crate) active_epoch: u64,
    pub(crate) control: ControlPlaneState,
    pub(crate) load_warning: Option<String>,
    pub(crate) pending_control_warnings: Vec<String>,
    pub(crate) pending_action_outcomes: Vec<LivePluginActionOutcome>,
    pub(crate) last_control_display: Option<ControlDisplayState>,
}

pub(crate) enum WorkerStep {
    Handled,
    Stop,
    Analyze(Box<LiveAnalysisJob>),
}

#[derive(PartialEq)]
pub(crate) struct ControlDisplayState {
    pub(crate) epoch: u64,
    pub(crate) execution: ExecutionContext,
    pub(crate) ui_descriptors: Vec<PluginUiDescriptor>,
    pub(crate) plugins: Vec<LivePluginControlStatus>,
    pub(crate) camera_sources: Vec<PluginCameraSourceSummary>,
    pub(crate) host_snapshots: Vec<HostDisplayState>,
    pub(crate) event_store_usage_bytes: usize,
    pub(crate) event_store_frame_count: usize,
}

#[derive(PartialEq)]
pub(crate) struct HostDisplayState {
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) registry: Option<HostViewRegistry>,
    pub(crate) datasets: Vec<DatasetDisplayState>,
    pub(crate) warning: Option<String>,
}

#[derive(PartialEq)]
pub(crate) struct DatasetDisplayState {
    pub(crate) id: String,
    pub(crate) generation: u64,
    pub(crate) status: Option<Result<(), String>>,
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
    pub(crate) fn new(plugins_dir: PathBuf, memory_budget_bytes: usize) -> Self {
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

    pub(crate) fn publish_control(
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
            camera_sources: result.camera_sources.clone(),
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
    pub(crate) fn handle_command(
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
            LiveAnalysisCommand::OpenCameraSource {
                plugin_index,
                expected_source_generation,
                expected_plugin_id,
                expected_driver_id,
                device_id,
                reply_tx,
            } => {
                let opened = open_camera_source_from_manager(
                    &mut self.manager,
                    plugin_index,
                    expected_source_generation,
                    expected_plugin_id.as_deref(),
                    &expected_driver_id,
                    device_id.as_deref(),
                );
                let _ = reply_tx.send(opened);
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
            LiveAnalysisCommand::ReloadPlugin {
                epoch,
                index,
                enabled_after_reload,
                result,
            } => {
                self.active_epoch = self.active_epoch.max(epoch);
                let outcome = match enabled_after_reload {
                    Some(enabled) => self.manager.reload_plugin_with_enabled(index, enabled),
                    None => self.manager.reload_plugin(index),
                };
                if result.is_none() {
                    if let Err(err) = &outcome {
                        self.pending_control_warnings.push(err.clone());
                    }
                }
                self.host_snapshot_cache.clear();
                self.event_store.clear();
                self.control.reset_requests();
                self.publish_control(control_results, notifications);
                if let Some(result) = result {
                    let _ = result.send(outcome);
                }
                *last_control_tick = Instant::now();
                handled
            }
            LiveAnalysisCommand::UnloadPlugin {
                epoch,
                index,
                result,
            } => {
                self.active_epoch = self.active_epoch.max(epoch);
                let outcome = self.manager.unload_plugin(index);
                if result.is_none() {
                    if let Err(err) = &outcome {
                        self.pending_control_warnings.push(err.clone());
                    }
                }
                self.host_snapshot_cache.clear();
                self.event_store.clear();
                self.control.reset_requests();
                self.publish_control(control_results, notifications);
                if let Some(result) = result {
                    let _ = result.send(outcome);
                }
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

pub(crate) fn merge_control_results(
    mut previous: LiveControlResult,
    latest: &mut LiveControlResult,
) {
    // `camera_sources` is a complete current snapshot, not a reliable event
    // queue: the latest value replaces the previous one, including when empty.
    previous.host_requests.append(&mut latest.host_requests);
    latest.host_requests = previous.host_requests;
    previous.action_outcomes.append(&mut latest.action_outcomes);
    latest.action_outcomes = previous.action_outcomes;
    previous.warnings.append(&mut latest.warnings);
    latest.warnings = previous.warnings;
}

pub(crate) fn process_live_analysis_job(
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
        job.frame.compact_events_snapshot()
    } else {
        Some(Vec::new())
    };
    let image_is_empty = job.frame.on_count == 0 && job.frame.off_count == 0;

    if raw_events.is_some() || image_is_empty {
        let history_cache = EventHistoryMaterializationCache::default();
        let pass = AnalysisPassContext {
            event_store,
            history_cache: &history_cache,
            execution: &job.execution,
        };
        manager.execute_pass(
            &job.frame,
            &raw_events.unwrap_or_default(),
            &pass,
            &mut output,
            &mut context_data,
            persistent_data,
        );
    } else {
        // To a plugin, no events would mean that nothing happened.
        output.warnings.push(AnalysisWarning {
            source: "plugin-runtime".into(),
            severity: CoreSeverity::Warning,
            message: "This image was not analyzed: its events were not kept.".into(),
        });
    }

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

pub(crate) fn collect_live_host_snapshots(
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

pub(crate) fn collect_sequenced_live_host_snapshots(
    manager: &PluginManager,
    cache: &mut HostSnapshotCache,
    sequence: &mut u64,
) -> (u64, Vec<LivePluginHostSnapshot>) {
    *sequence = sequence.wrapping_add(1).max(1);
    (*sequence, collect_live_host_snapshots(manager, cache))
}
