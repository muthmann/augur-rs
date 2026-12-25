use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{camera::CameraParameterValue, CameraError, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CameraConfig {
    pub biases: BiasConfig,
    pub roi: RoiConfig,
    pub pixel_mask: PixelMaskConfig,
    pub digital_filter: DigitalFilterConfig,
    #[serde(default)]
    pub external_triggers: ExternalTriggerConfig,
    /// Values of the settings a camera declares beyond the fields above. Keys
    /// that are missing here keep the camera's default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, CameraParameterValue>,
    #[serde(default)]
    pub global: GlobalSettingsConfig,
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            biases: BiasConfig::default(),
            roi: RoiConfig::full_frame(),
            pixel_mask: PixelMaskConfig::default(),
            digital_filter: DigitalFilterConfig::default(),
            external_triggers: ExternalTriggerConfig::default(),
            parameters: BTreeMap::new(),
            global: GlobalSettingsConfig::default(),
        }
    }
}

impl CameraConfig {
    pub fn for_capabilities(capabilities: &crate::camera::CameraCapabilities) -> Self {
        let mut config = Self::default();
        config.global.sensor_width = capabilities.geometry.width.max(1);
        config.global.sensor_height = capabilities.geometry.height.max(1);
        config.global.nm_per_pixel = capabilities
            .default_pixel_pitch_nm
            .unwrap_or(GlobalSettingsConfig::DEFAULT_NM_PER_PIXEL);
        config.roi =
            RoiConfig::full_frame_for(config.global.sensor_width, config.global.sensor_height);
        for spec in &capabilities.parameters.biases {
            config.biases.set(&spec.key, spec.default_offset);
        }
        for spec in &capabilities.extra_parameters {
            config
                .parameters
                .insert(spec.key.clone(), spec.default_value());
        }
        if let Some(ch) = capabilities.trigger_channels.first() {
            config.external_triggers.channel = ch.channel;
        }
        let filters = &capabilities.parameters.digital_filters;
        if filters.supports_stc && filters.stc_threshold_min_us > 0 {
            let max_us = filters
                .stc_threshold_max_us
                .max(filters.stc_threshold_min_us);
            config.digital_filter.stc_threshold_us = config
                .digital_filter
                .stc_threshold_us
                .clamp(filters.stc_threshold_min_us, max_us);
        }
        config
    }

    pub fn validate(&self, max_width: u16, max_height: u16) -> Result<()> {
        self.roi.validate(max_width, max_height)?;
        self.pixel_mask.validate(max_width, max_height)?;
        if self.digital_filter.stc_enabled && self.digital_filter.stc_threshold_us == 0 {
            return Err(CameraError::Config(
                "stc_threshold_us must be greater than 0".into(),
            ));
        }
        Ok(())
    }

    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        toml::from_str(&raw).map_err(|e| CameraError::Config(format!("failed to parse TOML: {e}")))
    }

    /// Reads a file for `camera`. Sensor size and pixel scale have no sensible
    /// default without a camera, so where the file leaves them out they come
    /// from `camera`. Returns the names of those fields.
    pub fn load_for_camera(
        path: impl AsRef<Path>,
        camera: &crate::camera::CameraCapabilities,
    ) -> Result<(Self, Vec<&'static str>)> {
        Self::load_with_sensor(
            path,
            camera.geometry.width.max(1),
            camera.geometry.height.max(1),
            camera.default_pixel_pitch_nm,
        )
    }

    /// Like [`Self::load_for_camera`], for a sensor known from elsewhere, such
    /// as the recording a sidecar belongs to.
    pub fn load_with_sensor(
        path: impl AsRef<Path>,
        width: u16,
        height: u16,
        pixel_pitch_nm: Option<f64>,
    ) -> Result<(Self, Vec<&'static str>)> {
        let raw = fs::read_to_string(path)?;
        let parse_error = |e| CameraError::Config(format!("failed to parse TOML: {e}"));
        let mut config: Self = toml::from_str(&raw).map_err(parse_error)?;
        let table: toml::Table = toml::from_str(&raw).map_err(parse_error)?;
        let global = table.get("global").and_then(toml::Value::as_table);
        let lacks = |key: &str| !global.is_some_and(|global| global.contains_key(key));

        let mut completed = Vec::new();
        if lacks("sensor_width") {
            config.global.sensor_width = width;
            completed.push("sensor_width");
        }
        if lacks("sensor_height") {
            config.global.sensor_height = height;
            completed.push("sensor_height");
        }
        if let Some(pitch) = pixel_pitch_nm.filter(|_| lacks("nm_per_pixel")) {
            config.global.nm_per_pixel = pitch;
            completed.push("nm_per_pixel");
        }
        Ok((config, completed))
    }

    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<()> {
        let encoded = toml::to_string_pretty(self)
            .map_err(|e| CameraError::Other(format!("failed to encode TOML: {e}")))?;
        fs::write(path, encoded)?;
        Ok(())
    }
}

/// A setting that a file leaves out takes its default, so a hand-written or
/// older file stays readable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GlobalSettingsConfig {
    pub nm_per_pixel: f64,
    /// Whether `nm_per_pixel` describes the sample plane of *this* setup.
    ///
    /// Behind any imaging optics the bare sensor pixel pitch is scaled by
    /// magnification, so measurements derived from it (scale bar, ruler) stay
    /// labelled as uncalibrated until someone confirms the calibrated scale.
    pub pixel_scale_calibrated: bool,
    pub sensor_width: u16,
    pub sensor_height: u16,
    pub acq_time_ms: u64,
    pub event_store_budget_mib: u64,
    pub preview_interval_ms: u64,
    pub point_cloud_interval_ms: u64,
    pub disk_writer_buffer_mib: u64,
    /// Persist the sensor-monitoring companion CSV with each camera recording.
    ///
    /// This is host-owned acquisition state. Keeping it in the configuration
    /// makes loading a named profile reproduce the recording behavior instead
    /// of only changing the visible camera registers.
    pub record_sensor_telemetry: bool,
}

impl GlobalSettingsConfig {
    pub const DEFAULT_NM_PER_PIXEL: f64 = 1_000.0;
    pub const DEFAULT_SENSOR_WIDTH: u16 = 640;
    pub const DEFAULT_SENSOR_HEIGHT: u16 = 480;
}

impl Default for GlobalSettingsConfig {
    fn default() -> Self {
        Self {
            nm_per_pixel: Self::DEFAULT_NM_PER_PIXEL,
            pixel_scale_calibrated: false,
            sensor_width: Self::DEFAULT_SENSOR_WIDTH,
            sensor_height: Self::DEFAULT_SENSOR_HEIGHT,
            acq_time_ms: 50,
            event_store_budget_mib: 100,
            preview_interval_ms: 33,
            point_cloud_interval_ms: 67,
            disk_writer_buffer_mib: 4,
            record_sensor_telemetry: false,
        }
    }
}

impl GlobalSettingsConfig {
    /// Return the effective host-safe values used by the runtime.
    pub fn normalized(mut self) -> Self {
        if !self.nm_per_pixel.is_finite() || self.nm_per_pixel <= 0.0 {
            self.nm_per_pixel = 1.0;
        }
        self.sensor_width = self.sensor_width.max(1);
        self.sensor_height = self.sensor_height.max(1);
        self.acq_time_ms = self.acq_time_ms.max(1);
        self.event_store_budget_mib = self.event_store_budget_mib.max(1);
        self.preview_interval_ms = self.preview_interval_ms.max(10);
        self.point_cloud_interval_ms = self.point_cloud_interval_ms.max(20);
        self.disk_writer_buffer_mib = self.disk_writer_buffer_mib.max(1);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct BiasConfig {
    #[serde(default)]
    pub diff_on: i32,
    #[serde(default)]
    pub diff_off: i32,
    #[serde(default)]
    pub fo: i32,
    #[serde(default)]
    pub hpf: i32,
    #[serde(default)]
    pub refr: i32,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, i32>,
}

impl BiasConfig {
    pub fn get(&self, key: &str) -> Option<i32> {
        match key {
            "diff_on" => Some(self.diff_on),
            "diff_off" => Some(self.diff_off),
            "fo" => Some(self.fo),
            "hpf" => Some(self.hpf),
            "refr" => Some(self.refr),
            _ => self.extra.get(key).copied(),
        }
    }

    pub fn get_mut_or_insert(&mut self, key: &str, default: i32) -> &mut i32 {
        match key {
            "diff_on" => &mut self.diff_on,
            "diff_off" => &mut self.diff_off,
            "fo" => &mut self.fo,
            "hpf" => &mut self.hpf,
            "refr" => &mut self.refr,
            _ => self.extra.entry(key.to_owned()).or_insert(default),
        }
    }

    pub fn set(&mut self, key: &str, value: i32) {
        *self.get_mut_or_insert(key, value) = value;
    }

    pub fn entries(&self) -> BTreeMap<String, i32> {
        let mut map = self.extra.clone();
        map.insert("diff_on".to_owned(), self.diff_on);
        map.insert("diff_off".to_owned(), self.diff_off);
        map.insert("fo".to_owned(), self.fo);
        map.insert("hpf".to_owned(), self.hpf);
        map.insert("refr".to_owned(), self.refr);
        map
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoiConfig {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl RoiConfig {
    pub fn full_frame() -> Self {
        Self::full_frame_for(
            GlobalSettingsConfig::DEFAULT_SENSOR_WIDTH,
            GlobalSettingsConfig::DEFAULT_SENSOR_HEIGHT,
        )
    }

    pub fn full_frame_for(width: u16, height: u16) -> Self {
        Self {
            x: 0,
            y: 0,
            width: width.max(1),
            height: height.max(1),
        }
    }

    pub fn validate(&self, max_width: u16, max_height: u16) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Err(CameraError::Config("ROI width/height must be > 0".into()));
        }
        let x_ok = self.x.saturating_add(self.width) <= max_width;
        let y_ok = self.y.saturating_add(self.height) <= max_height;
        if !x_ok || !y_ok {
            return Err(CameraError::Config(format!(
                "ROI [{},{} {}x{}] exceeds sensor bounds {}x{}",
                self.x, self.y, self.width, self.height, max_width, max_height
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PixelMaskConfig {
    #[serde(default, alias = "hot_pixels")]
    pub masked_pixels: Vec<(u16, u16)>,
    pub mask_file: Option<PathBuf>,
}

impl PixelMaskConfig {
    pub fn validate(&self, max_width: u16, max_height: u16) -> Result<()> {
        for &(x, y) in &self.masked_pixels {
            if x >= max_width || y >= max_height {
                return Err(CameraError::Config(format!(
                    "masked pixel ({x},{y}) outside sensor bounds {}x{}",
                    max_width, max_height
                )));
            }
        }
        Ok(())
    }

    /// Resolve explicit coordinates and an optional bitfield file into one
    /// immutable list of masked pixels.
    pub fn resolved_masked_pixels(&self, width: u16, height: u16) -> Result<Vec<(u16, u16)>> {
        self.validate(width, height)?;
        let mut pixels = self.masked_pixels.clone();

        if let Some(path) = &self.mask_file {
            let bytes = fs::read(path)?;
            let expected_size = (width as usize * height as usize).div_ceil(8);
            if bytes.len() != expected_size {
                return Err(CameraError::Config(format!(
                    "mask file '{}' has {} bytes, expected {} for {}x{} bitfield",
                    path.display(),
                    bytes.len(),
                    expected_size,
                    width,
                    height
                )));
            }

            for y in 0..height {
                for x in 0..width {
                    let index = y as usize * width as usize + x as usize;
                    if (bytes[index / 8] >> (index % 8)) & 1 == 1 {
                        pixels.push((x, y));
                    }
                }
            }
        }

        let mut seen = HashSet::new();
        pixels.retain(|pixel| seen.insert(*pixel));
        Ok(pixels)
    }

    pub fn to_bitfield(&self, width: u16, height: u16) -> Result<Vec<u8>> {
        let total_bits = width as usize * height as usize;
        let mut bits = vec![0_u8; total_bits.div_ceil(8)];
        for (x, y) in self.resolved_masked_pixels(width, height)? {
            let idx = y as usize * width as usize + x as usize;
            let byte = idx / 8;
            let bit = idx % 8;
            bits[byte] |= 1_u8 << bit;
        }
        Ok(bits)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DigitalFilterConfig {
    pub stc_enabled: bool,
    pub stc_threshold_us: u32,
    pub trail_enabled: bool,
}

impl Default for DigitalFilterConfig {
    fn default() -> Self {
        Self {
            stc_enabled: false,
            stc_threshold_us: 1_000,
            trail_enabled: false,
        }
    }
}

/// External hardware trigger input. When enabled, the sensor inserts
/// external trigger edge events into the stream on the selected channel,
/// timestamped on the same clock as change-detection events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ExternalTriggerConfig {
    pub enabled: bool,
    pub channel: u8,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn global_settings_missing_from_a_file_take_their_defaults() {
        let encoded = toml::to_string(&CameraConfig::default()).unwrap();
        let shortened: String = encoded
            .lines()
            .filter(|line| !line.starts_with("event_store_budget_mib"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_ne!(encoded, shortened);
        let config: CameraConfig = toml::from_str(&shortened).unwrap();
        assert_eq!(config.global, GlobalSettingsConfig::default());
    }

    #[test]
    fn a_file_without_a_sensor_size_takes_it_from_the_camera() {
        let path =
            std::env::temp_dir().join(format!("augur-old-config-{}.toml", std::process::id()));
        let encoded = toml::to_string(&CameraConfig::default()).unwrap();
        let old = encoded.split("[global]").next().unwrap();
        fs::write(&path, old).unwrap();
        let (config, completed) =
            CameraConfig::load_with_sensor(&path, 1280, 720, Some(4_860.0)).unwrap();
        assert_eq!(config.global.sensor_width, 1280);
        assert_eq!(config.global.sensor_height, 720);
        assert_eq!(config.global.nm_per_pixel, 4_860.0);
        assert_eq!(completed, ["sensor_width", "sensor_height", "nm_per_pixel"]);

        fs::write(&path, format!("{old}[global]\nsensor_width = 640\n")).unwrap();
        let (config, completed) = CameraConfig::load_with_sensor(&path, 1280, 720, None).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(config.global.sensor_width, 640);
        assert_eq!(config.global.sensor_height, 720);
        assert_eq!(completed, ["sensor_height"]);
    }

    fn temporary_mask_path(label: &str) -> PathBuf {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "augur-mask-{label}-{}-{}.bin",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn parses_hot_pixels_alias() {
        let cfg: CameraConfig = toml::from_str(
            r#"
            [biases]
            diff_on = 0
            diff_off = 0
            fo = 0
            hpf = 0
            refr = 0

            [roi]
            x = 0
            y = 0
            width = 1280
            height = 720

            [pixel_mask]
            hot_pixels = [[10, 20], [30, 40]]

            [digital_filter]
            stc_enabled = false
            stc_threshold_us = 1000
            trail_enabled = false
            "#,
        )
        .expect("valid toml");

        assert_eq!(cfg.pixel_mask.masked_pixels, vec![(10, 20), (30, 40)]);
        assert_eq!(cfg.global, GlobalSettingsConfig::default());
    }

    #[test]
    fn generic_validate_allows_non_exclusive_filters_and_arbitrary_trigger_channels() {
        let cfg = CameraConfig {
            digital_filter: DigitalFilterConfig {
                stc_enabled: true,
                stc_threshold_us: 1_000,
                trail_enabled: true,
            },
            external_triggers: ExternalTriggerConfig {
                enabled: true,
                channel: 2,
            },
            ..CameraConfig::default()
        };

        cfg.validate(
            GlobalSettingsConfig::DEFAULT_SENSOR_WIDTH,
            GlobalSettingsConfig::DEFAULT_SENSOR_HEIGHT,
        )
        .expect("generic config validation must not encode IMX636 constraints");
    }

    #[test]
    fn generic_validate_rejects_zero_stc_threshold_when_stc_enabled() {
        let cfg = CameraConfig {
            digital_filter: DigitalFilterConfig {
                stc_enabled: true,
                stc_threshold_us: 0,
                trail_enabled: false,
            },
            ..CameraConfig::default()
        };

        let err = cfg
            .validate(
                GlobalSettingsConfig::DEFAULT_SENSOR_WIDTH,
                GlobalSettingsConfig::DEFAULT_SENSOR_HEIGHT,
            )
            .expect_err("must reject zero STC threshold when enabled");
        assert!(err.to_string().contains("stc_threshold_us"));
    }

    #[test]
    fn bias_config_preserves_extra_keys_through_toml_roundtrip() {
        let mut biases = BiasConfig::default();
        biases.set("diff_on", 12);
        biases.set("custom_threshold", 42);
        let parameters = BTreeMap::from([
            (
                "exposure_us".to_owned(),
                CameraParameterValue::Integer(4_000),
            ),
            ("low_power".to_owned(), CameraParameterValue::Switch(true)),
            (
                "readout".to_owned(),
                CameraParameterValue::Choice("fast".into()),
            ),
        ]);
        assert_eq!(biases.get("custom_threshold"), Some(42));
        assert_eq!(biases.entries().get("custom_threshold"), Some(&42));

        let cfg = CameraConfig {
            biases,
            parameters: parameters.clone(),
            ..CameraConfig::default()
        };
        let encoded = toml::to_string_pretty(&cfg).expect("encode config");
        let decoded: CameraConfig = toml::from_str(&encoded).expect("decode config");
        assert_eq!(decoded.parameters, parameters);
        assert_eq!(decoded.biases.diff_on, 12);
        assert_eq!(decoded.biases.get("custom_threshold"), Some(42));
    }

    #[test]
    fn camera_config_for_capabilities_seeds_geometry_and_defaults() {
        use crate::camera::{
            BiasParameterSpec, CameraCapabilities, CameraParameterKind, CameraParameterSchema,
            CameraParameterSpec, DigitalFilterCapabilities, PixelMaskCapabilities, SensorGeometry,
            SensorMonitoringCapabilities, TriggerChannelSpec,
        };

        let caps = CameraCapabilities {
            geometry: SensorGeometry::new(346, 260),
            default_pixel_pitch_nm: Some(18_500.0),
            supports_roi: true,
            pixel_mask: PixelMaskCapabilities::default(),
            trigger_channels: vec![TriggerChannelSpec {
                channel: 3,
                label: "Trigger In".into(),
                description: String::new(),
            }],
            triggers_changeable_while_streaming: true,
            monitoring: SensorMonitoringCapabilities::default(),
            parameters: CameraParameterSchema {
                biases_summary: String::new(),
                biases: vec![BiasParameterSpec {
                    key: "custom_bias".into(),
                    label: "Custom".into(),
                    description: String::new(),
                    min: -10,
                    max: 20,
                    default_offset: 7,
                    monitored_quantity: None,
                }],
                digital_filters: DigitalFilterCapabilities {
                    supports_stc: true,
                    stc_threshold_min_us: 2_000,
                    stc_threshold_max_us: 50_000,
                    ..Default::default()
                },
            },
            extra_parameters: vec![CameraParameterSpec {
                key: "low_power".into(),
                label: "Low power".into(),
                description: String::new(),
                kind: CameraParameterKind::Switch { default: true },
            }],
        };

        let cfg = CameraConfig::for_capabilities(&caps);
        assert_eq!(cfg.global.sensor_width, 346);
        assert_eq!(cfg.global.sensor_height, 260);
        assert_eq!(cfg.global.nm_per_pixel, 18_500.0);
        assert_eq!(
            cfg.parameters.get("low_power"),
            Some(&CameraParameterValue::Switch(true))
        );
        assert_eq!(
            (cfg.roi.x, cfg.roi.y, cfg.roi.width, cfg.roi.height),
            (0, 0, 346, 260)
        );
        assert_eq!(cfg.biases.get("custom_bias"), Some(7));
        assert_eq!(cfg.external_triggers.channel, 3);
        assert_eq!(cfg.digital_filter.stc_threshold_us, 2_000);
    }

    #[test]
    fn pixel_mask_resolution_merges_and_deduplicates_file_pixels() {
        let path = temporary_mask_path("resolution");
        // 4x2 pixels: file masks (1,0) and (3,1).
        fs::write(&path, [0b1000_0010]).expect("mask fixture");
        let mask = PixelMaskConfig {
            masked_pixels: vec![(1, 0), (2, 1)],
            mask_file: Some(path.clone()),
        };

        assert_eq!(
            mask.resolved_masked_pixels(4, 2).expect("resolved mask"),
            vec![(1, 0), (2, 1), (3, 1)]
        );
        assert_eq!(
            mask.to_bitfield(4, 2).expect("resolved bitfield"),
            vec![0b1100_0010]
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn pixel_mask_resolution_rejects_wrong_bitfield_size() {
        let path = temporary_mask_path("size");
        fs::write(&path, [0_u8; 2]).expect("mask fixture");
        let mask = PixelMaskConfig {
            masked_pixels: Vec::new(),
            mask_file: Some(path.clone()),
        };

        let error = mask
            .resolved_masked_pixels(4, 2)
            .expect_err("wrong-sized bitfield must fail");
        assert!(error.to_string().contains("expected 1"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn global_settings_round_trip_through_toml() {
        let cfg = CameraConfig {
            global: GlobalSettingsConfig {
                nm_per_pixel: 42.5,
                pixel_scale_calibrated: true,
                sensor_width: 640,
                sensor_height: 480,
                acq_time_ms: 75,
                event_store_budget_mib: 256,
                preview_interval_ms: 40,
                point_cloud_interval_ms: 90,
                disk_writer_buffer_mib: 8,
                record_sensor_telemetry: true,
            },
            ..CameraConfig::default()
        };

        let encoded = toml::to_string_pretty(&cfg).expect("camera config must serialize");
        let decoded: CameraConfig = toml::from_str(&encoded).expect("camera config must parse");

        assert_eq!(decoded.global, cfg.global);
    }

    #[test]
    fn global_settings_normalization_matches_runtime_minima() {
        let normalized = GlobalSettingsConfig {
            nm_per_pixel: 0.0,
            sensor_width: 0,
            sensor_height: 0,
            acq_time_ms: 0,
            event_store_budget_mib: 0,
            preview_interval_ms: 0,
            point_cloud_interval_ms: 0,
            disk_writer_buffer_mib: 0,
            ..GlobalSettingsConfig::default()
        }
        .normalized();

        assert_eq!(normalized.nm_per_pixel, 1.0);
        assert_eq!(normalized.sensor_width, 1);
        assert_eq!(normalized.sensor_height, 1);
        assert_eq!(normalized.acq_time_ms, 1);
        assert_eq!(normalized.event_store_budget_mib, 1);
        assert_eq!(normalized.preview_interval_ms, 10);
        assert_eq!(normalized.point_cloud_interval_ms, 20);
        assert_eq!(normalized.disk_writer_buffer_mib, 1);
    }

    #[test]
    fn global_settings_normalization_preserves_positive_fractional_pixel_scales() {
        for value in [0.1, 0.25, 42.5] {
            let normalized = GlobalSettingsConfig {
                nm_per_pixel: value,
                ..GlobalSettingsConfig::default()
            }
            .normalized();
            assert_eq!(normalized.nm_per_pixel, value);
        }
        for value in [0.0, -0.25, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let normalized = GlobalSettingsConfig {
                nm_per_pixel: value,
                ..GlobalSettingsConfig::default()
            }
            .normalized();
            assert_eq!(normalized.nm_per_pixel, 1.0);
        }
    }

    #[test]
    fn old_toml_without_global_uses_defaults() {
        let cfg: CameraConfig = toml::from_str(
            r#"
            [biases]
            diff_on = 1
            diff_off = 2
            fo = 3
            hpf = 4
            refr = 5

            [roi]
            x = 0
            y = 0
            width = 1280
            height = 720

            [pixel_mask]
            masked_pixels = []

            [digital_filter]
            stc_enabled = false
            stc_threshold_us = 1000
            trail_enabled = false
            "#,
        )
        .expect("legacy toml without global must load");

        assert_eq!(cfg.global, GlobalSettingsConfig::default());
        // A config written before calibration provenance existed cannot claim
        // to be calibrated.
        assert!(!cfg.global.pixel_scale_calibrated);
        assert_eq!(cfg.external_triggers, ExternalTriggerConfig::default());
    }
}
