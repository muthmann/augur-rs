use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use super::tally::TallyDelta;

pub(super) const CURRENT_RATE_WINDOW: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Default)]
pub struct SensorTelemetrySnapshot {
    pub output_path: Option<PathBuf>,
    pub samples_written: u64,
    pub samples_dropped: u64,
    pub read_errors: u64,
    pub write_error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PipelineStatsSnapshot {
    pub elapsed_s: f64,
    pub bytes_total: u64,
    pub events_total: u64,
    pub recording_duration_us: Option<u64>,
    pub mb_per_s: f64,
    pub mev_per_s: f64,
    pub preview_packet_drops: u64,
    pub preview_packet_queue_high_water: usize,
    pub preview_frame_drops: u64,
    pub preview_frame_queue_high_water: usize,
    pub disk_queue_high_water: usize,
    pub disk_send_wait_us: u64,
    pub disk_write_us: u64,
    /// Nearest-rank quantiles of the most recent 2,048 writer operations.
    pub disk_write_p95_us: u64,
    pub disk_write_p99_us: u64,
    pub disk_write_timing_samples: usize,
    pub preview_packets_processed: u64,
    pub preview_frames_emitted: u64,
    pub preview_decode_us: u64,
    pub preview_accumulate_us: u64,
    pub preview_raw_event_copy_us: u64,
    pub preview_frame_send_us: u64,
    /// Total EVT3 `EXT_TRIGGER` edges decoded (both rising and falling),
    /// counted at decode time — before frame windowing, best-effort preview
    /// drops, and the rising-only filter plugins apply. An authoritative
    /// "did any edge reach the host?" signal for TRIG_IN debugging.
    pub triggers_total: u64,
    /// Wall-clock age of the most recently decoded trigger edge, if any.
    pub last_trigger_age_s: Option<f64>,
    /// Trigger edges discarded because the pending-annotation buffer hit
    /// `MAX_PENDING_TRIGGERS`. Nonzero only when CD events are too sparse to
    /// close preview windows (a dark box, or a trigger-only protocol), where
    /// the buffer would otherwise grow for the whole session.
    pub triggers_dropped: u64,
    /// How often the stream reader found the raw-buffer pool empty, i.e. the
    /// recording path could not accept the next packet.
    pub raw_pool_starvation_events: u64,
    /// Total time the stream reader spent waiting for a free raw buffer.
    pub raw_pool_starvation_us: u64,
    /// Longest single wait for a free raw buffer. Compare this host-side stall
    /// with the measured ingress rate and transport/device buffering. It warns
    /// of possible camera FIFO overflow; it does not prove device-side loss.
    pub raw_pool_starvation_max_us: u64,
    /// Packets recovered from the reader after the stream loop stopped, i.e.
    /// data the device had already handed to the host at stop time.
    pub stop_drain_packets: u64,
    /// Packets the camera driver reports as lost before the host read them.
    /// `None` when the driver keeps no count, which is not the same as zero.
    pub source_packets_dropped: Option<u64>,
    /// Trigger edges that reached the host during a decoded recording but are
    /// missing from the file, because its format stores no triggers.
    pub triggers_not_recorded: u64,
    /// Decoded events that were left out of the file because their pixel does
    /// not exist on the sensor.
    pub events_outside_sensor: u64,
    /// Decoded events that were stored with the time of the event before them,
    /// because the camera reported an earlier time.
    pub events_moved_in_time: u64,
    /// The recorded file was written to its end and closed without an error.
    pub recording_closed: bool,
    /// Room for waiting data between reader and drive, in the same unit as
    /// `disk_queue_high_water`. Zero without a recording.
    pub disk_queue_capacity: usize,
    /// Duration of the slowest write or flush call.
    pub disk_write_max_us: u64,
}

impl PipelineStatsSnapshot {
    pub(super) fn set_disk_write_timings(&mut self, mut samples: Vec<u64>) {
        samples.sort_unstable();
        let percentile = |percent: usize| {
            samples
                .get((samples.len() * percent).div_ceil(100).saturating_sub(1))
                .copied()
                .unwrap_or(0)
        };
        self.disk_write_p95_us = percentile(95);
        self.disk_write_p99_us = percentile(99);
        self.disk_write_timing_samples = samples.len();
    }

    /// Whether the recording path ever failed to accept data, or the camera
    /// driver lost packets before that. Either means a possible gap.
    pub fn recording_may_have_gaps(&self) -> bool {
        self.raw_pool_starvation_events > 0 || self.source_packets_dropped.unwrap_or(0) > 0
    }

    /// One sentence for each reason why the recording may lack data. Empty when
    /// nothing was observed.
    pub fn recording_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.raw_pool_starvation_events > 0 {
            warnings.push(format!(
                "Recording path stalled {} time(s) (longest {:.1} ms, total {:.1} ms). \
                 The camera buffer may have overflowed, so the recording may have event gaps.",
                self.raw_pool_starvation_events,
                self.raw_pool_starvation_max_us as f64 / 1_000.0,
                self.raw_pool_starvation_us as f64 / 1_000.0,
            ));
        }
        if let Some(dropped @ 1..) = self.source_packets_dropped {
            warnings.push(format!(
                "The camera driver lost {dropped} packet(s) before the host could read them. \
                 The recording has event gaps."
            ));
        }
        if self.triggers_not_recorded > 0 {
            warnings.push(format!(
                "{} trigger edge(s) are missing from the recording because its file format \
                 stores events only.",
                self.triggers_not_recorded
            ));
        }
        if self.events_outside_sensor > 0 {
            warnings.push(format!(
                "{} event(s) were left out because the camera reported a pixel outside its sensor.",
                self.events_outside_sensor
            ));
        }
        if self.events_moved_in_time > 0 {
            warnings.push(format!(
                "{} event(s) arrived with a time before the previous event and were stored with \
                 the time of that event.",
                self.events_moved_in_time
            ));
        }
        warnings
    }

    pub fn preview_decode_avg_ms(self) -> f64 {
        avg_stage_ms(self.preview_decode_us, self.preview_packets_processed)
    }

    pub fn preview_accumulate_avg_ms(self) -> f64 {
        avg_stage_ms(self.preview_accumulate_us, self.preview_packets_processed)
    }

    pub fn preview_raw_event_copy_avg_ms(self) -> f64 {
        avg_stage_ms(
            self.preview_raw_event_copy_us,
            self.preview_packets_processed,
        )
    }

    pub fn preview_frame_send_avg_ms(self) -> f64 {
        avg_stage_ms(self.preview_frame_send_us, self.preview_frames_emitted)
    }
}

pub(super) fn avg_stage_ms(total_us: u64, samples: u64) -> f64 {
    if samples == 0 {
        0.0
    } else {
        total_us as f64 / samples as f64 / 1_000.0
    }
}

pub(super) const DISK_WRITE_TIMING_CAPACITY: usize = 2_048;

#[derive(Debug)]
pub(super) struct PipelineStatsInner {
    pub(super) started: Instant,
    pub(super) bytes_total: u64,
    pub(super) events_total: u64,
    pub(super) first_timestamp_us: Option<u64>,
    pub(super) last_timestamp_us: Option<u64>,
    pub(super) preview_packet_drops: u64,
    pub(super) preview_packet_queue_high_water: usize,
    pub(super) preview_frame_drops: u64,
    pub(super) preview_frame_queue_high_water: usize,
    pub(super) disk_queue_high_water: usize,
    pub(super) disk_send_wait_us: u64,
    pub(super) disk_write_us: u64,
    pub(super) disk_write_timings_us: VecDeque<u64>,
    pub(super) preview_packets_processed: u64,
    pub(super) preview_frames_emitted: u64,
    pub(super) preview_decode_us: u64,
    pub(super) preview_accumulate_us: u64,
    pub(super) preview_raw_event_copy_us: u64,
    pub(super) preview_frame_send_us: u64,
    pub(super) triggers_total: u64,
    pub(super) triggers_dropped: u64,
    pub(super) last_trigger_at: Option<Instant>,
    pub(super) raw_pool_starvation_events: u64,
    pub(super) raw_pool_starvation_us: u64,
    pub(super) raw_pool_starvation_max_us: u64,
    pub(super) stop_drain_packets: u64,
    pub(super) source_packets_dropped: Option<u64>,
    pub(super) triggers_not_recorded: u64,
    pub(super) events_outside_sensor: u64,
    pub(super) events_moved_in_time: u64,
    /// Totals come from a [`StreamTally`](super::StreamTally) that sees every
    /// packet. The preview, which may skip some, does not add to them.
    pub(super) tallied: bool,
    pub(super) recording_closed: bool,
    pub(super) disk_queue_capacity: usize,
    pub(super) disk_write_max_us: u64,
    pub(super) recent_samples: VecDeque<PipelineStatsSample>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PipelineStatsSample {
    pub(super) at: Instant,
    pub(super) bytes: u64,
    pub(super) events: u64,
}

impl PipelineStatsInner {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            bytes_total: 0,
            events_total: 0,
            first_timestamp_us: None,
            last_timestamp_us: None,
            preview_packet_drops: 0,
            preview_packet_queue_high_water: 0,
            preview_frame_drops: 0,
            preview_frame_queue_high_water: 0,
            disk_queue_high_water: 0,
            disk_send_wait_us: 0,
            disk_write_us: 0,
            disk_write_timings_us: VecDeque::with_capacity(DISK_WRITE_TIMING_CAPACITY),
            preview_packets_processed: 0,
            preview_frames_emitted: 0,
            preview_decode_us: 0,
            preview_accumulate_us: 0,
            preview_raw_event_copy_us: 0,
            preview_frame_send_us: 0,
            triggers_total: 0,
            triggers_dropped: 0,
            last_trigger_at: None,
            raw_pool_starvation_events: 0,
            raw_pool_starvation_us: 0,
            raw_pool_starvation_max_us: 0,
            stop_drain_packets: 0,
            source_packets_dropped: None,
            triggers_not_recorded: 0,
            events_outside_sensor: 0,
            events_moved_in_time: 0,
            tallied: false,
            recording_closed: false,
            disk_queue_capacity: 0,
            disk_write_max_us: 0,
            recent_samples: VecDeque::new(),
        }
    }

    pub(super) fn record_previewed(&mut self, now: Instant, events: u64, triggers: usize) {
        if !self.tallied {
            self.record_packet(now, 0, events);
            self.record_triggers(now, triggers);
        }
    }

    pub(super) fn record_previewed_timestamps(&mut self, first_us: u64, last_us: u64) {
        if !self.tallied {
            self.record_event_timestamps(first_us, last_us);
        }
    }

    pub(super) fn record_tally(&mut self, now: Instant, delta: TallyDelta) {
        self.record_packet(now, 0, delta.events);
        self.record_triggers(now, delta.triggers as usize);
        if let (Some(first), Some(last)) = (delta.first_timestamp_us, delta.last_timestamp_us) {
            self.record_event_timestamps(first, last);
        }
    }

    pub(super) fn record_repaired_events(&mut self, outside_sensor: usize, moved_in_time: usize) {
        self.events_outside_sensor += outside_sensor as u64;
        self.events_moved_in_time += moved_in_time as u64;
    }

    pub(super) fn record_triggers(&mut self, now: Instant, count: usize) {
        if count > 0 {
            self.triggers_total += count as u64;
            self.last_trigger_at = Some(now);
        }
    }

    pub(super) fn record_dropped_triggers(&mut self, count: usize) {
        self.triggers_dropped += count as u64;
    }

    pub(super) fn record_triggers_not_recorded(&mut self, count: usize) {
        self.triggers_not_recorded = self.triggers_not_recorded.saturating_add(count as u64);
    }

    pub(super) fn record_packet(&mut self, now: Instant, bytes: u64, events: u64) {
        self.bytes_total += bytes;
        self.events_total += events;
        self.recent_samples.push_back(PipelineStatsSample {
            at: now,
            bytes,
            events,
        });
        self.prune_recent(now);
    }

    pub(super) fn record_written_bytes(&mut self, now: Instant, bytes: u64) {
        self.bytes_total = self.bytes_total.saturating_add(bytes);
        self.recent_samples.push_back(PipelineStatsSample {
            at: now,
            bytes,
            events: 0,
        });
        self.prune_recent(now);
    }

    pub(super) fn recording_anchor(&self, now: Instant) -> (u64, u64) {
        (
            now.saturating_duration_since(self.started).as_micros() as u64,
            self.bytes_total,
        )
    }

    #[cfg(test)]
    pub(super) fn snapshot(&mut self) -> PipelineStatsSnapshot {
        self.snapshot_at(Instant::now())
    }

    #[cfg(test)]
    pub(super) fn snapshot_at(&mut self, now: Instant) -> PipelineStatsSnapshot {
        let mut snapshot = self.snapshot_counts_at(now);
        snapshot.set_disk_write_timings(self.disk_write_timings_us.iter().copied().collect());
        snapshot
    }

    pub(super) fn snapshot_counts_at(&mut self, now: Instant) -> PipelineStatsSnapshot {
        self.prune_recent(now);

        let elapsed_s = now.duration_since(self.started).as_secs_f64().max(1e-6);
        let current_window_s = now
            .duration_since(self.started)
            .min(CURRENT_RATE_WINDOW)
            .as_secs_f64()
            .max(1e-6);
        let recent_bytes: u64 = self.recent_samples.iter().map(|sample| sample.bytes).sum();
        let recent_events: u64 = self.recent_samples.iter().map(|sample| sample.events).sum();
        PipelineStatsSnapshot {
            elapsed_s,
            bytes_total: self.bytes_total,
            events_total: self.events_total,
            recording_duration_us: self
                .last_timestamp_us
                .zip(self.first_timestamp_us)
                .and_then(|(last, first)| last.checked_sub(first)),
            mb_per_s: recent_bytes as f64 / current_window_s / 1_000_000.0,
            mev_per_s: recent_events as f64 / current_window_s / 1_000_000.0,
            preview_packet_drops: self.preview_packet_drops,
            preview_packet_queue_high_water: self.preview_packet_queue_high_water,
            preview_frame_drops: self.preview_frame_drops,
            preview_frame_queue_high_water: self.preview_frame_queue_high_water,
            disk_queue_high_water: self.disk_queue_high_water,
            disk_send_wait_us: self.disk_send_wait_us,
            disk_write_us: self.disk_write_us,
            disk_write_p95_us: 0,
            disk_write_p99_us: 0,
            disk_write_timing_samples: self.disk_write_timings_us.len(),
            preview_packets_processed: self.preview_packets_processed,
            preview_frames_emitted: self.preview_frames_emitted,
            preview_decode_us: self.preview_decode_us,
            preview_accumulate_us: self.preview_accumulate_us,
            preview_raw_event_copy_us: self.preview_raw_event_copy_us,
            preview_frame_send_us: self.preview_frame_send_us,
            triggers_total: self.triggers_total,
            last_trigger_age_s: self
                .last_trigger_at
                .map(|at| now.saturating_duration_since(at).as_secs_f64()),
            triggers_dropped: self.triggers_dropped,
            raw_pool_starvation_events: self.raw_pool_starvation_events,
            raw_pool_starvation_us: self.raw_pool_starvation_us,
            raw_pool_starvation_max_us: self.raw_pool_starvation_max_us,
            stop_drain_packets: self.stop_drain_packets,
            source_packets_dropped: self.source_packets_dropped,
            events_outside_sensor: self.events_outside_sensor,
            events_moved_in_time: self.events_moved_in_time,
            recording_closed: self.recording_closed,
            disk_queue_capacity: self.disk_queue_capacity,
            disk_write_max_us: self.disk_write_max_us,
            triggers_not_recorded: self.triggers_not_recorded,
        }
    }

    pub(super) fn prune_recent(&mut self, now: Instant) {
        let cutoff = now.checked_sub(CURRENT_RATE_WINDOW).unwrap_or(self.started);
        while matches!(self.recent_samples.front(), Some(sample) if sample.at < cutoff) {
            self.recent_samples.pop_front();
        }
    }

    pub(super) fn record_preview_packet_drop(&mut self) {
        self.preview_packet_drops = self.preview_packet_drops.saturating_add(1);
    }

    pub(super) fn record_preview_packet_queue_depth(&mut self, queue_depth: usize) {
        self.preview_packet_queue_high_water =
            self.preview_packet_queue_high_water.max(queue_depth);
    }

    pub(super) fn record_event_timestamps(
        &mut self,
        first_timestamp_us: u64,
        last_timestamp_us: u64,
    ) {
        self.first_timestamp_us.get_or_insert(first_timestamp_us);
        self.last_timestamp_us = Some(
            self.last_timestamp_us
                .map_or(last_timestamp_us, |high_water| {
                    high_water.max(last_timestamp_us)
                }),
        );
    }

    pub(super) fn record_preview_frame_drop(&mut self) {
        self.preview_frame_drops = self.preview_frame_drops.saturating_add(1);
    }

    pub(super) fn record_preview_frame_queue_depth(&mut self, queue_depth: usize) {
        self.preview_frame_queue_high_water = self.preview_frame_queue_high_water.max(queue_depth);
    }

    pub(super) fn record_disk_queue_depth(&mut self, queue_depth: usize) {
        self.disk_queue_high_water = self.disk_queue_high_water.max(queue_depth);
    }

    /// Records that the stream reader had to wait for a free raw buffer, i.e.
    /// the recording path could not accept data for `wait`.
    pub(super) fn record_raw_pool_starvation(&mut self, wait: Duration) {
        let wait_us = wait.as_micros() as u64;
        self.raw_pool_starvation_events = self.raw_pool_starvation_events.saturating_add(1);
        self.raw_pool_starvation_us = self.raw_pool_starvation_us.saturating_add(wait_us);
        self.raw_pool_starvation_max_us = self.raw_pool_starvation_max_us.max(wait_us);
    }

    pub(super) fn record_stop_drain_packet(&mut self) {
        self.stop_drain_packets = self.stop_drain_packets.saturating_add(1);
    }

    pub(super) fn record_disk_send_wait(&mut self, wait: Duration) {
        self.disk_send_wait_us = self
            .disk_send_wait_us
            .saturating_add(wait.as_micros() as u64);
    }

    pub(super) fn record_disk_write_time(&mut self, write_time: Duration) {
        let elapsed_us = write_time.as_micros().min(u128::from(u64::MAX)) as u64;
        self.disk_write_us = self.disk_write_us.saturating_add(elapsed_us);
        if self.disk_write_timings_us.len() == DISK_WRITE_TIMING_CAPACITY {
            self.disk_write_timings_us.pop_front();
        }
        self.disk_write_timings_us.push_back(elapsed_us);
        self.disk_write_max_us = self.disk_write_max_us.max(elapsed_us);
    }

    pub(super) fn record_preview_decode_time(&mut self, duration: Duration) {
        self.preview_packets_processed = self.preview_packets_processed.saturating_add(1);
        self.preview_decode_us = self
            .preview_decode_us
            .saturating_add(duration.as_micros() as u64);
    }

    pub(super) fn record_preview_accumulate_time(&mut self, duration: Duration) {
        self.preview_accumulate_us = self
            .preview_accumulate_us
            .saturating_add(duration.as_micros() as u64);
    }

    #[cfg(test)]
    pub(super) fn record_preview_raw_event_copy_time(&mut self, duration: Duration) {
        self.preview_raw_event_copy_us = self
            .preview_raw_event_copy_us
            .saturating_add(duration.as_micros() as u64);
    }

    pub(super) fn record_preview_frame_send_time(&mut self, duration: Duration) {
        self.preview_frames_emitted = self.preview_frames_emitted.saturating_add(1);
        self.preview_frame_send_us = self
            .preview_frame_send_us
            .saturating_add(duration.as_micros() as u64);
    }
}

/// Stores the driver's running loss count. A driver without a count leaves the
/// field unset instead of claiming zero losses.
pub(super) fn record_source_loss(stats: &Mutex<PipelineStatsInner>, dropped_packets: Option<u64>) {
    let Some(dropped_packets) = dropped_packets else {
        return;
    };
    if let Ok(mut stats) = stats.lock() {
        stats.source_packets_dropped = Some(
            stats
                .source_packets_dropped
                .unwrap_or(0)
                .max(dropped_packets),
        );
    }
}

/// Limits how often a pipeline thread asks the driver for its loss count.
pub(super) struct SourceLossPoll(Instant);

impl SourceLossPoll {
    const INTERVAL: Duration = Duration::from_millis(250);

    pub(super) fn new() -> Self {
        Self(Instant::now())
    }

    pub(super) fn is_due(&mut self) -> bool {
        let due = self.0.elapsed() >= Self::INTERVAL;
        if due {
            self.0 = Instant::now();
        }
        due
    }
}

pub(super) fn pipeline_stats_snapshot(stats: &Mutex<PipelineStatsInner>) -> PipelineStatsSnapshot {
    let (mut snapshot, samples) = {
        let mut stats = stats.lock().unwrap_or_else(PoisonError::into_inner);
        (
            stats.snapshot_counts_at(Instant::now()),
            stats.disk_write_timings_us.iter().copied().collect(),
        )
    };
    // Sorting runs after the shared capture-statistics guard is released.
    snapshot.set_disk_write_timings(samples);
    snapshot
}
