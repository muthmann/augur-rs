use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::Path,
};

use gethostname::gethostname;
use serde::{Deserialize, Serialize};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

use crate::{camera::DeviceInfo, config::CameraConfig, CameraError, Result};

const HEADER_KEYS: &[&str] = &[
    "serial_number",
    "system_id",
    "firmware_version",
    "sensor_compatible",
    "driver_id",
    "source_is_virtual",
    "augur_version",
    "recording_date",
    "recording_hostname",
    "pixel_pitch_nm",
];

const NON_HEADER_KEYS: &[&str] = &[
    "recording_duration_us",
    "total_events",
    "reader_stall_events",
    "reader_stall_max_us",
    "reader_stall_total_us",
    "driver_packets_dropped",
    "triggers_not_recorded",
    "events_outside_sensor",
    "events_moved_in_time",
    "finished",
    "settings_changes",
    "experiment_id",
    "operator",
    "notes",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl RecordingAnnotations {
    pub fn normalized(mut self) -> Self {
        self.experiment_id = normalize_optional(self.experiment_id);
        self.operator = normalize_optional(self.operator);
        self.notes = normalize_optional(self.notes);
        self
    }
}

/// Camera settings that took effect during a recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsChange {
    /// Host time since the start of the pipeline.
    pub elapsed_us: u64,
    /// Payload bytes that had arrived by then. The change shows up in the
    /// events shortly after this position.
    pub raw_data_offset: u64,
    #[serde(flatten)]
    pub config: CameraConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecordingMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensor_compatible: Option<String>,
    /// Stable ID of the driver that actually opened the recording source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_id: Option<String>,
    /// Whether that driver represents a virtual/simulated source. `None` is
    /// retained for sidecars written before provenance was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_is_virtual: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub augur_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixel_pitch_nm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_duration_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_events: Option<u64>,
    /// How often the recording path could not accept the next packet because
    /// the raw-buffer pool was empty. `Some(0)` is the self-describing
    /// "recorded without a single stall" statement; `None` means the writer did
    /// not report integrity at all (older recordings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_stall_events: Option<u64>,
    /// Longest single wait for a free raw buffer. Non-zero means the camera
    /// FIFO may have overflowed for that long, i.e. the file may have a gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_stall_max_us: Option<u64>,
    /// Total time the recording path spent unable to accept data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_stall_total_us: Option<u64>,
    /// Packets the camera driver lost before the host could read them. `None`
    /// means the driver keeps no count, not that nothing was lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_packets_dropped: Option<u64>,
    /// Trigger edges that arrived during the recording but are missing from
    /// the file, because its format stores no triggers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triggers_not_recorded: Option<u64>,
    /// Events that were left out of a decoded recording because their pixel
    /// does not exist on the sensor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events_outside_sensor: Option<u64>,
    /// Events of a decoded recording that were stored with the time of the
    /// event before them, because the camera reported an earlier time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events_moved_in_time: Option<u64>,
    /// `false` from the start of a recording until it was closed properly. A
    /// file that still says so ended with a crash or a power cut: its last
    /// seconds may be missing. `None` in recordings from older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<bool>,
    #[serde(default, skip_serializing_if = "annotations_are_empty")]
    pub annotations: RecordingAnnotations,
    /// Settings that were applied while the recording was running, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings_changes: Vec<SettingsChange>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, String>,
}

impl RecordingMetadata {
    pub fn from_context(device: &DeviceInfo, config: &CameraConfig) -> Self {
        Self {
            serial_number: normalize_optional(device.serial.clone()),
            system_id: build_system_id(device),
            firmware_version: normalize_optional(device.firmware.clone()),
            sensor_compatible: normalize_optional(device.compatible.clone()),
            augur_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            recording_date: recording_date_now_utc(),
            recording_hostname: normalize_optional(Some(
                gethostname().to_string_lossy().into_owned(),
            )),
            pixel_pitch_nm: config
                .global
                .nm_per_pixel
                .is_finite()
                .then_some(config.global.nm_per_pixel),
            ..Self::default()
        }
    }

    pub fn with_annotations(mut self, annotations: RecordingAnnotations) -> Self {
        self.annotations = annotations.normalized();
        self
    }

    pub fn with_driver_provenance(
        mut self,
        driver_id: impl Into<String>,
        source_is_virtual: bool,
    ) -> Self {
        self.driver_id = normalize_optional(Some(driver_id.into()));
        self.source_is_virtual = Some(source_is_virtual);
        self
    }

    pub fn to_header_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        push_header_line(&mut lines, "serial_number", self.serial_number.as_deref());
        push_header_line(&mut lines, "system_id", self.system_id.as_deref());
        push_header_line(
            &mut lines,
            "firmware_version",
            self.firmware_version.as_deref(),
        );
        push_header_line(
            &mut lines,
            "sensor_compatible",
            self.sensor_compatible.as_deref(),
        );
        push_header_line(&mut lines, "driver_id", self.driver_id.as_deref());
        if let Some(source_is_virtual) = self.source_is_virtual {
            lines.push(format!("% source_is_virtual {source_is_virtual}"));
        }
        push_header_line(&mut lines, "augur_version", self.augur_version.as_deref());
        push_header_line(&mut lines, "recording_date", self.recording_date.as_deref());
        push_header_line(
            &mut lines,
            "recording_hostname",
            self.recording_hostname.as_deref(),
        );
        if let Some(pixel_pitch_nm) = self.pixel_pitch_nm {
            lines.push(format!("% pixel_pitch_nm {pixel_pitch_nm}"));
        }
        for (key, value) in &self.extra {
            if HEADER_KEYS.contains(&key.as_str()) || NON_HEADER_KEYS.contains(&key.as_str()) {
                continue;
            }
            lines.push(format!("% {key} {value}"));
        }
        lines
    }

    pub fn from_header_lines<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut metadata = Self::default();
        for (key, value) in pairs {
            let key = key.into();
            let value = value.into();
            if key.eq_ignore_ascii_case("serial_number") {
                metadata.serial_number = normalize_optional(Some(value));
            } else if key.eq_ignore_ascii_case("system_id") {
                if value.trim().chars().all(|c| c.is_ascii_digit()) {
                    metadata.extra.insert(key, value);
                } else {
                    metadata.system_id = normalize_optional(Some(value));
                }
            } else if key.eq_ignore_ascii_case("firmware_version") {
                metadata.firmware_version = normalize_optional(Some(value));
            } else if key.eq_ignore_ascii_case("sensor_compatible") {
                metadata.sensor_compatible = normalize_optional(Some(value));
            } else if key.eq_ignore_ascii_case("driver_id") {
                metadata.driver_id = normalize_optional(Some(value));
            } else if key.eq_ignore_ascii_case("source_is_virtual") {
                if value.trim().eq_ignore_ascii_case("true") {
                    metadata.source_is_virtual = Some(true);
                } else if value.trim().eq_ignore_ascii_case("false") {
                    metadata.source_is_virtual = Some(false);
                } else {
                    metadata.extra.insert(key, value);
                }
            } else if key.eq_ignore_ascii_case("augur_version") {
                metadata.augur_version = normalize_optional(Some(value));
            } else if key.eq_ignore_ascii_case("recording_date") || key.eq_ignore_ascii_case("date")
            {
                metadata.recording_date = normalize_optional(Some(value));
            } else if key.eq_ignore_ascii_case("recording_hostname") {
                metadata.recording_hostname = normalize_optional(Some(value));
            } else if key.eq_ignore_ascii_case("pixel_pitch_nm") {
                match value.trim().parse::<f64>() {
                    Ok(pixel_pitch_nm) if pixel_pitch_nm.is_finite() => {
                        metadata.pixel_pitch_nm = Some(pixel_pitch_nm);
                    }
                    _ => {
                        metadata.extra.insert(key, value);
                    }
                }
            } else {
                metadata.extra.insert(key, value);
            }
        }
        metadata
    }

    pub fn update_timing(&mut self, recording_duration_us: Option<u64>, total_events: u64) {
        self.recording_duration_us = Some(recording_duration_us.unwrap_or(0));
        self.total_events = Some(total_events);
    }

    /// Records how the recording path behaved, so a file states its own
    /// completeness instead of leaving it to be inferred.
    pub fn update_integrity(&mut self, stall_events: u64, stall_max_us: u64, stall_total_us: u64) {
        self.reader_stall_events = Some(stall_events);
        self.reader_stall_max_us = Some(stall_max_us);
        self.reader_stall_total_us = Some(stall_total_us);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingSidecar {
    #[serde(flatten)]
    pub config: CameraConfig,
    #[serde(default)]
    pub metadata: RecordingMetadata,
}

impl RecordingSidecar {
    pub fn new(config: CameraConfig, metadata: RecordingMetadata) -> Self {
        Self { config, metadata }
    }

    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self> {
        let encoded = std::fs::read_to_string(path)?;
        toml::from_str(&encoded)
            .map_err(|e| CameraError::Config(format!("failed to parse TOML: {e}")))
    }

    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<()> {
        let encoded = toml::to_string_pretty(self)
            .map_err(|e| CameraError::Other(format!("failed to encode TOML: {e}")))?;
        // Written next to the old file and then swapped in. A full drive or a
        // crash leaves the old sidecar in place instead of an empty one.
        let path = path.as_ref();
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".tmp");
        let temporary = Path::new(&temporary);
        let written = File::create(temporary)
            .and_then(|mut file| {
                file.write_all(encoded.as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| swap_in(temporary, path));
        if written.is_err() {
            let _ = fs::remove_file(temporary);
        }
        written?;
        Ok(())
    }

    pub fn save_new_to_path(&self, path: impl AsRef<Path>) -> Result<()> {
        let encoded = toml::to_string_pretty(self)
            .map_err(|e| CameraError::Other(format!("failed to encode TOML: {e}")))?;
        let path = path.as_ref();
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        if let Err(err) = file.write_all(encoded.as_bytes()) {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(err.into());
        }
        Ok(())
    }
}

/// Puts `new` in the place of `path`. On Windows a virus scanner or a backup
/// program can hold a fresh file for a moment, which makes the swap fail.
fn swap_in(new: &Path, path: &Path) -> std::io::Result<()> {
    let retries = if cfg!(windows) { 20 } else { 0 };
    for _ in 0..retries {
        if fs::rename(new, path).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    fs::rename(new, path)
}

fn annotations_are_empty(annotations: &RecordingAnnotations) -> bool {
    annotations == &RecordingAnnotations::default()
}

fn normalize_optional(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then_some(trimmed.to_owned())
    })
}

fn recording_date_now_utc() -> Option<String> {
    OffsetDateTime::now_utc().format(&Rfc3339).ok()
}

fn build_system_id(device: &DeviceInfo) -> Option<String> {
    match (
        normalize_optional(Some(device.vendor.clone())),
        normalize_optional(Some(device.model.clone())),
    ) {
        (Some(vendor), Some(model)) => Some(format!("{vendor} {model}")),
        (Some(vendor), None) => Some(vendor),
        (None, Some(model)) => Some(model),
        (None, None) => None,
    }
}

fn push_header_line(lines: &mut Vec<String>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        lines.push(format!("% {key} {value}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_pairs(lines: &[String]) -> Vec<(String, String)> {
        lines
            .iter()
            .map(|line| {
                let rest = line
                    .strip_prefix("% ")
                    .expect("header lines must start with `% `");
                let (key, value) = rest
                    .split_once(' ')
                    .expect("header lines must contain a key and value");
                (key.to_owned(), value.to_owned())
            })
            .collect()
    }

    #[test]
    fn round_trips_header_fields_and_unknown_extra_lines() {
        let mut metadata = RecordingMetadata {
            serial_number: Some("00a1b2c3d4e5f678".into()),
            system_id: Some("Prophesee EVK4".into()),
            firmware_version: Some("0x040200".into()),
            sensor_compatible: Some("imx636,ccam5_gen42".into()),
            driver_id: Some("prophesee-evk4".into()),
            source_is_virtual: Some(false),
            augur_version: Some("0.2.0".into()),
            recording_date: Some("2026-04-01T14:30:00Z".into()),
            recording_hostname: Some("lab-workstation-03".into()),
            pixel_pitch_nm: Some(4_860.0),
            recording_duration_us: Some(25_000_000),
            total_events: Some(4_200_000),
            annotations: RecordingAnnotations {
                experiment_id: Some("exp-42".into()),
                operator: Some("Ada".into()),
                notes: Some("test".into()),
            },
            ..RecordingMetadata::default()
        };
        metadata.extra.insert("beamline".into(), "B03".into());

        let header_lines = metadata.to_header_lines();
        assert!(header_lines.contains(&"% beamline B03".to_owned()));
        assert!(header_lines.contains(&"% driver_id prophesee-evk4".to_owned()));
        assert!(header_lines.contains(&"% source_is_virtual false".to_owned()));
        assert!(!header_lines
            .iter()
            .any(|line| line.contains("recording_duration_us")));
        assert!(!header_lines
            .iter()
            .any(|line| line.contains("experiment_id")));

        let parsed = RecordingMetadata::from_header_lines(header_pairs(&header_lines));
        assert_eq!(parsed.serial_number, metadata.serial_number);
        assert_eq!(parsed.system_id, metadata.system_id);
        assert_eq!(parsed.firmware_version, metadata.firmware_version);
        assert_eq!(parsed.sensor_compatible, metadata.sensor_compatible);
        assert_eq!(parsed.driver_id, metadata.driver_id);
        assert_eq!(parsed.source_is_virtual, metadata.source_is_virtual);
        assert_eq!(parsed.augur_version, metadata.augur_version);
        assert_eq!(parsed.recording_date, metadata.recording_date);
        assert_eq!(parsed.recording_hostname, metadata.recording_hostname);
        assert_eq!(parsed.pixel_pitch_nm, metadata.pixel_pitch_nm);
        assert_eq!(parsed.extra.get("beamline"), Some(&"B03".to_owned()));
        assert_eq!(parsed.recording_duration_us, None);
        assert_eq!(parsed.total_events, None);
        assert_eq!(parsed.annotations, RecordingAnnotations::default());
    }

    #[test]
    fn parses_case_insensitive_standard_keys_and_keeps_numeric_system_id_extra() {
        let parsed = RecordingMetadata::from_header_lines([
            ("Date", "2020-09-25 07:48:29"),
            ("firmware_version", "3.2.3"),
            ("system_ID", "48"),
            ("integrator_name", "Prophesee"),
        ]);

        assert_eq!(
            parsed.recording_date.as_deref(),
            Some("2020-09-25 07:48:29")
        );
        assert_eq!(parsed.firmware_version.as_deref(), Some("3.2.3"));
        assert_eq!(
            parsed.extra.get("system_ID").map(String::as_str),
            Some("48")
        );
        assert_eq!(
            parsed.extra.get("integrator_name").map(String::as_str),
            Some("Prophesee")
        );
        assert!(parsed.system_id.is_none());
    }

    #[test]
    fn driver_provenance_round_trips_and_old_sidecars_remain_compatible() {
        let sidecar = RecordingSidecar::new(
            CameraConfig::default(),
            RecordingMetadata::default().with_driver_provenance("simulated", true),
        );
        let encoded = toml::to_string_pretty(&sidecar).expect("sidecar must encode");
        let decoded: RecordingSidecar = toml::from_str(&encoded).expect("sidecar must decode");
        assert_eq!(decoded.metadata.driver_id.as_deref(), Some("simulated"));
        assert_eq!(decoded.metadata.source_is_virtual, Some(true));
        let physical = RecordingMetadata::default().with_driver_provenance("hardware", false);
        let encoded = toml::to_string_pretty(&physical).unwrap();
        assert!(encoded.contains("source_is_virtual = false"));
        let decoded: RecordingMetadata = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.source_is_virtual, Some(false));

        let legacy = toml::to_string_pretty(&RecordingSidecar::new(
            CameraConfig::default(),
            RecordingMetadata::default(),
        ))
        .expect("legacy-shaped sidecar must encode");
        assert!(!legacy.contains("driver_id"));
        assert!(!legacy.contains("source_is_virtual"));
        let decoded: RecordingSidecar =
            toml::from_str(&legacy).expect("missing provenance fields must default");
        assert_eq!(decoded.metadata.driver_id, None);
        assert_eq!(decoded.metadata.source_is_virtual, None);
    }

    #[test]
    fn sidecar_toml_keeps_camera_config_compatible() {
        let config = CameraConfig::default();
        let mut metadata = RecordingMetadata::default();
        metadata.update_timing(Some(25_000_000), 4_200_000);
        metadata.annotations = RecordingAnnotations {
            operator: Some("Ada".into()),
            ..RecordingAnnotations::default()
        };
        let sidecar = RecordingSidecar::new(config.clone(), metadata);

        let encoded = toml::to_string_pretty(&sidecar).expect("sidecar must encode");
        let decoded_config: CameraConfig =
            toml::from_str(&encoded).expect("camera config must ignore metadata table");
        let decoded_toml: toml::Value = toml::from_str(&encoded).expect("TOML must parse");

        assert_eq!(decoded_config.global, config.global);
        assert_eq!(
            decoded_toml["metadata"]["total_events"].as_integer(),
            Some(4_200_000)
        );
        assert_eq!(
            decoded_toml["metadata"]["annotations"]["operator"].as_str(),
            Some("Ada")
        );
    }
}
