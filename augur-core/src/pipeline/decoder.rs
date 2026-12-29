use std::{
    ops::Range,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Instant,
};

use augur_event_types::{CompactEvent, CursorId, EventBatch, ExternalTriggerEvent};
use crossbeam_channel::Sender;
use evt3_core::{CdEvent as Evt3CdEvent, Evt3Decoder, TriggerEvent as Evt3TriggerEvent};

use super::{
    stats::PipelineStatsInner,
    tally::{Evt3Tally, StreamTally},
    CameraConfig, CdEvent, LiveEventSource, PREVIEW_FRAME_QUEUE_CAPACITY,
};
use crate::{
    camera::{SensorMonitoring, SensorMonitoringSelection},
    evt3_timestamps::Evt3TimestampMapper,
    CameraError, Result,
};

pub(super) const PREVIEW_FRAME_POOL_CAPACITY: usize = PREVIEW_FRAME_QUEUE_CAPACITY * 2;
/// Upper bound on trigger edges held as pending preview-frame annotations.
/// Only a CD-driven frame emission or the EOF flush drains them, so a stream
/// without CD events needs this cap to stay bounded. At 16 B per edge this is
/// ~1 MB, far more than any single frame window annotates.
pub(super) const MAX_PENDING_TRIGGERS: usize = 65_536;

pub trait PreviewDecoder: Send + 'static {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()>;

    /// Appends the external trigger edges decoded by the most recent
    /// `decode_bytes` call to `out`, draining the decoder's internal buffer.
    /// Decoders without a trigger concept keep the default no-op.
    fn take_triggers(&mut self, out: &mut Vec<ExternalTriggerEvent>) {
        let _ = out;
    }

    fn finish_stream(&mut self) -> Result<()> {
        Ok(())
    }

    /// A counter for everything that passes through the stream, for formats that
    /// have one. It runs apart from this decoder, which may miss packets.
    fn stream_tally(&self) -> Option<Box<dyn StreamTally>> {
        None
    }

    fn estimate_event_count(bytes: &[u8]) -> u64
    where
        Self: Sized,
    {
        let _ = bytes;
        0
    }
}

impl PreviewDecoder for Box<dyn PreviewDecoder> {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()> {
        (**self).decode_bytes(bytes, out)
    }

    fn take_triggers(&mut self, out: &mut Vec<ExternalTriggerEvent>) {
        (**self).take_triggers(out);
    }

    fn finish_stream(&mut self) -> Result<()> {
        (**self).finish_stream()
    }

    fn stream_tally(&self) -> Option<Box<dyn StreamTally>> {
        (**self).stream_tally()
    }
}

/// Streaming reader yielding already-decoded event batches directly into the
/// preview/analysis pipeline without intermediate wire-format serialization.
pub trait EventBatchReader: Send {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        Ok(())
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        Ok(SensorMonitoring::default())
    }

    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        self.read_monitoring()
            .map(|values| selection.filter(values))
    }

    /// Transport packets the driver knows it lost since the source was opened,
    /// or `None` when it keeps no such count.
    fn dropped_packets(&mut self) -> Option<u64> {
        None
    }

    /// Fill `out` with the next decoded batch. Returns `Ok(false)` at EOF, or
    /// `Err(CameraError::Timeout(_))` when paused/idle so the worker polls stop.
    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool>;
}

impl EventBatchReader for Box<dyn EventBatchReader> {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        (**self).configure(config)
    }

    fn start(&mut self) -> Result<()> {
        (**self).start()
    }

    fn stop(&mut self) -> Result<()> {
        (**self).stop()
    }

    fn read_monitoring(&mut self) -> Result<SensorMonitoring> {
        (**self).read_monitoring()
    }

    fn read_monitoring_selected(
        &mut self,
        selection: SensorMonitoringSelection,
    ) -> Result<SensorMonitoring> {
        (**self).read_monitoring_selected(selection)
    }

    fn dropped_packets(&mut self) -> Option<u64> {
        (**self).dropped_packets()
    }

    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        (**self).read_batch(out)
    }
}

#[derive(Debug, Default)]
pub struct Evt3CorePreviewDecoder {
    inner: Evt3Decoder,
    cd_scratch: Vec<Evt3CdEvent>,
    trigger_scratch: Vec<Evt3TriggerEvent>,
    pending_triggers: Vec<ExternalTriggerEvent>,
    timestamp_mapper: Evt3TimestampMapper,
}

impl Evt3CorePreviewDecoder {
    pub fn with_expected_timestamp(expected_timestamp_us: u64) -> Self {
        Self {
            timestamp_mapper: Evt3TimestampMapper::with_expected_timestamp(expected_timestamp_us),
            ..Self::default()
        }
    }
}

impl PreviewDecoder for Evt3CorePreviewDecoder {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()> {
        out.clear();
        self.cd_scratch.clear();
        self.trigger_scratch.clear();

        self.inner
            .decode_bytes(bytes, &mut self.cd_scratch, &mut self.trigger_scratch)
            .map_err(|e| CameraError::Other(format!("evt3 decode failed: {e}")))?;

        self.timestamp_mapper.anchor_batch(
            self.cd_scratch.first().map(|event| event.timestamp),
            self.trigger_scratch.first().map(|event| event.timestamp),
        );
        out.reserve(self.cd_scratch.len());
        for event in &self.cd_scratch {
            out.push(CdEvent {
                x: event.x,
                y: event.y,
                timestamp: self.timestamp_mapper.map_cd(event.timestamp),
                polarity: event.polarity != 0,
            });
        }

        // evt3 owns rollover reconstruction. Both streams share the batch's
        // fixed replay offset and clamp regressions independently.
        self.pending_triggers.reserve(self.trigger_scratch.len());
        for trigger in &self.trigger_scratch {
            let timestamp_us = self.timestamp_mapper.map_trigger(trigger.timestamp);
            self.pending_triggers.push(ExternalTriggerEvent::new(
                timestamp_us,
                trigger.id,
                trigger.value != 0,
            ));
        }

        Ok(())
    }

    fn take_triggers(&mut self, out: &mut Vec<ExternalTriggerEvent>) {
        out.append(&mut self.pending_triggers);
    }

    fn finish_stream(&mut self) -> Result<()> {
        self.inner.finish_stream_lenient();
        Ok(())
    }

    fn stream_tally(&self) -> Option<Box<dyn StreamTally>> {
        Some(Box::<Evt3Tally>::default())
    }

    fn estimate_event_count(bytes: &[u8]) -> u64 {
        estimate_evt3_cd_events(bytes)
    }
}

#[derive(Debug, Clone)]
pub struct PreviewFrame {
    /// Host monotonic time when accumulation produced this frame. Retained
    /// snapshots keep this value so hosts can measure queue and display age.
    pub produced_at: Instant,
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u16>,
    pub pixels_on: Vec<u16>,
    pub pixels_off: Vec<u16>,
    pub cached_total_histogram: Vec<u64>,
    pub cached_signed_histogram: Vec<u64>,
    pub on_count: u64,
    pub off_count: u64,
    pub events: Option<Vec<CdEvent>>,
    pub event_range: Option<Range<u64>>,
    pub event_source: Option<LiveEventSource>,
    /// External trigger edges whose timestamps fall inside this frame's
    /// accumulation window, in timestamp order. Delivery through the bounded
    /// preview channel is best-effort; exact trigger data is recomputed from
    /// the recorded RAW file.
    pub external_triggers: Vec<ExternalTriggerEvent>,
    pub window_start_us: u64,
    pub window_end_us: u64,
}

impl PreviewFrame {
    pub fn raw_events_available(&self) -> bool {
        self.events.is_some() || (self.event_source.is_some() && self.event_range.is_some())
    }

    pub fn event_count(&self) -> Option<usize> {
        if let Some(events) = &self.events {
            return Some(events.len());
        }
        let range = self.event_range.as_ref()?;
        usize::try_from(range.end.saturating_sub(range.start)).ok()
    }

    pub fn events_snapshot(&self) -> Option<Vec<CdEvent>> {
        if let Some(events) = &self.events {
            return Some(events.clone());
        }
        let source = self.event_source.as_ref()?;
        source.events_for_range(self.event_range.clone()?)
    }

    pub fn compact_events_snapshot(&self) -> Option<Vec<CompactEvent>> {
        if let Some(events) = &self.events {
            return Some(events.iter().copied().map(CompactEvent::from).collect());
        }
        let source = self.event_source.as_ref()?;
        source.compact_events_for_range(self.event_range.clone()?)
    }
}

pub fn accumulate_compact_frame(
    events: &[CompactEvent],
    external_triggers: &[ExternalTriggerEvent],
    width: u16,
    height: u16,
    window_start_us: u64,
    window_end_us: u64,
    include_raw_events: bool,
) -> PreviewFrame {
    let pixel_count = width as usize * height as usize;
    let mut frame_buffers = take_preview_frame_buffers(pixel_count);
    frame_buffers.pixels.fill(0);
    frame_buffers.pixels_on.fill(0);
    frame_buffers.pixels_off.fill(0);
    reset_histogram_bins(&mut frame_buffers.total_histogram, pixel_count as u64);
    reset_histogram_bins(&mut frame_buffers.signed_histogram, pixel_count as u64);

    let mut on_count = 0_u64;
    let mut off_count = 0_u64;
    let mut raw_events = include_raw_events.then(|| Vec::with_capacity(events.len()));

    for compact in events {
        let event = CdEvent::from(*compact);
        if event.x >= width || event.y >= height {
            continue;
        }
        if let Some(raw_events) = &mut raw_events {
            raw_events.push(event);
        }
        let idx = event.y as usize * width as usize + event.x as usize;
        let old_total = frame_buffers.pixels[idx];
        let new_total = old_total.saturating_add(1);
        frame_buffers.pixels[idx] = new_total;
        transition_histogram_bin(&mut frame_buffers.total_histogram, old_total, new_total);

        let old_on = frame_buffers.pixels_on[idx];
        let old_off = frame_buffers.pixels_off[idx];
        if event.polarity {
            frame_buffers.pixels_on[idx] = old_on.saturating_add(1);
            on_count += 1;
        } else {
            frame_buffers.pixels_off[idx] = old_off.saturating_add(1);
            off_count += 1;
        }
        let new_on = frame_buffers.pixels_on[idx];
        let new_off = frame_buffers.pixels_off[idx];
        transition_histogram_bin(
            &mut frame_buffers.signed_histogram,
            old_on.abs_diff(old_off),
            new_on.abs_diff(new_off),
        );
    }

    PreviewFrame {
        produced_at: Instant::now(),
        width,
        height,
        pixels: frame_buffers.pixels,
        pixels_on: frame_buffers.pixels_on,
        pixels_off: frame_buffers.pixels_off,
        cached_total_histogram: frame_buffers.total_histogram,
        cached_signed_histogram: frame_buffers.signed_histogram,
        on_count,
        off_count,
        events: raw_events,
        event_range: None,
        event_source: None,
        external_triggers: augur_event_types::inclusive_trigger_window(
            external_triggers,
            window_start_us,
            window_end_us,
        )
        .to_vec(),
        window_start_us,
        window_end_us,
    }
}

/// Accumulates the camera-independent plugin input without preview-only
/// polarity planes or histogram caches. The total pixel plane, polarity counts,
/// raw-event visibility and inclusive trigger annotation match the preview path.
pub fn accumulate_compact_analysis_frame(
    events: &[CompactEvent],
    external_triggers: &[ExternalTriggerEvent],
    width: u16,
    height: u16,
    window_start_us: u64,
    window_end_us: u64,
    include_raw_events: bool,
) -> PreviewFrame {
    let pixel_count = width as usize * height as usize;
    let mut frame_buffers = take_frame_buffers(pixel_count, false);
    let mut on_count = 0_u64;
    let mut off_count = 0_u64;
    let mut raw_events = include_raw_events.then(|| Vec::with_capacity(events.len()));
    for compact in events {
        let event = CdEvent::from(*compact);
        if event.x >= width || event.y >= height {
            continue;
        }
        if let Some(raw_events) = &mut raw_events {
            raw_events.push(event);
        }
        let idx = event.y as usize * width as usize + event.x as usize;
        frame_buffers.pixels[idx] = frame_buffers.pixels[idx].saturating_add(1);
        if event.polarity {
            on_count += 1;
        } else {
            off_count += 1;
        }
    }
    PreviewFrame {
        produced_at: Instant::now(),
        width,
        height,
        pixels: frame_buffers.pixels,
        pixels_on: frame_buffers.pixels_on,
        pixels_off: frame_buffers.pixels_off,
        cached_total_histogram: frame_buffers.total_histogram,
        cached_signed_histogram: frame_buffers.signed_histogram,
        on_count,
        off_count,
        events: raw_events,
        event_range: None,
        event_source: None,
        external_triggers: augur_event_types::inclusive_trigger_window(
            external_triggers,
            window_start_us,
            window_end_us,
        )
        .to_vec(),
        window_start_us,
        window_end_us,
    }
}

impl Drop for PreviewFrame {
    fn drop(&mut self) {
        recycle_preview_frame_buffers(PreviewFrameBuffers {
            pixels: std::mem::take(&mut self.pixels),
            pixels_on: std::mem::take(&mut self.pixels_on),
            pixels_off: std::mem::take(&mut self.pixels_off),
            total_histogram: std::mem::take(&mut self.cached_total_histogram),
            signed_histogram: std::mem::take(&mut self.cached_signed_histogram),
        });
    }
}

pub const PREVIEW_HISTOGRAM_BINS: usize = 4096;

#[derive(Debug)]
pub(super) struct PreviewFrameBuffers {
    pub(super) pixels: Vec<u16>,
    pub(super) pixels_on: Vec<u16>,
    pub(super) pixels_off: Vec<u16>,
    pub(super) total_histogram: Vec<u64>,
    pub(super) signed_histogram: Vec<u64>,
}

static PREVIEW_FRAME_BUFFER_POOL: OnceLock<Mutex<Vec<PreviewFrameBuffers>>> = OnceLock::new();

pub(super) fn preview_frame_buffer_pool() -> &'static Mutex<Vec<PreviewFrameBuffers>> {
    PREVIEW_FRAME_BUFFER_POOL
        .get_or_init(|| Mutex::new(Vec::with_capacity(PREVIEW_FRAME_POOL_CAPACITY)))
}

pub(super) fn take_preview_frame_buffers(pixel_count: usize) -> PreviewFrameBuffers {
    take_frame_buffers(pixel_count, true)
}

pub(super) fn take_frame_buffers(pixel_count: usize, preview_planes: bool) -> PreviewFrameBuffers {
    let mut buffers = preview_frame_buffer_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut frame_buffers = buffers.pop().unwrap_or_else(|| PreviewFrameBuffers {
        pixels: Vec::new(),
        pixels_on: Vec::new(),
        pixels_off: Vec::new(),
        total_histogram: Vec::new(),
        signed_histogram: Vec::new(),
    });
    frame_buffers.pixels.clear();
    frame_buffers.pixels.resize(pixel_count, 0);
    frame_buffers.pixels_on.clear();
    frame_buffers.pixels_off.clear();
    frame_buffers.total_histogram.clear();
    frame_buffers.signed_histogram.clear();
    if preview_planes {
        frame_buffers.pixels_on.resize(pixel_count, 0);
        frame_buffers.pixels_off.resize(pixel_count, 0);
        reset_histogram_bins(&mut frame_buffers.total_histogram, pixel_count as u64);
        reset_histogram_bins(&mut frame_buffers.signed_histogram, pixel_count as u64);
    }
    frame_buffers
}

pub(super) fn recycle_preview_frame_buffers(buffers: PreviewFrameBuffers) {
    let mut pool = preview_frame_buffer_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if pool.len() < PREVIEW_FRAME_POOL_CAPACITY {
        pool.push(buffers);
    }
}

pub(super) fn reset_preview_frame_accumulators(
    frame_buffers: &mut PreviewFrameBuffers,
    frame_events: &mut Vec<CdEvent>,
    on_count: &mut u64,
    off_count: &mut u64,
    frame_start_ts: &mut Option<u64>,
) {
    frame_buffers.pixels.fill(0);
    frame_buffers.pixels_on.fill(0);
    frame_buffers.pixels_off.fill(0);
    let pixel_count = frame_buffers.pixels.len() as u64;
    reset_histogram_bins(&mut frame_buffers.total_histogram, pixel_count);
    reset_histogram_bins(&mut frame_buffers.signed_histogram, pixel_count);
    frame_events.clear();
    *on_count = 0;
    *off_count = 0;
    *frame_start_ts = None;
}

/// Caps the pending-annotation buffer at `MAX_PENDING_TRIGGERS`, dropping the
/// oldest edges first, and returns how many were dropped.
///
/// Only a CD-driven frame emission or the EOF flush drains this buffer, so a
/// stream whose CD events are too sparse to close a window (a dark box, or a
/// trigger-only protocol) would otherwise grow it for the whole session. The
/// recent tail is kept because that is what an upcoming frame would annotate.
pub(super) fn bound_pending_triggers(pending_triggers: &mut Vec<ExternalTriggerEvent>) -> usize {
    let excess = pending_triggers.len().saturating_sub(MAX_PENDING_TRIGGERS);
    if excess > 0 {
        pending_triggers.drain(..excess);
    }
    excess
}

/// Splits off the pending triggers that belong to a frame ending at
/// `window_end_us`. Pending triggers are timestamp-ordered, so this is the
/// prefix with `timestamp_us <= window_end_us`.
pub(super) fn split_frame_triggers(
    pending_triggers: &mut Vec<ExternalTriggerEvent>,
    window_end_us: u64,
) -> Vec<ExternalTriggerEvent> {
    let split = pending_triggers.partition_point(|trigger| trigger.timestamp_us <= window_end_us);
    let remainder = pending_triggers.split_off(split);
    std::mem::replace(pending_triggers, remainder)
}

/// A jump in a replay: which image the consumer waits for, and what happens
/// after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewJump {
    /// The first image that ends at or after this time is delivered even if
    /// the consumer is slow. The images before it are only in the way.
    pub target_us: u64,
    /// Wait after that image until [`super::PipelineController::resume_preview`]
    /// or the next jump, so that the image after it is not lost.
    pub then_wait: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewFlow {
    Running,
    Jumping(PreviewJump),
    Waiting,
}

#[derive(Debug, Clone)]
pub(super) struct PreviewGate(Arc<Mutex<PreviewFlow>>);

impl PreviewGate {
    pub(super) fn new(jump: Option<PreviewJump>) -> Self {
        Self(Arc::new(Mutex::new(
            jump.map_or(PreviewFlow::Running, PreviewFlow::Jumping),
        )))
    }

    fn flow(&self) -> std::sync::MutexGuard<'_, PreviewFlow> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn jump(&self, jump: PreviewJump) {
        *self.flow() = PreviewFlow::Jumping(jump);
    }

    pub(super) fn wait(&self) {
        *self.flow() = PreviewFlow::Waiting;
    }

    pub(super) fn run(&self) {
        *self.flow() = PreviewFlow::Running;
    }

    fn is_jumping(&self) -> bool {
        matches!(*self.flow(), PreviewFlow::Jumping(_))
    }

    /// Returns when an image that ends at `window_end_us` may be sent. For the
    /// wanted image there is a free place in the queue then.
    fn pass(&self, frame_tx: &Sender<PreviewFrame>, window_end_us: u64, is_last: bool) {
        loop {
            let flow = *self.flow();
            let hold = match flow {
                PreviewFlow::Running => false,
                PreviewFlow::Waiting => true,
                PreviewFlow::Jumping(jump) => {
                    (is_last || window_end_us >= jump.target_us) && frame_tx.is_full()
                }
            };
            if !hold {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn delivered(&self, window_end_us: u64) {
        let mut flow = self.flow();
        if let PreviewFlow::Jumping(jump) = *flow {
            if window_end_us >= jump.target_us {
                *flow = if jump.then_wait {
                    PreviewFlow::Waiting
                } else {
                    PreviewFlow::Running
                };
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_preview_frame(
    frame_tx: &Sender<PreviewFrame>,
    stats_preview: &Arc<Mutex<PipelineStatsInner>>,
    event_source: &LiveEventSource,
    recording_cursor: Option<CursorId>,
    frame_buffers: &mut PreviewFrameBuffers,
    frame_events: &mut Vec<CdEvent>,
    pending_triggers: &mut Vec<ExternalTriggerEvent>,
    capture_raw_events: bool,
    on_count: &mut u64,
    off_count: &mut u64,
    frame_start_ts: &mut Option<u64>,
    width: u16,
    height: u16,
    pixel_count: usize,
    window_end_us: u64,
    gate: &PreviewGate,
    is_last: bool,
) {
    let Some(window_start_us) = *frame_start_ts else {
        return;
    };

    // Triggers assigned to this frame leave the pending queue either way:
    // if the frame is dropped below, its triggers drop with it (live preview
    // delivery is best-effort; replayed RAW data is exact).
    let frame_triggers = split_frame_triggers(pending_triggers, window_end_us);

    let event_range = if !capture_raw_events || frame_events.is_empty() {
        None
    } else {
        // Archiving a frame's raw events into the shared ring is best-effort.
        // A single accumulation window can legitimately exceed the ring
        // capacity (high event rates, or a long replay window), in which case
        // `append_cd_frame` returns `FrameTooLarge`. That must NOT tear down the
        // preview thread: the visual frame is already fully accumulated and can
        // still be shown. We emit it without a ring-backed event range and count
        // the archival miss as a frame drop for visibility.
        match event_source.append_cd_frame(frame_events, window_start_us, window_end_us) {
            Ok(range) => {
                if let Some(cursor) = recording_cursor {
                    event_source.advance_cursor(cursor, range.end);
                }
                Some(range)
            }
            Err(_err) => {
                if let Ok(mut s) = stats_preview.lock() {
                    s.record_preview_frame_drop();
                }
                None
            }
        }
    };

    gate.pass(frame_tx, window_end_us, is_last);
    if frame_tx.is_full() {
        reset_preview_frame_accumulators(
            frame_buffers,
            frame_events,
            on_count,
            off_count,
            frame_start_ts,
        );
        if let Ok(mut s) = stats_preview.lock() {
            s.record_preview_frame_drop();
        }
        return;
    }

    let frame_send_started = Instant::now();
    let raw_events = if capture_raw_events {
        let next_capacity = frame_events.capacity().max(8_192);
        Some(std::mem::replace(
            frame_events,
            Vec::with_capacity(next_capacity),
        ))
    } else {
        frame_events.clear();
        None
    };
    let frame_buffers = std::mem::replace(frame_buffers, take_preview_frame_buffers(pixel_count));
    let frame = PreviewFrame {
        produced_at: Instant::now(),
        width,
        height,
        pixels: frame_buffers.pixels,
        pixels_on: frame_buffers.pixels_on,
        pixels_off: frame_buffers.pixels_off,
        cached_total_histogram: frame_buffers.total_histogram,
        cached_signed_histogram: frame_buffers.signed_histogram,
        on_count: *on_count,
        off_count: *off_count,
        events: raw_events,
        event_range,
        event_source: Some(event_source.clone()),
        external_triggers: frame_triggers,
        window_start_us,
        window_end_us,
    };
    match frame_tx.try_send(frame) {
        Ok(()) => {
            gate.delivered(window_end_us);
            if let Ok(mut s) = stats_preview.lock() {
                s.record_preview_frame_queue_depth(frame_tx.len());
                s.record_preview_frame_send_time(frame_send_started.elapsed());
            }
        }
        Err(_err) => {
            if let Ok(mut s) = stats_preview.lock() {
                s.record_preview_frame_drop();
            }
        }
    }
    *on_count = 0;
    *off_count = 0;
    *frame_start_ts = None;
}

pub(super) fn histogram_index(value: u16) -> usize {
    usize::from(value).min(PREVIEW_HISTOGRAM_BINS - 1)
}

#[cfg(test)]
pub(super) fn histogram_bins_with_zero_count(pixel_count: u64) -> Vec<u64> {
    let mut histogram = vec![0_u64; PREVIEW_HISTOGRAM_BINS];
    histogram[0] = pixel_count;
    histogram
}

pub(super) fn reset_histogram_bins(histogram: &mut Vec<u64>, pixel_count: u64) {
    histogram.clear();
    histogram.resize(PREVIEW_HISTOGRAM_BINS, 0);
    histogram[0] = pixel_count;
}

pub(super) fn transition_histogram_bin(histogram: &mut [u64], old_value: u16, new_value: u16) {
    let old_index = histogram_index(old_value);
    let new_index = histogram_index(new_value);
    histogram[old_index] = histogram[old_index].saturating_sub(1);
    histogram[new_index] = histogram[new_index].saturating_add(1);
}

#[cfg(test)]
pub(super) fn preview_frame_pool_len() -> usize {
    preview_frame_buffer_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len()
}

#[cfg(test)]
pub(super) fn clear_preview_frame_pool() {
    preview_frame_buffer_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

pub(super) struct PreviewAccumulator {
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) pixel_count: usize,
    pub(super) frame_events: Vec<CdEvent>,
    pub(super) pending_triggers: Vec<ExternalTriggerEvent>,
    pub(super) frame_buffers: PreviewFrameBuffers,
    pub(super) on_count: u64,
    pub(super) off_count: u64,
    pub(super) frame_start_ts: Option<u64>,
    pub(super) last_event_ts: Option<u64>,
    pub(super) frame_tx: Sender<PreviewFrame>,
    pub(super) stats_preview: Arc<Mutex<PipelineStatsInner>>,
    pub(super) event_source_preview: LiveEventSource,
    pub(super) recording_event_cursor: Option<CursorId>,
    pub(super) acq_preview: Arc<AtomicU64>,
    pub(super) raw_events_preview: Arc<AtomicBool>,
    /// Whether the image that is being built keeps its events. Decided at its
    /// start: an image has all of its events or none.
    pub(super) keeps_events: bool,
    pub(super) gate: PreviewGate,
}

impl PreviewAccumulator {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        width: u16,
        height: u16,
        frame_tx: Sender<PreviewFrame>,
        stats_preview: Arc<Mutex<PipelineStatsInner>>,
        event_source_preview: LiveEventSource,
        recording_event_cursor: Option<CursorId>,
        acq_preview: Arc<AtomicU64>,
        raw_events_preview: Arc<AtomicBool>,
        gate: PreviewGate,
    ) -> Self {
        let pixel_count = width as usize * height as usize;
        Self {
            width,
            height,
            pixel_count,
            frame_events: Vec::with_capacity(8_192),
            pending_triggers: Vec::with_capacity(64),
            frame_buffers: take_preview_frame_buffers(pixel_count),
            on_count: 0,
            off_count: 0,
            frame_start_ts: None,
            last_event_ts: None,
            frame_tx,
            stats_preview,
            event_source_preview,
            recording_event_cursor,
            acq_preview,
            raw_events_preview,
            keeps_events: false,
            gate,
        }
    }

    pub(super) fn push_cd_and_triggers(
        &mut self,
        events: &[CdEvent],
        packet_triggers: &[ExternalTriggerEvent],
    ) {
        self.pending_triggers.extend_from_slice(packet_triggers);
        if let Ok(mut s) = self.stats_preview.lock() {
            let now = Instant::now();
            s.record_previewed(now, events.len() as u64, packet_triggers.len());
            let first = events
                .first()
                .map(|event| event.timestamp)
                .into_iter()
                .chain(packet_triggers.first().map(|t| t.timestamp_us))
                .min();
            let last = events
                .last()
                .map(|event| event.timestamp)
                .into_iter()
                .chain(packet_triggers.last().map(|t| t.timestamp_us))
                .max();
            if let (Some(first), Some(last)) = (first, last) {
                s.record_previewed_timestamps(first, last);
            }
        }
        let dropped = bound_pending_triggers(&mut self.pending_triggers);
        if dropped > 0 {
            if let Ok(mut s) = self.stats_preview.lock() {
                s.record_dropped_triggers(dropped);
            }
        }
        let accumulate_started = Instant::now();
        for ev in events {
            if ev.x >= self.width || ev.y >= self.height {
                continue;
            }
            if self.frame_start_ts.is_none() {
                self.keeps_events = self.raw_events_preview.load(Ordering::Relaxed);
            }
            if self.keeps_events {
                self.frame_events.push(*ev);
            }
            let idx = ev.y as usize * self.width as usize + ev.x as usize;
            let old_total = self.frame_buffers.pixels[idx];
            let new_total = old_total.saturating_add(1);
            self.frame_buffers.pixels[idx] = new_total;
            transition_histogram_bin(
                &mut self.frame_buffers.total_histogram,
                old_total,
                new_total,
            );
            let old_on = self.frame_buffers.pixels_on[idx];
            let old_off = self.frame_buffers.pixels_off[idx];
            if ev.polarity {
                self.frame_buffers.pixels_on[idx] = old_on.saturating_add(1);
                self.on_count += 1;
            } else {
                self.frame_buffers.pixels_off[idx] = old_off.saturating_add(1);
                self.off_count += 1;
            }
            let new_on = self.frame_buffers.pixels_on[idx];
            let new_off = self.frame_buffers.pixels_off[idx];
            transition_histogram_bin(
                &mut self.frame_buffers.signed_histogram,
                old_on.abs_diff(old_off),
                new_on.abs_diff(new_off),
            );
            self.frame_start_ts.get_or_insert(ev.timestamp);
            self.last_event_ts = Some(ev.timestamp);

            if self.frame_start_ts.is_some_and(|t0| {
                ev.timestamp.saturating_sub(t0) >= self.acq_preview.load(Ordering::Relaxed)
            }) {
                emit_preview_frame(
                    &self.frame_tx,
                    &self.stats_preview,
                    &self.event_source_preview,
                    self.recording_event_cursor,
                    &mut self.frame_buffers,
                    &mut self.frame_events,
                    &mut self.pending_triggers,
                    self.keeps_events,
                    &mut self.on_count,
                    &mut self.off_count,
                    &mut self.frame_start_ts,
                    self.width,
                    self.height,
                    self.pixel_count,
                    ev.timestamp,
                    &self.gate,
                    false,
                );
            }
        }
        let accumulate_elapsed = accumulate_started.elapsed();
        if let Ok(mut s) = self.stats_preview.lock() {
            s.record_preview_accumulate_time(accumulate_elapsed);
        }
    }

    pub(super) fn flush_eof(&mut self, trailing_triggers: &[ExternalTriggerEvent]) {
        self.pending_triggers.extend_from_slice(trailing_triggers);
        if self.frame_start_ts.is_none() {
            self.keeps_events = self.raw_events_preview.load(Ordering::Relaxed);
            self.frame_start_ts = self.pending_triggers.first().map(|t| t.timestamp_us);
        }
        // The rest of a file is shorter than one image. It is shown when it
        // carries trigger edges, or when a jump asked for the end.
        let wanted = !self.pending_triggers.is_empty() || self.gate.is_jumping();
        if let (Some(t0), true) = (self.frame_start_ts, wanted) {
            let window_end_us = self
                .pending_triggers
                .last()
                .map(|t| t.timestamp_us)
                .into_iter()
                .chain(self.last_event_ts)
                .max()
                .unwrap_or(t0)
                .max(t0);
            emit_preview_frame(
                &self.frame_tx,
                &self.stats_preview,
                &self.event_source_preview,
                self.recording_event_cursor,
                &mut self.frame_buffers,
                &mut self.frame_events,
                &mut self.pending_triggers,
                self.keeps_events,
                &mut self.on_count,
                &mut self.off_count,
                &mut self.frame_start_ts,
                self.width,
                self.height,
                self.pixel_count,
                window_end_us,
                &self.gate,
                true,
            );
        }
    }
}

pub(super) fn estimate_evt3_cd_events(bytes: &[u8]) -> u64 {
    let mut events = 0_u64;
    for chunk in bytes.chunks_exact(2) {
        let w = u16::from_le_bytes([chunk[0], chunk[1]]);
        match (w >> 12) & 0xF {
            0x2 => events += 1,                                // ADDR_X
            0x5 => events += (w & 0x00FF).count_ones() as u64, // VECT_8
            0x4 => events += (w & 0x0FFF).count_ones() as u64, // VECT_12
            _ => {}
        }
    }
    events
}
