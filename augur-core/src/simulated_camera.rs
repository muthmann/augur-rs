use std::{collections::HashSet, thread, time::Duration};

use augur_event_types::{CompactEvent, EventBatch, SensorGeometry};

use crate::{
    camera::{
        BiasParameterSpec, CameraCapabilities, CameraDescriptor, CameraDriver,
        CameraParameterSchema, CameraStream, DeviceInfo, DigitalFilterCapabilities, OpenedCamera,
        PixelMaskCapabilities, SensorMonitoringCapabilities,
    },
    config::CameraConfig,
    pipeline::EventBatchReader,
    CameraError, Result,
};

const DEFAULT_WIDTH: u16 = 640;
const DEFAULT_HEIGHT: u16 = 480;
const DEFAULT_DEVICE_ID: &str = "sim-0";
const BATCH_STEP_US: u64 = 2_000;

/// Synthetic event camera test fixture for hardware-free pipeline and GUI tests.
///
/// Gated behind `#[cfg(any(test, feature = "test-support"))]` so production
/// builds do not register a toy simulator; real simulators should be loaded as
/// external `CameraSourcePlugin` implementations.
pub struct SimulatedCameraDriver;

impl CameraDriver for SimulatedCameraDriver {
    fn driver_id(&self) -> &str {
        "simulated"
    }

    fn display_name(&self) -> &str {
        "Simulated Event Camera"
    }

    fn is_virtual(&self) -> bool {
        true
    }

    fn default_capabilities(&self) -> CameraCapabilities {
        CameraCapabilities {
            geometry: SensorGeometry::new(DEFAULT_WIDTH, DEFAULT_HEIGHT),
            default_pixel_pitch_nm: None,
            supports_roi: true,
            pixel_mask: PixelMaskCapabilities {
                supported: true,
                max_slots: None,
                label: "Software Pixel Mask".into(),
                description: "Suppresses synthetic events at masked pixel coordinates.".into(),
            },
            trigger_channels: Vec::new(),
            triggers_changeable_while_streaming: false,
            monitoring: SensorMonitoringCapabilities::default(),
            parameters: CameraParameterSchema {
                biases_summary: "Synthetic event generator parameters.".into(),
                biases: vec![
                    BiasParameterSpec {
                        key: "activity_level".into(),
                        label: "Activity".into(),
                        description: "Controls synthetic scene motion and edge event rate.".into(),
                        min: -50,
                        max: 50,
                        default_offset: 0,
                        monitored_quantity: None,
                    },
                    BiasParameterSpec {
                        key: "noise_level".into(),
                        label: "Shot Noise".into(),
                        description: "Controls sparse background random events.".into(),
                        min: -50,
                        max: 50,
                        default_offset: 0,
                        monitored_quantity: None,
                    },
                ],
                digital_filters: DigitalFilterCapabilities::default(),
            },
            extra_parameters: Vec::new(),
        }
    }

    fn enumerate(&self) -> Result<Vec<CameraDescriptor>> {
        Ok(vec![CameraDescriptor {
            driver_id: self.driver_id().into(),
            display_name: self.display_name().into(),
            device_id: DEFAULT_DEVICE_ID.into(),
            info: DeviceInfo {
                vendor: "AugurRS".into(),
                model: "Simulated Event Camera (640x480)".into(),
                serial: Some("SIM-0001".into()),
                firmware: Some("builtin".into()),
                compatible: Some("augur,simulated-dvs".into()),
            },
            capabilities: self.default_capabilities(),
        }])
    }

    fn open(&self, device_id: Option<&str>) -> Result<OpenedCamera> {
        if let Some(id) = device_id {
            if id != DEFAULT_DEVICE_ID {
                return Err(CameraError::Transport(format!(
                    "unknown simulated camera device '{id}'"
                )));
            }
        }
        let descriptor = self.enumerate()?.remove(0);
        Ok(OpenedCamera {
            descriptor,
            stream: CameraStream::DecodedBatches {
                reader: Box::new(SimulatedBatchReader::new(DEFAULT_WIDTH, DEFAULT_HEIGHT)),
                geometry: SensorGeometry::new(DEFAULT_WIDTH, DEFAULT_HEIGHT),
            },
        })
    }
}

struct SimulatedBatchReader {
    width: u16,
    height: u16,
    timestamp_us: u64,
    rng_state: u64,
    started: bool,
    config: CameraConfig,
    masked_pixels: HashSet<(u16, u16)>,
}

impl SimulatedBatchReader {
    fn new(width: u16, height: u16) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let config = CameraConfig {
            roi: crate::config::RoiConfig::full_frame_for(width, height),
            ..CameraConfig::default()
        };
        Self {
            width,
            height,
            timestamp_us: 0,
            rng_state: 0x9E37_79B9_7F4A_7C15,
            started: false,
            config,
            masked_pixels: HashSet::new(),
        }
    }

    fn event_enabled(&self, x: u16, y: u16) -> bool {
        let roi = self.config.roi;
        let in_roi = u32::from(x) >= u32::from(roi.x)
            && u32::from(y) >= u32::from(roi.y)
            && u32::from(x) < u32::from(roi.x) + u32::from(roi.width)
            && u32::from(y) < u32::from(roi.y) + u32::from(roi.height);
        in_roi && !self.masked_pixels.contains(&(x, y))
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        (x >> 32) as u32
    }
}

impl EventBatchReader for SimulatedBatchReader {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        config.validate(self.width, self.height)?;
        let masked_pixels = config
            .pixel_mask
            .resolved_masked_pixels(self.width, self.height)?
            .into_iter()
            .collect();
        self.config = config.clone();
        self.masked_pixels = masked_pixels;
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.started = false;
        Ok(())
    }

    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        out.clear();
        if self.started {
            thread::sleep(Duration::from_millis(2));
        }

        let phase = (self.timestamp_us as f64) * 0.000_002_5;
        let cx = f64::from(self.width) * 0.5;
        let cy = f64::from(self.height) * 0.5;
        let radius = f64::from(self.width.min(self.height)) * 0.34;
        let cos_a = phase.cos();
        let sin_a = phase.sin();

        let activity = self.config.biases.get("activity_level").unwrap_or(0);
        let activity_percent = (activity + 50).clamp(0, 100) as usize;
        let noise = self.config.biases.get("noise_level").unwrap_or(0);
        let noise_percent = (noise + 50).clamp(0, 100) as usize;
        let steps = 48 * activity_percent / 50;
        let spot_events = (16 * activity_percent / 50) as u16;
        let noise_events = 8 * noise_percent / 50;
        out.events
            .reserve(steps * 2 + usize::from(spot_events) + noise_events);

        // Rotating contrast bar (leading ON edge, trailing OFF edge)
        for step in 0..steps {
            let frac = if steps == 1 {
                0.0
            } else {
                (step as f64 / (steps - 1) as f64) * 2.0 - 1.0
            };
            let px = cx + cos_a * radius * frac;
            let py = cy + sin_a * radius * frac;
            let nx = -sin_a * 2.0;
            let ny = cos_a * 2.0;

            let ev_ts = self.timestamp_us + (step as u64 * BATCH_STEP_US) / (steps as u64 + 1);
            let on_x = (px + nx).round().clamp(0.0, f64::from(self.width - 1)) as u16;
            let on_y = (py + ny).round().clamp(0.0, f64::from(self.height - 1)) as u16;
            out.events.push(CompactEvent::new(on_x, on_y, ev_ts, 1));

            let off_x = (px - nx).round().clamp(0.0, f64::from(self.width - 1)) as u16;
            let off_y = (py - ny).round().clamp(0.0, f64::from(self.height - 1)) as u16;
            out.events.push(CompactEvent::new(off_x, off_y, ev_ts, 0));
        }

        // Orbiting bright/dark spot + sparse background noise
        let spot_x = cx + (phase * 1.7).cos() * (radius * 0.72);
        let spot_y = cy + (phase * 1.7).sin() * (radius * 0.72);
        for k in 0..spot_events {
            let a = f64::from(k) * (std::f64::consts::TAU / 16.0);
            let x = (spot_x + a.cos() * 10.0)
                .round()
                .clamp(0.0, f64::from(self.width - 1)) as u16;
            let y = (spot_y + a.sin() * 10.0)
                .round()
                .clamp(0.0, f64::from(self.height - 1)) as u16;
            out.events.push(CompactEvent::new(
                x,
                y,
                self.timestamp_us + BATCH_STEP_US - 10,
                u8::from(k % 2 == 0),
            ));
        }

        for _ in 0..noise_events {
            let x = (self.next_u32() % u32::from(self.width)) as u16;
            let y = (self.next_u32() % u32::from(self.height)) as u16;
            let p = (self.next_u32() & 1) as u8;
            out.events.push(CompactEvent::new(
                x,
                y,
                self.timestamp_us + BATCH_STEP_US - 1,
                p,
            ));
        }

        out.events
            .retain(|event| self.event_enabled(event.x, event.y));
        out.events.sort_by_key(|ev| ev.t_us);
        self.timestamp_us = self.timestamp_us.saturating_add(BATCH_STEP_US);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{camera::CameraDriverRegistry, config::CameraConfig, pipeline::PipelineOptions};

    #[test]
    fn simulated_driver_enumerates_opens_and_streams_batches() {
        let driver = SimulatedCameraDriver;
        assert!(driver.is_virtual());
        let listed = driver.enumerate().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].driver_id, "simulated");
        assert_eq!(listed[0].device_id, "sim-0");
        assert_eq!(
            listed[0].capabilities.geometry,
            SensorGeometry::new(640, 480)
        );

        assert!(driver.open(Some("missing")).is_err());

        let opened = driver.open(None).unwrap();
        match opened.stream {
            CameraStream::DecodedBatches {
                mut reader,
                geometry,
            } => {
                assert_eq!(geometry, SensorGeometry::new(640, 480));
                let mut batch = EventBatch::default();
                assert!(reader.read_batch(&mut batch).unwrap());
                assert!(!batch.events.is_empty());
                assert!(batch
                    .events
                    .windows(2)
                    .all(|pair| pair[0].t_us <= pair[1].t_us));
                assert!(batch
                    .events
                    .iter()
                    .all(|ev| ev.x < 640 && ev.y < 480 && (ev.polarity == 0 || ev.polarity == 1)));
            }
            CameraStream::NativePackets { .. } => panic!("expected DecodedBatches stream"),
        }
    }

    #[test]
    fn simulated_reader_reconfigures_activity_roi_and_pixel_mask() {
        let mut control_reader = SimulatedBatchReader::new(64, 48);
        let mut control = EventBatch::default();
        control_reader.read_batch(&mut control).unwrap();
        let masked = (control.events[0].x, control.events[0].y);
        let masked_count = control
            .events
            .iter()
            .filter(|event| (event.x, event.y) == masked)
            .count();
        assert!(masked_count > 0);

        let mut reader = SimulatedBatchReader::new(64, 48);
        let mut config = CameraConfig {
            roi: crate::config::RoiConfig::full_frame_for(64, 48),
            ..CameraConfig::default()
        };
        config.pixel_mask.masked_pixels.push(masked);
        reader.configure(&config).unwrap();
        let mut batch = EventBatch::default();
        reader.read_batch(&mut batch).unwrap();
        assert_eq!(batch.events.len(), control.events.len() - masked_count);
        assert!(batch
            .events
            .iter()
            .all(|event| (event.x, event.y) != masked));

        control_reader.read_batch(&mut control).unwrap();
        let roi_event = control
            .events
            .iter()
            .find(|event| (event.x, event.y) != masked)
            .expect("an unmasked control event");
        let roi = (roi_event.x, roi_event.y);
        let expected_roi_events = control
            .events
            .iter()
            .filter(|event| (event.x, event.y) == roi)
            .count();
        config.roi = crate::config::RoiConfig {
            x: roi.0,
            y: roi.1,
            width: 1,
            height: 1,
        };
        reader.configure(&config).unwrap();
        reader.read_batch(&mut batch).unwrap();
        assert!(expected_roi_events > 0);
        assert_eq!(batch.events.len(), expected_roi_events);
        assert!(batch.events.iter().all(|event| (event.x, event.y) == roi));

        config.roi = crate::config::RoiConfig::full_frame_for(64, 48);
        config.pixel_mask.masked_pixels.clear();
        config.biases.set("activity_level", -50);
        reader.configure(&config).unwrap();
        reader.read_batch(&mut batch).unwrap();
        assert_eq!(batch.events.len(), 8, "noise remains independently active");

        config.biases.set("activity_level", 0);
        config.biases.set("noise_level", -50);
        reader.configure(&config).unwrap();
        reader.read_batch(&mut batch).unwrap();
        assert_eq!(batch.events.len(), 112, "scene activity remains active");

        config.biases.set("activity_level", -50);
        reader.configure(&config).unwrap();
        reader.read_batch(&mut batch).unwrap();
        assert!(batch.events.is_empty());
    }

    #[test]
    fn registry_open_first_skips_virtual_drivers_but_explicit_open_works() {
        let mut registry = CameraDriverRegistry::new();
        registry.register(Box::new(SimulatedCameraDriver));

        let err = match registry.open_first() {
            Ok(_) => panic!("virtual driver must not auto-connect in open_first"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("no physical camera drivers"),
            "{err}"
        );

        let opened = registry.open("simulated", None).unwrap();
        assert_eq!(opened.descriptor.driver_id, "simulated");
    }

    #[test]
    fn simulated_camera_spawns_batch_pipeline_and_produces_preview_frames() {
        let driver = SimulatedCameraDriver;
        let opened = driver.open(None).unwrap();
        let cfg = CameraConfig::for_capabilities(opened.capabilities());
        let controller = opened
            .spawn_pipeline(cfg, PipelineOptions::preview_only(640, 480))
            .expect("spawn simulated camera pipeline");

        let frame = controller
            .frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("simulated camera emits preview frame");
        assert_eq!((frame.width, frame.height), (640, 480));
        assert!(frame.on_count + frame.off_count > 0);
        controller.shutdown().expect("shutdown simulated camera");
    }
}
