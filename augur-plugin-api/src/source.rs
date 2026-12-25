use std::{collections::BTreeMap, ffi::c_void};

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

/// How an opened camera session delivers its data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraStreamFormatV1 {
    /// Decoded events through [`CameraSourceSession::read_batch`]. Recorded as
    /// `.es` or `.dat`, which cannot store external trigger edges.
    #[default]
    Decoded,
    /// Prophesee EVT 3.0 bytes exactly as sent by the camera, through
    /// [`CameraSourceSession::read_packet`]. The host records them unchanged
    /// as `.raw` and decodes a copy for the preview, as for the built-in EVK4.
    Evt3,
}

/// Value of a camera setting declared by [`CameraParameterSpecV1`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CameraParameterValueV1 {
    Switch(bool),
    Integer(i64),
    Choice(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraParameterOptionV1 {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CameraParameterKindV1 {
    Switch {
        default: bool,
    },
    Integer {
        min: i64,
        max: i64,
        default: i64,
        /// Physical unit, only when the vendor documents one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
    },
    Choice {
        options: Vec<CameraParameterOptionV1>,
        default: String,
    },
}

/// One camera setting without a dedicated field in
/// [`CameraConfigurationSnapshotV1`], such as an exposure time, a readout
/// rate, or an event-rate limit. The host draws the control, stores the value
/// in profiles and sidecars, and passes it back in
/// `CameraConfigurationSnapshotV1::parameters` under `key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraParameterSpecV1 {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub kind: CameraParameterKindV1,
}

impl CameraParameterSpecV1 {
    pub fn default_value(&self) -> CameraParameterValueV1 {
        match &self.kind {
            CameraParameterKindV1::Switch { default } => CameraParameterValueV1::Switch(*default),
            CameraParameterKindV1::Integer { default, .. } => {
                CameraParameterValueV1::Integer(*default)
            }
            CameraParameterKindV1::Choice { default, .. } => {
                CameraParameterValueV1::Choice(default.clone())
            }
        }
    }
}

/// Values of the settings declared by [`CameraParameterSpecV1`], by key.
pub type CameraParameterValuesV1 = BTreeMap<String, CameraParameterValueV1>;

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
    #[serde(default)]
    pub stream_format: CameraStreamFormatV1,
    /// Settings beyond biases, ROI, pixel mask, digital filters, and triggers.
    #[serde(default)]
    pub extra_parameters: Vec<CameraParameterSpecV1>,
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
            stream_format: CameraStreamFormatV1::default(),
            extra_parameters: Vec::new(),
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

/// Outcome of [`CameraSourceSession::read_packet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketReadStatus {
    /// This many bytes were written to the start of the host buffer.
    Ready(usize),
    Timeout,
    Eof,
}

/// Data a driver knows it lost before the host could read it.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceLoss {
    /// Transport packets lost since the session was opened. Never decreases.
    pub dropped_packets: u64,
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
    /// Fills a host buffer: session, timeout in ms, buffer, capacity, bytes
    /// written, error bytes, error length.
    pub read_packet: unsafe extern "C" fn(
        *mut c_void,
        u32,
        *mut u8,
        usize,
        *mut usize,
        *mut *const u8,
        *mut usize,
    ) -> FfiBatchReadStatus,
    /// Writes the loss counters. Returns `false` if the driver keeps none.
    pub read_loss: unsafe extern "C" fn(*mut c_void, *mut SourceLoss) -> bool,
}

// SAFETY: `PluginSourceVTable` contains stateless function pointers and a size.
unsafe impl Sync for PluginSourceVTable {}

/// Optional extension for plugins that provide camera event streams.
///
/// One plugin may serve several camera models: capabilities reported by a
/// device in [`Self::list_devices`] take precedence over
/// [`Self::source_capabilities`].
pub trait CameraSourcePlugin: Plugin {
    fn source_descriptor(&self) -> CameraSourceDescriptorV1;
    fn source_capabilities(&self) -> CameraSourceCapabilitiesV1;

    /// Cameras connected right now.
    ///
    /// The host calls this many times per second, also while a camera streams,
    /// so that a camera appears as soon as it is plugged in. It must return a
    /// cached list at once and never open or claim a device. `device_id`
    /// should stay the same when a camera is plugged in again, so prefer the
    /// serial number to a bus address.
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

    /// Delivers decoded events. Required for [`CameraStreamFormatV1::Decoded`];
    /// the host never calls it for a raw stream.
    fn read_batch(
        &mut self,
        _timeout_ms: u32,
        _sink: &mut EventBatchSink<'_>,
    ) -> Result<BatchReadStatus, String> {
        Err("this camera source does not deliver decoded events".into())
    }

    /// Writes unmodified camera bytes to the start of `buffer`. Required for
    /// every raw [`CameraStreamFormatV1`]; the host never calls it for a
    /// decoded stream.
    ///
    /// - Write whole data words, for EVT 3.0 an even number of bytes. Keep what
    ///   does not fit and return it on the next call.
    /// - Return within roughly `timeout_ms`. Other calls to this session wait
    ///   until the read returns.
    /// - When a recording ends, shortly before or after [`Self::stop`], the host
    ///   reads with a timeout of 0 to fetch data that already arrived. Return
    ///   [`PacketReadStatus::Timeout`] once nothing is left.
    fn read_packet(
        &mut self,
        _timeout_ms: u32,
        _buffer: &mut [u8],
    ) -> Result<PacketReadStatus, String> {
        Err("this camera source does not deliver raw packets".into())
    }

    /// Loss counted by the driver, or `None` if it cannot tell. The host shows
    /// the count and writes it to the recording's sidecar, so report `None`
    /// rather than zero when losses would go unnoticed.
    fn loss(&mut self) -> Option<SourceLoss> {
        None
    }

    fn read_monitoring(
        &mut self,
        _selection: MonitoringSelectionV1,
    ) -> Result<SensorMonitoringV1, String> {
        Ok(SensorMonitoringV1::default())
    }
}
