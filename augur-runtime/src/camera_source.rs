use std::{
    ffi::c_void,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};

use augur_core::{
    camera::{
        BiasReadback, CameraCapabilities, CameraDescriptor, CameraDriver, CameraParameterSchema,
        CameraStream, DeviceInfo, DigitalFilterCapabilities, OpenedCamera, PixelMaskCapabilities,
        SensorGeometry, SensorMonitoring, SensorMonitoringCapabilities, SensorMonitoringSelection,
        TriggerChannelSpec,
    },
    config::CameraConfig,
    pipeline::EventBatchReader,
    CameraError, Result,
};
use augur_event_types::EventBatch;
use augur_plugin_api::{
    CameraConfigurationSnapshotV1, CameraDigitalFilterV1, CameraExternalTriggerV1,
    CameraGlobalSettingsV1, CameraSourceCapabilitiesV1, CameraSourceDescriptorV1,
    CameraSourceDeviceV1, FfiBatchReadStatus, FfiCdEvent, FfiEventBatchSink,
    FfiExternalTriggerEvent, FfiSlice, MonitoringSelectionV1, PluginSourceVTable, RoiV1,
    SensorMonitoringV1,
};
use libloading::Library;

use crate::{
    loader::bytes_from_out_ptr,
    manager::PluginManager,
    worker::{LiveAnalysisCommand, SharedWorkerInbox},
};

pub(crate) fn capabilities_from_api(caps: &CameraSourceCapabilitiesV1) -> CameraCapabilities {
    CameraCapabilities {
        geometry: SensorGeometry::new(caps.width, caps.height),
        default_pixel_pitch_nm: caps.default_pixel_pitch_nm,
        supports_roi: caps.supports_roi,
        pixel_mask: PixelMaskCapabilities {
            supported: caps.pixel_mask.supported,
            max_slots: caps.pixel_mask.max_slots,
            label: caps.pixel_mask.label.clone(),
            description: caps.pixel_mask.description.clone(),
        },
        trigger_channels: caps
            .trigger_channels
            .iter()
            .map(|channel| TriggerChannelSpec {
                channel: channel.channel,
                label: channel.label.clone(),
                description: channel.description.clone(),
            })
            .collect(),
        triggers_changeable_while_streaming: caps.triggers_changeable_while_streaming,
        monitoring: SensorMonitoringCapabilities {
            pixel_dead_time: caps.monitoring.pixel_dead_time,
            illumination: caps.monitoring.illumination,
            temperature: caps.monitoring.temperature,
            bias_codes: caps.monitoring.bias_codes,
        },
        parameters: CameraParameterSchema {
            biases_summary: caps.parameters.biases_summary.clone(),
            biases: caps
                .parameters
                .biases
                .iter()
                .map(|bias| augur_core::camera::BiasParameterSpec {
                    key: bias.key.clone(),
                    label: bias.label.clone(),
                    description: bias.description.clone(),
                    min: bias.min,
                    max: bias.max,
                    default_offset: bias.default_offset,
                    monitored_quantity: bias.monitored_quantity.clone(),
                })
                .collect(),
            digital_filters: DigitalFilterCapabilities {
                supports_stc: caps.parameters.digital_filters.supports_stc,
                supports_trail: caps.parameters.digital_filters.supports_trail,
                stc_and_trail_mutually_exclusive: caps
                    .parameters
                    .digital_filters
                    .stc_and_trail_mutually_exclusive,
                stc_threshold_min_us: caps.parameters.digital_filters.stc_threshold_min_us,
                stc_threshold_max_us: caps.parameters.digital_filters.stc_threshold_max_us,
                summary: caps.parameters.digital_filters.summary.clone(),
            },
        },
    }
}

pub(crate) fn device_from_api(
    driver_id: &str,
    display_name: &str,
    default_caps: &CameraCapabilities,
    dev: &CameraSourceDeviceV1,
) -> CameraDescriptor {
    CameraDescriptor {
        driver_id: driver_id.to_owned(),
        display_name: dev
            .display_name
            .clone()
            .unwrap_or_else(|| display_name.to_owned()),
        device_id: dev.device_id.clone(),
        info: DeviceInfo {
            vendor: dev.info.vendor.clone(),
            model: dev.info.model.clone(),
            serial: dev.info.serial.clone(),
            firmware: dev.info.firmware.clone(),
            compatible: dev.info.compatible.clone(),
        },
        capabilities: dev
            .capabilities
            .as_ref()
            .map(capabilities_from_api)
            .unwrap_or_else(|| default_caps.clone()),
    }
}

pub(crate) fn config_to_api(config: &CameraConfig) -> CameraConfigurationSnapshotV1 {
    CameraConfigurationSnapshotV1 {
        schema_version: 1,
        driver_id: None,
        biases: config.biases.entries(),
        roi: RoiV1 {
            x: config.roi.x,
            y: config.roi.y,
            width: config.roi.width,
            height: config.roi.height,
        },
        masked_pixels: config.pixel_mask.masked_pixels.clone(),
        digital_filter: CameraDigitalFilterV1 {
            stc_enabled: config.digital_filter.stc_enabled,
            stc_threshold_us: config.digital_filter.stc_threshold_us,
            trail_enabled: config.digital_filter.trail_enabled,
            erc_enabled: Some(false),
        },
        external_trigger: CameraExternalTriggerV1 {
            enabled: config.external_triggers.enabled,
            channel: config.external_triggers.channel,
        },
        global: CameraGlobalSettingsV1 {
            nm_per_pixel: config.global.nm_per_pixel,
            pixel_scale_calibrated: config.global.pixel_scale_calibrated,
            sensor_width: config.global.sensor_width,
            sensor_height: config.global.sensor_height,
            acq_time_ms: config.global.acq_time_ms,
            event_store_budget_mib: config.global.event_store_budget_mib,
            preview_interval_ms: config.global.preview_interval_ms,
            point_cloud_interval_ms: config.global.point_cloud_interval_ms,
            disk_writer_buffer_mib: config.global.disk_writer_buffer_mib,
            record_sensor_telemetry: config.global.record_sensor_telemetry,
        },
    }
}

pub(crate) fn monitoring_selection_to_api(
    selection: SensorMonitoringSelection,
) -> MonitoringSelectionV1 {
    MonitoringSelectionV1 {
        pixel_dead_time: selection.pixel_dead_time,
        illumination: selection.illumination,
        temperature: selection.temperature,
        biases: selection.biases,
    }
}

pub(crate) fn monitoring_from_api(monitoring: &SensorMonitoringV1) -> SensorMonitoring {
    let biases = monitoring.bias_codes.as_ref().and_then(|readback| {
        // `BiasReadback::default()` uses an empty `reported` set for the native
        // legacy contract (all five fields available). An empty dynamic map has
        // no readings at all, so represent it as `None` rather than fabricating
        // zero-valued legacy measurements.
        if readback.biases.is_empty() {
            return None;
        }
        let mut biases = BiasReadback::default();
        biases.reported = readback.biases.keys().cloned().collect();
        for (key, value) in &readback.biases {
            let target = match key.as_str() {
                "diff_on" => Some((
                    &mut biases.current.diff_on,
                    &mut biases.factory_default.diff_on,
                )),
                "diff_off" => Some((
                    &mut biases.current.diff_off,
                    &mut biases.factory_default.diff_off,
                )),
                "fo" => Some((&mut biases.current.fo, &mut biases.factory_default.fo)),
                "hpf" => Some((&mut biases.current.hpf, &mut biases.factory_default.hpf)),
                "refr" => Some((&mut biases.current.refr, &mut biases.factory_default.refr)),
                _ => None,
            };
            if let Some((current, factory_default)) = target {
                *current = value.current;
                *factory_default = value.factory_default;
            } else {
                biases
                    .additional
                    .insert(key.clone(), (value.current, value.factory_default));
            }
        }
        Some(biases)
    });
    SensorMonitoring {
        pixel_dead_time_us: monitoring.pixel_dead_time_us,
        illumination_lux: monitoring.illumination_lux,
        temperature_c: monitoring.temperature_c,
        biases,
    }
}

#[derive(Debug, Clone)]
pub struct PluginCameraSourceSummary {
    pub plugin_index: usize,
    /// Manager generation in which this source's identity and device metadata
    /// were discovered. Opening a stale generation is rejected.
    pub source_generation: u64,
    pub plugin_id: Option<String>,
    pub plugin_name: String,
    pub descriptor: CameraSourceDescriptorV1,
    pub capabilities: CameraCapabilities,
    pub devices: Vec<CameraDescriptor>,
    pub is_virtual: bool,
}

impl PluginCameraSourceSummary {
    pub fn driver_id(&self) -> &str {
        &self.descriptor.driver_id
    }
}

impl PartialEq for PluginCameraSourceSummary {
    fn eq(&self, other: &Self) -> bool {
        self.plugin_index == other.plugin_index
            && self.source_generation == other.source_generation
            && self.plugin_id == other.plugin_id
            && self.plugin_name == other.plugin_name
            && self.descriptor == other.descriptor
            && self.capabilities == other.capabilities
            && self.is_virtual == other.is_virtual
            && self.devices.len() == other.devices.len()
            && self.devices.iter().zip(&other.devices).all(|(a, b)| {
                a.driver_id == b.driver_id
                    && a.display_name == b.display_name
                    && a.device_id == b.device_id
                    && a.info.vendor == b.info.vendor
                    && a.info.model == b.info.model
                    && a.info.serial == b.info.serial
                    && a.info.firmware == b.info.firmware
                    && a.info.compatible == b.info.compatible
                    && a.capabilities == b.capabilities
            })
    }
}

pub struct PluginCameraBatchReader {
    session: *mut c_void,
    vtable: PluginSourceVTable,
    active_sessions: Arc<AtomicUsize>,
    // Keep the dynamic library loaded until after destroy_session has run.
    _lib: Arc<Library>,
    started: bool,
}

impl PluginCameraBatchReader {
    pub(crate) fn new(
        session: *mut c_void,
        vtable: PluginSourceVTable,
        active_sessions: Arc<AtomicUsize>,
        lib: Arc<Library>,
    ) -> Self {
        Self {
            session,
            vtable,
            active_sessions,
            _lib: lib,
            started: false,
        }
    }
}

// SAFETY: CameraSourceSession is Send, and the FFI session is accessed only through &mut self.
// Moving this reader therefore transfers exclusive session access to the pipeline thread. The
// Arc<Library> keeps all session code loaded until Drop has stopped/destroyed the session.
unsafe impl Send for PluginCameraBatchReader {}

impl Drop for PluginCameraBatchReader {
    fn drop(&mut self) {
        if self.started {
            let mut err_ptr = std::ptr::null();
            let mut err_len = 0;
            unsafe {
                (self.vtable.stop_session)(self.session, &mut err_ptr, &mut err_len);
            }
            self.started = false;
        }
        unsafe {
            (self.vtable.destroy_session)(self.session);
        }
        self.active_sessions.fetch_sub(1, Ordering::AcqRel);
        // `_lib` drops automatically after this method, so the library cannot unload earlier.
    }
}

fn session_error(operation: &str, err_ptr: *const u8, err_len: usize) -> CameraError {
    let message = String::from_utf8_lossy(unsafe { bytes_from_out_ptr(err_ptr, err_len) });
    if message.is_empty() {
        CameraError::Transport(format!("plugin camera source {operation} failed"))
    } else {
        CameraError::Transport(format!(
            "plugin camera source {operation} failed: {message}"
        ))
    }
}

impl EventBatchReader for PluginCameraBatchReader {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        let json = serde_json::to_vec(&config_to_api(config)).map_err(|err| {
            CameraError::Config(format!(
                "serializing plugin camera source configuration failed: {err}"
            ))
        })?;
        let mut err_ptr = std::ptr::null();
        let mut err_len = 0;
        let ok = unsafe {
            (self.vtable.configure_session)(
                self.session,
                FfiSlice::from_slice(&json),
                &mut err_ptr,
                &mut err_len,
            )
        };
        if ok {
            Ok(())
        } else {
            Err(session_error("configure", err_ptr, err_len))
        }
    }

    fn start(&mut self) -> Result<()> {
        if self.started {
            return Ok(());
        }
        let mut err_ptr = std::ptr::null();
        let mut err_len = 0;
        let ok = unsafe { (self.vtable.start_session)(self.session, &mut err_ptr, &mut err_len) };
        if ok {
            self.started = true;
            Ok(())
        } else {
            Err(session_error("start", err_ptr, err_len))
        }
    }

    fn stop(&mut self) -> Result<()> {
        if !self.started {
            return Ok(());
        }
        let mut err_ptr = std::ptr::null();
        let mut err_len = 0;
        let ok = unsafe { (self.vtable.stop_session)(self.session, &mut err_ptr, &mut err_len) };
        if ok {
            self.started = false;
            Ok(())
        } else {
            Err(session_error("stop", err_ptr, err_len))
        }
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        self.read_monitoring_selected(SensorMonitoringSelection::ALL)
    }

    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        let json = serde_json::to_vec(&monitoring_selection_to_api(selection)).map_err(|err| {
            CameraError::Other(format!(
                "serializing plugin camera monitoring selection failed: {err}"
            ))
        })?;
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0;
        let ok = unsafe {
            (self.vtable.read_monitoring)(
                self.session,
                FfiSlice::from_slice(&json),
                &mut out_ptr,
                &mut out_len,
            )
        };
        let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
        if !ok {
            return Err(session_error("monitoring read", out_ptr, out_len));
        }
        let monitoring: SensorMonitoringV1 = serde_json::from_slice(bytes).map_err(|err| {
            CameraError::Transport(format!(
                "plugin camera source returned invalid monitoring JSON: {err}"
            ))
        })?;
        Ok(monitoring_from_api(&monitoring))
    }

    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        out.clear();
        let mut bridge = SinkBridge { out };
        let mut sink = FfiEventBatchSink {
            ctx: (&mut bridge as *mut SinkBridge<'_>).cast(),
            emit_events: sink_emit_events,
        };
        let mut err_ptr = std::ptr::null();
        let mut err_len = 0;
        let status = unsafe {
            (self.vtable.read_batch)(self.session, 50, &mut sink, &mut err_ptr, &mut err_len)
        };
        match status {
            FfiBatchReadStatus::Ready => Ok(true),
            FfiBatchReadStatus::Timeout => Err(CameraError::Timeout(
                "plugin camera source batch timed out".into(),
            )),
            FfiBatchReadStatus::Eof => Ok(false),
            FfiBatchReadStatus::Error => Err(session_error("batch read", err_ptr, err_len)),
        }
    }
}

struct SinkBridge<'a> {
    out: &'a mut EventBatch,
}

unsafe extern "C" fn sink_emit_events(
    ctx: *mut c_void,
    cd_events: FfiSlice<FfiCdEvent>,
    trigger_events: FfiSlice<FfiExternalTriggerEvent>,
) {
    let Some(bridge) = (unsafe { ctx.cast::<SinkBridge<'_>>().as_mut() }) else {
        return;
    };
    bridge
        .out
        .events
        .extend_from_slice(unsafe { cd_events.as_slice() });
    bridge
        .out
        .triggers
        .extend_from_slice(unsafe { trigger_events.as_slice() });
}

pub(crate) enum CameraSourceOpener {
    WorkerBridge(Arc<SharedWorkerInbox>),
    Direct(Arc<Mutex<PluginManager>>),
}

/// Camera driver backed by a worker-owned or directly managed plugin instance.
///
/// Worker-backed opens transfer the session request to the analysis worker.
/// Direct opens serialize manager access through a mutex; ABI v7 plugin
/// instances are `Send`, so the manager and its instances may move to the
/// calling camera thread.
pub struct PluginCameraDriver {
    summary: PluginCameraSourceSummary,
    opener: CameraSourceOpener,
}

impl PluginCameraDriver {
    pub(crate) fn worker(
        summary: &PluginCameraSourceSummary,
        inbox: Arc<SharedWorkerInbox>,
    ) -> Self {
        Self {
            summary: summary.clone(),
            opener: CameraSourceOpener::WorkerBridge(inbox),
        }
    }

    pub(crate) fn direct(
        summary: PluginCameraSourceSummary,
        manager: Arc<Mutex<PluginManager>>,
    ) -> Self {
        Self {
            summary,
            opener: CameraSourceOpener::Direct(manager),
        }
    }
}

impl CameraDriver for PluginCameraDriver {
    fn driver_id(&self) -> &str {
        self.summary.driver_id()
    }

    fn display_name(&self) -> &str {
        &self.summary.descriptor.display_name
    }

    fn is_virtual(&self) -> bool {
        self.summary.is_virtual
    }

    fn default_capabilities(&self) -> CameraCapabilities {
        self.summary.capabilities.clone()
    }

    fn enumerate(&self) -> Result<Vec<CameraDescriptor>> {
        Ok(self.summary.devices.clone())
    }

    fn open(&self, device_id: Option<&str>) -> Result<OpenedCamera> {
        match &self.opener {
            CameraSourceOpener::WorkerBridge(inbox) => {
                let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                if !inbox.send(LiveAnalysisCommand::OpenCameraSource {
                    plugin_index: self.summary.plugin_index,
                    expected_source_generation: self.summary.source_generation,
                    expected_plugin_id: self.summary.plugin_id.clone(),
                    expected_driver_id: self.summary.driver_id().to_owned(),
                    device_id: device_id.map(str::to_owned),
                    reply_tx,
                }) {
                    return Err(CameraError::Transport(
                        "plugin camera source worker is not running".into(),
                    ));
                }
                reply_rx
                    .recv_timeout(Duration::from_secs(2))
                    .map_err(|err| {
                        CameraError::Transport(format!(
                            "plugin camera source open reply failed: {err}"
                        ))
                    })?
            }
            CameraSourceOpener::Direct(manager) => {
                let mut manager = manager.lock().map_err(|_| {
                    CameraError::Transport("plugin manager lock is poisoned".into())
                })?;
                open_camera_source_from_manager(
                    &mut manager,
                    self.summary.plugin_index,
                    self.summary.source_generation,
                    self.summary.plugin_id.as_deref(),
                    self.summary.driver_id(),
                    device_id,
                )
            }
        }
    }
}

pub(crate) fn open_camera_source_from_manager(
    manager: &mut PluginManager,
    plugin_index: usize,
    expected_source_generation: u64,
    expected_plugin_id: Option<&str>,
    expected_driver_id: &str,
    device_id: Option<&str>,
) -> Result<OpenedCamera> {
    if manager.source_generation != expected_source_generation {
        return Err(CameraError::Config(format!(
            "camera source catalog changed after discovery (expected source generation {expected_source_generation}, found {}); refresh the camera driver list before opening",
            manager.source_generation
        )));
    }
    let record = manager.records_mut().get_mut(plugin_index).ok_or_else(|| {
        CameraError::Config(format!("plugin index {plugin_index} is out of range"))
    })?;
    let plugin = record
        .plugin_mut()
        .ok_or_else(|| CameraError::Config(format!("plugin index {plugin_index} is not loaded")))?;
    if !plugin.has_source_extension() {
        return Err(CameraError::Config(format!(
            "plugin '{}' has no camera source extension",
            plugin.name()
        )));
    }
    let actual_plugin_id = plugin.id();
    if actual_plugin_id != expected_plugin_id {
        return Err(CameraError::Config(format!(
            "camera source at plugin index {plugin_index} changed after discovery (expected plugin ID '{}', found '{}'); refresh the camera driver list before opening",
            expected_plugin_id.unwrap_or("<none>"),
            actual_plugin_id.unwrap_or("<none>")
        )));
    }

    let descriptor = plugin.source_descriptor().map_err(CameraError::Transport)?;
    if descriptor.driver_id != expected_driver_id {
        return Err(CameraError::Config(format!(
            "camera source at plugin index {plugin_index} changed after discovery (expected driver '{expected_driver_id}', found '{}'); refresh the camera driver list before opening",
            descriptor.driver_id
        )));
    }
    let default_caps = capabilities_from_api(
        &plugin
            .source_capabilities()
            .map_err(CameraError::Transport)?,
    );
    let devices = plugin.source_devices().map_err(CameraError::Transport)?;
    let device = match device_id {
        Some(device_id) => devices
            .iter()
            .find(|device| device.device_id == device_id)
            .ok_or_else(|| {
                CameraError::Config(format!(
                    "unknown device '{device_id}' for camera driver '{}'",
                    descriptor.driver_id
                ))
            })?,
        None => devices.first().ok_or_else(|| {
            CameraError::Config(format!(
                "camera driver '{}' has no devices",
                descriptor.driver_id
            ))
        })?,
    };
    let camera_descriptor = device_from_api(
        &descriptor.driver_id,
        &descriptor.display_name,
        &default_caps,
        device,
    );
    let geometry = camera_descriptor.capabilities.geometry;
    let reader = plugin
        .open_camera_source(&device.device_id)
        .map_err(CameraError::Transport)?;
    Ok(OpenedCamera {
        descriptor: camera_descriptor,
        stream: CameraStream::DecodedBatches {
            reader: Box::new(reader),
            geometry,
        },
    })
}
