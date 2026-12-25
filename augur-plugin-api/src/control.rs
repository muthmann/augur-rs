use std::{collections::BTreeMap, ffi::c_void};

use serde::{Deserialize, Serialize};

use crate::{ExecutionContext, FfiExecutionContext, FfiSlice, Plugin, RoiV1};

pub type ControlEmitFn = unsafe extern "C" fn(*mut c_void, FfiSlice<u8>);
pub type ControlEmitBinaryFn = unsafe extern "C" fn(*mut c_void, FfiSlice<u8>, FfiSlice<u8>);

/// Frame-independent control invocation. `inbox_json` and every callback
/// context are borrowed for this call only and must not be retained.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FfiPluginControlContext {
    pub ctx: *mut c_void,
    pub inbox_json: FfiSlice<u8>,
    pub execution: FfiExecutionContext,
    pub emit_service_request: ControlEmitFn,
    pub emit_service_request_binary: ControlEmitBinaryFn,
    pub emit_host_command: ControlEmitFn,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PluginControlVTable {
    pub vtable_size: usize,
    pub process_control: unsafe extern "C" fn(*mut c_void, *mut FfiPluginControlContext),
    pub handle_service_request: unsafe extern "C" fn(
        *mut c_void,
        FfiSlice<u8>,
        FfiSlice<u8>,
        FfiExecutionContext,
        *mut *const u8,
        *mut usize,
    ),
    pub control_snapshots: unsafe extern "C" fn(*const c_void, *mut *const u8, *mut usize),
}

// SAFETY: Every pointer in `PluginControlVTable` is a stateless extern "C" fn item.
unsafe impl Sync for PluginControlVTable {}

/// Safe, call-scoped wrapper for the frame-independent plugin service plane.
pub struct PluginControlContext<'a> {
    raw: &'a mut FfiPluginControlContext,
    inbox: PluginControlInbox,
}

impl<'a> PluginControlContext<'a> {
    pub fn new(raw: &'a mut FfiPluginControlContext) -> Self {
        let inbox =
            serde_json::from_slice(unsafe { raw.inbox_json.as_slice() }).unwrap_or_default();
        Self { raw, inbox }
    }

    pub fn execution(&self) -> ExecutionContext {
        ExecutionContext::from_ffi(&self.raw.execution)
    }

    pub fn inbox(&self) -> &PluginControlInbox {
        &self.inbox
    }

    pub fn request_service(&mut self, request: &PluginServiceRequest) -> Result<(), String> {
        self.emit(request, self.raw.emit_service_request)
    }

    pub fn request_service_with_binary(
        &mut self,
        request: &PluginServiceRequest,
        binary_payload: &[u8],
    ) -> Result<(), String> {
        let json = serde_json::to_vec(request).map_err(|err| err.to_string())?;
        unsafe {
            (self.raw.emit_service_request_binary)(
                self.raw.ctx,
                FfiSlice::from_slice(&json),
                FfiSlice::from_slice(binary_payload),
            )
        };
        Ok(())
    }

    pub fn request_host(&mut self, request: &HostCommandRequest) -> Result<(), String> {
        self.emit(request, self.raw.emit_host_command)
    }

    fn emit<T: Serialize>(
        &mut self,
        value: &T,
        callback: unsafe extern "C" fn(*mut c_void, FfiSlice<u8>),
    ) -> Result<(), String> {
        let json = serde_json::to_vec(value).map_err(|err| err.to_string())?;
        unsafe { callback(self.raw.ctx, FfiSlice::from_slice(&json)) };
        Ok(())
    }
}

/// Optional extension trait for control-plane plugins that coordinate hardware,
/// peer services, or automated recordings independently of frame processing.
pub trait ControlPlugin: Plugin {
    /// Frame-independent service-plane tick. The live worker invokes this at
    /// a bounded cadence even when no camera frame is available.
    fn process_control(&mut self, _context: &mut PluginControlContext<'_>) {}

    /// Handle one semantic request on the target plugin's worker-owned
    /// instance. The default is fail-closed.
    fn handle_service_request(
        &mut self,
        request: &PluginServiceRequest,
        _execution: &ExecutionContext,
    ) -> PluginServiceReply {
        PluginServiceReply {
            request_id: request.request_id,
            source_plugin_id: request.source_plugin_id.clone(),
            target_plugin_id: request.target_plugin_id.clone(),
            service: request.service.clone(),
            outcome: PluginServiceOutcome::Rejected {
                code: "unsupported_service".into(),
                message: format!("service '{}' is not supported", request.service),
            },
        }
    }

    /// Handle a semantic request with an optional binary payload. Existing
    /// control plugins keep their JSON-only behavior through this default.
    fn handle_service_request_binary(
        &mut self,
        request: &PluginServiceRequest,
        _binary_payload: &[u8],
        execution: &ExecutionContext,
    ) -> PluginServiceReply {
        self.handle_service_request(request, execution)
    }

    /// Small versioned status snapshots available to peer plugins on the
    /// next control tick. Bulk data must use datasets or plugin-owned files.
    fn control_snapshots(&self) -> Vec<PluginControlSnapshot> {
        Vec::new()
    }
}

/// A semantic, target-defined service request routed by the host between
/// worker-owned plugin instances.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginServiceRequest {
    pub request_id: u64,
    #[serde(default)]
    pub source_plugin_id: String,
    pub target_plugin_id: String,
    pub service: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PluginServiceOutcome {
    Accepted {
        #[serde(default)]
        payload: serde_json::Value,
    },
    Rejected {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginServiceReply {
    pub request_id: u64,
    pub source_plugin_id: String,
    pub target_plugin_id: String,
    pub service: String,
    pub outcome: PluginServiceOutcome,
}

/// Small versioned state published by one plugin for peer monitoring.
/// High-rate or bulk sample arrays belong in plugin-owned files/datasets,
/// not in this JSON control plane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginControlSnapshot {
    #[serde(default)]
    pub plugin_id: String,
    pub topic: String,
    pub revision: u64,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum HostCommand {
    StartRecording {
        run_id: String,
        base_path: String,
        /// Absolute recording root; omitted requests use the host output directory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root_dir: Option<String>,
        #[serde(default)]
        metadata: BTreeMap<String, String>,
    },
    StopRecording,
    /// Apply a complete host-camera configuration inside an exclusive session.
    /// The first call preserves the active configuration for a later restore;
    /// subsequent calls from the same plugin update the session without losing
    /// that original state.
    ApplyCameraConfiguration {
        configuration: CameraConfigurationSourceV1,
    },
    /// Restore the host configuration that was active before this plugin's
    /// configuration session began. Only the owning plugin may restore it.
    RestoreCameraConfiguration,
    /// Add pixels to the camera's hardware pixel mask in the host settings.
    /// The host skips pixels that are already masked and stops at the sensor's
    /// mask limit. The user still applies the changed settings to the camera.
    AddToPixelMask {
        /// Sensor coordinates as `(x, y)`.
        pixels: Vec<(u16, u16)>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostCommandRequest {
    pub request_id: u64,
    pub command: HostCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
// Boxing the snapshot would break every plugin that matches on it, and replies
// are far too rare for the size to matter.
#[allow(clippy::large_enum_variant)]
pub enum HostCommandOutcome {
    RecordingStarted {
        actual_raw_path: String,
        started_at: String,
    },
    RecordingFinalized {
        actual_raw_path: String,
        size: u64,
        sha256: String,
        duration_us: u64,
    },
    /// The host stopped the pipeline, but at least one finalization step
    /// failed. The actual path is always reported; size/hash are present when
    /// the file remained readable so callers can retain or quarantine it.
    RecordingPartial {
        actual_raw_path: String,
        size: Option<u64>,
        sha256: Option<String>,
        duration_us: u64,
        reason: String,
    },
    CameraConfigurationApplied {
        snapshot: CameraConfigurationSnapshotV1,
        provenance: CameraConfigurationProvenanceV1,
        readback: SensorBiasReadbackV1,
        readback_age_s: f64,
    },
    CameraConfigurationRestored {
        readback: SensorBiasReadbackV1,
        readback_age_s: f64,
    },
    PixelMaskUpdated {
        added: usize,
        already_masked: usize,
        /// Pixels left out because the sensor's mask is full.
        over_limit: usize,
    },
    Rejected {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostCommandReply {
    pub request_id: u64,
    pub outcome: HostCommandOutcome,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PluginControlInbox {
    #[serde(default)]
    pub service_replies: Vec<PluginServiceReply>,
    #[serde(default)]
    pub host_replies: Vec<HostCommandReply>,
    #[serde(default)]
    pub snapshots: Vec<PluginControlSnapshot>,
}

/// Source for a complete host-owned camera configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum CameraConfigurationSourceV1 {
    /// Preserve and confirm the configuration currently active in the host.
    Current,
    /// Resolve a named host profile at apply time.
    NamedProfile { name: String },
    /// Apply an immutable, versioned snapshot supplied by the plugin.
    Snapshot {
        snapshot: CameraConfigurationSnapshotV1,
    },
}

/// Programmed 8-bit bias code together with the per-unit factory trim default
/// that the configured offset is relative to.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct BiasCodeReadbackV1 {
    pub current: u8,
    pub factory_default: u8,
}

/// Per-bias programmed register codes and factory-trimmed defaults, keyed by
/// camera bias key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SensorBiasReadbackV1 {
    #[serde(default)]
    pub biases: BTreeMap<String, BiasCodeReadbackV1>,
}

/// Versioned host-owned camera/global settings snapshot. It intentionally
/// contains no plugin-local settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CameraConfigurationSnapshotV1 {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_id: Option<String>,
    #[serde(default)]
    pub biases: BTreeMap<String, i32>,
    pub roi: RoiV1,
    #[serde(default)]
    pub masked_pixels: Vec<(u16, u16)>,
    pub digital_filter: CameraDigitalFilterV1,
    #[serde(default)]
    pub external_trigger: CameraExternalTriggerV1,
    /// Values of the settings a camera declares in
    /// `CameraSourceCapabilitiesV1::extra_parameters`. Empty for cameras
    /// without such settings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: crate::CameraParameterValuesV1,
    pub global: CameraGlobalSettingsV1,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct CameraDigitalFilterV1 {
    pub stc_enabled: bool,
    pub stc_threshold_us: u32,
    pub trail_enabled: bool,
    /// Event-rate controller state. `None` means the host did not report it;
    /// scientific consumers must not interpret an older missing field as OFF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erc_enabled: Option<bool>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CameraExternalTriggerV1 {
    pub enabled: bool,
    pub channel: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CameraGlobalSettingsV1 {
    pub nm_per_pixel: f64,
    #[serde(default)]
    pub pixel_scale_calibrated: bool,
    pub sensor_width: u16,
    pub sensor_height: u16,
    pub acq_time_ms: u64,
    pub event_store_budget_mib: u64,
    pub preview_interval_ms: u64,
    pub point_cloud_interval_ms: u64,
    pub disk_writer_buffer_mib: u64,
    #[serde(default)]
    pub record_sensor_telemetry: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CameraConfigurationProvenanceV1 {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_revision: Option<u64>,
    pub sha256: String,
}
