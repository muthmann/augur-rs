use std::{
    collections::{hash_map::DefaultHasher, HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
};

use augur_plugin_api::{
    ExecutionContext, HostCommand, HostCommandReply, HostCommandRequest, PluginControlInbox,
    PluginControlSnapshot, PluginServiceOutcome, PluginServiceReply, PluginServiceRequest,
    StatusEntry,
};

use crate::{
    datasets::HostSnapshotCache,
    loader::{DynPlugin, EmittedServiceRequest},
    manager::{ManagedPlugin, PluginManager},
    worker::{collect_sequenced_live_host_snapshots, LiveControlResult},
};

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

/// Upper bound on retained request/reply dedupe entries, per map. Reached only
/// by a plugin issuing requests continuously for hours; eviction is
/// oldest-first, so a replayed *recent* request is still deduped.
pub(crate) const MAX_RETAINED_CONTROL_REQUESTS: usize = 1024;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ServiceCacheKey {
    pub(crate) request: PluginServiceRequest,
    pub(crate) binary_len: usize,
    pub(crate) binary_hash: u64,
}

impl ServiceCacheKey {
    pub(crate) fn new(request: &PluginServiceRequest, binary_payload: &[u8]) -> Self {
        let mut hasher = DefaultHasher::new();
        binary_payload.hash(&mut hasher);
        Self {
            request: request.clone(),
            binary_len: binary_payload.len(),
            binary_hash: hasher.finish(),
        }
    }
}

#[derive(Default)]
pub(crate) struct ControlPlaneState {
    pub(crate) execution: ExecutionContext,
    pub(crate) service_replies: HashMap<String, Vec<PluginServiceReply>>,
    pub(crate) host_replies: HashMap<String, Vec<HostCommandReply>>,
    pub(crate) service_cache: HashMap<(String, u64), (ServiceCacheKey, PluginServiceReply)>,
    pub(crate) host_requests:
        HashMap<(String, u64), (HostCommandRequest, Option<HostCommandReply>)>,
    /// Insertion order for `service_cache` / `host_requests`, used to evict
    /// oldest-first once `MAX_RETAINED_CONTROL_REQUESTS` is exceeded.
    pub(crate) service_cache_order: VecDeque<(String, u64)>,
    pub(crate) host_requests_order: VecDeque<(String, u64)>,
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
    pub(crate) fn reset_requests(&mut self) {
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
    pub(crate) fn forget_answered_requests(&mut self) {
        self.service_cache.clear();
        self.service_cache_order.clear();
        self.host_requests.retain(|_, (_, reply)| reply.is_none());
        self.host_requests_order
            .retain(|key| self.host_requests.contains_key(key));
    }

    pub(crate) fn cache_service_reply(
        &mut self,
        key: (String, u64),
        request: ServiceCacheKey,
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

    pub(crate) fn record_host_request(&mut self, key: (String, u64), request: HostCommandRequest) {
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
    pub(crate) fn resolve_host_request(&mut self, plugin_id: String, reply: HostCommandReply) {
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
    pub(crate) fn prune_inboxes(&mut self, manager: &PluginManager) {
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

pub(crate) fn host_command_verb(command: &HostCommand) -> &'static str {
    match command {
        HostCommand::StartRecording { .. } => "start_recording",
        HostCommand::StopRecording => "stop_recording",
        HostCommand::ApplyCameraConfiguration { .. } => "apply_camera_configuration",
        HostCommand::RestoreCameraConfiguration => "restore_camera_configuration",
        HostCommand::AddToPixelMask { .. } => "add_to_pixel_mask",
    }
}

pub(crate) fn rejected_service_reply(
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

pub(crate) fn collect_control_snapshots(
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

pub(crate) fn tick_control_plane(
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
                for emitted in &mut emissions.service_requests {
                    emitted.request.source_plugin_id = plugin_id.clone();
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

    for EmittedServiceRequest {
        request,
        binary_payload,
    } in service_requests
    {
        let binary_payload = binary_payload.as_deref().unwrap_or(&[]);
        let fingerprint = ServiceCacheKey::new(&request, binary_payload);
        let key = (request.source_plugin_id.clone(), request.request_id);
        let reply = if let Some((previous, reply)) = state.service_cache.get(&key) {
            if previous == &fingerprint {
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
                    .handle_service_request(&request, binary_payload, &state.execution)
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
            // The dedupe key retains only a length/hash fingerprint. Bulk binary
            // payloads are dropped after this routing pass instead of accumulating.
            state.cache_service_reply(key, fingerprint, reply.clone());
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
    let camera_sources = manager.camera_source_summaries(&mut warnings);

    let (host_snapshot_sequence, host_snapshots) =
        collect_sequenced_live_host_snapshots(manager, host_snapshot_cache, host_snapshot_sequence);
    LiveControlResult {
        epoch: 0,
        execution: state.execution.clone(),
        ui_descriptors,
        plugins,
        camera_sources,
        host_snapshot_sequence,
        host_snapshots,
        host_requests: routed_host_requests,
        action_outcomes: Vec::new(),
        warnings,
        event_store_usage_bytes: 0,
        event_store_frame_count: 0,
    }
}
