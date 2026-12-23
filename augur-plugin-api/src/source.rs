use std::ffi::c_void;

use serde::{Deserialize, Serialize};

use crate::{
    CameraConfigurationSnapshotV1, FfiCdEvent, FfiExternalTriggerEvent, FfiSlice, FfiString,
    Plugin, SensorMonitoringV1,
};

/// Driver-level identity for a camera source plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSourceDescriptorV1 {
    pub driver_id: String,
    pub display_name: String,
    pub is_virtual: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSourceDeviceInfoV1 {
    pub vendor: String,
    pub model: String,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub compatible: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiasParameterSpecV1 {
    pub key: String,
    pub label: String,
    pub description: String,
    pub min: i32,
    pub max: i32,
    pub default_offset: i32,
    pub monitored_quantity: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalFilterCapabilitiesV1 {
    pub supports_stc: bool,
    pub supports_trail: bool,
    pub stc_and_trail_mutually_exclusive: bool,
    pub stc_threshold_min_us: u32,
    pub stc_threshold_max_us: u32,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerChannelSpecV1 {
    pub channel: u8,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelMaskCapabilitiesV1 {
    pub supported: bool,
    pub max_slots: Option<usize>,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorMonitoringCapabilitiesV1 {
    pub pixel_dead_time: bool,
    pub illumination: bool,
    pub temperature: bool,
    pub bias_codes: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraParameterSchemaV1 {
    pub biases_summary: String,
    pub biases: Vec<BiasParameterSpecV1>,
    pub digital_filters: DigitalFilterCapabilitiesV1,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraSourceCapabilitiesV1 {
    pub width: u16,
    pub height: u16,
    pub default_pixel_pitch_nm: Option<f64>,
    pub supports_roi: bool,
    pub pixel_mask: PixelMaskCapabilitiesV1,
    pub trigger_channels: Vec<TriggerChannelSpecV1>,
    pub triggers_changeable_while_streaming: bool,
    pub monitoring: SensorMonitoringCapabilitiesV1,
    pub parameters: CameraParameterSchemaV1,
}

impl Default for CameraSourceCapabilitiesV1 {
    fn default() -> Self {
        Self::generic_unknown(1280, 720)
    }
}

impl CameraSourceCapabilitiesV1 {
    /// Capabilities for a source whose optional hardware features are unknown.
    pub fn generic_unknown(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            default_pixel_pitch_nm: None,
            supports_roi: false,
            pixel_mask: PixelMaskCapabilitiesV1::default(),
            trigger_channels: Vec::new(),
            triggers_changeable_while_streaming: false,
            monitoring: SensorMonitoringCapabilitiesV1::default(),
            parameters: CameraParameterSchemaV1::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CameraSourceDeviceV1 {
    pub device_id: String,
    pub display_name: Option<String>,
    pub info: CameraSourceDeviceInfoV1,
    pub capabilities: Option<CameraSourceCapabilitiesV1>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitoringSelectionV1 {
    pub pixel_dead_time: bool,
    pub illumination: bool,
    pub temperature: bool,
    pub biases: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiBatchReadStatus {
    Ready = 0,
    Timeout = 1,
    Eof = 2,
    Error = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchReadStatus {
    Ready,
    Timeout,
    Eof,
}

pub type SourceEmitEventsFn =
    unsafe extern "C" fn(*mut c_void, FfiSlice<FfiCdEvent>, FfiSlice<FfiExternalTriggerEvent>);

/// Borrowed host callback used by a source session to emit one event batch.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FfiEventBatchSink {
    pub ctx: *mut c_void,
    pub emit_events: SourceEmitEventsFn,
}

/// Safe call-scoped wrapper around [`FfiEventBatchSink`].
pub struct EventBatchSink<'a> {
    raw: &'a mut FfiEventBatchSink,
}

impl<'a> EventBatchSink<'a> {
    pub fn new(raw: &'a mut FfiEventBatchSink) -> Self {
        Self { raw }
    }

    pub fn emit(&mut self, cd_events: &[FfiCdEvent], trigger_events: &[FfiExternalTriggerEvent]) {
        unsafe {
            (self.raw.emit_events)(
                self.raw.ctx,
                FfiSlice::from_slice(cd_events),
                FfiSlice::from_slice(trigger_events),
            )
        };
    }

    pub fn emit_cd(&mut self, cd_events: &[FfiCdEvent]) {
        self.emit(cd_events, &[]);
    }

    pub fn emit_triggers(&mut self, trigger_events: &[FfiExternalTriggerEvent]) {
        self.emit(&[], trigger_events);
    }
}

/// Optional camera-source extension vtable.
///
/// JSON output buffers remain owned by the plugin and valid until its next FFI
/// call. `read_monitoring` returns JSON `SensorMonitoringV1` on success and a
/// UTF-8 error message on failure. The other boolean-returning session methods
/// similarly return UTF-8 error bytes on failure.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PluginSourceVTable {
    pub vtable_size: usize,
    pub descriptor: unsafe extern "C" fn(*const c_void, *mut *const u8, *mut usize),
    pub capabilities: unsafe extern "C" fn(*const c_void, *mut *const u8, *mut usize),
    pub list_devices: unsafe extern "C" fn(*const c_void, *mut *const u8, *mut usize),
    pub open_session:
        unsafe extern "C" fn(*mut c_void, FfiString, *mut *const u8, *mut usize) -> *mut c_void,
    pub destroy_session: unsafe extern "C" fn(*mut c_void),
    pub start_session: unsafe extern "C" fn(*mut c_void, *mut *const u8, *mut usize) -> bool,
    pub stop_session: unsafe extern "C" fn(*mut c_void, *mut *const u8, *mut usize) -> bool,
    pub configure_session:
        unsafe extern "C" fn(*mut c_void, FfiSlice<u8>, *mut *const u8, *mut usize) -> bool,
    pub read_batch: unsafe extern "C" fn(
        *mut c_void,
        u32,
        *mut FfiEventBatchSink,
        *mut *const u8,
        *mut usize,
    ) -> FfiBatchReadStatus,
    pub read_monitoring:
        unsafe extern "C" fn(*mut c_void, FfiSlice<u8>, *mut *const u8, *mut usize) -> bool,
}

// SAFETY: `PluginSourceVTable` contains stateless function pointers and a size.
unsafe impl Sync for PluginSourceVTable {}

/// Optional extension for plugins that provide camera event streams.
pub trait CameraSourcePlugin: Plugin {
    fn source_descriptor(&self) -> CameraSourceDescriptorV1;
    fn source_capabilities(&self) -> CameraSourceCapabilitiesV1;
    fn list_devices(&self) -> Vec<CameraSourceDeviceV1>;
    fn open_source(&mut self, device_id: &str) -> Result<Box<dyn CameraSourceSession>, String>;
}

/// A self-contained opened camera-source session.
///
/// The host may move the session from the opening thread to its owning camera
/// pipeline thread before calling any session method. Calls are serialized
/// through exclusive access, so sessions do not need to be `Sync`.
pub trait CameraSourceSession: Send {
    fn start(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn configure(&mut self, _config: &CameraConfigurationSnapshotV1) -> Result<(), String> {
        Ok(())
    }

    fn read_batch(
        &mut self,
        timeout_ms: u32,
        sink: &mut EventBatchSink<'_>,
    ) -> Result<BatchReadStatus, String>;

    fn read_monitoring(
        &mut self,
        _selection: MonitoringSelectionV1,
    ) -> Result<SensorMonitoringV1, String> {
        Ok(SensorMonitoringV1::default())
    }
}
