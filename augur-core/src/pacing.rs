use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

use crate::{replay::ReplayControls, CameraError, Result};

pub(crate) const PAUSE_POLL_INTERVAL: Duration = Duration::from_millis(10);
const THROTTLE_SLEEP_SLICE: Duration = Duration::from_millis(10);

#[derive(Debug)]
pub(crate) struct ReplayPacer {
    pub(crate) session_start_ts_us: u64,
    pub(crate) last_speed_epoch: u32,
    pub(crate) playback_started_at: Option<Instant>,
    pub(crate) paused_at: Option<Instant>,
    pub(crate) total_paused: Duration,
}

impl ReplayPacer {
    pub(crate) fn new(last_speed_epoch: u32, session_start_ts_us: u64) -> Self {
        Self {
            session_start_ts_us,
            last_speed_epoch,
            playback_started_at: None,
            paused_at: None,
            total_paused: Duration::ZERO,
        }
    }

    pub(crate) fn mark_started(&mut self) {
        self.playback_started_at.get_or_insert_with(Instant::now);
    }

    pub(crate) fn mark_paused(&mut self, now: Instant) {
        if self.paused_at.is_none() {
            self.paused_at = Some(now);
        }
    }

    pub(crate) fn mark_resumed(&mut self, now: Instant) {
        if let Some(paused_at) = self.paused_at.take() {
            self.total_paused += now.saturating_duration_since(paused_at);
        }
        self.playback_started_at.get_or_insert(now);
    }

    pub(crate) fn speed_multiplier(controls: &ReplayControls) -> f32 {
        f32::from_bits(controls.speed_bits.load(Ordering::Relaxed))
    }

    pub(crate) fn reset_timing_baseline(&mut self, now: Instant, current_ts: u64) {
        self.session_start_ts_us = current_ts;
        self.playback_started_at = Some(now);
        self.total_paused = Duration::ZERO;
        self.paused_at = None;
    }

    pub(crate) fn clear_baseline(&mut self) {
        self.session_start_ts_us = 0;
        self.playback_started_at = None;
        self.total_paused = Duration::ZERO;
        self.paused_at = None;
    }

    pub(crate) fn check_speed_epoch(&mut self, controls: &ReplayControls) -> Option<Instant> {
        let epoch = controls.speed_epoch.load(Ordering::Relaxed);
        if epoch == self.last_speed_epoch {
            return None;
        }
        self.last_speed_epoch = epoch;
        Some(Instant::now())
    }

    pub(crate) fn check_paused(&mut self, controls: &ReplayControls) -> Result<()> {
        let now = Instant::now();
        if controls.paused.load(Ordering::Relaxed) {
            self.mark_paused(now);
            thread::sleep(PAUSE_POLL_INTERVAL);
            return Err(CameraError::Timeout("replay paused".into()));
        }
        let read_us = controls.current_timestamp_us.load(Ordering::Relaxed);
        if read_us >= controls.slow_from_us.load(Ordering::Relaxed) {
            thread::sleep(PAUSE_POLL_INTERVAL);
        }
        self.mark_resumed(now);
        Ok(())
    }

    pub(crate) fn throttle_elapsed(
        &mut self,
        controls: &ReplayControls,
        now: Instant,
        event_elapsed_us: u64,
    ) -> Result<()> {
        if event_elapsed_us == 0 {
            return Ok(());
        }
        let speed = Self::speed_multiplier(controls);
        if !speed.is_finite() || speed <= 0.0 {
            return Ok(());
        }

        let started_at = *self.playback_started_at.get_or_insert(now);
        loop {
            let now = Instant::now();
            if controls.paused.load(Ordering::Relaxed) {
                self.mark_paused(now);
                thread::sleep(PAUSE_POLL_INTERVAL);
                return Err(CameraError::Timeout("replay paused".into()));
            }

            self.mark_resumed(now);
            let active_elapsed = now
                .saturating_duration_since(started_at)
                .saturating_sub(self.total_paused);
            let desired_elapsed_s = event_elapsed_us as f64 / (speed as f64 * 1_000_000.0);
            let remaining_s = desired_elapsed_s - active_elapsed.as_secs_f64();
            if remaining_s <= 0.0 {
                break;
            }

            thread::sleep(Duration::from_secs_f64(
                remaining_s.min(THROTTLE_SLEEP_SLICE.as_secs_f64()),
            ));
        }

        Ok(())
    }
}
