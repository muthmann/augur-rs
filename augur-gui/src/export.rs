use std::{
    fs::File,
    io::{BufWriter, Seek, Write},
    path::PathBuf,
};

use augur_core::{config::RoiConfig, io::ReplaySourceHandle, pipeline::CdEvent};
use augur_event_types::EventBatch;
use tiff::encoder::{colortype::Gray16, TiffEncoder};

#[derive(Debug, Clone)]
pub(crate) struct TiffStackExportParams {
    pub(crate) acq_time_us: u64,
    pub(crate) start_us: u64,
    pub(crate) end_us: u64,
    pub(crate) roi: Option<RoiConfig>,
    pub(crate) output_path: PathBuf,
    pub(crate) width: u16,
    pub(crate) height: u16,
}

pub(crate) type ExportEventSource = ReplaySourceHandle;

/// The exclusive end of a time range that a slider set in seconds, relative to
/// the first event. The slider rounds to milliseconds, so an end within that
/// distance of the last event means "to the end" and includes the last event.
pub(crate) fn range_end_offset_us(end_seconds: f64, duration_us: u64) -> u64 {
    let end_us = (end_seconds.max(0.0) * 1_000_000.0).round() as u64;
    if end_us.saturating_add(500) >= duration_us {
        duration_us.saturating_add(1)
    } else {
        end_us
    }
}

pub(crate) fn estimate_tiff_stack_frames(start_us: u64, end_us: u64, acq_time_us: u64) -> usize {
    if end_us <= start_us || acq_time_us == 0 {
        return 0;
    }

    let duration_us = end_us - start_us;
    duration_us
        .saturating_add(acq_time_us - 1)
        .saturating_div(acq_time_us)
        .min(usize::MAX as u64) as usize
}

pub(crate) fn export_tiff_stack(
    source: ExportEventSource,
    params: &TiffStackExportParams,
) -> Result<usize, String> {
    let validated = ValidatedExportParams::new(params)?;
    let file = File::create(&validated.output_path)
        .map_err(|err| format!("creating {} failed: {err}", validated.output_path.display()))?;
    let writer = BufWriter::new(file);
    let mut exporter = TiffStackWriter::new(writer, validated)?;

    let mut reader = source
        .open_reader(None)
        .map_err(|err| format!("opening export source failed: {err}"))?;
    let mut batch = EventBatch::default();
    'chunks: while reader
        .read_next_batch(16_384, &mut batch)
        .map_err(|err| format!("reading export events failed: {err}"))?
    {
        for event in batch.events.iter().copied().map(CdEvent::from) {
            if !exporter.process_event(event)? {
                break 'chunks;
            }
        }
    }

    exporter.finish()
}

#[derive(Debug, Clone)]
struct ValidatedExportParams {
    acq_time_us: u64,
    start_us: u64,
    end_us: u64,
    roi: Option<RoiConfig>,
    output_path: PathBuf,
    width: u16,
    height: u16,
    output_width: u32,
    output_height: u32,
}

impl ValidatedExportParams {
    fn new(params: &TiffStackExportParams) -> Result<Self, String> {
        if params.acq_time_us == 0 {
            return Err("acquisition time must be > 0".into());
        }
        if params.width == 0 || params.height == 0 {
            return Err("export dimensions must be > 0".into());
        }
        if params.end_us <= params.start_us {
            return Err("export end time must be greater than start time".into());
        }

        let roi = match params.roi {
            Some(roi) => {
                roi.validate(params.width, params.height)
                    .map_err(|err| format!("invalid export ROI: {err}"))?;
                Some(roi)
            }
            None => None,
        };
        let (output_width, output_height) = roi
            .map(|roi| (u32::from(roi.width), u32::from(roi.height)))
            .unwrap_or((u32::from(params.width), u32::from(params.height)));

        Ok(Self {
            acq_time_us: params.acq_time_us,
            start_us: params.start_us,
            end_us: params.end_us,
            roi,
            output_path: params.output_path.clone(),
            width: params.width,
            height: params.height,
            output_width,
            output_height,
        })
    }
}

struct TiffStackWriter<W> {
    encoder: TiffEncoder<W>,
    params: ValidatedExportParams,
    frame_start_us: u64,
    frame_end_us: u64,
    full_frame: Vec<u16>,
    roi_frame: Vec<u16>,
    frame_count: usize,
    finished: bool,
}

impl<W> TiffStackWriter<W>
where
    W: Write + Seek,
{
    fn new(writer: W, params: ValidatedExportParams) -> Result<Self, String> {
        let encoder = TiffEncoder::new(writer)
            .map_err(|err| format!("creating TIFF encoder failed: {err}"))?;
        let pixel_count = usize::from(params.width) * usize::from(params.height);
        Ok(Self {
            encoder,
            frame_start_us: params.start_us,
            frame_end_us: params.start_us.saturating_add(params.acq_time_us),
            full_frame: vec![0; pixel_count],
            roi_frame: Vec::new(),
            frame_count: 0,
            finished: false,
            params,
        })
    }

    fn process_event(&mut self, event: CdEvent) -> Result<bool, String> {
        if self.finished {
            return Ok(false);
        }
        if event.timestamp < self.params.start_us {
            return Ok(true);
        }

        while event.timestamp >= self.frame_end_us && self.frame_start_us < self.params.end_us {
            self.write_current_frame()?;
            self.advance_frame();
        }

        if self.frame_start_us >= self.params.end_us || event.timestamp >= self.params.end_us {
            self.finished = true;
            return Ok(false);
        }

        if event.x < self.params.width && event.y < self.params.height {
            let idx = usize::from(event.y) * usize::from(self.params.width) + usize::from(event.x);
            self.full_frame[idx] = self.full_frame[idx].saturating_add(1);
        }

        Ok(true)
    }

    fn finish(mut self) -> Result<usize, String> {
        while self.frame_start_us < self.params.end_us {
            self.write_current_frame()?;
            self.advance_frame();
        }

        Ok(self.frame_count)
    }

    fn write_current_frame(&mut self) -> Result<(), String> {
        let image = self
            .encoder
            .new_image::<Gray16>(self.params.output_width, self.params.output_height)
            .map_err(|err| format!("creating TIFF frame {} failed: {err}", self.frame_count + 1))?;

        if let Some(roi) = self.params.roi {
            self.roi_frame.clear();
            self.roi_frame
                .reserve_exact(usize::from(roi.width) * usize::from(roi.height));
            for y in roi.y..roi.y.saturating_add(roi.height) {
                let start = usize::from(y) * usize::from(self.params.width) + usize::from(roi.x);
                let end = start + usize::from(roi.width);
                self.roi_frame
                    .extend_from_slice(&self.full_frame[start..end]);
            }
            image.write_data(&self.roi_frame).map_err(|err| {
                format!("writing TIFF frame {} failed: {err}", self.frame_count + 1)
            })?;
        } else {
            image.write_data(&self.full_frame).map_err(|err| {
                format!("writing TIFF frame {} failed: {err}", self.frame_count + 1)
            })?;
        }

        self.frame_count += 1;
        self.full_frame.fill(0);
        self.roi_frame.clear();
        Ok(())
    }

    fn advance_frame(&mut self) {
        self.frame_start_us = self.frame_end_us;
        self.frame_end_us = self.frame_end_us.saturating_add(self.params.acq_time_us);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        io::BufReader,
        path::PathBuf,
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };

    use tiff::decoder::{Decoder, DecodingResult};

    use super::{
        estimate_tiff_stack_frames, export_tiff_stack, ExportEventSource, TiffStackExportParams,
    };
    use augur_core::{
        config::RoiConfig, metadata::RecordingMetadata, pipeline::CdEvent, replay::ReplayFileInfo,
    };

    #[test]
    fn estimated_frame_count_rounds_up_partial_windows() {
        assert_eq!(estimate_tiff_stack_frames(0, 100_000, 50_000), 2);
        assert_eq!(estimate_tiff_stack_frames(0, 100_001, 50_000), 3);
        assert_eq!(estimate_tiff_stack_frames(50_000, 50_000, 50_000), 0);
    }

    #[test]
    fn decoded_export_writes_multi_page_roi_tiff() {
        let output_path = unique_temp_path("decoded_roi_stack");
        let events = Arc::new(vec![
            CdEvent {
                x: 2,
                y: 2,
                timestamp: 20_000,
                polarity: true,
            },
            CdEvent {
                x: 1,
                y: 1,
                timestamp: 60_000,
                polarity: false,
            },
        ]);
        let params = TiffStackExportParams {
            acq_time_us: 50_000,
            start_us: 0,
            end_us: 100_000,
            roi: Some(RoiConfig {
                x: 1,
                y: 1,
                width: 2,
                height: 2,
            }),
            output_path: output_path.clone(),
            width: 4,
            height: 3,
        };

        let info = ReplayFileInfo {
            file_size: 0,
            data_offset: 0,
            width: 4,
            height: 3,
            metadata: RecordingMetadata::default(),
            total_duration_us: 100_000,
            first_timestamp_us: 0,
            nominal_bytes_per_sec: None,
            time_index: Default::default(),
        };
        let frame_count = export_tiff_stack(
            ExportEventSource::from_decoded_events(events.into(), info),
            &params,
        )
        .unwrap();
        assert_eq!(frame_count, 2);

        let mut decoder = Decoder::new(BufReader::new(File::open(&output_path).unwrap())).unwrap();
        let mut pages = Vec::new();
        loop {
            assert_eq!(decoder.dimensions().unwrap(), (2, 2));
            match decoder.read_image().unwrap() {
                DecodingResult::U16(pixels) => pages.push(pixels),
                other => panic!("unexpected TIFF pixel format: {other:?}"),
            }
            if decoder.more_images() {
                decoder.next_image().unwrap();
            } else {
                break;
            }
        }

        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0], vec![0, 0, 0, 1]);
        assert_eq!(pages[1], vec![1, 0, 0, 0]);

        fs::remove_file(output_path).unwrap();
    }

    #[test]
    fn raw_export_writes_multi_page_tiff_via_format_registry() {
        let raw_path = std::env::temp_dir().join(format!(
            "raw_export_input_{}_{}.raw",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let output_path = unique_temp_path("raw_stack");
        let mut raw_bytes =
            b"% format EVT3;width=4;height=4\n% geometry 4x4\n% evt 3.0\n% end\n".to_vec();
        let words: [u16; 7] = [
            0x8000,                 // TIME_HIGH = 0
            0x6000 | 10,            // TIME_LOW = 10
            1,                      // ADDR_Y = 1
            0x2000 | (1 << 11) | 2, // ADDR_X = 2, ON
            0x6000 | 60,            // TIME_LOW = 60
            2,                      // ADDR_Y = 2
            0x2000 | 3,             // ADDR_X = 3, OFF
        ];
        for word in words {
            raw_bytes.extend_from_slice(&word.to_le_bytes());
        }
        fs::write(&raw_path, raw_bytes).unwrap();

        let session = augur_core::io::EventFormatRegistry::default_registry()
            .open_replay_session(
                &raw_path,
                50,
                augur_core::pipeline::PipelineOptions::preview_only(4, 4),
                None,
            )
            .unwrap();
        session.controller.shutdown().unwrap();

        let params = TiffStackExportParams {
            acq_time_us: 50,
            start_us: 0,
            end_us: 100,
            roi: None,
            output_path: output_path.clone(),
            width: 4,
            height: 4,
        };
        let frame_count = export_tiff_stack(session.source, &params).unwrap();
        assert_eq!(frame_count, 2);

        fs::remove_file(raw_path).unwrap();
        fs::remove_file(output_path).unwrap();
    }

    fn unique_temp_path(stem: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("{stem}_{}_{}.tiff", std::process::id(), nanos))
    }
}
