use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{pipeline::CdEvent, CameraError, Result};

pub(crate) mod aedat4;
pub(crate) mod dat;
pub(crate) mod es;

pub(crate) fn check_cancel(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(CameraError::Config(
            "decoded replay operation cancelled".into(),
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn infer_geometry(
    events: &[CdEvent],
    explicit_width: Option<u32>,
    explicit_height: Option<u32>,
    path: &Path,
    format_label: &str,
) -> Result<(u16, u16)> {
    let mut max_x = 0_u32;
    let mut max_y = 0_u32;
    if explicit_width.is_none() || explicit_height.is_none() {
        for event in events {
            max_x = max_x.max(u32::from(event.x));
            max_y = max_y.max(u32::from(event.y));
        }
    }

    let raw_width = explicit_width.unwrap_or_else(|| {
        if events.is_empty() {
            1
        } else {
            max_x.saturating_add(1).max(1)
        }
    });
    let raw_height = explicit_height.unwrap_or_else(|| {
        if events.is_empty() {
            1
        } else {
            max_y.saturating_add(1).max(1)
        }
    });

    let width = parse_dimension("width", raw_width, path, format_label)?;
    let height = parse_dimension("height", raw_height, path, format_label)?;
    Ok((width, height))
}

fn parse_dimension(name: &str, raw: u32, path: &Path, format_label: &str) -> Result<u16> {
    if raw == 0 {
        return Err(CameraError::Config(format!(
            "{format_label} file {} has invalid zero {name}",
            path.display()
        )));
    }
    u16::try_from(raw).map_err(|_| {
        CameraError::Config(format!(
            "{format_label} file {} {name} {raw} exceeds maximum 65535",
            path.display()
        ))
    })
}
