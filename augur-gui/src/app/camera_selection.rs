//! Which camera is selected, and which settings belong to it.

use std::time::{Duration, Instant};

use augur_core::{
    camera::{CameraCapabilities, CameraDescriptor, DeviceInfo},
    config::CameraConfig,
};

use super::*;

/// How long a device list stays valid while the Camera menu is open. Listing
/// EVK4 cameras opens each of them briefly to read its serial number.
const DEVICE_LIST_MAX_AGE: Duration = Duration::from_secs(2);

/// The camera model a configuration was made for. Bias values, exposure times
/// and masks of one model mean nothing on another.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CameraModelKey {
    pub(super) driver_id: String,
    /// `None` until a camera of this driver has been opened.
    pub(super) model: Option<String>,
}

impl CameraModelKey {
    fn covers(&self, other: &Self) -> bool {
        self.driver_id == other.driver_id && (self.model.is_none() || self.model == other.model)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RememberedCameraSettings {
    key: CameraModelKey,
    config: CameraConfig,
    mask_file: String,
}

#[derive(Default)]
pub(crate) struct CameraDeviceList {
    devices: Vec<CameraDescriptor>,
    read_at: Option<Instant>,
}

/// Menu label of a connected camera: model and serial number, or whatever the
/// driver reports instead.
pub(super) fn camera_device_label(device: &CameraDescriptor) -> String {
    let model = device.info.model.trim();
    let name = if model.is_empty() {
        device.display_name.as_str()
    } else {
        model
    };
    match device.info.serial.as_deref().map(str::trim) {
        Some(serial) if !serial.is_empty() => format!("{name} \u{00B7} {serial}"),
        _ => format!("{name} \u{00B7} {}", device.device_id),
    }
}

impl CameraApp {
    /// Connected cameras for the Camera menu. USB devices are only listed while
    /// idle, so that opening the menu never disturbs a running camera.
    pub(super) fn connected_cameras(&mut self) -> Vec<CameraDescriptor> {
        let stale = self
            .camera_devices
            .read_at
            .is_none_or(|read_at| read_at.elapsed() >= DEVICE_LIST_MAX_AGE);
        if stale && self.mode == AppMode::Idle {
            self.camera_devices = CameraDeviceList {
                devices: self.camera_registry.enumerate(),
                read_at: Some(Instant::now()),
            };
        }
        self.camera_devices.devices.clone()
    }

    pub(super) fn forget_connected_cameras(&mut self) {
        self.camera_devices = CameraDeviceList::default();
    }

    /// Makes the configuration fit the camera that was just opened. Settings
    /// made for another model are put aside and come back with that model; a
    /// model seen for the first time starts from its own defaults.
    ///
    /// Returns whether the configuration was replaced.
    pub(super) fn adopt_config_for_camera(
        &mut self,
        driver_id: &str,
        info: &DeviceInfo,
        capabilities: &CameraCapabilities,
    ) -> bool {
        let model = info.model.trim();
        let key = CameraModelKey {
            driver_id: driver_id.to_owned(),
            model: (!model.is_empty()).then(|| model.to_owned()),
        };
        // Without an owner, the user loaded this configuration from a file that
        // names no camera. It is meant for the camera being opened.
        let Some(previous) = self
            .config_camera
            .replace(key.clone())
            .filter(|previous| !previous.covers(&key))
        else {
            return false;
        };

        self.sync_config_global_from_runtime();
        let remembered = self
            .remembered_camera_settings
            .iter()
            .position(|settings| settings.key == key)
            .map(|index| self.remembered_camera_settings.swap_remove(index));
        self.remembered_camera_settings
            .retain(|settings| settings.key != previous);
        self.remembered_camera_settings
            .push(RememberedCameraSettings {
                key: previous,
                config: self.config.clone(),
                mask_file: std::mem::take(&mut self.mask_file),
            });

        let (mut config, mask_file) = match remembered {
            Some(settings) => (settings.config, settings.mask_file),
            None => (CameraConfig::for_capabilities(capabilities), String::new()),
        };
        // Preview timing and buffer sizes belong to this computer and stay.
        // Sensor size and pixel scale belong to the camera and its optics.
        config.global = GlobalSettingsConfig {
            nm_per_pixel: config.global.nm_per_pixel,
            pixel_scale_calibrated: config.global.pixel_scale_calibrated,
            sensor_width: config.global.sensor_width,
            sensor_height: config.global.sensor_height,
            ..self.config.global.clone()
        };
        let global = config.global.clone();
        self.config = config;
        self.mask_file = mask_file;
        self.apply_global_config(&global);
        true
    }
}
