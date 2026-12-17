use serde::{Deserialize, Serialize};

pub const CTX_STREAM_METADATA: &str = "augur.stream_metadata";

/// Per-frame context bus key carrying [`SensorMonitoringV1`]. Host-written and
/// read-only for plugins. Absent whenever the host is not streaming from a
/// camera that can measure these values — see the type's docs.
pub const CTX_SENSOR_MONITORING: &str = "augur.sensor_monitoring";

/// Active region of interest in sensor pixel coordinates, mirrored from the
/// host camera config so plugins can restrict analysis to the effective sensor
/// window. A zero `width`/`height` means "use the full sensor".
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct RoiV1 {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// Host-published stream and sensor configuration metadata for the current
/// frame pass.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StreamMetadata {
    pub sensor_width: u16,
    pub sensor_height: u16,
    #[serde(default)]
    pub driver_id: String,
    #[serde(default)]
    pub source_is_virtual: bool,
    pub pixel_pitch_nm: f64,
    #[serde(default)]
    pub pixel_scale_calibrated: bool,
    pub acq_time_ms: u64,
    pub event_store_budget_bytes: usize,
    /// Whether live recordings persist the sensor-monitoring companion file.
    #[serde(default)]
    pub record_sensor_telemetry: bool,
    /// Active ROI from the host camera config.
    #[serde(default)]
    pub roi: RoiV1,
    /// Masked (dead/hot) pixels from the host camera config.
    #[serde(default)]
    pub masked_pixels: Vec<(u16, u16)>,
    /// Names of active sensor-side event filters that shape incoming events.
    #[serde(default)]
    pub active_filters: Vec<String>,
}

/// Absolute, sensor-measured counterparts to the abstract camera settings.
///
/// **Availability:** present only while the host streams from a camera with a
/// monitoring block. Replay, decoded imports and deterministic offline analysis
/// runs never carry it, because there is no device to ask — a plugin that needs
/// these values must treat them as optional and must not change its results
/// depending on their presence, or live and offline runs over the same data will
/// disagree.
///
/// A `None` field means the sensor cannot report that quantity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SensorMonitoringV1 {
    /// Measured pixel dead time (refractory period) in microseconds.
    #[serde(default)]
    pub pixel_dead_time_us: Option<f32>,
    /// Scene illumination in lux, integrated by the sensor.
    #[serde(default)]
    pub illumination_lux: Option<f32>,
    /// Sensor die temperature in degrees Celsius.
    #[serde(default)]
    pub temperature_c: Option<f32>,
    /// Absolute bias codes plus the factory defaults they offset from, keyed by
    /// bias identifier.
    #[serde(default)]
    pub bias_codes: Option<crate::control::SensorBiasReadbackV1>,
    /// Seconds since the host actually read these values from the sensor.
    #[serde(default)]
    pub age_s: f64,
}

#[cfg(test)]
mod stream_metadata_tests {
    use super::*;

    #[test]
    fn stream_metadata_round_trips_through_json() {
        let meta = StreamMetadata {
            sensor_width: 1280,
            sensor_height: 720,
            driver_id: "prophesee".into(),
            source_is_virtual: false,
            pixel_pitch_nm: 4_860.0,
            pixel_scale_calibrated: true,
            acq_time_ms: 50,
            event_store_budget_bytes: 100 * 1024 * 1024,
            record_sensor_telemetry: true,
            roi: RoiV1 {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            masked_pixels: vec![(3, 4)],
            active_filters: vec!["stc".into()],
        };
        let encoded = serde_json::to_vec(&meta).expect("encode");
        let decoded: StreamMetadata = serde_json::from_slice(&encoded).expect("decode");
        assert_eq!(decoded, meta);
        assert_eq!(CTX_STREAM_METADATA, "augur.stream_metadata");
    }

    #[test]
    fn stream_metadata_deserializes_without_source_identity_fields() {
        let legacy = serde_json::json!({
            "sensor_width": 640,
            "sensor_height": 480,
            "pixel_pitch_nm": 1000.0,
            "acq_time_ms": 50,
            "event_store_budget_bytes": 1024
        });
        let decoded: StreamMetadata =
            serde_json::from_value(legacy).expect("legacy metadata must deserialize");
        assert_eq!(decoded.driver_id, "");
        assert!(!decoded.source_is_virtual);
    }
}
