//! What the program tells the user about how things are running: the line below
//! the image, the Statistics window and the summary after a recording.
//!
//! Every value is named in plain words and explains itself on hover. Numbers
//! that only help while developing stay in a closed section at the end.

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use augur_core::pipeline::{
    free_space, seconds_until_full, sync_to_drive, PipelineStatsSnapshot, BUF_SIZE,
};

use crate::{
    help,
    preview_perf::{PerfMetricSnapshot, PreviewPerfSnapshot},
    theme::{self, Tone},
    viewer_widget::AppMode,
};

const FREE_SPACE_INTERVAL: Duration = Duration::from_secs(3);
const WARN_SECONDS_LEFT: f64 = 600.0;
/// Less than this is worth a warning even before anything is recorded.
const WARN_BYTES_LEFT: u64 = 2_000_000_000;

fn request_id() -> egui::Id {
    egui::Id::new("statistics_window_request")
}

/// Opens the Statistics window from anywhere, the separate preview window
/// included.
pub(crate) fn open(ctx: &egui::Context) {
    ctx.data_mut(|data| data.insert_temp(request_id(), true));
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

/// Whether the drive itself has the finished file. Before that it may exist
/// only in the memory of the computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OnDrive {
    Writing,
    Yes,
    Failed(String),
}

/// How a recording ended.
#[derive(Debug, Clone)]
pub(crate) struct RecordingReport {
    pub(crate) path: PathBuf,
    pub(crate) stats: PipelineStatsSnapshot,
    pub(crate) bytes: u64,
    pub(crate) error: Option<String>,
    pub(crate) on_drive: OnDrive,
}

impl RecordingReport {
    pub(crate) fn new(path: PathBuf, stats: PipelineStatsSnapshot, error: Option<String>) -> Self {
        Self {
            bytes: std::fs::metadata(&path).map_or(0, |file| file.len()),
            path,
            stats,
            error,
            on_drive: OnDrive::Writing,
        }
    }

    pub(crate) fn file_name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }

    pub(crate) fn health(&self) -> Health {
        if let OnDrive::Failed(_) = self.on_drive {
            return Health::Incomplete;
        }
        if !self.stats.recording_closed {
            return Health::Incomplete;
        }
        Health::of(&self.stats)
    }

    /// One line for the footer and the toast.
    pub(crate) fn summary(&self) -> String {
        if !self.stats.recording_closed {
            // Some of the counted events are not in the file.
            return format!(
                "{}: {}. {}",
                self.file_name(),
                bytes_text(self.bytes),
                self.health().headline()
            );
        }
        format!(
            "{}: {}, {} events. {}",
            self.file_name(),
            bytes_text(self.bytes),
            count_text(self.stats.events_total),
            self.health().headline()
        )
    }
}

/// The one question that matters about a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Health {
    /// Nothing on this computer points to missing data.
    Complete,
    /// Everything is there, but something about it is worth knowing.
    Notes,
    PossibleGaps,
    /// The file could not be written to its end.
    Incomplete,
}

impl Health {
    pub(crate) fn of(stats: &PipelineStatsSnapshot) -> Self {
        if stats.recording_may_have_gaps() {
            Self::PossibleGaps
        } else if !stats.recording_warnings().is_empty() {
            Self::Notes
        } else {
            Self::Complete
        }
    }

    pub(crate) fn headline(self) -> &'static str {
        match self {
            Self::Complete => "No gaps detected",
            Self::Notes => "No gaps detected, see the notes",
            Self::PossibleGaps => "Possible gaps",
            Self::Incomplete => "Incomplete",
        }
    }

    pub(crate) fn tone(self) -> Tone {
        match self {
            Self::Complete => Tone::Success,
            Self::Notes => Tone::Warn,
            Self::PossibleGaps | Self::Incomplete => Tone::Error,
        }
    }

    pub(crate) fn explanation(self) -> &'static str {
        match self {
            Self::Complete => {
                "The computer took over everything the camera delivered, and the camera \
                 reported no loss. A camera that drops events inside its sensor cannot \
                 report that."
            }
            Self::Notes => "The file has everything it can store. The notes say what differs.",
            Self::PossibleGaps => {
                "At some point the computer could not take over data in time, or the camera \
                 reported a loss. Events may be missing at that point."
            }
            Self::Incomplete => {
                "The file could not be written to its end. What was written before is usable."
            }
        }
    }
}

/// Free space on the drive that holds the recordings. A drive on the network
/// may take long to answer, so a thread asks.
#[derive(Default)]
struct DriveSpace {
    folder: PathBuf,
    free: Option<u64>,
    asked_at: Option<Instant>,
    answer: Option<Receiver<Option<u64>>>,
}

impl DriveSpace {
    fn poll(&mut self, output: &Path) {
        if let Some(free) = self
            .answer
            .as_ref()
            .and_then(|answer| answer.try_recv().ok())
        {
            self.free = free;
            self.answer = None;
        }
        let folder = output.parent().unwrap_or(output);
        if folder != self.folder {
            self.folder = folder.to_owned();
            self.free = None;
            self.asked_at = None;
        }
        let due = self
            .asked_at
            .is_none_or(|asked_at| asked_at.elapsed() >= FREE_SPACE_INTERVAL);
        if due && self.answer.is_none() {
            let (sender, answer) = mpsc::channel();
            let folder = self.folder.clone();
            std::thread::spawn(move || sender.send(free_space(&folder)));
            self.answer = Some(answer);
            self.asked_at = Some(Instant::now());
        }
    }
}

/// Everything the window shows that lives somewhere else in the app.
pub(crate) struct Sources<'a> {
    pub(crate) mode: AppMode,
    pub(crate) stats: Option<&'a PipelineStatsSnapshot>,
    pub(crate) recording: Option<&'a Path>,
    pub(crate) last_recording: Option<&'a RecordingReport>,
    pub(crate) perf: PreviewPerfSnapshot,
    /// Live analysis windows that were seen and that were analysed.
    pub(crate) live_windows: (u64, u64),
    pub(crate) renderer: Vec<(&'static str, &'static str, String)>,
    pub(crate) gpu_timing_supported: bool,
}

#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) reset_timings: bool,
    pub(crate) gpu_timing: Option<bool>,
}

#[derive(Default)]
pub(crate) struct Statistics {
    pub(crate) open: bool,
    gpu_timing: bool,
    drive: DriveSpace,
    drive_warned: bool,
    /// Answer of the thread that waits for the drive after a recording.
    confirmation: Option<(PathBuf, Receiver<Result<(), String>>)>,
    pictures: u64,
    pictures_at: Option<Instant>,
    pictures_per_s: f64,
}

impl Statistics {
    /// Waits in the background until the drive has the finished file.
    pub(crate) fn confirm_on_drive(&mut self, path: &Path) {
        let (sender, answer) = mpsc::channel();
        let file = path.to_owned();
        std::thread::spawn(move || {
            let _ = sender.send(sync_to_drive(&file).map_err(|err| err.to_string()));
        });
        self.confirmation = Some((path.to_owned(), answer));
    }

    /// The drive has not confirmed the last recording yet.
    pub(crate) fn waits_for_drive(&self) -> bool {
        self.confirmation.is_some()
    }

    /// Stands in for a drive that answers when the test says so.
    #[cfg(test)]
    pub(crate) fn wait_for_test_drive(&mut self) -> mpsc::Sender<Result<(), String>> {
        let (sender, answer) = mpsc::channel();
        self.confirmation = Some((PathBuf::from("test.raw"), answer));
        sender
    }

    /// Updates `report` once the drive has answered. Returns a message when it
    /// could not store the file.
    pub(crate) fn poll_confirmation(
        &mut self,
        ctx: &egui::Context,
        report: Option<&mut RecordingReport>,
    ) -> Option<String> {
        let (path, answer) = self.confirmation.as_ref()?;
        let Ok(result) = answer.try_recv() else {
            ctx.request_repaint_after(Duration::from_millis(200));
            return None;
        };
        let message = result.as_ref().err().map(|err| {
            format!(
                "The drive could not store {} completely: {err}. Copy the file to another \
                 drive now, as long as AugurRS is open.",
                path.display()
            )
        });
        if let Some(report) = report.filter(|report| report.path == *path) {
            report.on_drive = match result {
                Ok(()) => OnDrive::Yes,
                Err(err) => OnDrive::Failed(err),
            };
        }
        self.confirmation = None;
        message
    }

    /// Follows the free space and says once when it runs out.
    pub(crate) fn poll_drive(
        &mut self,
        output: &Path,
        recording: Option<&PipelineStatsSnapshot>,
    ) -> Option<String> {
        self.drive.poll(output);
        let Some(stats) = recording else {
            self.drive_warned = false;
            return None;
        };
        let warning = self.drive_warning(stats.mb_per_s)?;
        (!std::mem::replace(&mut self.drive_warned, true)).then_some(warning)
    }

    /// What to say about the free space, if it is short.
    pub(crate) fn drive_warning(&self, mb_per_s: f64) -> Option<String> {
        let free = self.drive.free?;
        let left = seconds_until_full(free, mb_per_s);
        if left.is_some_and(|seconds| seconds < WARN_SECONDS_LEFT) || free < WARN_BYTES_LEFT {
            let time = left.map_or(String::new(), |seconds| {
                format!(", enough for about {}", duration_text(seconds))
            });
            return Some(format!(
                "The drive has only {} left{time}.",
                bytes_text(free)
            ));
        }
        None
    }

    fn count_pictures(&mut self, shown: u64) {
        let now = Instant::now();
        let Some(since) = self.pictures_at else {
            (self.pictures, self.pictures_at) = (shown, Some(now));
            return;
        };
        let elapsed = now.duration_since(since).as_secs_f64();
        if elapsed >= 1.0 || shown < self.pictures {
            self.pictures_per_s = shown.saturating_sub(self.pictures) as f64 / elapsed.max(1e-3);
            (self.pictures, self.pictures_at) = (shown, Some(now));
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, sources: &Sources<'_>) -> Changes {
        let mut changes = Changes::default();
        if ctx
            .data_mut(|data| data.remove_temp::<bool>(request_id()))
            .is_some()
        {
            self.open = true;
        }
        self.count_pictures(sources.perf.frame_total.samples);
        if !self.open {
            return changes;
        }
        let mut open = true;
        theme::window(ctx, "Statistics")
            .open(&mut open)
            .resizable(false)
            .default_width(WINDOW_WIDTH)
            .show(ctx, |ui| {
                ui.set_width(WINDOW_WIDTH);
                // The least height lets the window grow with its rows again.
                let height = (ctx.content_rect().height() - 120.0).max(200.0);
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .min_scrolled_height(height)
                    .show(ui, |ui| {
                        ui.set_width(WINDOW_WIDTH - 12.0);
                        self.recording_section(ui, sources);
                        self.live_sections(ui, sources);
                        self.developer_section(ui, sources, &mut changes);
                    });
            });
        self.open &= open && !theme::closed_by_escape(ctx, "Statistics");
        if self.open {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        changes
    }

    fn recording_section(&self, ui: &mut egui::Ui, sources: &Sources<'_>) {
        help::floating_button(ui, help::Topic::STATISTICS);
        theme::section_subhead(ui, "Recording");
        let (stats, path, report) = match (sources.recording, sources.last_recording) {
            (Some(path), _) => (sources.stats, Some(path), None),
            (None, Some(report)) => (
                Some(&report.stats),
                Some(report.path.as_path()),
                Some(report),
            ),
            (None, None) => (None, None, None),
        };
        if let (Some(stats), Some(path)) = (stats, path) {
            let health = report.map_or_else(|| Health::of(stats), RecordingReport::health);
            ui.horizontal(|ui| {
                health_label(ui, health, 14.0);
                ui.weak(if report.is_some() {
                    "in the last recording"
                } else {
                    "so far"
                });
            });
            for warning in stats.recording_warnings() {
                ui.label(warning);
            }
            if let Some(error) = report.and_then(|report| report.error.as_deref()) {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.add_space(theme::sp::SP_1);
            row(
                ui,
                "File",
                &path.file_name().unwrap_or_default().to_string_lossy(),
                &path.display().to_string(),
            );
            let bytes = report.map_or(stats.bytes_total, |report| report.bytes);
            row(ui, "Size", &bytes_text(bytes), "Size of the file.");
            row(
                ui,
                "Events in the file",
                &grouped(stats.events_total),
                "Counted while the file is written. Events the preview skips are included.",
            );
            row(
                ui,
                "Length",
                &duration_text(stats.recording_duration_us.unwrap_or(0) as f64 / 1e6),
                "From the first to the last event, measured with the clock of the camera.",
            );
            if report.is_none() {
                row(
                    ui,
                    "Written per second",
                    &format!("{:.1} MB", stats.mb_per_s),
                    "Average of the last second.",
                );
            }
            row(
                ui,
                "Fullest the buffer got",
                &backlog_text(stats),
                "Data waits in this buffer when the drive pauses. At 100 % the camera has to \
                 wait, and events may be lost.",
            );
            row(
                ui,
                "Longest pause of the drive",
                &format!("{:.0} ms", stats.disk_write_max_us as f64 / 1_000.0),
                "The longest that one write took. Short pauses are normal and end up in the \
                 buffer.",
            );
            if let Some(report) = report {
                let (text, tip) = match &report.on_drive {
                    OnDrive::Writing => (
                        "being written",
                        "The computer still moves the file from its memory to the drive. Do not \
                         unplug the drive yet.",
                    ),
                    OnDrive::Yes => ("yes", "The drive has confirmed the whole file."),
                    OnDrive::Failed(err) => ("failed", err.as_str()),
                };
                row(ui, "Safely on the drive", text, tip);
            }
        } else {
            ui.weak("Nothing was recorded yet since the start of the program.");
        }
        let rate = sources
            .recording
            .and(sources.stats)
            .map_or(0.0, |stats| stats.mb_per_s);
        if let Some(free) = self.drive.free {
            let left = seconds_until_full(free, rate).map_or(String::new(), |seconds| {
                format!(" ({})", duration_text(seconds))
            });
            row(
                ui,
                "Free space",
                &format!("{}{left}", bytes_text(free)),
                "On the drive of the output folder, with the time it lasts at the current rate.",
            );
        }
        if let Some(warning) = self.drive_warning(rate) {
            ui.colored_label(ui.visuals().warn_fg_color, warning);
        }
    }

    fn live_sections(&self, ui: &mut egui::Ui, sources: &Sources<'_>) {
        let Some(stats) = sources.stats else {
            return;
        };
        if sources.mode != AppMode::Replaying {
            ui.add_space(theme::sp::SP_2);
            theme::section_subhead(ui, "Camera");
            row(
                ui,
                "Events per second",
                &count_text((stats.mev_per_s * 1e6) as u64),
                "Average of the last second.",
            );
            row(
                ui,
                "Running for",
                &duration_text(stats.elapsed_s),
                "Since the camera was started.",
            );
            if stats.triggers_total > 0 {
                row(
                    ui,
                    "Trigger edges",
                    &grouped(stats.triggers_total),
                    "Signals at the trigger input of the camera, rising and falling edges.",
                );
            }
            row(
                ui,
                "Lost before AugurRS",
                &stats
                    .source_packets_dropped
                    .map_or("not reported".into(), |lost| format!("{lost} packets")),
                "What the driver of the camera could not hand over. Not every camera counts this.",
            );
        }
        ui.add_space(theme::sp::SP_2);
        theme::section_subhead(ui, "Preview");
        ui.weak(
            "The preview may skip data when the computer is busy. A recording never depends on it.",
        );
        row(
            ui,
            "Images per second",
            &format!("{:.0}", self.pictures_per_s),
            "How often the image is redrawn with new events.",
        );
        row(
            ui,
            "Delay of the image",
            &format!("{:.0} ms", sources.perf.frame_input_age.avg_ms),
            "From a finished image to its display, on average.",
        );
        row(
            ui,
            "Skipped",
            &format!(
                "{} packets, {} images",
                grouped(stats.preview_packet_drops),
                grouped(stats.preview_frame_drops)
            ),
            "Data the preview left out to keep up. It is in the recording all the same.",
        );
        let (seen, analysed) = sources.live_windows;
        if analysed > 0 {
            row(
                ui,
                "Analysed live",
                &format!(
                    "{:.0} % of the images",
                    100.0 * analysed as f64 / seen as f64
                ),
                "Live results are a sample. An analysis run covers every event.",
            );
        }
    }

    fn developer_section(
        &mut self,
        ui: &mut egui::Ui,
        sources: &Sources<'_>,
        changes: &mut Changes,
    ) {
        ui.add_space(theme::sp::SP_2);
        theme::collapse(
            ui,
            "statistics_developer",
            "For developers",
            false,
            None,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .small_button("Copy report")
                        .on_hover_text("Copies all numbers as text, for a bug report.")
                        .clicked()
                    {
                        ui.ctx().copy_text(report_text(sources));
                    }
                    if ui
                        .small_button("Reset timings")
                        .on_hover_text("Starts the averages below again.")
                        .clicked()
                    {
                        changes.reset_timings = true;
                    }
                    // A double-clicked app has no terminal that could name the file.
                    if let Some(log) = crate::diagnostics::log_path() {
                        if ui
                            .small_button("Copy log path")
                            .on_hover_text(log.display().to_string())
                            .clicked()
                        {
                            ui.ctx().copy_text(log.display().to_string());
                        }
                    }
                });
                if let Some(stats) = sources.stats {
                    for (label, value) in pipeline_rows(stats) {
                        theme::inspector_row(ui, label, &value);
                    }
                }
                for (label, tip, value) in &sources.renderer {
                    row(ui, label, value, tip);
                }
                let timing = ui
                    .add_enabled(
                        sources.gpu_timing_supported,
                        egui::Checkbox::new(&mut self.gpu_timing, "Measure the GPU"),
                    )
                    .on_hover_text("Adds a little work per image while it is on.")
                    .on_disabled_hover_text("This graphics card does not support time stamps.");
                if timing.changed() {
                    changes.gpu_timing = Some(self.gpu_timing);
                }
                ui.add_space(theme::sp::SP_1);
                egui::Grid::new("statistics_timings")
                    .num_columns(6)
                    .spacing([12.0, 3.0])
                    .show(ui, |ui| {
                        for head in ["Milliseconds", "Last", "Average", "p95", "p99", "Max"] {
                            ui.strong(head);
                        }
                        ui.end_row();
                        for (label, tip, metric) in timing_rows(&sources.perf) {
                            ui.label(label).on_hover_text(tip);
                            for value in [
                                metric.last_ms,
                                metric.avg_ms,
                                metric.p95_ms,
                                metric.p99_ms,
                                metric.max_ms,
                            ] {
                                ui.monospace(if metric.samples == 0 {
                                    "\u{2013}".to_owned()
                                } else {
                                    format!("{value:.2}")
                                });
                            }
                            ui.end_row();
                        }
                    });
            },
        );
    }
}

const WINDOW_WIDTH: f32 = 400.0;

fn row(ui: &mut egui::Ui, label: &str, value: &str, tip: &str) {
    theme::inspector_row(ui, label, value).on_hover_text(tip);
}

/// A coloured dot with the headline. The words carry the meaning, the colour
/// only helps to find it.
pub(crate) fn health_label(ui: &mut egui::Ui, health: Health, size: f32) {
    let color = health
        .tone()
        .color(&theme::palette_for_visuals(ui.visuals()));
    ui.label(egui::RichText::new("\u{25CF}").size(size).color(color));
    ui.label(egui::RichText::new(health.headline()).size(size).strong())
        .on_hover_text(health.explanation());
}

fn backlog_text(stats: &PipelineStatsSnapshot) -> String {
    let Some(capacity) = (stats.disk_queue_capacity > 0).then_some(stats.disk_queue_capacity)
    else {
        return "\u{2013}".into();
    };
    format!(
        "{:.0} %",
        100.0 * stats.disk_queue_high_water.min(capacity) as f64 / capacity as f64
    )
}

fn pipeline_rows(stats: &PipelineStatsSnapshot) -> Vec<(&'static str, String)> {
    let ms = |us: u64| format!("{:.3} ms", us as f64 / 1_000.0);
    vec![
        (
            "Disk queue, highest / capacity",
            format!(
                "{} / {}",
                stats.disk_queue_high_water, stats.disk_queue_capacity
            ),
        ),
        (
            "Reader waits for a buffer",
            format!(
                "{} (total {})",
                stats.raw_pool_starvation_events,
                ms(stats.raw_pool_starvation_us)
            ),
        ),
        (
            "Write call p95 / p99",
            format!(
                "{} / {}",
                ms(stats.disk_write_p95_us),
                ms(stats.disk_write_p99_us)
            ),
        ),
        (
            "Write calls in total",
            format!(
                "{} writing, {} queueing",
                ms(stats.disk_write_us),
                ms(stats.disk_send_wait_us)
            ),
        ),
        (
            "Preview queues, highest",
            format!(
                "{} packets, {} frames",
                stats.preview_packet_queue_high_water, stats.preview_frame_queue_high_water
            ),
        ),
        (
            "Preview per packet",
            format!(
                "decode {:.3} ms, accumulate {:.3} ms",
                stats.preview_decode_avg_ms(),
                stats.preview_accumulate_avg_ms()
            ),
        ),
        (
            "Preview per frame",
            format!("send {:.3} ms", stats.preview_frame_send_avg_ms()),
        ),
        ("Raw packet buffer", format!("{} KiB", BUF_SIZE / 1024)),
    ]
}

type TimingRow = (&'static str, &'static str, PerfMetricSnapshot);

fn timing_rows(perf: &PreviewPerfSnapshot) -> [TimingRow; 11] {
    [
        (
            "Whole window",
            "One complete update of the main window: 2D, 3D and all panels. CPU time.",
            perf.gui_update,
        ),
        (
            "New picture",
            "CPU work for one new preview frame, from the analysis to the drawing order. Compare \
             this value between two renderers.",
            perf.frame_total,
        ),
        (
            "  Fetch",
            "Taking new frames from the queue and keeping the latest.",
            perf.dequeue,
        ),
        (
            "  Analysis",
            "Built-in analysis and handing the frame to plugins.",
            perf.analysis,
        ),
        (
            "  Histogram",
            "For the Contrast window and Auto.",
            perf.histogram,
        ),
        (
            "  Line profile",
            "For the line that is drawn.",
            perf.line_profile,
        ),
        (
            "  Drawing on the CPU",
            "Only with the glow renderer or when the GPU path failed.",
            perf.cpu_fallback_render,
        ),
        (
            "  Handing over to the GPU",
            "Copying the data and submitting the work. Does not wait for the GPU.",
            perf.upload_submit,
        ),
        (
            "GPU",
            "Time of the render pass on the graphics card, if measured.",
            perf.gpu_render_pass,
        ),
        (
            "Age of a new frame",
            "From the end of its accumulation to its arrival in the window.",
            perf.frame_input_age,
        ),
        (
            "Age of the shown frame",
            "At every update of the window. Grows while the preview is paused.",
            perf.frame_age,
        ),
    ]
}

fn report_text(sources: &Sources<'_>) -> String {
    use std::fmt::Write;
    let mut text = format!("AugurRS {}\n", env!("CARGO_PKG_VERSION"));
    for (label, _, value) in &sources.renderer {
        let _ = writeln!(text, "{label}: {value}");
    }
    let recorded = sources.last_recording.map(|report| &report.stats);
    for (title, stats) in [("Now", sources.stats), ("Last recording", recorded)] {
        let Some(stats) = stats else { continue };
        let _ = writeln!(text, "\n{title}");
        for (label, value) in pipeline_rows(stats) {
            let _ = writeln!(text, "{label}: {value}");
        }
        let _ = writeln!(text, "{stats:?}");
    }
    let _ = writeln!(text, "\nTimings in ms: last / average / p95 / p99 / max");
    for (label, _, metric) in timing_rows(&sources.perf) {
        let _ = writeln!(
            text,
            "{}: {:.3} / {:.3} / {:.3} / {:.3} / {:.3} ({} samples)",
            label.trim_start(),
            metric.last_ms,
            metric.avg_ms,
            metric.p95_ms,
            metric.p99_ms,
            metric.max_ms,
            metric.samples
        );
    }
    text
}

/// Size in the decimal units that Finder and drive makers use.
/// "1 file", "3 files".
pub(crate) fn plural(count: usize, one: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        _ => format!("{} {one}s", grouped(count as u64)),
    }
}

pub(crate) fn bytes_text(bytes: u64) -> String {
    let value = bytes as f64;
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.0} KB", value / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", value / 1e6),
        1_000_000_000..1_000_000_000_000 => format!("{:.1} GB", value / 1e9),
        _ => format!("{:.2} TB", value / 1e12),
    }
}

/// A large number with a word instead of a unit: `2.4 million`.
pub(crate) fn count_text(count: u64) -> String {
    let value = count as f64;
    match count {
        0..10_000 => grouped(count),
        10_000..1_000_000 => format!("{:.0} thousand", value / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} million", value / 1e6),
        _ => format!("{:.2} billion", value / 1e9),
    }
}

/// `1192227` as `1,192,227`.
pub(crate) fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.char_indices() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub(crate) fn duration_text(seconds: f64) -> String {
    let whole = seconds.max(0.0) as u64;
    match whole {
        0..10 => format!("{seconds:.1} s"),
        10..60 => format!("{whole} s"),
        60..3_600 => format!("{} min {:02} s", whole / 60, whole % 60),
        3_600..172_800 => format!("{} h {:02} min", whole / 3_600, whole % 3_600 / 60),
        _ => format!("{} days", whole / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closed() -> PipelineStatsSnapshot {
        PipelineStatsSnapshot {
            recording_closed: true,
            ..PipelineStatsSnapshot::default()
        }
    }

    #[test]
    fn a_recording_is_only_called_complete_when_nothing_speaks_against_it() {
        let report = |stats| RecordingReport::new("missing.raw".into(), stats, None);
        assert_eq!(report(closed()).health(), Health::Complete);

        let mut stats = closed();
        stats.raw_pool_starvation_events = 1;
        assert_eq!(report(stats).health(), Health::PossibleGaps);

        let mut stats = closed();
        stats.triggers_not_recorded = 4;
        assert_eq!(report(stats).health(), Health::Notes);

        let unfinished = PipelineStatsSnapshot::default();
        assert_eq!(report(unfinished).health(), Health::Incomplete);

        let mut failed = report(closed());
        failed.on_drive = OnDrive::Failed("input/output error".into());
        assert_eq!(failed.health(), Health::Incomplete);
    }

    #[test]
    fn little_space_is_said_once_per_recording() {
        let mut statistics = Statistics::default();
        let output = Path::new("/recordings/a.raw");
        statistics.drive = DriveSpace {
            folder: "/recordings".into(),
            free: Some(30_000_000_000),
            asked_at: Some(Instant::now()),
            answer: None,
        };
        let mut stats = PipelineStatsSnapshot {
            mb_per_s: 10.0,
            ..PipelineStatsSnapshot::default()
        };
        assert_eq!(statistics.poll_drive(output, Some(&stats)), None);

        stats.mb_per_s = 200.0;
        let warning = statistics.poll_drive(output, Some(&stats)).unwrap();
        assert_eq!(
            warning,
            "The drive has only 30.0 GB left, enough for about 2 min 30 s."
        );
        assert_eq!(statistics.poll_drive(output, Some(&stats)), None);
        statistics.poll_drive(output, None);
        assert!(statistics.poll_drive(output, Some(&stats)).is_some());
    }

    #[test]
    fn numbers_read_like_words() {
        assert_eq!(bytes_text(4_700_000), "4.7 MB");
        assert_eq!(bytes_text(999), "999 bytes");
        assert_eq!(count_text(9_999), "9,999");
        assert_eq!(count_text(2_430_000), "2.4 million");
        assert_eq!(grouped(1_192_227), "1,192,227");
        assert_eq!(duration_text(4.25), "4.2 s");
        assert_eq!(duration_text(83.0), "1 min 23 s");
        assert_eq!(duration_text(7_260.0), "2 h 01 min");
    }
}
