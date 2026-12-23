use std::{
    fs::{File, OpenOptions},
    io::BufWriter,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{pipeline::CdEvent, CameraError, Result};

use self::{dat::DatEventWriter, es::EsEventWriter};

pub(crate) mod aedat4;
pub(crate) mod dat;
pub(crate) mod es;

pub(crate) enum DecodedEventWriter {
    Es(EsEventWriter<BufWriter<File>>),
    Dat(DatEventWriter<BufWriter<File>>),
}

impl DecodedEventWriter {
    pub(crate) fn create(
        path: &Path,
        width: u16,
        height: u16,
        buffer_bytes: usize,
    ) -> Result<Self> {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        let format = match extension.as_deref() {
            Some("es") => "es",
            Some("dat") => "dat",
            Some("raw") => {
                return Err(CameraError::Config(format!(
                    "decoded recording {} cannot write .raw; choose .es (Event Stream v2.0 DVS) or .dat (v2)",
                    path.display()
                )))
            }
            _ => {
                return Err(CameraError::Config(format!(
                    "unsupported decoded recording extension for {}; choose .es (Event Stream v2.0 DVS) or .dat (v2)",
                    path.display()
                )))
            }
        };

        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let writer = BufWriter::with_capacity(buffer_bytes.max(1), file);
        let result = match format {
            "es" => EsEventWriter::new(writer, width, height).map(Self::Es),
            "dat" => DatEventWriter::new(writer, width, height).map(Self::Dat),
            _ => unreachable!("decoded recording format was validated above"),
        };
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result
    }

    pub(crate) fn write_batch(&mut self, events: &[CdEvent]) -> Result<usize> {
        match self {
            Self::Es(writer) => writer.write_events(events),
            Self::Dat(writer) => writer.write_events(events),
        }
    }

    pub(crate) fn flush_and_finish(self) -> Result<u64> {
        match self {
            Self::Es(writer) => writer.finish().map(|bytes| bytes as u64),
            Self::Dat(writer) => writer.finish().map(|bytes| bytes as u64),
        }
    }
}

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
