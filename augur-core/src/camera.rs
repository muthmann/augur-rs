use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub use augur_event_types::SensorGeometry;

use crate::{
    config::{
        CameraConfig, ExternalTriggerConfig, GlobalSettingsConfig, PixelMaskConfig, RoiConfig,
    },
    CameraError, Result,
};

#[derive(Debug, Clone, Default)]
pub struct DeviceInfo {
    pub vendor: String,
    pub model: String,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub compatible: Option<String>,
}

/// Absolute 8-bit bias DAC codes as they sit in the sensor's bias registers.
///
/// [`crate::config::BiasConfig`] only carries *relative* offsets, because the
/// usable code for a given bias is trimmed per sensor unit at the factory. The
/// code actually programmed is `factory_default + offset`, clamped to
/// `0..=255`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BiasCodes {
    pub diff_on: u8,
    pub diff_off: u8,
    pub fo: u8,
    pub hpf: u8,
    pub refr: u8,
}

/// Bias registers read back from the sensor together with the per-unit
/// factory defaults the configured offsets are relative to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BiasReadback {
    /// Codes currently programmed on the sensor.
    pub current: BiasCodes,
    /// Factory-trimmed defaults, i.e. the codes that correspond to offset 0.
    pub factory_default: BiasCodes,
    /// Vendor-neutral `(current, factory_default)` codes for keys other than
    /// the five legacy IMX636 fields above. These entries are authoritative
    /// regardless of `reported`.
    pub additional: BTreeMap<String, (u8, u8)>,
    /// Which legacy fields were actually present in a dynamic readback. An
    /// empty set retains the native/legacy contract: all five fields are
    /// reported. A nonempty set makes omitted legacy fields unavailable rather
    /// than exposing their zero-initialized storage as real measurements.
    pub reported: BTreeSet<String>,
}

impl BiasReadback {
    pub fn code_by_key(&self, key: &str) -> Option<(u8, u8)> {
        match key {
            "diff_on" => {
                self.legacy_code(key, (self.current.diff_on, self.factory_default.diff_on))
            }
            "diff_off" => {
                self.legacy_code(key, (self.current.diff_off, self.factory_default.diff_off))
            }
            "fo" => self.legacy_code(key, (self.current.fo, self.factory_default.fo)),
            "hpf" => self.legacy_code(key, (self.current.hpf, self.factory_default.hpf)),
            "refr" => self.legacy_code(key, (self.current.refr, self.factory_default.refr)),
            _ => self.additional.get(key).copied(),
        }
    }

    fn legacy_code(&self, key: &str, codes: (u8, u8)) -> Option<(u8, u8)> {
        (self.reported.is_empty() || self.reported.contains(key)).then_some(codes)
    }
}

/// Hardware-measured absolute values for settings the configuration can only
/// express in abstract or relative terms.
///
/// A `None` field means this sensor has no readback for that quantity — the
/// GUI must not substitute a computed guess, because no vendor-documented
/// mapping exists for the remaining biases.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SensorMonitoring {
    /// Measured pixel dead time, i.e. the refractory period: the minimum time
    /// between two events from one pixel. This is the absolute counterpart to
    /// the `refr` bias offset.
    pub pixel_dead_time_us: Option<f32>,
    /// Scene illumination as integrated by the sensor's LIFO block.
    pub illumination_lux: Option<f32>,
    /// Sensor die temperature.
    pub temperature_c: Option<f32>,
    /// Absolute bias codes plus the factory defaults they are offset from.
    pub biases: Option<BiasReadback>,
}

impl SensorMonitoring {
    /// True when no field carries a reading, i.e. the sensor reported nothing.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Selects which monitoring blocks a camera should physically read.
///
/// Keeping this separate from [`SensorMonitoring`] lets low-rate recorders
/// avoid waking unrelated ADC/register blocks merely to discard their values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SensorMonitoringSelection {
    pub pixel_dead_time: bool,
    pub illumination: bool,
    pub temperature: bool,
    pub biases: bool,
}

impl SensorMonitoringSelection {
    pub const ALL: Self = Self {
        pixel_dead_time: true,
        illumination: true,
        temperature: true,
        biases: true,
    };

    pub const ILLUMINATION: Self = Self {
        illumination: true,
        ..Self::NONE
    };

    pub const SLOW_TELEMETRY: Self = Self {
        pixel_dead_time: true,
        temperature: true,
        ..Self::NONE
    };

    pub const NONE: Self = Self {
        pixel_dead_time: false,
        illumination: false,
        temperature: false,
        biases: false,
    };

    pub fn union(self, other: Self) -> Self {
        Self {
            pixel_dead_time: self.pixel_dead_time || other.pixel_dead_time,
            illumination: self.illumination || other.illumination,
            temperature: self.temperature || other.temperature,
            biases: self.biases || other.biases,
        }
    }

    pub fn is_empty(self) -> bool {
        self == Self::NONE
    }

    pub(crate) fn filter(self, mut values: SensorMonitoring) -> SensorMonitoring {
        if !self.pixel_dead_time {
            values.pixel_dead_time_us = None;
        }
        if !self.illumination {
            values.illumination_lux = None;
        }
        if !self.temperature {
            values.temperature_c = None;
        }
        if !self.biases {
            values.biases = None;
        }
        values
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiasParameterSpec {
    pub key: String,
    pub label: String,
    pub description: String,
    pub min: i32,
    pub max: i32,
    pub default_offset: i32,
    pub monitored_quantity: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalFilterCapabilities {
    pub supports_stc: bool,
    pub supports_trail: bool,
    pub stc_and_trail_mutually_exclusive: bool,
    pub stc_threshold_min_us: u32,
    pub stc_threshold_max_us: u32,
    pub summary: String,
}

impl DigitalFilterCapabilities {
    pub fn any_supported(&self) -> bool {
        self.supports_stc || self.supports_trail
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerChannelSpec {
    pub channel: u8,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelMaskCapabilities {
    pub supported: bool,
    pub max_slots: Option<usize>,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorMonitoringCapabilities {
    pub pixel_dead_time: bool,
    pub illumination: bool,
    pub temperature: bool,
    pub bias_codes: bool,
}

impl SensorMonitoringCapabilities {
    pub fn any_supported(&self) -> bool {
        self.pixel_dead_time || self.illumination || self.temperature || self.bias_codes
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraParameterSchema {
    pub biases_summary: String,
    pub biases: Vec<BiasParameterSpec>,
    pub digital_filters: DigitalFilterCapabilities,
}

/// Value of a camera setting declared by [`CameraParameterSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CameraParameterValue {
    Switch(bool),
    Integer(i64),
    Choice(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraParameterOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CameraParameterKind {
    Switch {
        default: bool,
    },
    Integer {
        min: i64,
        max: i64,
        default: i64,
        unit: Option<String>,
    },
    Choice {
        options: Vec<CameraParameterOption>,
        default: String,
    },
}

/// A camera setting without a dedicated field in [`CameraConfig`], such as an
/// exposure time or a readout rate. Its value lives in
/// [`CameraConfig::parameters`] under `key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraParameterSpec {
    pub key: String,
    pub label: String,
    pub description: String,
    pub kind: CameraParameterKind,
}

impl CameraParameterSpec {
    pub fn default_value(&self) -> CameraParameterValue {
        match &self.kind {
            CameraParameterKind::Switch { default } => CameraParameterValue::Switch(*default),
            CameraParameterKind::Integer { default, .. } => CameraParameterValue::Integer(*default),
            CameraParameterKind::Choice { default, .. } => {
                CameraParameterValue::Choice(default.clone())
            }
        }
    }

    pub fn validate(&self, value: &CameraParameterValue) -> Result<()> {
        let accepted = match (&self.kind, value) {
            (CameraParameterKind::Switch { .. }, CameraParameterValue::Switch(_)) => true,
            (
                CameraParameterKind::Integer { min, max, .. },
                CameraParameterValue::Integer(value),
            ) => (min..=max).contains(&value),
            (CameraParameterKind::Choice { options, .. }, CameraParameterValue::Choice(value)) => {
                options.iter().any(|option| option.value == *value)
            }
            _ => false,
        };
        if accepted {
            return Ok(());
        }
        let expected = match &self.kind {
            CameraParameterKind::Switch { .. } => "true or false".to_owned(),
            CameraParameterKind::Integer { min, max, .. } => format!("a number in [{min}..={max}]"),
            CameraParameterKind::Choice { options, .. } => format!(
                "one of {}",
                options
                    .iter()
                    .map(|option| format!("'{}'", option.value))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        Err(CameraError::Config(format!(
            "camera setting '{}' must be {expected}, got {value:?}",
            self.key
        )))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraCapabilities {
    pub geometry: SensorGeometry,
    pub default_pixel_pitch_nm: Option<f64>,
    pub supports_roi: bool,
    pub pixel_mask: PixelMaskCapabilities,
    pub trigger_channels: Vec<TriggerChannelSpec>,
    pub triggers_changeable_while_streaming: bool,
    pub monitoring: SensorMonitoringCapabilities,
    pub parameters: CameraParameterSchema,
    /// Settings beyond biases, ROI, pixel mask, digital filters, and triggers.
    #[serde(default)]
    pub extra_parameters: Vec<CameraParameterSpec>,
}

impl Default for CameraCapabilities {
    fn default() -> Self {
        Self::generic_unknown(SensorGeometry::new(
            GlobalSettingsConfig::DEFAULT_SENSOR_WIDTH,
            GlobalSettingsConfig::DEFAULT_SENSOR_HEIGHT,
        ))
    }
}

impl CameraCapabilities {
    pub fn generic_unknown(geometry: SensorGeometry) -> Self {
        Self {
            geometry,
            default_pixel_pitch_nm: None,
            supports_roi: false,
            pixel_mask: PixelMaskCapabilities::default(),
            trigger_channels: Vec::new(),
            triggers_changeable_while_streaming: false,
            monitoring: SensorMonitoringCapabilities::default(),
            parameters: CameraParameterSchema::default(),
            extra_parameters: Vec::new(),
        }
    }

    pub fn validate_config(&self, config: &CameraConfig) -> Result<()> {
        self.validate_config_with_geometry(config, self.geometry.width, self.geometry.height)
    }

    pub fn validate_config_with_geometry(
        &self,
        config: &CameraConfig,
        max_width: u16,
        max_height: u16,
    ) -> Result<()> {
        config.validate(max_width, max_height)?;

        if !self.supports_roi && config.roi != RoiConfig::full_frame_for(max_width, max_height) {
            return Err(CameraError::Config(
                "a non-full-frame ROI is not supported by this camera".into(),
            ));
        }
        if !self.pixel_mask.supported
            && (!config.pixel_mask.masked_pixels.is_empty()
                || config.pixel_mask.mask_file.is_some())
        {
            return Err(CameraError::Config(
                "pixel masks are not supported by this camera".into(),
            ));
        }

        if self.pixel_mask.supported {
            if let Some(max_slots) = self.pixel_mask.max_slots {
                if config.pixel_mask.masked_pixels.len() > max_slots {
                    return Err(CameraError::Config(format!(
                        "{} supports up to {max_slots} masked pixels, got {}",
                        self.pixel_mask.label,
                        config.pixel_mask.masked_pixels.len()
                    )));
                }
            }
        }

        for bias in &self.parameters.biases {
            if let Some(val) = config.biases.get(&bias.key) {
                if val < bias.min || val > bias.max {
                    return Err(CameraError::Config(format!(
                        "bias '{}' value {} out of range [{}..={}]",
                        bias.key, val, bias.min, bias.max
                    )));
                }
            }
        }

        for (key, value) in &config.parameters {
            self.extra_parameters
                .iter()
                .find(|spec| spec.key == *key)
                .ok_or_else(|| {
                    CameraError::Config(format!("this camera has no setting named '{key}'"))
                })?
                .validate(value)?;
        }

        let filters = &self.parameters.digital_filters;
        if config.digital_filter.stc_enabled && !filters.supports_stc {
            return Err(CameraError::Config(
                "STC digital filter is not supported by this camera".into(),
            ));
        }
        if config.digital_filter.trail_enabled && !filters.supports_trail {
            return Err(CameraError::Config(
                "Trail digital filter is not supported by this camera".into(),
            ));
        }
        if filters.stc_and_trail_mutually_exclusive
            && config.digital_filter.stc_enabled
            && config.digital_filter.trail_enabled
        {
            return Err(CameraError::Config(
                "STC and Trail cannot both be enabled".into(),
            ));
        }
        if (config.digital_filter.stc_enabled || config.digital_filter.trail_enabled)
            && filters.stc_threshold_max_us > 0
        {
            let min = filters.stc_threshold_min_us;
            let max = filters.stc_threshold_max_us;
            if config.digital_filter.stc_threshold_us < min
                || config.digital_filter.stc_threshold_us > max
            {
                return Err(CameraError::Config(format!(
                    "stc_threshold_us must be in [{min}, {max}]"
                )));
            }
        }

        if config.external_triggers.enabled
            && !self
                .trigger_channels
                .iter()
                .any(|c| c.channel == config.external_triggers.channel)
        {
            return Err(CameraError::Config(format!(
                "external trigger channel {} is not supported",
                config.external_triggers.channel
            )));
        }

        Ok(())
    }
}

pub trait RoiControl {
    fn set_roi(&mut self, roi: &RoiConfig) -> Result<()>;
}

pub trait PixelMaskControl {
    fn set_pixel_mask(&mut self, mask: &PixelMaskConfig) -> Result<()>;
    fn max_pixel_mask_slots(&self) -> Option<usize>;
}

pub trait ExternalTriggerControl {
    fn set_external_trigger(&mut self, cfg: &ExternalTriggerConfig) -> Result<()>;
    fn supported_trigger_channels(&self) -> &[TriggerChannelSpec];
}

pub trait SensorMonitoringControl {
    fn read_monitoring(&mut self) -> Result<SensorMonitoring>;
    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring>;
}

pub trait EventCamera: Send {
    fn configure(&mut self, config: &CameraConfig) -> Result<()>;
    fn start_streaming(&mut self) -> Result<()>;
    fn stop_streaming(&mut self) -> Result<()>;
    fn device_info(&self) -> DeviceInfo;

    fn capabilities(&self) -> CameraCapabilities {
        CameraCapabilities::generic_unknown(SensorGeometry::default())
    }

    /// Reads the sensor's monitoring block for absolute counterparts to the
    /// abstract settings in [`CameraConfig`].
    ///
    /// Sources without monitoring hardware (replay, in-memory, ingress) keep
    /// the default and report nothing. Callers must treat this as a
    /// side-effecting device access: it issues register writes and reads, so
    /// it belongs on the same thread that owns camera control.
    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        Ok(SensorMonitoring::default())
    }

    /// Reads only the requested monitoring blocks when the hardware supports
    /// selective access. The default preserves compatibility with camera
    /// implementations that can only perform one monolithic read.
    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        self.read_monitoring()
            .map(|values| selection.filter(values))
    }

    /// Transport packets the driver knows it lost since the camera was opened,
    /// or `None` when it keeps no such count.
    fn dropped_packets(&mut self) -> Option<u64> {
        None
    }
}

/// Stream-only packet reader split off a `PacketStreamCamera`, so the
/// pipeline can keep draining the device on a dedicated thread while camera
/// control (configure, start/stop) runs elsewhere.
pub trait PacketStreamReader: Send {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize>;

    /// Services the transport without delivering a packet.
    ///
    /// Readers that keep transfers queued in the kernel must be able to reap
    /// completions and re-arm them even while the pipeline has no free buffer
    /// to receive data into. Without this the transfer queue drains during a
    /// downstream stall, the device endpoint runs dry, and the camera FIFO
    /// overflows — a hard, unrecoverable gap in the recording that is far
    /// longer than the stall itself.
    ///
    /// Implementations must return within roughly `budget` and must never
    /// discard received data. The default is a no-op, which is correct for
    /// readers that hold no queued transfers.
    fn service(&mut self, _budget: std::time::Duration) {}

    /// Moves one packet the reader already received, but has not delivered,
    /// into `out`.
    ///
    /// Called after the stream loop stops so data the device already handed to
    /// the host still reaches the recording instead of being dropped with the
    /// reader. Returns `Ok(0)` when nothing is buffered. The default reports
    /// no buffered data.
    fn take_buffered_packet(&mut self, _out: &mut [u8]) -> Result<usize> {
        Ok(0)
    }
}

pub trait PacketStreamCamera: EventCamera {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize>;

    /// Splits off an independent stream reader sharing the underlying
    /// transport. When supported, the pipeline reads packets on a dedicated
    /// thread while reconfiguration runs on a control thread, so applying
    /// settings never stalls stream reads (a stalled reader overflows the
    /// camera FIFO and leaves gaps in the recording).
    fn split_stream_reader(&mut self) -> Option<Box<dyn PacketStreamReader>> {
        None
    }

    /// Whether the data stays where it is until it is read, as in a file.
    /// The pipeline then waits for a slow preview instead of leaving packets
    /// out. A camera goes on sending and must not wait.
    fn can_wait(&self) -> bool {
        false
    }
}

impl EventCamera for Box<dyn PacketStreamCamera> {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        (**self).configure(config)
    }

    fn start_streaming(&mut self) -> Result<()> {
        (**self).start_streaming()
    }

    fn stop_streaming(&mut self) -> Result<()> {
        (**self).stop_streaming()
    }

    fn device_info(&self) -> DeviceInfo {
        (**self).device_info()
    }

    fn capabilities(&self) -> CameraCapabilities {
        (**self).capabilities()
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        (**self).read_monitoring()
    }

    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        (**self).read_monitoring_selected(selection)
    }

    fn dropped_packets(&mut self) -> Option<u64> {
        (**self).dropped_packets()
    }
}

impl PacketStreamCamera for Box<dyn PacketStreamCamera> {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        (**self).read_packet(buf)
    }

    fn split_stream_reader(&mut self) -> Option<Box<dyn PacketStreamReader>> {
        (**self).split_stream_reader()
    }

    fn can_wait(&self) -> bool {
        (**self).can_wait()
    }
}

#[derive(Debug, Clone)]
pub struct CameraDescriptor {
    pub driver_id: String,
    pub display_name: String,
    pub device_id: String,
    pub info: DeviceInfo,
    pub capabilities: CameraCapabilities,
}

pub enum CameraStream {
    NativePackets {
        camera: Box<dyn PacketStreamCamera>,
        decoder: Box<dyn crate::pipeline::PreviewDecoder>,
        write_evt3_header: bool,
    },
    DecodedBatches {
        reader: Box<dyn crate::pipeline::EventBatchReader>,
        geometry: SensorGeometry,
    },
}

pub struct OpenedCamera {
    pub descriptor: CameraDescriptor,
    pub stream: CameraStream,
}

impl OpenedCamera {
    pub fn device_info(&self) -> &DeviceInfo {
        &self.descriptor.info
    }

    pub fn capabilities(&self) -> &CameraCapabilities {
        &self.descriptor.capabilities
    }

    pub fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        match &mut self.stream {
            CameraStream::NativePackets { camera, .. } => camera.read_monitoring(),
            CameraStream::DecodedBatches { reader, .. } => reader.read_monitoring(),
        }
    }

    pub fn spawn_pipeline(
        self,
        initial_config: CameraConfig,
        mut options: crate::pipeline::PipelineOptions,
    ) -> Result<crate::pipeline::PipelineController> {
        match self.stream {
            CameraStream::NativePackets {
                camera,
                decoder,
                write_evt3_header,
            } => {
                if let Some(path) = options.output_path.as_mut() {
                    let raw_extension = path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("raw"));
                    if !raw_extension {
                        // This boundary owns native packet naming even for
                        // non-CLI/GUI callers, and runs before any collision or
                        // sidecar handling in the pipeline.
                        path.set_extension("raw");
                    }
                    options.write_evt3_header &= write_evt3_header;
                }
                crate::pipeline::spawn_pipeline(camera, decoder, initial_config, options)
            }
            CameraStream::DecodedBatches { reader, .. } => {
                crate::pipeline::spawn_batch_pipeline(reader, initial_config, options)
            }
        }
    }
}

pub trait CameraDriver: Send + Sync {
    fn driver_id(&self) -> &str;
    fn display_name(&self) -> &str;
    /// Virtual/simulated drivers are excluded from automatic `open_first()`
    /// physical camera discovery and must be opened explicitly by `driver_id`.
    fn is_virtual(&self) -> bool {
        false
    }
    fn default_capabilities(&self) -> CameraCapabilities;
    fn enumerate(&self) -> Result<Vec<CameraDescriptor>>;
    fn open(&self, device_id: Option<&str>) -> Result<OpenedCamera>;
}

#[derive(Default)]
pub struct CameraDriverRegistry {
    drivers: Vec<Box<dyn CameraDriver>>,
}

impl CameraDriverRegistry {
    pub fn new() -> Self {
        Self {
            drivers: Vec::new(),
        }
    }

    pub fn register(&mut self, driver: Box<dyn CameraDriver>) {
        self.drivers.push(driver);
    }

    pub fn replace_or_register(&mut self, driver: Box<dyn CameraDriver>) {
        if let Some(index) = self
            .drivers
            .iter()
            .position(|existing| existing.driver_id() == driver.driver_id())
        {
            self.drivers[index] = driver;
        } else {
            self.drivers.push(driver);
        }
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&dyn CameraDriver) -> bool) {
        self.drivers.retain(|driver| keep(driver.as_ref()));
    }

    pub fn drivers(&self) -> &[Box<dyn CameraDriver>] {
        &self.drivers
    }

    pub fn driver(&self, driver_id: &str) -> Option<&dyn CameraDriver> {
        self.drivers
            .iter()
            .find(|driver| driver.driver_id() == driver_id)
            .map(AsRef::as_ref)
    }

    fn default_driver(&self) -> Option<&dyn CameraDriver> {
        self.drivers
            .iter()
            .find(|driver| !driver.is_virtual())
            .or_else(|| self.drivers.first())
            .map(AsRef::as_ref)
    }

    /// Driver whose settings a host shows before any camera has been opened.
    pub fn default_driver_id(&self) -> Option<&str> {
        self.default_driver().map(CameraDriver::driver_id)
    }

    pub fn default_capabilities(&self) -> CameraCapabilities {
        self.default_driver()
            .map(CameraDriver::default_capabilities)
            .unwrap_or_default()
    }

    pub fn enumerate_with_errors(&self) -> (Vec<CameraDescriptor>, Vec<(String, CameraError)>) {
        let mut descriptors = Vec::new();
        let mut errors = Vec::new();
        for driver in &self.drivers {
            match driver.enumerate() {
                Ok(found) => descriptors.extend(found),
                Err(err) => errors.push((driver.driver_id().to_owned(), err)),
            }
        }
        (descriptors, errors)
    }

    pub fn enumerate(&self) -> Vec<CameraDescriptor> {
        self.enumerate_with_errors().0
    }

    pub fn open_first(&self) -> Result<OpenedCamera> {
        if self.drivers.is_empty() {
            return Err(CameraError::Config("no camera drivers registered".into()));
        }
        let mut errors = Vec::new();
        let mut saw_physical_driver = false;
        for driver in &self.drivers {
            if driver.is_virtual() {
                continue;
            }
            saw_physical_driver = true;
            match driver.open(None) {
                Ok(opened) => return Ok(opened),
                Err(err) => errors.push(format!("{}: {err}", driver.driver_id())),
            }
        }
        if !saw_physical_driver {
            return Err(CameraError::Config(
                "no physical camera drivers registered".into(),
            ));
        }
        // A driver can also fail with a camera that is there. Only that reason
        // helps then.
        let (cameras, failed) = self.enumerate_with_errors();
        let is_physical = |id: &str| self.driver(id).is_some_and(|driver| !driver.is_virtual());
        if !cameras.iter().any(|camera| is_physical(&camera.driver_id))
            && !failed.iter().any(|(id, _)| is_physical(id))
        {
            return Err(CameraError::NoCamera {
                tried: errors.join("; "),
            });
        }
        Err(CameraError::Transport(format!(
            "no camera available across registered drivers ({})",
            errors.join("; ")
        )))
    }

    pub fn open(&self, driver_id: &str, device_id: Option<&str>) -> Result<OpenedCamera> {
        let driver = self
            .driver(driver_id)
            .ok_or_else(|| CameraError::Config(format!("unknown camera driver '{driver_id}'")))?;
        driver.open(device_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{EventBatchReader, PipelineOptions, PreviewDecoder};
    use augur_event_types::{CompactEvent, EventBatch};

    fn test_capabilities() -> CameraCapabilities {
        CameraCapabilities {
            geometry: SensorGeometry::new(320, 240),
            default_pixel_pitch_nm: Some(12_000.0),
            supports_roi: true,
            pixel_mask: PixelMaskCapabilities {
                supported: true,
                max_slots: Some(2),
                label: "Test Mask".into(),
                description: String::new(),
            },
            trigger_channels: vec![TriggerChannelSpec {
                channel: 2,
                label: "Ch2".into(),
                description: String::new(),
            }],
            triggers_changeable_while_streaming: false,
            monitoring: SensorMonitoringCapabilities::default(),
            parameters: CameraParameterSchema {
                biases_summary: String::new(),
                biases: vec![BiasParameterSpec {
                    key: "gain".into(),
                    label: "Gain".into(),
                    description: String::new(),
                    min: -10,
                    max: 10,
                    default_offset: 0,
                    monitored_quantity: None,
                }],
                digital_filters: DigitalFilterCapabilities {
                    supports_stc: true,
                    supports_trail: true,
                    stc_and_trail_mutually_exclusive: true,
                    stc_threshold_min_us: 500,
                    stc_threshold_max_us: 10_000,
                    summary: String::new(),
                },
            },
            extra_parameters: vec![
                CameraParameterSpec {
                    key: "exposure_us".into(),
                    label: "Exposure".into(),
                    description: String::new(),
                    kind: CameraParameterKind::Integer {
                        min: 1,
                        max: 100,
                        default: 40,
                        unit: Some("µs".into()),
                    },
                },
                CameraParameterSpec {
                    key: "readout".into(),
                    label: "Readout".into(),
                    description: String::new(),
                    kind: CameraParameterKind::Choice {
                        options: vec![
                            CameraParameterOption {
                                value: "slow".into(),
                                label: "Slow".into(),
                            },
                            CameraParameterOption {
                                value: "fast".into(),
                                label: "Fast".into(),
                            },
                        ],
                        default: "slow".into(),
                    },
                },
            ],
        }
    }

    #[test]
    fn capabilities_validate_config_enforces_schema_and_unlimited_masks() {
        let caps = test_capabilities();
        let valid = CameraConfig::for_capabilities(&caps);
        caps.validate_config(&valid).expect("valid config");

        assert_eq!(
            valid.parameters.get("exposure_us"),
            Some(&CameraParameterValue::Integer(40))
        );
        for (key, value) in [
            ("exposure_us", CameraParameterValue::Integer(101)),
            ("exposure_us", CameraParameterValue::Switch(true)),
            ("readout", CameraParameterValue::Choice("warp".into())),
            ("unknown", CameraParameterValue::Integer(1)),
        ] {
            let mut bad = valid.clone();
            bad.parameters.insert(key.into(), value);
            let err = caps.validate_config(&bad).expect_err("invalid setting");
            assert!(err.to_string().contains(key), "{err}");
        }

        let mut bad_mask = valid.clone();
        bad_mask.pixel_mask.masked_pixels = vec![(0, 0), (1, 1), (2, 2)];
        assert!(caps.validate_config(&bad_mask).is_err());

        let mut unlimited = caps.clone();
        unlimited.pixel_mask.max_slots = None;
        unlimited
            .validate_config(&bad_mask)
            .expect("unlimited mask slots should allow arbitrary pixels");

        let mut bad_bias = valid.clone();
        bad_bias.biases.set("gain", 11);
        assert!(caps.validate_config(&bad_bias).is_err());

        let mut bad_filter = valid.clone();
        bad_filter.digital_filter.stc_enabled = true;
        bad_filter.digital_filter.trail_enabled = true;
        assert!(caps.validate_config(&bad_filter).is_err());

        let mut bad_threshold = valid.clone();
        bad_threshold.digital_filter.stc_enabled = true;
        bad_threshold.digital_filter.stc_threshold_us = 100;
        assert!(caps.validate_config(&bad_threshold).is_err());

        let mut bad_trigger = valid;
        bad_trigger.external_triggers.enabled = true;
        bad_trigger.external_triggers.channel = 0;
        assert!(caps.validate_config(&bad_trigger).is_err());
    }

    #[test]
    fn capabilities_reject_unsupported_roi_and_inline_or_file_masks() {
        let caps = CameraCapabilities::generic_unknown(SensorGeometry::new(64, 48));
        let neutral = CameraConfig::for_capabilities(&caps);
        caps.validate_config(&neutral)
            .expect("full-frame ROI and an empty mask are neutral");

        let mut narrowed_roi = neutral.clone();
        narrowed_roi.roi.width = 63;
        let error = caps
            .validate_config(&narrowed_roi)
            .expect_err("unsupported non-full-frame ROI");
        assert!(error.to_string().contains("non-full-frame ROI"));

        let mut inline_mask = neutral.clone();
        inline_mask.pixel_mask.masked_pixels.push((1, 1));
        let error = caps
            .validate_config(&inline_mask)
            .expect_err("unsupported inline mask");
        assert!(error.to_string().contains("pixel masks are not supported"));

        let mut file_mask = neutral;
        file_mask.pixel_mask.mask_file = Some("mask.bin".into());
        let error = caps
            .validate_config(&file_mask)
            .expect_err("unsupported file-backed mask");
        assert!(error.to_string().contains("pixel masks are not supported"));
    }

    #[test]
    fn bias_readback_preserves_additional_keys_without_mapping_them_to_legacy_fields() {
        let readback = BiasReadback {
            additional: BTreeMap::from([("gain".into(), (17, 9))]),
            ..BiasReadback::default()
        };
        assert_eq!(readback.code_by_key("gain"), Some((17, 9)));
        assert_eq!(readback.code_by_key("diff_on"), Some((0, 0)));
        assert_eq!(readback.current.diff_on, 0);
        assert_eq!(readback.current.diff_off, 0);
        assert!(!SensorMonitoring {
            biases: Some(readback),
            ..SensorMonitoring::default()
        }
        .is_empty());
    }

    #[test]
    fn bias_readback_reported_distinguishes_unavailable_legacy_fields() {
        let readback = BiasReadback {
            current: BiasCodes {
                diff_on: 11,
                diff_off: 22,
                fo: 33,
                hpf: 44,
                refr: 55,
            },
            factory_default: BiasCodes {
                diff_on: 1,
                diff_off: 2,
                fo: 3,
                hpf: 4,
                refr: 5,
            },
            additional: BTreeMap::from([("gain".into(), (17, 9))]),
            reported: BTreeSet::from(["diff_on".into()]),
        };

        assert_eq!(readback.code_by_key("diff_on"), Some((11, 1)));
        for omitted in ["diff_off", "fo", "hpf", "refr"] {
            assert_eq!(readback.code_by_key(omitted), None, "{omitted}");
        }
        assert_eq!(readback.code_by_key("gain"), Some((17, 9)));

        let legacy = BiasReadback {
            current: readback.current,
            factory_default: readback.factory_default,
            ..BiasReadback::default()
        };
        assert!(legacy.reported.is_empty());
        assert_eq!(legacy.code_by_key("refr"), Some((55, 5)));
    }

    struct MockPacketCamera;
    impl EventCamera for MockPacketCamera {
        fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
            Ok(())
        }
        fn start_streaming(&mut self) -> Result<()> {
            Ok(())
        }
        fn stop_streaming(&mut self) -> Result<()> {
            Ok(())
        }
        fn device_info(&self) -> DeviceInfo {
            DeviceInfo {
                vendor: "MockVendor".into(),
                model: "PacketCam".into(),
                ..Default::default()
            }
        }
    }
    impl PacketStreamCamera for MockPacketCamera {
        fn read_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
            Ok(0)
        }
    }

    struct MockPacketDecoder;
    impl PreviewDecoder for MockPacketDecoder {
        fn decode_bytes(
            &mut self,
            _bytes: &[u8],
            out: &mut Vec<crate::pipeline::CdEvent>,
        ) -> Result<()> {
            out.clear();
            Ok(())
        }
    }

    struct MockBatchReader {
        sent: bool,
    }
    impl EventBatchReader for MockBatchReader {
        fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
            if self.sent {
                return Ok(false);
            }
            self.sent = true;
            out.clear();
            out.events.push(CompactEvent::new(10, 20, 100, 1));
            Ok(true)
        }
    }

    struct MockPacketDriver;
    impl CameraDriver for MockPacketDriver {
        fn driver_id(&self) -> &str {
            "mock-packet"
        }
        fn display_name(&self) -> &str {
            "Mock Packet"
        }
        fn default_capabilities(&self) -> CameraCapabilities {
            test_capabilities()
        }
        fn enumerate(&self) -> Result<Vec<CameraDescriptor>> {
            Ok(vec![CameraDescriptor {
                driver_id: self.driver_id().into(),
                display_name: self.display_name().into(),
                device_id: "pkt-0".into(),
                info: MockPacketCamera.device_info(),
                capabilities: self.default_capabilities(),
            }])
        }
        fn open(&self, device_id: Option<&str>) -> Result<OpenedCamera> {
            if let Some(id) = device_id {
                if id != "pkt-0" {
                    return Err(CameraError::Transport("unknown pkt device".into()));
                }
            }
            Ok(OpenedCamera {
                descriptor: self.enumerate()?.remove(0),
                stream: CameraStream::NativePackets {
                    camera: Box::new(MockPacketCamera),
                    decoder: Box::new(MockPacketDecoder),
                    write_evt3_header: true,
                },
            })
        }
    }

    struct MockBatchDriver;
    impl CameraDriver for MockBatchDriver {
        fn driver_id(&self) -> &str {
            "mock-batch"
        }
        fn display_name(&self) -> &str {
            "Mock Batch"
        }
        fn default_capabilities(&self) -> CameraCapabilities {
            CameraCapabilities::generic_unknown(SensorGeometry::new(160, 120))
        }
        fn enumerate(&self) -> Result<Vec<CameraDescriptor>> {
            Ok(vec![CameraDescriptor {
                driver_id: self.driver_id().into(),
                display_name: self.display_name().into(),
                device_id: "batch-0".into(),
                info: DeviceInfo {
                    vendor: "MockVendor".into(),
                    model: "BatchCam".into(),
                    ..Default::default()
                },
                capabilities: self.default_capabilities(),
            }])
        }
        fn open(&self, _device_id: Option<&str>) -> Result<OpenedCamera> {
            Ok(OpenedCamera {
                descriptor: self.enumerate()?.remove(0),
                stream: CameraStream::DecodedBatches {
                    reader: Box::new(MockBatchReader { sent: false }),
                    geometry: SensorGeometry::new(160, 120),
                },
            })
        }
    }

    #[test]
    fn opened_camera_normalizes_native_decoded_extensions_before_output_creation() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        for extension in ["es", "dat", "ES", "aedat4", "csv", "h5", "unknown"] {
            let requested = std::env::temp_dir().join(format!(
                "augur-native-recording-boundary-{}-{nanos}.{extension}",
                std::process::id()
            ));
            std::fs::write(&requested, b"keep decoded-name collision").unwrap();
            let camera = MockPacketDriver.open(None).unwrap();
            let config = CameraConfig::for_capabilities(camera.capabilities());
            let controller = camera
                .spawn_pipeline(config, PipelineOptions::new(&requested))
                .expect("native recording must target the normalized .raw path");
            controller.shutdown().unwrap();

            let normalized = requested.with_extension("raw");
            assert!(normalized.exists());
            assert_eq!(
                std::fs::read(&requested).unwrap(),
                b"keep decoded-name collision"
            );
            std::fs::remove_file(&normalized).unwrap();
            std::fs::remove_file(normalized.with_extension("toml")).unwrap();
            std::fs::remove_file(requested).unwrap();
        }
    }

    #[test]
    fn opened_camera_preserves_decoded_event_extensions() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let output = std::env::temp_dir().join(format!(
            "augur-decoded-recording-boundary-{}-{nanos}.es",
            std::process::id()
        ));
        let camera = MockBatchDriver.open(None).unwrap();
        let config = CameraConfig::for_capabilities(camera.capabilities());
        let controller = camera
            .spawn_pipeline(config, PipelineOptions::new(&output))
            .expect("decoded .es recording must remain decoded");
        controller.shutdown().unwrap();

        assert!(output.exists());
        assert!(!output.with_extension("raw").exists());
        std::fs::remove_file(&output).unwrap();
        std::fs::remove_file(output.with_extension("toml")).unwrap();
    }

    #[test]
    fn driver_registry_replaces_in_place_appends_and_retains() {
        let mut registry = CameraDriverRegistry::new();
        registry.replace_or_register(Box::new(MockPacketDriver));
        registry.replace_or_register(Box::new(MockBatchDriver));
        registry.replace_or_register(Box::new(MockPacketDriver));

        assert_eq!(registry.drivers().len(), 2);
        assert_eq!(registry.drivers()[0].driver_id(), "mock-packet");
        assert_eq!(registry.drivers()[1].driver_id(), "mock-batch");

        registry.retain(|driver| driver.driver_id() == "mock-batch");
        assert_eq!(registry.drivers().len(), 1);
        assert!(registry.driver("mock-packet").is_none());
        assert!(registry.driver("mock-batch").is_some());
    }

    #[test]
    fn driver_registry_enumerates_opens_and_spawns_both_stream_paths() {
        let mut registry = CameraDriverRegistry::new();
        registry.register(Box::new(MockPacketDriver));
        registry.register(Box::new(MockBatchDriver));

        let listed = registry.enumerate();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].device_id, "pkt-0");
        assert_eq!(listed[1].device_id, "batch-0");

        let pkt_opened = registry
            .open("mock-packet", Some("pkt-0"))
            .expect("open packet camera");
        let pkt_cfg = CameraConfig::for_capabilities(pkt_opened.capabilities());
        let pkt_ctrl = pkt_opened
            .spawn_pipeline(pkt_cfg, PipelineOptions::preview_only(320, 240))
            .expect("spawn native packet pipeline");
        pkt_ctrl.shutdown().expect("shutdown packet pipeline");

        let batch_opened = registry
            .open("mock-batch", None)
            .expect("open batch camera");
        let batch_cfg = CameraConfig::for_capabilities(batch_opened.capabilities());
        let batch_ctrl = batch_opened
            .spawn_pipeline(batch_cfg, PipelineOptions::preview_only(160, 120))
            .expect("spawn decoded batch pipeline");
        batch_ctrl.shutdown().expect("shutdown batch pipeline");
    }
}
