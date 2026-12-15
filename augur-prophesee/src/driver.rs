use augur_core::{
    camera::{
        CameraCapabilities, CameraDescriptor, CameraDriver, CameraStream, DeviceInfo, EventCamera,
        OpenedCamera,
    },
    pipeline::Evt3CorePreviewDecoder,
    Result,
};

use crate::{evk4::Evk4Camera, sensors::Imx636, transport::Transport};

pub struct PropheseeDriver;

impl CameraDriver for PropheseeDriver {
    fn driver_id(&self) -> &'static str {
        "prophesee-evk4"
    }

    fn display_name(&self) -> &'static str {
        "Prophesee EVK4 (Treuzell USB)"
    }

    fn default_capabilities(&self) -> CameraCapabilities {
        Imx636::capabilities()
    }

    fn enumerate(&self) -> Result<Vec<CameraDescriptor>> {
        let capabilities = self.default_capabilities();
        let boards = Transport::enumerate_boards()?;
        Ok(boards
            .into_iter()
            .map(|board| {
                let device_id = board.device_id();
                let info = DeviceInfo {
                    vendor: board
                        .board_info
                        .manufacturer
                        .unwrap_or_else(|| "Prophesee".into()),
                    model: board.board_info.product.unwrap_or_else(|| "EVK4".into()),
                    serial: board.board_info.usb_serial,
                    firmware: None,
                    compatible: Some("imx636".into()),
                };
                CameraDescriptor {
                    driver_id: self.driver_id().into(),
                    display_name: self.display_name().into(),
                    device_id,
                    info,
                    capabilities: capabilities.clone(),
                }
            })
            .collect())
    }

    fn open(&self, device_id: Option<&str>) -> Result<OpenedCamera> {
        let camera = Evk4Camera::open_imx636_device(device_id)?;
        let info = camera.device_info();
        let capabilities = camera.capabilities();
        let resolved_id = info
            .serial
            .clone()
            .unwrap_or_else(|| device_id.unwrap_or("default").to_owned());

        Ok(OpenedCamera {
            descriptor: CameraDescriptor {
                driver_id: self.driver_id().into(),
                display_name: self.display_name().into(),
                device_id: resolved_id,
                info,
                capabilities,
            },
            stream: CameraStream::NativePackets {
                camera: Box::new(camera),
                decoder: Box::new(Evt3CorePreviewDecoder::default()),
                write_evt3_header: true,
            },
        })
    }
}
