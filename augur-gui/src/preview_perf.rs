use std::{collections::VecDeque, time::Duration};

const TAIL_SAMPLE_CAPACITY: usize = 512;

#[derive(Debug, Clone, Copy, Default)]
pub struct PerfMetricSnapshot {
    pub last_ms: f64,
    pub avg_ms: f64,
    pub max_ms: f64,
    pub samples: u64,
    /// Nearest-rank percentiles over the most recent 512 samples.
    pub p95_ms: f64,
    pub p99_ms: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewPerfSnapshot {
    pub frame_total: PerfMetricSnapshot,
    pub gui_update: PerfMetricSnapshot,
    pub gpu_render_pass: PerfMetricSnapshot,
    pub frame_age: PerfMetricSnapshot,
    pub frame_input_age: PerfMetricSnapshot,
    pub dequeue: PerfMetricSnapshot,
    pub analysis: PerfMetricSnapshot,
    pub histogram: PerfMetricSnapshot,
    pub line_profile: PerfMetricSnapshot,
    pub cpu_fallback_render: PerfMetricSnapshot,
    pub upload_submit: PerfMetricSnapshot,
    pub external_bridge: PerfMetricSnapshot,
}

#[derive(Debug, Clone, Default)]
struct PerfMetric {
    last_ms: f64,
    avg_ms: f64,
    max_ms: f64,
    samples: u64,
    recent_ms: VecDeque<f64>,
}

impl PerfMetric {
    fn record(&mut self, duration: Duration) {
        let millis = duration.as_secs_f64() * 1_000.0;
        if self.recent_ms.len() == TAIL_SAMPLE_CAPACITY {
            self.recent_ms.pop_front();
        }
        self.recent_ms.push_back(millis);
        self.last_ms = millis;
        self.samples = self.samples.saturating_add(1);
        if self.samples == 1 {
            self.avg_ms = millis;
        } else {
            let samples = self.samples as f64;
            self.avg_ms += (millis - self.avg_ms) / samples;
        }
        self.max_ms = self.max_ms.max(millis);
    }

    fn snapshot(&self) -> PerfMetricSnapshot {
        let mut sorted: Vec<_> = self.recent_ms.iter().copied().collect();
        sorted.sort_unstable_by(f64::total_cmp);
        let percentile = |percent: usize| {
            sorted
                .get((sorted.len() * percent).div_ceil(100).saturating_sub(1))
                .copied()
                .unwrap_or(0.0)
        };
        PerfMetricSnapshot {
            last_ms: self.last_ms,
            avg_ms: self.avg_ms,
            max_ms: self.max_ms,
            samples: self.samples,
            p95_ms: percentile(95),
            p99_ms: percentile(99),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct PreviewPerfStats {
    frame_total: PerfMetric,
    gui_update: PerfMetric,
    gpu_render_pass: PerfMetric,
    frame_age: PerfMetric,
    frame_input_age: PerfMetric,
    dequeue: PerfMetric,
    analysis: PerfMetric,
    histogram: PerfMetric,
    line_profile: PerfMetric,
    cpu_fallback_render: PerfMetric,
    upload_submit: PerfMetric,
    external_bridge: PerfMetric,
}

impl PreviewPerfStats {
    pub fn record_gpu_render_pass(&mut self, duration: Duration) {
        self.gpu_render_pass.record(duration);
    }

    pub fn record_gui_update(&mut self, duration: Duration) {
        self.gui_update.record(duration);
    }

    pub fn record_frame_input_age(&mut self, duration: Duration) {
        self.frame_input_age.record(duration);
    }

    pub fn record_frame_age(&mut self, duration: Duration) {
        self.frame_age.record(duration);
    }

    pub fn record_frame_total(&mut self, duration: Duration) {
        self.frame_total.record(duration);
    }

    pub fn record_dequeue(&mut self, duration: Duration) {
        self.dequeue.record(duration);
    }

    pub fn record_analysis(&mut self, duration: Duration) {
        self.analysis.record(duration);
    }

    pub fn record_histogram(&mut self, duration: Duration) {
        self.histogram.record(duration);
    }

    pub fn record_line_profile(&mut self, duration: Duration) {
        self.line_profile.record(duration);
    }

    pub fn record_cpu_fallback_render(&mut self, duration: Duration) {
        self.cpu_fallback_render.record(duration);
    }

    pub fn record_upload_submit(&mut self, duration: Duration) {
        self.upload_submit.record(duration);
    }

    pub fn record_external_bridge(&mut self, duration: Duration) {
        self.external_bridge.record(duration);
    }

    pub fn snapshot(&self) -> PreviewPerfSnapshot {
        PreviewPerfSnapshot {
            frame_total: self.frame_total.snapshot(),
            gui_update: self.gui_update.snapshot(),
            gpu_render_pass: self.gpu_render_pass.snapshot(),
            frame_age: self.frame_age.snapshot(),
            frame_input_age: self.frame_input_age.snapshot(),
            dequeue: self.dequeue.snapshot(),
            analysis: self.analysis.snapshot(),
            histogram: self.histogram.snapshot(),
            line_profile: self.line_profile.snapshot(),
            cpu_fallback_render: self.cpu_fallback_render.snapshot(),
            upload_submit: self.upload_submit.snapshot(),
            external_bridge: self.external_bridge.snapshot(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_percentiles_are_nearest_rank_and_bounded() {
        let mut stats = PreviewPerfStats::default();
        for value in 1..=100 {
            stats.record_gui_update(Duration::from_millis(value));
        }
        let metric = stats.snapshot().gui_update;
        assert_eq!((metric.p95_ms, metric.p99_ms), (95.0, 99.0));
        for _ in 0..TAIL_SAMPLE_CAPACITY {
            stats.record_gui_update(Duration::from_millis(1));
        }
        let metric = stats.snapshot().gui_update;
        assert_eq!((metric.p95_ms, metric.p99_ms), (1.0, 1.0));
        assert_eq!(stats.gui_update.recent_ms.len(), TAIL_SAMPLE_CAPACITY);
        assert_eq!(metric.max_ms, 100.0);
        stats.reset();
        assert_eq!(stats.snapshot().gui_update.samples, 0);
    }
}
