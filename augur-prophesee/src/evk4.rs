use std::time::{Duration, Instant};

use augur_core::{
    camera::{
        CameraCapabilities, DeviceInfo, EventCamera, ExternalTriggerControl, PacketStreamCamera,
        PacketStreamReader, PixelMaskControl, RoiControl, SensorMonitoring,
        SensorMonitoringControl, SensorMonitoringSelection, TriggerChannelSpec,
    },
    config::{CameraConfig, ExternalTriggerConfig, PixelMaskConfig, RoiConfig},
    CameraError, Result,
};

use crate::{
    async_stream::{AsyncBulkStreamReader, QUEUED_TRANSFERS, TRANSFER_BUF_SIZE},
    debug,
    sensors::{Imx636, PseeSensor},
    transport::Transport,
    treuzell::Treuzell,
};

pub struct Evk4Camera<S: PseeSensor> {
    transport: Transport,
    sensor: S,
    config: CameraConfig,
    info: DeviceInfo,
    trigger_channels: Vec<TriggerChannelSpec>,
    streaming: bool,
}

impl Evk4Camera<Imx636> {
    pub fn open_imx636() -> Result<Self> {
        Self::open_imx636_device(None)
    }

    pub fn open_imx636_device(device_id: Option<&str>) -> Result<Self> {
        let mut transport = Transport::open_device(device_id)?;
        let board = transport.board_info().clone();
        let interface_number = transport.interface_number();

        let mut fw_version = None;
        let mut serial = None;
        let mut sensor_id = None;
        let mut sensor_compatible = Vec::new();
        let mut sensor_name = None;
        let mut discovered_devices = Vec::new();

        {
            let mut tz = Treuzell::new(&mut transport);

            if let Ok(v) = tz.release_version() {
                fw_version = Some(format!("0x{v:06x}"));
            }
            if let Ok(raw) = tz.serial_raw() {
                serial = format_serial_hex(&raw);
            }

            let device_count = tz.get_device_count()?;
            debug::log(format!(
                "Treuzell reported {device_count} device(s) on interface {}",
                interface_number
            ));
            for dev in 0..device_count {
                let device_name = tz.get_device_name(dev);
                let compatible_result = tz.get_device_compatible(dev);
                let compatible = compatible_result.as_ref().cloned().unwrap_or_default();
                let probe_result = Imx636::probe(&mut tz, dev);
                let has_imx636_compat = compatible.iter().any(|c| {
                    c.contains("imx636") || c.contains("ccam5_gen42") || c.contains("gen42")
                });
                let probe_match = probe_result.as_ref().copied().unwrap_or(false);

                let compatible_summary = if compatible.is_empty() {
                    match &compatible_result {
                        Ok(_) => "<none>".to_string(),
                        Err(err) => format!("<error: {err}>"),
                    }
                } else {
                    compatible.join(",")
                };
                let name_summary = match &device_name {
                    Ok(name) => name.clone(),
                    Err(err) => format!("<error: {err}>"),
                };
                let probe_summary = match &probe_result {
                    Ok(value) => format!("{value}"),
                    Err(err) => format!("error: {err}"),
                };
                let summary = format!(
                    "device {dev}: name={name_summary}, compatible={compatible_summary}, imx636_compat={has_imx636_compat}, probe={probe_summary}"
                );
                debug::log(&summary);
                discovered_devices.push(summary);

                if has_imx636_compat || probe_match {
                    sensor_name = device_name.ok();
                    sensor_id = Some(dev);
                    sensor_compatible = compatible;
                    debug::log(format!("selected Treuzell device {dev} for IMX636 init"));
                    break;
                }
            }
        }

        let sensor_id = sensor_id.ok_or_else(|| {
            CameraError::Transport(format!(
                "no IMX636-compatible Treuzell device found on board; discovered: {}",
                if discovered_devices.is_empty() {
                    "<none>".to_string()
                } else {
                    discovered_devices.join(" | ")
                }
            ))
        })?;

        let mut sensor = Imx636::new(sensor_id, sensor_compatible.clone());
        sensor.init(&mut transport)?;
        discard_previous_session_data(&mut transport);

        let info = DeviceInfo {
            vendor: board.manufacturer.unwrap_or_else(|| "Prophesee".into()),
            model: board.product.unwrap_or_else(|| "EVK4".into()),
            serial: serial.or(board.usb_serial),
            firmware: fw_version,
            compatible: Some(if sensor_compatible.is_empty() {
                sensor_name.unwrap_or_else(|| sensor.name().into())
            } else {
                sensor_compatible.join(",")
            }),
        };

        let capabilities = sensor.capabilities();
        let trigger_channels = capabilities.trigger_channels.clone();
        let config = CameraConfig::for_capabilities(&capabilities);

        Ok(Self {
            transport,
            sensor,
            config,
            info,
            trigger_channels,
            streaming: false,
        })
    }
}

impl<S: PseeSensor> EventCamera for Evk4Camera<S> {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        let prepared = self.sensor.prepare_configuration(config)?;
        if self.streaming && prepared.external_triggers != self.config.external_triggers {
            return Err(CameraError::Config(
                "external triggers cannot be toggled while streaming".into(),
            ));
        }
        self.sensor
            .set_biases(&mut self.transport, &prepared.biases)?;
        self.sensor.set_roi(&mut self.transport, &prepared.roi)?;
        self.sensor
            .set_pixel_mask(&mut self.transport, &prepared.pixel_mask)?;
        self.sensor
            .set_digital_filter(&mut self.transport, &prepared.digital_filter)?;
        if !self.streaming || prepared.external_triggers != self.config.external_triggers {
            self.sensor
                .set_external_trigger(&mut self.transport, &prepared.external_triggers)?;
        }
        self.config = prepared;
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        if !self.streaming {
            self.sensor.start_streaming(&mut self.transport)?;
            self.streaming = true;
        }
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        if self.streaming {
            self.sensor.stop_streaming(&mut self.transport)?;
            self.streaming = false;
        }
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        self.info.clone()
    }

    fn capabilities(&self) -> CameraCapabilities {
        self.sensor.capabilities()
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        self.sensor.read_monitoring(&mut self.transport)
    }

    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        self.sensor
            .read_monitoring_selected(&mut self.transport, selection)
    }
}

impl<S: PseeSensor> RoiControl for Evk4Camera<S> {
    fn set_roi(&mut self, roi: &RoiConfig) -> Result<()> {
        self.sensor.set_roi(&mut self.transport, roi)?;
        self.config.roi = *roi;
        Ok(())
    }
}

impl<S: PseeSensor> PixelMaskControl for Evk4Camera<S> {
    fn set_pixel_mask(&mut self, mask: &PixelMaskConfig) -> Result<()> {
        self.sensor.set_pixel_mask(&mut self.transport, mask)?;
        self.config.pixel_mask = mask.clone();
        Ok(())
    }

    fn max_pixel_mask_slots(&self) -> Option<usize> {
        self.sensor.capabilities().pixel_mask.max_slots
    }
}

impl<S: PseeSensor> ExternalTriggerControl for Evk4Camera<S> {
    fn set_external_trigger(&mut self, cfg: &ExternalTriggerConfig) -> Result<()> {
        if self.streaming && *cfg != self.config.external_triggers {
            return Err(CameraError::Config(
                "external triggers cannot be toggled while streaming".into(),
            ));
        }
        self.sensor.set_external_trigger(&mut self.transport, cfg)?;
        self.config.external_triggers = cfg.clone();
        Ok(())
    }

    fn supported_trigger_channels(&self) -> &[TriggerChannelSpec] {
        &self.trigger_channels
    }
}

impl<S: PseeSensor> SensorMonitoringControl for Evk4Camera<S> {
    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        self.sensor.read_monitoring(&mut self.transport)
    }

    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        self.sensor
            .read_monitoring_selected(&mut self.transport, selection)
    }
}

/// Stream-endpoint reader sharing the camera's USB handle. Bulk reads on the
/// stream endpoint are safe to run concurrently with control transfers on the
/// control endpoints, which is what lets reconfiguration avoid stalling reads.
pub struct Evk4StreamReader {
    transport: Transport,
}

impl PacketStreamReader for Evk4StreamReader {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.transport.read_stream(buf)
    }
}

impl<S: PseeSensor> PacketStreamCamera for Evk4Camera<S> {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.transport.read_stream(buf)
    }

    fn split_stream_reader(&mut self) -> Option<Box<dyn PacketStreamReader>> {
        // Prefer the async multi-URB reader: it keeps transfers queued in the
        // kernel so there is no dead time between reads. Fall back to
        // synchronous single-transfer reads if setup fails.
        match AsyncBulkStreamReader::new(self.transport.clone(), QUEUED_TRANSFERS) {
            Ok(reader) => Some(Box::new(reader)),
            Err(err) => {
                debug::log(format!(
                    "async stream reader unavailable ({err}); using synchronous stream reads"
                ));
                Some(Box::new(Evk4StreamReader {
                    transport: self.transport.clone(),
                }))
            }
        }
    }
}

/// Longest time spent emptying the stream endpoint. The sensor is stopped, so
/// only a few device-side buffers are left and one read timeout ends the loop.
const STALE_DRAIN_LIMIT: Duration = Duration::from_secs(1);

/// Empties the stream endpoint of events the previous session left behind.
///
/// Call this only while the sensor is stopped. The board buffers data the last
/// session never read. Those events would become the first ones of the new
/// session, in the preview and in the recorded file, with the old session's
/// timestamps. The sensor clock restarts at zero, so every new event would then
/// lie in the past, and the first accumulation window could stay open for up to
/// one 16.8 s EVT3 clock period.
///
/// Best effort: a session that was killed can leave the endpoint with a
/// pending error. That must not keep the camera from opening, and the stream
/// itself reports an endpoint that stays broken.
fn discard_previous_session_data(transport: &mut Transport) {
    let started = Instant::now();
    let mut buffer = vec![0_u8; TRANSFER_BUF_SIZE];
    let mut discarded = 0_usize;
    while started.elapsed() < STALE_DRAIN_LIMIT {
        match transport.read_stream(&mut buffer) {
            Ok(len) => discarded += len,
            Err(CameraError::Timeout(_)) => break,
            Err(error) => {
                debug::log(format!("leftover data could not be read: {error}"));
                break;
            }
        }
    }
    if discarded > 0 {
        debug::log(format!(
            "discarded {discarded} bytes left over from the previous session"
        ));
    }
}

fn format_serial_hex(raw: &[u8]) -> Option<String> {
    if let Ok(bytes) = <[u8; 8]>::try_from(&raw[..raw.len().min(8)]) {
        return Some(format!("{:016x}", u64::from_le_bytes(bytes)));
    }
    if let Ok(bytes) = <[u8; 4]>::try_from(&raw[..raw.len().min(4)]) {
        return Some(format!("{:08x}", u32::from_le_bytes(bytes)));
    }
    None
}
