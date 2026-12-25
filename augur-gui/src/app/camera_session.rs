use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{mpsc, OnceLock},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use time::{format_description::well_known::Rfc3339, OffsetDateTime, UtcOffset};

use augur_core::{
    camera::CameraDriverRegistry,
    config::{CameraConfig, GlobalSettingsConfig},
    pipeline::PipelineController,
};
use augur_plugin_api::{
    BiasCodeReadbackV1, CameraConfigurationProvenanceV1, CameraConfigurationSnapshotV1,
    CameraConfigurationSourceV1, CameraDigitalFilterV1, CameraExternalTriggerV1,
    CameraGlobalSettingsV1, HostCommand, HostCommandOutcome, HostCommandReply,
    SensorBiasReadbackV1,
};

use crate::{
    profile_store::{ProfileStore, PROFILE_SCHEMA_VERSION},
    viewer_widget::{AppMode, ViewerState},
};

use super::*;

/// Maps only the active camera's declared bias readback onto the
/// vendor-neutral plugin-facing type. Unknown legacy fields must not appear as
/// plausible zero readings for a source that never declared them.
pub(super) fn sensor_bias_readback_v1(
    readback: &augur_core::camera::BiasReadback,
    capabilities: &augur_core::camera::CameraCapabilities,
) -> SensorBiasReadbackV1 {
    let mut biases = BTreeMap::new();
    for spec in &capabilities.parameters.biases {
        if let Some((current, factory_default)) = readback.code_by_key(&spec.key) {
            biases.insert(
                spec.key.clone(),
                BiasCodeReadbackV1 {
                    current,
                    factory_default,
                },
            );
        }
    }
    SensorBiasReadbackV1 { biases }
}

#[derive(Debug)]
pub(super) struct PluginRecordingSession {
    pub(super) source_plugin_id: String,
    pub(super) run_id: String,
    pub(super) raw_path: PathBuf,
    /// The `StartRecording` request, already answered with `RecordingStarted`.
    pub(super) start_request_id: u64,
    /// The plugin's own `StopRecording`, if the plugin ended the run. `None`
    /// when the operator pressed Stop or the pipeline failed — the finalize
    /// receipt is then delivered under `start_request_id` as a best-effort
    /// end-of-run notification, since `PluginControlInbox` carries no
    /// unsolicited host events. The runtime's reply cache is write-once, so
    /// that fallback cannot displace the cached `RecordingStarted`.
    pub(super) stop_request_id: Option<u64>,
}

impl PluginRecordingSession {
    pub(super) fn receipt_request_id(&self) -> u64 {
        self.stop_request_id.unwrap_or(self.start_request_id)
    }
}

#[derive(Debug)]
pub(super) struct PluginRecordingFinalizeResult {
    pub(super) source_plugin_id: String,
    pub(super) reply: HostCommandReply,
    /// Only a plugin-requested stop that finalized cleanly returns the host to
    /// live preview. An operator Stop or a pipeline failure must leave the
    /// device closed.
    pub(super) auto_restart_preview: bool,
}

#[derive(Debug)]
pub(super) struct PluginRecordingFinalizeTask {
    pub(super) rx: mpsc::Receiver<PluginRecordingFinalizeResult>,
}

#[derive(Debug, Clone)]
pub(super) struct CameraConfigurationSession {
    pub(super) owner_plugin_id: String,
    pub(super) original: CameraConfig,
    pub(super) applied: CameraConfigurationSnapshotV1,
    pub(super) provenance: CameraConfigurationProvenanceV1,
}

#[derive(Debug)]
pub(super) enum PendingCameraConfigurationKind {
    Apply(Box<PendingCameraConfigurationApply>),
    /// The requested configuration failed readback and the host has applied
    /// the pre-run configuration again. The original rejection is returned
    /// only after that rollback has its own fresh readback.
    RollbackAfterFailedApply {
        rejection_code: String,
        rejection_message: String,
    },
    Restore,
}

#[derive(Debug)]
pub(super) struct PendingCameraConfigurationApply {
    /// Configuration active immediately before this apply. A failed update
    /// rolls back here, while the session's original remains available for the
    /// final explicit restore.
    pub(super) rollback: CameraConfig,
    pub(super) original: CameraConfig,
    pub(super) snapshot: CameraConfigurationSnapshotV1,
    pub(super) provenance: CameraConfigurationProvenanceV1,
}

#[derive(Debug)]
pub(super) struct PendingCameraConfiguration {
    pub(super) source_plugin_id: String,
    pub(super) request_id: u64,
    pub(super) expected: CameraConfig,
    pub(super) required_generation: u64,
    pub(super) submitted_at: Instant,
    pub(super) kind: PendingCameraConfigurationKind,
}

/// How long the host waits for a monitoring read that confirms a camera
/// configuration. The control thread re-reads the bias block immediately after
/// a reconfigure, so this is many times the expected latency.
pub(super) const CAMERA_CONFIGURATION_READBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Programmed code for one bias, the way the sensor computes it: the per-unit
/// factory trim plus the configured offset, saturated into the 8-bit register.
/// Mirrors `Imx636::encode_bias` so the host can say what it expects to read
/// back before it reads it.
pub(super) fn expected_bias_code(factory_default: u8, offset: i32) -> u8 {
    (factory_default as i32 + offset).clamp(0, 255) as u8
}

pub(super) fn camera_configuration_snapshot(
    config: &CameraConfig,
    driver_id: Option<&str>,
) -> CameraConfigurationSnapshotV1 {
    CameraConfigurationSnapshotV1 {
        schema_version: PROFILE_SCHEMA_VERSION,
        driver_id: driver_id.map(str::to_owned),
        biases: config.biases.entries(),
        roi: augur_plugin_api::RoiV1 {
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
            // This host has no ERC implementation. Publishing explicit OFF is
            // distinct from an older host omitting the state entirely.
            erc_enabled: Some(false),
        },
        external_trigger: CameraExternalTriggerV1 {
            enabled: config.external_triggers.enabled,
            channel: config.external_triggers.channel,
        },
        parameters: augur_runtime::camera_parameters_to_api(&config.parameters),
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

pub(super) fn default_camera_registry() -> CameraDriverRegistry {
    let mut registry = CameraDriverRegistry::new();
    registry.register(Box::new(augur_prophesee::PropheseeDriver));
    registry
}

pub(super) fn resolved_camera_configuration(
    mut config: CameraConfig,
) -> Result<CameraConfig, String> {
    config.global = config.global.normalized();
    let width = config.global.sensor_width;
    let height = config.global.sensor_height;
    config.pixel_mask.masked_pixels = config
        .pixel_mask
        .resolved_masked_pixels(width, height)
        .map_err(|error| format!("camera pixel mask is invalid: {error}"))?;
    config.pixel_mask.mask_file = None;
    config
        .validate(width, height)
        .map_err(|error| format!("camera configuration is invalid: {error}"))?;
    Ok(config)
}

pub(super) fn camera_config_from_snapshot(
    snapshot: &CameraConfigurationSnapshotV1,
) -> Result<CameraConfig, String> {
    if snapshot.schema_version != PROFILE_SCHEMA_VERSION {
        return Err(format!(
            "camera snapshot schema {} is unsupported (supported: {})",
            snapshot.schema_version, PROFILE_SCHEMA_VERSION
        ));
    }
    match snapshot.digital_filter.erc_enabled {
        Some(false) => {}
        Some(true) => {
            return Err(
                "camera snapshot requests ERC enabled, but this host has no ERC support".into(),
            )
        }
        None => {
            return Err(
                "camera snapshot does not state the ERC state; save a new profile with this host"
                    .into(),
            )
        }
    }
    let mut biases = augur_core::config::BiasConfig::default();
    for (key, &value) in &snapshot.biases {
        biases.set(key, value);
    }
    let config = CameraConfig {
        biases,
        roi: augur_core::config::RoiConfig {
            x: snapshot.roi.x,
            y: snapshot.roi.y,
            width: snapshot.roi.width,
            height: snapshot.roi.height,
        },
        pixel_mask: augur_core::config::PixelMaskConfig {
            masked_pixels: snapshot.masked_pixels.clone(),
            mask_file: None,
        },
        digital_filter: augur_core::config::DigitalFilterConfig {
            stc_enabled: snapshot.digital_filter.stc_enabled,
            stc_threshold_us: snapshot.digital_filter.stc_threshold_us,
            trail_enabled: snapshot.digital_filter.trail_enabled,
        },
        external_triggers: augur_core::config::ExternalTriggerConfig {
            enabled: snapshot.external_trigger.enabled,
            channel: snapshot.external_trigger.channel,
        },
        parameters: augur_runtime::camera_parameters_from_api(&snapshot.parameters),
        global: GlobalSettingsConfig {
            nm_per_pixel: snapshot.global.nm_per_pixel,
            pixel_scale_calibrated: snapshot.global.pixel_scale_calibrated,
            sensor_width: snapshot.global.sensor_width,
            sensor_height: snapshot.global.sensor_height,
            acq_time_ms: snapshot.global.acq_time_ms,
            event_store_budget_mib: snapshot.global.event_store_budget_mib,
            preview_interval_ms: snapshot.global.preview_interval_ms,
            point_cloud_interval_ms: snapshot.global.point_cloud_interval_ms,
            disk_writer_buffer_mib: snapshot.global.disk_writer_buffer_mib,
            record_sensor_telemetry: snapshot.global.record_sensor_telemetry,
        },
    };
    resolved_camera_configuration(config)
        .map_err(|error| format!("camera snapshot is invalid: {error}"))
}

pub(super) fn camera_configuration_requires_restart(
    current: &CameraConfig,
    desired: &CameraConfig,
) -> bool {
    desired.external_triggers.enabled != current.external_triggers.enabled
        || desired.external_triggers.channel != current.external_triggers.channel
        || desired.global.sensor_width != current.global.sensor_width
        || desired.global.sensor_height != current.global.sensor_height
        || desired.global.disk_writer_buffer_mib != current.global.disk_writer_buffer_mib
}

pub(super) fn should_resume_plugin_preview(
    plugin_requested_stop: bool,
    pipeline_failed: bool,
    configuration_workflow_active: bool,
) -> bool {
    plugin_requested_stop && !pipeline_failed && !configuration_workflow_active
}

pub(super) fn validate_camera_configuration_recording_start(
    current: &CameraConfig,
    pending: bool,
    session: Option<&CameraConfigurationSession>,
    owner_plugin_id: Option<&str>,
) -> Result<(), String> {
    if pending {
        return Err(
            "recording cannot start while a camera configuration is waiting for confirmation"
                .into(),
        );
    }
    let Some(session) = session else {
        return Ok(());
    };
    if owner_plugin_id != Some(session.owner_plugin_id.as_str()) {
        return Err("recording cannot start while a plugin owns the camera configuration".into());
    }
    if camera_configuration_snapshot(current, session.applied.driver_id.as_deref())
        != session.applied
    {
        return Err(
            "the active camera configuration no longer matches the confirmed plugin snapshot"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn snapshot_sha256(snapshot: &CameraConfigurationSnapshotV1) -> Result<String, String> {
    let bytes = serde_json::to_vec(snapshot)
        .map_err(|error| format!("cannot serialize camera snapshot: {error}"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// What the latest monitoring snapshot says about an applied configuration.
#[derive(Debug, PartialEq)]
pub(super) enum ConfigurationReadbackVerdict {
    /// No reading yet that could settle it, and the timeout has not run out.
    Waiting,
    Confirmed {
        readback: SensorBiasReadbackV1,
        age_s: f64,
    },
    Refused {
        code: &'static str,
        message: String,
    },
}

pub(super) fn configuration_readback_verdict(
    expected: &CameraConfig,
    capabilities: &augur_core::camera::CameraCapabilities,
    required_generation: u64,
    snapshot: Option<(u64, u64, f64, Option<augur_core::camera::BiasReadback>)>,
    since_submit: Duration,
) -> ConfigurationReadbackVerdict {
    // Every source must acknowledge that the queued configuration was applied.
    // Bias-free sources skip only the value comparison below, never this
    // generation check, and their reported age comes from the actual snapshot.
    let Some((applied_generation, bias_generation, age_s, biases)) = snapshot else {
        if since_submit < CAMERA_CONFIGURATION_READBACK_TIMEOUT {
            return ConfigurationReadbackVerdict::Waiting;
        }
        return ConfigurationReadbackVerdict::Refused {
            code: "configuration_readback_unavailable",
            message: "the source did not confirm the applied configuration generation".into(),
        };
    };
    if applied_generation < required_generation {
        if since_submit < CAMERA_CONFIGURATION_READBACK_TIMEOUT {
            return ConfigurationReadbackVerdict::Waiting;
        }
        return ConfigurationReadbackVerdict::Refused {
            code: "configuration_readback_unavailable",
            message: format!(
                "the source configuration is still at generation {applied_generation}; waiting for {required_generation}"
            ),
        };
    }

    if !capabilities.monitoring.bias_codes || capabilities.parameters.biases.is_empty() {
        return ConfigurationReadbackVerdict::Confirmed {
            readback: SensorBiasReadbackV1::default(),
            age_s,
        };
    }

    let Some(biases) = biases else {
        if since_submit < CAMERA_CONFIGURATION_READBACK_TIMEOUT {
            return ConfigurationReadbackVerdict::Waiting;
        }
        return ConfigurationReadbackVerdict::Refused {
            code: "bias_readback_unavailable",
            message:
                "the sensor did not report its declared bias codes after the camera configuration change"
                    .to_owned(),
        };
    };
    if bias_generation < required_generation {
        if since_submit < CAMERA_CONFIGURATION_READBACK_TIMEOUT {
            return ConfigurationReadbackVerdict::Waiting;
        }
        return ConfigurationReadbackVerdict::Refused {
            code: "bias_readback_unavailable",
            message: format!(
                "the sensor bias readback is still at generation {bias_generation}; waiting for {required_generation}"
            ),
        };
    }

    let mut mismatches = Vec::new();
    for spec in &capabilities.parameters.biases {
        let Some((actual, factory_default)) = biases.code_by_key(&spec.key) else {
            return ConfigurationReadbackVerdict::Refused {
                code: "bias_readback_unavailable",
                message: format!(
                    "the sensor did not report its declared '{}' bias code",
                    spec.key
                ),
            };
        };
        let offset = expected
            .biases
            .get(&spec.key)
            .unwrap_or(spec.default_offset);
        let expected_code = expected_bias_code(factory_default, offset);
        if actual != expected_code {
            mismatches.push(format!(
                "{}: read {actual}, expected {expected_code}",
                spec.key
            ));
        }
    }
    if !mismatches.is_empty() {
        return ConfigurationReadbackVerdict::Refused {
            code: "bias_readback_mismatch",
            message: format!(
                "sensor bias codes do not match the applied configuration ({})",
                mismatches.join(", ")
            ),
        };
    }
    ConfigurationReadbackVerdict::Confirmed {
        readback: sensor_bias_readback_v1(&biases, capabilities),
        age_s,
    }
}

/// Offset of the computer's time zone. Found out at the start of the program:
/// on Linux it can only be read safely while there is a single thread.
static LOCAL_OFFSET: OnceLock<UtcOffset> = OnceLock::new();

pub(crate) fn remember_local_time_zone() {
    let _ = LOCAL_OFFSET.set(UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC));
}

/// Time for file names, as the clock on the wall shows it. Metadata inside the
/// files uses UTC with an explicit offset.
pub(super) fn format_timestamp_now() -> String {
    let offset = LOCAL_OFFSET.get().copied().unwrap_or(UtcOffset::UTC);
    let now = OffsetDateTime::now_utc().to_offset(offset);
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

/// The name without a trailing `_YYYYMMDD_HHMMSS`, so that a new timestamp
/// replaces the old one.
fn without_timestamp(stem: &str) -> &str {
    let digits = |text: &str, count: usize| {
        text.len() == count && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    let mut parts = stem.rsplitn(3, '_');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(time), Some(date), Some(name))
            if digits(time, 6) && digits(date, 8) && !name.is_empty() =>
        {
            name
        }
        _ => stem,
    }
}

/// `name.raw` becomes `name_YYYYMMDD_HHMMSS.raw`.
pub(super) fn insert_timestamp_suffix(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("raw");
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = without_timestamp(stem);
    let ts = format_timestamp_now();
    parent.join(format!("{stem}_{ts}.{ext}"))
}

pub(super) fn recording_started_at_now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| format_timestamp_now())
}

pub(super) fn normalize_recording_output_path(
    mut path: PathBuf,
    decoded_recording: bool,
) -> PathBuf {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_owned);
    let replace_extension = extension.is_none()
        || extension.as_deref().is_some_and(|extension| {
            if decoded_recording {
                extension.eq_ignore_ascii_case("raw")
            } else {
                // Native packet bytes are RAW regardless of the suffix asked
                // for before the actual stream was opened. Never label them as
                // a decoded/container format or an unknown extension.
                !extension.eq_ignore_ascii_case("raw")
            }
        });
    if replace_extension {
        path.set_extension(if decoded_recording { "es" } else { "raw" });
    }
    path
}

pub(super) fn resolve_plugin_recording_path(
    configured_output: &Path,
    root_dir: Option<&str>,
    base_path: &str,
    run_id: &str,
    always_timestamp: bool,
    decoded_recording: bool,
    check_existing: bool,
) -> Result<PathBuf, (&'static str, String)> {
    let relative = if base_path.trim().is_empty() {
        PathBuf::from(sanitize_file_stem(run_id))
    } else {
        PathBuf::from(base_path.trim())
    };
    if relative.is_absolute()
        || relative.components().any(|component| {
            !matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return Err((
            "path_outside_output_directory",
            "plugin recording path must be relative and stay below the configured output directory"
                .into(),
        ));
    }

    let relative = normalize_recording_output_path(relative, decoded_recording);
    let configured_dir = configured_output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory_error = |err: std::io::Error| {
        (
            "output_directory_unavailable",
            format!("resolving recording directory failed: {err}"),
        )
    };
    let data_dir = if let Some(root) = root_dir {
        let root = Path::new(root);
        if !root.is_absolute()
            || root
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err((
                "invalid_recording_root",
                "recording root must be absolute without parent traversal".into(),
            ));
        }
        root.to_path_buf()
    } else if configured_dir.is_absolute() {
        configured_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(directory_error)?
            .join(configured_dir)
    };
    fs::create_dir_all(&data_dir).map_err(directory_error)?;
    let data_dir = fs::canonicalize(data_dir).map_err(directory_error)?;
    let mut parent = data_dir.clone();
    for component in relative
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .components()
    {
        parent.push(component);
        // Check each existing ancestor before creating children beneath it.
        if fs::symlink_metadata(&parent).is_ok() {
            parent = fs::canonicalize(&parent).map_err(directory_error)?;
            if !parent.starts_with(&data_dir) {
                return Err((
                    "path_outside_output_directory",
                    "recording parent escapes the recording root".into(),
                ));
            }
        } else {
            fs::create_dir(&parent).map_err(directory_error)?;
        }
    }
    let mut output = parent.join(relative.file_name().ok_or_else(|| {
        (
            "invalid_recording_path",
            "recording path must have a file name".into(),
        )
    })?);
    if always_timestamp {
        output = insert_timestamp_suffix(&output);
    }
    if check_existing && fs::symlink_metadata(&output).is_ok() {
        return Err((
            "recording_path_exists",
            format!(
                "plugin recording target already exists: {}",
                output.display()
            ),
        ));
    }
    Ok(output)
}

pub(super) fn sha256_file(path: &Path) -> Result<(u64, String), String> {
    let mut file = fs::File::open(path).map_err(|err| {
        format!(
            "opening finalized recording {} failed: {err}",
            path.display()
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    let mut size = 0_u64;
    loop {
        let read = file.read(&mut buffer).map_err(|err| {
            format!(
                "hashing finalized recording {} failed: {err}",
                path.display()
            )
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size = size.saturating_add(read as u64);
    }
    Ok((size, format!("{:x}", hasher.finalize())))
}

pub(super) fn recording_finalize_outcome(
    path: &Path,
    duration_us: u64,
    pipeline_failure: Option<String>,
) -> HostCommandOutcome {
    let actual_raw_path = path.display().to_string();
    match (pipeline_failure, sha256_file(path)) {
        (None, Ok((size, sha256))) => HostCommandOutcome::RecordingFinalized {
            actual_raw_path,
            size,
            sha256,
            duration_us,
        },
        (failure, hash_result) => {
            let (size, sha256, hash_failure) = match hash_result {
                Ok((size, sha256)) => (Some(size), Some(sha256), None),
                Err(message) => (
                    fs::metadata(path).ok().map(|metadata| metadata.len()),
                    None,
                    Some(message),
                ),
            };
            let reason = [failure, hash_failure]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("; ");
            HostCommandOutcome::RecordingPartial {
                actual_raw_path,
                size,
                sha256,
                duration_us,
                reason,
            }
        }
    }
}

impl CameraApp {
    pub(super) fn submit_plugin_host_reply(&self, plugin_id: String, reply: HostCommandReply) {
        self.live_analysis_worker
            .submit_host_reply(plugin_id, reply);
    }

    pub(super) fn reject_plugin_host_command(
        &self,
        plugin_id: String,
        request_id: u64,
        code: &str,
        message: impl Into<String>,
    ) {
        let message = message.into();
        crate::diagnostics::error(format!(
            "plugin {plugin_id} request {request_id} rejected ({code}): {message}"
        ));
        self.submit_plugin_host_reply(
            plugin_id,
            HostCommandReply {
                request_id,
                outcome: HostCommandOutcome::Rejected {
                    code: code.into(),
                    message,
                },
            },
        );
    }

    pub(super) fn execute_plugin_host_command(
        &mut self,
        source_plugin_id: String,
        request: augur_plugin_api::HostCommandRequest,
    ) {
        if !self.live_control_execution.hardware_effects_allowed() {
            self.reject_plugin_host_command(
                source_plugin_id,
                request.request_id,
                "effects_not_allowed",
                "host recording commands are allowed only during live capture",
            );
            return;
        }

        match request.command {
            HostCommand::StartRecording {
                run_id,
                base_path,
                root_dir,
                mut metadata,
            } => {
                if run_id.trim().is_empty() {
                    self.reject_plugin_host_command(
                        source_plugin_id,
                        request.request_id,
                        "invalid_run_id",
                        "run_id must not be empty",
                    );
                    return;
                }
                if self.plugin_recording_session.is_some()
                    || self.plugin_recording_finalize_task.is_some()
                {
                    self.reject_plugin_host_command(
                        source_plugin_id,
                        request.request_id,
                        "recording_busy",
                        "a plugin recording is already active or being finalized",
                    );
                    return;
                }
                // Automatic fallback can change the final extension after the
                // stream opens. Check only the final path in that case, not a
                // provisional .raw/.es target that will never be written.
                let opens_first = self
                    .active_driver_id
                    .as_deref()
                    .is_none_or(|driver_id| self.camera_registry.driver(driver_id).is_none());
                let path = match resolve_plugin_recording_path(
                    Path::new(&self.output_path),
                    root_dir.as_deref(),
                    &base_path,
                    &run_id,
                    self.always_timestamp,
                    self.active_driver_uses_decoded_recording(),
                    !opens_first,
                ) {
                    Ok(path) => path,
                    Err((code, message)) => {
                        self.reject_plugin_host_command(
                            source_plugin_id,
                            request.request_id,
                            code,
                            message,
                        );
                        return;
                    }
                };
                crate::diagnostics::note(format!("recording {run_id} → {}", path.display()));
                if let Some(session) = self
                    .camera_configuration_session
                    .as_ref()
                    .filter(|session| session.owner_plugin_id == source_plugin_id)
                {
                    metadata.insert(
                        "camera_configuration_source".into(),
                        session.provenance.source.clone(),
                    );
                    if let Some(name) = &session.provenance.profile_name {
                        metadata.insert("camera_profile_name".into(), name.clone());
                    }
                    if let Some(revision) = session.provenance.profile_revision {
                        metadata.insert("camera_profile_revision".into(), revision.to_string());
                    }
                    metadata.insert(
                        "camera_configuration_schema".into(),
                        session.provenance.schema_version.to_string(),
                    );
                    metadata.insert(
                        "camera_configuration_sha256".into(),
                        session.provenance.sha256.clone(),
                    );
                    if let Ok(snapshot_json) = serde_json::to_string(&session.applied) {
                        metadata.insert("camera_configuration_snapshot_json".into(), snapshot_json);
                    }
                }
                let mut recording_metadata = metadata
                    .into_iter()
                    .map(|(key, value)| (format!("plugin_{}", sanitize_file_stem(&key)), value))
                    .collect::<BTreeMap<_, _>>();
                recording_metadata.insert("plugin_source_id".into(), source_plugin_id.clone());
                recording_metadata.insert("plugin_run_id".into(), run_id.clone());
                match self.begin_recording(
                    Some(path.clone()),
                    recording_metadata,
                    Some(&source_plugin_id),
                ) {
                    Ok(actual_path) => {
                        self.plugin_recording_session = Some(PluginRecordingSession {
                            source_plugin_id: source_plugin_id.clone(),
                            run_id,
                            raw_path: actual_path.clone(),
                            start_request_id: request.request_id,
                            stop_request_id: None,
                        });
                        self.toast_queue.push(
                            format!(
                                "{} started recording {}",
                                source_plugin_id,
                                actual_path.display()
                            ),
                            crate::toast::ToastTone::Info,
                        );
                        self.submit_plugin_host_reply(
                            source_plugin_id,
                            HostCommandReply {
                                request_id: request.request_id,
                                outcome: HostCommandOutcome::RecordingStarted {
                                    actual_raw_path: actual_path.display().to_string(),
                                    started_at: recording_started_at_now(),
                                },
                            },
                        );
                    }
                    Err(message) => self.reject_plugin_host_command(
                        source_plugin_id,
                        request.request_id,
                        "recording_start_failed",
                        message,
                    ),
                }
            }
            HostCommand::StopRecording => {
                let Some(session) = self.plugin_recording_session.as_mut() else {
                    self.reject_plugin_host_command(
                        source_plugin_id,
                        request.request_id,
                        "no_plugin_recording",
                        "there is no active plugin-initiated recording",
                    );
                    return;
                };
                if session.source_plugin_id != source_plugin_id {
                    self.reject_plugin_host_command(
                        source_plugin_id,
                        request.request_id,
                        "recording_owned_by_other_plugin",
                        "only the plugin that started the recording may stop it",
                    );
                    return;
                }
                session.stop_request_id = Some(request.request_id);
                self.stop_pipeline();
            }
            HostCommand::ApplyCameraConfiguration { configuration } => self
                .execute_plugin_apply_camera_configuration(
                    source_plugin_id,
                    request.request_id,
                    configuration,
                ),
            HostCommand::RestoreCameraConfiguration => self
                .execute_plugin_restore_camera_configuration(source_plugin_id, request.request_id),
            HostCommand::AddToPixelMask { pixels } => match self.add_to_pixel_mask(&pixels) {
                Ok(outcome) => self.submit_plugin_host_reply(
                    source_plugin_id,
                    HostCommandReply {
                        request_id: request.request_id,
                        outcome,
                    },
                ),
                Err((code, message)) => {
                    self.toast_queue
                        .push(message.clone(), crate::toast::ToastTone::Warn);
                    self.reject_plugin_host_command(
                        source_plugin_id,
                        request.request_id,
                        code,
                        message,
                    );
                }
            },
        }
    }

    /// Add pixels to the mask in the camera settings. The camera itself changes
    /// only when the user applies the settings.
    pub(super) fn add_to_pixel_mask(
        &mut self,
        pixels: &[(u16, u16)],
    ) -> Result<HostCommandOutcome, (&'static str, String)> {
        if self.settings_are_locked() {
            return Err((
                "settings_locked",
                "The camera settings are locked, so no pixels were masked.".into(),
            ));
        }
        if !self.camera_capabilities.pixel_mask.supported {
            return Err((
                "pixel_mask_unsupported",
                "This camera has no hardware pixel mask.".into(),
            ));
        }
        if let Some((x, y)) = pixels
            .iter()
            .find(|(x, y)| *x >= self.sensor_width || *y >= self.sensor_height)
        {
            return Err((
                "pixel_outside_sensor",
                format!("Pixel ({x}, {y}) lies outside the sensor."),
            ));
        }

        let max_slots = self.camera_capabilities.pixel_mask.max_slots;
        let masked = &mut self.config.pixel_mask.masked_pixels;
        let (mut added, mut already_masked, mut over_limit) = (0, 0, 0);
        for pixel in pixels {
            if masked.contains(pixel) {
                already_masked += 1;
            } else if max_slots.is_some_and(|limit| masked.len() >= limit) {
                over_limit += 1;
            } else {
                masked.push(*pixel);
                added += 1;
            }
        }

        if added > 0 {
            self.config_dirty = self.controller.is_some();
        }
        let mut message = match added {
            0 => "No new pixels were added to the mask.".to_owned(),
            1 => "1 pixel added to the mask.".to_owned(),
            count => format!("{count} pixels added to the mask."),
        };
        if over_limit > 0 {
            message.push_str(&format!(" {over_limit} did not fit, the mask is full."));
        }
        if self.config_dirty && added > 0 {
            message.push_str(" Click Apply to send it to the camera.");
        }
        let tone = if over_limit > 0 {
            crate::toast::ToastTone::Warn
        } else {
            crate::toast::ToastTone::Success
        };
        self.toast_queue.push(message, tone);
        Ok(HostCommandOutcome::PixelMaskUpdated {
            added,
            already_masked,
            over_limit,
        })
    }

    pub(super) fn execute_plugin_apply_camera_configuration(
        &mut self,
        source_plugin_id: String,
        request_id: u64,
        configuration: CameraConfigurationSourceV1,
    ) {
        if self.mode == AppMode::Recording
            || self.plugin_recording_session.is_some()
            || self.plugin_recording_finalize_task.is_some()
        {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "recording_active",
                "camera configuration cannot change during a recording or finalization",
            );
            return;
        }
        if self.controller.is_none()
            && self
                .camera_configuration_session
                .as_ref()
                .is_none_or(|session| session.owner_plugin_id != source_plugin_id)
        {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "no_camera",
                "no camera is running, so there is no configuration to apply",
            );
            return;
        }
        if self.config_dirty || self.acq_dirty {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "unapplied_operator_settings",
                "apply or discard the operator's pending camera edits before starting a configuration session",
            );
            return;
        }
        if self.pending_camera_configuration.is_some() {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "camera_configuration_busy",
                "a camera configuration change is already waiting for confirmation",
            );
            return;
        }
        if self
            .camera_configuration_session
            .as_ref()
            .is_some_and(|session| session.owner_plugin_id != source_plugin_id)
        {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "camera_configuration_owned_by_other_plugin",
                "another plugin owns the active camera-configuration session",
            );
            return;
        }

        let (desired, provenance_source, profile_name, profile_revision) = match configuration {
            CameraConfigurationSourceV1::Current => {
                (self.config.clone(), "current_configuration", None, None)
            }
            CameraConfigurationSourceV1::NamedProfile { name } => {
                let loaded =
                    match ProfileStore::in_app_config_dir().and_then(|store| store.load(&name)) {
                        Ok(loaded) => loaded,
                        Err(error) => {
                            self.reject_plugin_host_command(
                                source_plugin_id,
                                request_id,
                                "profile_invalid",
                                error,
                            );
                            return;
                        }
                    };
                let identity = loaded.identity;
                (
                    loaded.profile.camera,
                    "named_profile",
                    Some(identity.name),
                    Some(identity.revision),
                )
            }
            CameraConfigurationSourceV1::Snapshot { snapshot } => {
                let mut config = match camera_config_from_snapshot(&snapshot) {
                    Ok(config) => config,
                    Err(error) => {
                        self.reject_plugin_host_command(
                            source_plugin_id,
                            request_id,
                            "snapshot_invalid",
                            error,
                        );
                        return;
                    }
                };
                // A plugin built before camera-specific settings existed drops
                // them from the snapshot. Keep their current values instead of
                // letting the camera fall back to its defaults unnoticed.
                for spec in &self.camera_capabilities.extra_parameters {
                    if !config.parameters.contains_key(&spec.key) {
                        let current = self.config.parameters.get(&spec.key).cloned();
                        config.parameters.insert(
                            spec.key.clone(),
                            current.unwrap_or_else(|| spec.default_value()),
                        );
                    }
                }
                (config, "inline_snapshot", None, None)
            }
        };
        let desired = match resolved_camera_configuration(desired) {
            Ok(config) => config,
            Err(error) => {
                self.reject_plugin_host_command(
                    source_plugin_id,
                    request_id,
                    "snapshot_invalid",
                    error,
                );
                return;
            }
        };
        let snapshot = camera_configuration_snapshot(&desired, self.active_driver_id.as_deref());
        let sha256 = match snapshot_sha256(&snapshot) {
            Ok(value) => value,
            Err(error) => {
                self.reject_plugin_host_command(
                    source_plugin_id,
                    request_id,
                    "snapshot_invalid",
                    error,
                );
                return;
            }
        };
        let provenance = CameraConfigurationProvenanceV1 {
            source: provenance_source.into(),
            profile_name,
            schema_version: PROFILE_SCHEMA_VERSION,
            profile_revision,
            sha256,
        };
        let rollback = self.config.clone();
        let original = self
            .camera_configuration_session
            .as_ref()
            .map_or_else(|| rollback.clone(), |session| session.original.clone());
        let required_generation = match self.apply_plugin_camera_configuration_now(desired.clone())
        {
            Ok(generation) => generation,
            Err(error) => {
                let rollback_generation = match self
                    .apply_plugin_camera_configuration_now(rollback.clone())
                {
                    Ok(generation) => generation,
                    Err(restore_error) => {
                        self.reject_plugin_host_command(
                                    source_plugin_id,
                                    request_id,
                                    "camera_configuration_rollback_failed",
                                    format!(
                                        "the camera did not accept the plugin configuration ({error}) and the previous configuration could not be reapplied ({restore_error})"
                                    ),
                                );
                        return;
                    }
                };
                self.pending_camera_configuration = Some(PendingCameraConfiguration {
                    source_plugin_id,
                    request_id,
                    expected: rollback,
                    required_generation: rollback_generation,
                    submitted_at: Instant::now(),
                    kind: PendingCameraConfigurationKind::RollbackAfterFailedApply {
                        rejection_code: "camera_configuration_apply_failed".into(),
                        rejection_message: format!(
                            "the camera did not accept the plugin configuration ({error})"
                        ),
                    },
                });
                return;
            }
        };
        self.pending_camera_configuration = Some(PendingCameraConfiguration {
            source_plugin_id,
            request_id,
            expected: desired,
            required_generation,
            submitted_at: Instant::now(),
            kind: PendingCameraConfigurationKind::Apply(Box::new(
                PendingCameraConfigurationApply {
                    rollback,
                    original,
                    snapshot,
                    provenance,
                },
            )),
        });
    }

    /// Apply a complete plugin-owned configuration immediately. Settings that
    /// the live control thread cannot change cause an automatic Preview
    /// restart; this command never parks waiting for an operator Apply click.
    pub(super) fn apply_plugin_camera_configuration_now(
        &mut self,
        desired: CameraConfig,
    ) -> Result<u64, String> {
        let restart = self.controller.is_none()
            || camera_configuration_requires_restart(&self.config, &desired);
        if restart {
            self.stop_preview_for_plugin_configuration()?;
        }

        self.config = desired;
        self.mask_file = self
            .config
            .pixel_mask
            .mask_file
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let global = self.config.global.clone();
        self.apply_global_config(&global);

        if restart {
            self.start_preview_for_plugin_configuration()?;
            return Ok(0);
        }

        self.config_dirty = true;
        self.acq_dirty = true;
        let generation = self
            .apply_runtime_changes_now_with_feedback(false)?
            .ok_or_else(|| "the camera control path is unavailable".to_owned())?;
        if self.config_dirty || self.acq_dirty {
            return Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "the camera did not accept the configuration".into()));
        }
        Ok(generation)
    }

    /// Stop only the camera pipeline. The live plugin worker and its pending
    /// host request must survive, otherwise the plugin that requested the
    /// restart could never receive its readback reply.
    pub(super) fn stop_preview_for_plugin_configuration(&mut self) -> Result<(), String> {
        let Some(controller) = self.controller.take() else {
            return Ok(());
        };
        controller
            .shutdown()
            .map_err(|error| format!("pipeline shutdown failed: {error}"))?;
        self.texture = None;
        self.latest_frame = None;
        self.pending_preview_frame = None;
        self.carried_external_triggers.clear();
        self.preview_renderer.reset();
        self.preview_perf.reset();
        self.last_preview_process_at = None;
        Ok(())
    }

    /// Start Preview without resetting the plugin worker. This is the second
    /// half of one in-flight `ApplyCameraConfiguration` operation.
    pub(super) fn start_preview_for_plugin_configuration(&mut self) -> Result<(), String> {
        let controller = self.start_pipeline_inner(true)?;
        self.sync_pipeline_requirements(&controller);
        self.controller = Some(controller);
        self.mode = AppMode::Previewing;
        self.with_active_viewer_mut(ViewerState::clear_session_state);
        self.config_dirty = false;
        self.acq_dirty = false;
        self.last_error = None;
        self.camera_status = "Previewing with plugin camera configuration.".into();
        Ok(())
    }

    pub(super) fn execute_plugin_restore_camera_configuration(
        &mut self,
        source_plugin_id: String,
        request_id: u64,
    ) {
        let Some(session) = self.camera_configuration_session.as_ref() else {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "no_camera_configuration_session",
                "this plugin has no camera configuration to restore",
            );
            return;
        };
        if session.owner_plugin_id != source_plugin_id {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "camera_configuration_owned_by_other_plugin",
                "only the plugin that applied the camera configuration may restore it",
            );
            return;
        }
        if self.mode == AppMode::Recording
            || self.plugin_recording_session.is_some()
            || self.plugin_recording_finalize_task.is_some()
            || self.pending_camera_configuration.is_some()
        {
            self.reject_plugin_host_command(
                source_plugin_id,
                request_id,
                "camera_configuration_busy",
                "finish the recording or pending camera change before restoring",
            );
            return;
        }
        let original = session.original.clone();
        let required_generation = match self.apply_plugin_camera_configuration_now(original.clone())
        {
            Ok(generation) => generation,
            Err(error) => {
                self.reject_plugin_host_command(
                    source_plugin_id,
                    request_id,
                    "camera_configuration_restore_failed",
                    error,
                );
                return;
            }
        };
        self.pending_camera_configuration = Some(PendingCameraConfiguration {
            source_plugin_id,
            request_id,
            expected: original,
            required_generation,
            submitted_at: Instant::now(),
            kind: PendingCameraConfigurationKind::Restore,
        });
    }

    pub(super) fn poll_pending_camera_configuration(&mut self) {
        let Some(pending) = self.pending_camera_configuration.as_ref() else {
            return;
        };
        let since_submit = pending.submitted_at.elapsed();
        let snapshot = self
            .controller
            .as_ref()
            .and_then(PipelineController::sensor_monitoring);
        let verdict = configuration_readback_verdict(
            &pending.expected,
            &self.camera_capabilities,
            pending.required_generation,
            snapshot.as_ref().map(|snapshot| {
                (
                    snapshot.applied_configuration_generation,
                    snapshot.bias_configuration_generation,
                    snapshot.age_s,
                    snapshot.values.biases.clone(),
                )
            }),
            since_submit,
        );
        if verdict == ConfigurationReadbackVerdict::Waiting {
            return;
        }
        let pending = self
            .pending_camera_configuration
            .take()
            .expect("checked above");
        match verdict {
            ConfigurationReadbackVerdict::Waiting => unreachable!("returned above"),
            ConfigurationReadbackVerdict::Confirmed { readback, age_s } => match pending.kind {
                PendingCameraConfigurationKind::Apply(apply) => {
                    let PendingCameraConfigurationApply {
                        rollback: _,
                        original,
                        snapshot,
                        provenance,
                    } = *apply;
                    self.camera_configuration_session = Some(CameraConfigurationSession {
                        owner_plugin_id: pending.source_plugin_id.clone(),
                        original,
                        applied: snapshot.clone(),
                        provenance: provenance.clone(),
                    });
                    self.toast_queue.push(
                        "Plugin camera configuration confirmed by sensor readback",
                        crate::toast::ToastTone::Success,
                    );
                    self.submit_plugin_host_reply(
                        pending.source_plugin_id,
                        HostCommandReply {
                            request_id: pending.request_id,
                            outcome: HostCommandOutcome::CameraConfigurationApplied {
                                snapshot,
                                provenance,
                                readback,
                                readback_age_s: age_s,
                            },
                        },
                    );
                }
                PendingCameraConfigurationKind::Restore => {
                    self.camera_configuration_session = None;
                    self.toast_queue.push(
                        "Pre-run camera configuration restored and confirmed",
                        crate::toast::ToastTone::Success,
                    );
                    self.submit_plugin_host_reply(
                        pending.source_plugin_id,
                        HostCommandReply {
                            request_id: pending.request_id,
                            outcome: HostCommandOutcome::CameraConfigurationRestored {
                                readback,
                                readback_age_s: age_s,
                            },
                        },
                    );
                }
                PendingCameraConfigurationKind::RollbackAfterFailedApply {
                    rejection_code,
                    rejection_message,
                } => {
                    self.reject_plugin_host_command(
                        pending.source_plugin_id,
                        pending.request_id,
                        &rejection_code,
                        format!(
                            "{rejection_message}; the previous camera configuration was restored and confirmed"
                        ),
                    );
                }
            },
            ConfigurationReadbackVerdict::Refused { code, message } => {
                self.refuse_pending_camera_configuration(pending, code, message);
            }
        }
    }

    /// Answers a plugin whose configuration did not make it to the sensor, and
    /// brings back the previous one first.
    pub(super) fn refuse_pending_camera_configuration(
        &mut self,
        pending: PendingCameraConfiguration,
        code: &str,
        message: String,
    ) {
        match pending.kind {
                PendingCameraConfigurationKind::Apply(apply) => {
                    let rollback = apply.rollback;
                    match self.apply_plugin_camera_configuration_now(rollback.clone()) {
                        Err(restore_error) => self.reject_plugin_host_command(
                            pending.source_plugin_id,
                            pending.request_id,
                            "camera_configuration_rollback_failed",
                            format!(
                                "camera configuration was rejected ({code}: {message}) and the previous configuration could not be reapplied ({restore_error})"
                            ),
                        ),
                        Ok(required_generation) => {
                            self.pending_camera_configuration = Some(PendingCameraConfiguration {
                                source_plugin_id: pending.source_plugin_id,
                                request_id: pending.request_id,
                                expected: rollback,
                                required_generation,
                                submitted_at: Instant::now(),
                                kind: PendingCameraConfigurationKind::RollbackAfterFailedApply {
                                    rejection_code: code.to_owned(),
                                    rejection_message: message,
                                },
                            });
                        }
                    }
                }
                PendingCameraConfigurationKind::RollbackAfterFailedApply {
                    rejection_code,
                    rejection_message,
                } => self.reject_plugin_host_command(
                    pending.source_plugin_id,
                    pending.request_id,
                    "camera_configuration_rollback_unconfirmed",
                    format!(
                        "camera configuration was rejected ({rejection_code}: {rejection_message}); the previous configuration was reapplied but its sensor readback failed ({code}: {message})"
                    ),
                ),
                PendingCameraConfigurationKind::Restore => self.reject_plugin_host_command(
                    pending.source_plugin_id,
                    pending.request_id,
                    code,
                    message,
                ),
        }
    }

    pub(super) fn poll_plugin_recording_finalize(&mut self) {
        let result = self
            .plugin_recording_finalize_task
            .as_ref()
            .and_then(|task| task.rx.try_recv().ok());
        let Some(result) = result else {
            return;
        };
        self.plugin_recording_finalize_task = None;
        // The point is on disk. A crash from here until the next row started is
        // a crash *between* points, which is a different fault from one during
        // a recording — the breadcrumb has to be able to say which.
        crate::diagnostics::note("idle between plugin recordings");
        let partial = matches!(
            &result.reply.outcome,
            HostCommandOutcome::RecordingPartial { .. }
        );
        self.toast_queue.push(
            if partial {
                format!(
                    "{} recording stopped with a partial receipt",
                    result.source_plugin_id
                )
            } else {
                format!("{} recording finalized", result.source_plugin_id)
            },
            if partial {
                crate::toast::ToastTone::Warn
            } else {
                crate::toast::ToastTone::Info
            },
        );
        // An owned configuration session starts its next capture directly from
        // Idle. Other healthy plugin recordings retain the live-preview behavior.
        if result.auto_restart_preview {
            self.start_preview();
        }
        self.submit_plugin_host_reply(result.source_plugin_id, result.reply);
    }
}
