use crate::{colormap::Colormap, preview::PreviewMode};
use egui::{Color32, Sense};

const PANEL_WIDTH: f32 = 288.0;
const PLOT_HEIGHT: f32 = 96.0;
const RAMP_HEIGHT: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContrastMode {
    Auto,
    Manual,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContrastSettings {
    pub mode: ContrastMode,
    pub auto_percentile: f32,
    pub display_min: u16,
    pub display_max: u16,
    pub gamma: f32,
}

impl Default for ContrastSettings {
    fn default() -> Self {
        Self {
            mode: ContrastMode::Auto,
            auto_percentile: 99.5,
            display_min: 0,
            display_max: 255,
            gamma: 0.5,
        }
    }
}

impl ContrastSettings {
    pub fn update_auto_range(&mut self, histogram: &[u64]) {
        if self.mode != ContrastMode::Auto {
            return;
        }
        self.display_min = 0;
        self.display_max = percentile_bin(histogram, self.auto_percentile).max(1);
    }

    pub fn set_manual_range(&mut self, display_min: u16, display_max: u16) {
        self.mode = ContrastMode::Manual;
        self.display_min = display_min.min(display_max.saturating_sub(1));
        self.display_max = display_max.max(self.display_min.saturating_add(1));
    }
}

/// The contrast panel: a small floating panel inside the viewer.
///
/// It is deliberately not a separate OS window. A child viewport only repaints
/// on its own schedule, so it stayed blank next to a live preview, and edits
/// made there raced with the state of the main window.
#[derive(Debug, Default)]
pub struct HistogramWindow {
    pub open: bool,
    /// Where the panel appears the first time, below its toolbar button.
    pub(crate) anchor: Option<egui::Pos2>,
    histogram: Vec<u64>,
    drag_target: Option<MarkerDragTarget>,
    /// Last plotted bin. Kept while dragging so the axis does not move away
    /// under the pointer.
    view_max: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkerDragTarget {
    Min,
    Max,
}

impl HistogramWindow {
    pub fn set_histogram(&mut self, histogram: Vec<u64>) {
        self.histogram = histogram;
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        contrast: &mut ContrastSettings,
        mode: PreviewMode,
    ) {
        if !self.open {
            self.drag_target = None;
            return;
        }

        let mut open = true;
        let mut window = egui::Window::new(crate::theme::window_title("Contrast"))
            .id(crate::theme::window_id("Contrast"))
            .open(&mut open)
            .collapsible(false)
            .default_width(PANEL_WIDTH)
            .min_width(PANEL_WIDTH)
            .resizable(false);
        if let Some(anchor) = self.anchor {
            window = window.default_pos(anchor);
        }
        window.show(ctx, |ui| self.contents(ui, contrast, mode));
        self.open = open && !crate::theme::closed_by_escape(ctx, "Contrast");
    }

    fn contents(&mut self, ui: &mut egui::Ui, contrast: &mut ContrastSettings, mode: PreviewMode) {
        let palette = crate::theme::palette_for_visuals(ui.visuals());
        ui.set_width(PANEL_WIDTH);
        ui.spacing_mut().item_spacing.y = crate::theme::sp::SP_2;

        ui.horizontal(|ui| {
            let selected = usize::from(contrast.mode == ContrastMode::Manual);
            match crate::theme::pill_cluster(
                ui,
                &["Auto", "Manual"],
                selected,
                &[true, true],
                &[
                    "Follow the brightness of the current frame",
                    "Keep the range you set",
                ],
            ) {
                Some(0) => {
                    contrast.mode = ContrastMode::Auto;
                    contrast.update_auto_range(&self.histogram);
                }
                Some(_) => contrast.mode = ContrastMode::Manual,
                None => {}
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                crate::help::button(ui, crate::help::Topic::PREVIEW_MODES);
                if ui
                    .button("Reset")
                    .on_hover_text("Back to automatic contrast with default settings")
                    .clicked()
                {
                    *contrast = ContrastSettings::default();
                    contrast.update_auto_range(&self.histogram);
                }
            });
        });

        self.plot(ui, contrast, mode);

        let (quantity, note) = histogram_quantity(mode);
        let total: u64 = self.histogram.iter().sum();
        let empty = self.histogram.first().copied().unwrap_or(0);
        let share = if total == 0 {
            "No frame yet.".to_owned()
        } else {
            format!(
                "{:.1} % of pixels are empty and not plotted.",
                empty as f64 * 100.0 / total as f64
            )
        };
        ui.label(
            egui::RichText::new(format!("{quantity}\n{share}"))
                .size(11.0)
                .color(palette.fg_2),
        )
        .on_hover_text(note);

        let highest = self.histogram.len().saturating_sub(1).clamp(1, 65_535) as u16;
        egui::Grid::new("contrast_controls")
            .num_columns(2)
            .striped(false)
            .spacing([crate::theme::sp::SP_3, crate::theme::sp::SP_2])
            .show(ui, |ui| {
                ui.label("Range");
                ui.horizontal(|ui| {
                    let mut display_min = contrast.display_min;
                    let mut display_max = contrast.display_max;
                    let min_changed = ui
                        .add(egui::DragValue::new(&mut display_min).range(0..=highest - 1))
                        .on_hover_text("Values up to here are black")
                        .changed();
                    ui.label("to");
                    let max_changed = ui
                        .add(egui::DragValue::new(&mut display_max).range(1..=highest))
                        .on_hover_text("Values from here on have full brightness")
                        .changed();
                    if min_changed {
                        contrast.set_manual_range(display_min, contrast.display_max);
                    } else if max_changed {
                        contrast.set_manual_range(
                            contrast.display_min.min(display_max.saturating_sub(1)),
                            display_max,
                        );
                    }
                });
                ui.end_row();

                ui.label("Gamma");
                ui.add(egui::Slider::new(&mut contrast.gamma, 0.1..=2.0).logarithmic(true))
                    .on_hover_text("Below 1 lifts faint pixels, above 1 suppresses them");
                ui.end_row();

                if contrast.mode == ContrastMode::Auto {
                    ui.label("Clip");
                    let mut clip = 100.0 - contrast.auto_percentile;
                    if ui
                        .add(
                            egui::Slider::new(&mut clip, 0.0..=10.0)
                                .fixed_decimals(1)
                                .suffix(" %"),
                        )
                        .on_hover_text(
                            "Share of the brightest pixels that may saturate. \
                             More clipping gives a brighter image.",
                        )
                        .changed()
                    {
                        contrast.auto_percentile = 100.0 - clip;
                        contrast.update_auto_range(&self.histogram);
                    }
                    ui.end_row();
                }
            });
    }

    /// Histogram with draggable range markers, and below it the colours that
    /// the preview assigns to each value.
    fn plot(&mut self, ui: &mut egui::Ui, contrast: &mut ContrastSettings, mode: PreviewMode) {
        let palette = crate::theme::palette_for_visuals(ui.visuals());
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), PLOT_HEIGHT + RAMP_HEIGHT + 4.0),
            Sense::click_and_drag(),
        );
        let plot = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), PLOT_HEIGHT));
        let ramp = egui::Rect::from_min_max(egui::pos2(rect.left(), plot.bottom() + 4.0), rect.max);
        let painter = ui.painter_at(rect.expand(1.0));
        painter.rect_filled(plot, 2.0, palette.bg_2);

        let histogram_max = self.histogram.len().saturating_sub(1).clamp(1, 65_535) as u16;
        if self.drag_target.is_none() {
            self.view_max = plot_range(&self.histogram, contrast.display_max);
        }
        let view_max = self.view_max.max(1);
        let bin_width = plot.width() / (f32::from(view_max) + 1.0);
        // A value sits at the centre of its bar.
        let x_of = |value: u16| plot.left() + (f32::from(value.min(view_max)) + 0.5) * bin_width;

        if response.drag_started() || response.clicked() {
            if let Some(pointer) = response.interact_pointer_pos() {
                let to_min = (pointer.x - x_of(contrast.display_min)).abs();
                let to_max = (pointer.x - x_of(contrast.display_max)).abs();
                self.drag_target = Some(if to_min < to_max {
                    MarkerDragTarget::Min
                } else {
                    MarkerDragTarget::Max
                });
            }
        }
        if let (Some(target), Some(pointer)) = (self.drag_target, response.interact_pointer_pos()) {
            let value = ((pointer.x - plot.left()) / bin_width)
                .floor()
                .clamp(0.0, f32::from(view_max.min(histogram_max))) as u16;
            match target {
                MarkerDragTarget::Min => contrast.set_manual_range(
                    value.min(contrast.display_max.saturating_sub(1)),
                    contrast.display_max,
                ),
                MarkerDragTarget::Max => contrast.set_manual_range(
                    contrast.display_min,
                    value.max(contrast.display_min.saturating_add(1)),
                ),
            }
        }
        if response.drag_stopped() || response.clicked() {
            self.drag_target = None;
        }

        // Most pixels of an event frame are empty. Plotted, they would flatten
        // everything else, so their share is named below.
        let tallest = self
            .histogram
            .iter()
            .skip(1)
            .take(usize::from(view_max))
            .copied()
            .max()
            .unwrap_or(0);
        if tallest > 0 {
            for (bin, count) in self
                .histogram
                .iter()
                .enumerate()
                .skip(1)
                .take(usize::from(view_max))
            {
                if *count == 0 {
                    continue;
                }
                let height =
                    (log_value(*count) / log_value(tallest)) as f32 * (plot.height() - 16.0);
                let left = plot.left() + bin as f32 * bin_width;
                let gap = if bin_width > 4.0 { 1.0 } else { 0.0 };
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(left, plot.bottom() - height.max(1.0)),
                        egui::pos2(left + bin_width - gap, plot.bottom()),
                    ),
                    0.0,
                    palette.fg_3,
                );
            }
        }
        // Everything outside the range is black or saturated.
        let (min_x, max_x) = (x_of(contrast.display_min), x_of(contrast.display_max));
        for outside in [
            egui::Rect::from_min_max(plot.min, egui::pos2(min_x, plot.bottom())),
            egui::Rect::from_min_max(egui::pos2(max_x, plot.top()), plot.max),
        ] {
            painter.rect_filled(outside, 0.0, palette.bg_0.gamma_multiply(0.6));
        }
        for (target, x) in [
            (MarkerDragTarget::Min, min_x),
            (MarkerDragTarget::Max, max_x),
        ] {
            let width = if self.drag_target == Some(target) {
                2.5
            } else {
                1.5
            };
            painter.line_segment(
                [egui::pos2(x, plot.top()), egui::pos2(x, plot.bottom())],
                egui::Stroke::new(width, palette.accent),
            );
            painter.circle_filled(egui::pos2(x, plot.bottom() - 5.0), 4.0, palette.accent);
        }

        let lanes: &[RampLane] = match mode {
            PreviewMode::RedBlue | PreviewMode::SignedCount => &[RampLane::On, RampLane::Off],
            _ => &[RampLane::Single],
        };
        let lane_height = ramp.height() / lanes.len() as f32;
        let steps = 96;
        for (lane_index, lane) in lanes.iter().enumerate() {
            let top = ramp.top() + lane_index as f32 * lane_height;
            for step in 0..steps {
                let left = ramp.left() + ramp.width() * step as f32 / steps as f32;
                let right = ramp.left() + ramp.width() * (step + 1) as f32 / steps as f32;
                let value = ((left + right) * 0.5 - plot.left()) / bin_width - 0.5;
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(left, top),
                        egui::pos2(right, top + lane_height),
                    ),
                    0.0,
                    ramp_color(mode, *lane, display_brightness(contrast, value)),
                );
            }
        }
        painter.rect_stroke(
            ramp,
            0.0,
            egui::Stroke::new(1.0, palette.line),
            egui::StrokeKind::Inside,
        );

        response
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
            .on_hover_text("Drag the markers to set the darkest and brightest value");
    }
}

/// The last bin worth plotting. Event counts rarely exceed a handful per
/// pixel, so a fixed 0–255 axis would squeeze the data into its first
/// few pixels. Steps keep the axis still while a live frame fluctuates.
fn plot_range(histogram: &[u64], display_max: u16) -> u16 {
    let highest = histogram.len().saturating_sub(1).clamp(1, 65_535) as u16;
    let active = histogram.get(1..).unwrap_or_default();
    // Without the few hot pixels that would stretch the axis on their own.
    let data_max = percentile_bin(active, 99.9).saturating_add(1);
    let needed = data_max.max(display_max.saturating_add(1));
    [8, 16, 32, 64, 128]
        .into_iter()
        .find(|step| *step >= needed)
        .unwrap_or(highest)
        .min(highest)
}

/// Same mapping as the preview shaders: linear in the range, then gamma.
fn display_brightness(contrast: &ContrastSettings, value: f32) -> f32 {
    let min = f32::from(contrast.display_min);
    let span = (f32::from(contrast.display_max) - min).max(1.0);
    ((value - min) / span)
        .clamp(0.0, 1.0)
        .powf(contrast.gamma.max(0.01))
}

/// What one histogram bin counts, as a short caption and a full explanation.
///
/// The preview is an event map, so the bin index is an event count (or a decay
/// value in the time-surface mode) — never a photometric intensity.
fn histogram_quantity(mode: PreviewMode) -> (&'static str, &'static str) {
    match mode {
        PreviewMode::SignedCount => (
            "Pixel value: |ON \u{2212} OFF| events per frame",
            "One bin is the net polarity magnitude accumulated by a pixel in the current window. \
             Bar heights are logarithmic.",
        ),
        PreviewMode::TimeSurface => (
            "Pixel value: time-surface decay, 0\u{2013}255",
            "One bin is a pixel's exponential decay value since its last event, not an event \
             count. Bar heights are logarithmic.",
        ),
        PreviewMode::RedBlue | PreviewMode::Intensity(_) => (
            "Pixel value: ON + OFF events per frame",
            "One bin is the total event count a pixel accumulated in the current window \u{2014} \
             not a photometric intensity. Bar heights are logarithmic.",
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RampLane {
    Single,
    On,
    Off,
}

fn ramp_color(mode: PreviewMode, lane: RampLane, brightness: f32) -> Color32 {
    match mode {
        PreviewMode::RedBlue => {
            let [r, g, b] = if lane == RampLane::Off {
                crate::theme::POLARITY_OFF_RGB
            } else {
                crate::theme::POLARITY_ON_RGB
            };
            let scale = |channel: u8| (f32::from(channel) * brightness).round() as u8;
            Color32::from_rgb(scale(r), scale(g), scale(b))
        }
        PreviewMode::SignedCount => Colormap::BlueWhiteRed.lookup(if lane == RampLane::Off {
            0.5 - 0.5 * brightness
        } else {
            0.5 + 0.5 * brightness
        }),
        PreviewMode::Intensity(colormap) => colormap.lookup(brightness),
        PreviewMode::TimeSurface => {
            Color32::from_gray((brightness.clamp(0.0, 1.0) * 255.0).round() as u8)
        }
    }
}

fn percentile_bin(histogram: &[u64], percentile: f32) -> u16 {
    if histogram.is_empty() {
        return 1;
    }

    let total: u64 = histogram.iter().sum();
    if total == 0 {
        return 1;
    }

    let target =
        ((total as f64 * percentile.clamp(0.0, 100.0) as f64 / 100.0).ceil() as u64).max(1);
    let mut cumulative = 0u64;
    for (bin, count) in histogram.iter().copied().enumerate() {
        cumulative += count;
        if cumulative >= target {
            return bin.min(u16::MAX as usize) as u16;
        }
    }
    histogram.len().saturating_sub(1).min(u16::MAX as usize) as u16
}

fn log_value(value: u64) -> f64 {
    if value == 0 {
        0.0
    } else {
        (value as f64 + 1.0).log10()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        display_brightness, histogram_quantity, plot_range, ContrastMode, ContrastSettings,
        HistogramWindow,
    };
    use crate::{colormap::Colormap, preview::PreviewMode};

    #[test]
    fn no_preview_mode_labels_its_bins_as_an_intensity() {
        for mode in [
            PreviewMode::RedBlue,
            PreviewMode::SignedCount,
            PreviewMode::Intensity(Colormap::Grays),
            PreviewMode::TimeSurface,
        ] {
            let (axis, note) = histogram_quantity(mode);
            let lowered = format!("{axis} {note}").to_lowercase();
            assert!(
                !lowered.contains("pixel intensity"),
                "{mode:?} still calls its bins an intensity: {axis}"
            );
            assert!(axis.starts_with("Pixel value"), "{mode:?} -> {axis}");
        }
    }

    #[test]
    fn auto_range_picks_percentile_bin() {
        let mut settings = ContrastSettings::default();
        settings.update_auto_range(&[1, 1, 10]);
        assert_eq!(settings.display_min, 0);
        assert!(settings.display_max >= 1);
        assert_eq!(settings.mode, ContrastMode::Auto);
    }

    #[test]
    fn manual_range_keeps_max_above_min() {
        let mut settings = ContrastSettings::default();
        settings.set_manual_range(10, 10);
        assert_eq!(settings.display_min, 9);
        assert_eq!(settings.display_max, 10);
        assert_eq!(settings.mode, ContrastMode::Manual);
    }

    #[test]
    fn axis_follows_sparse_event_counts_instead_of_the_full_bin_range() {
        let mut histogram = vec![0u64; 256];
        histogram[0] = 900_000;
        histogram[1] = 30_000;
        histogram[2] = 4_000;
        histogram[3] = 500;
        // One hot pixel must not stretch the axis.
        histogram[255] = 1;
        assert_eq!(plot_range(&histogram, 2), 8);
        // A range marker is always on the axis, with room to drag it further.
        assert_eq!(plot_range(&histogram, 8), 16);
        assert_eq!(plot_range(&histogram, 255), 255);
        assert_eq!(plot_range(&[], 1), 1);
    }

    #[test]
    fn ramp_uses_the_display_mapping() {
        let contrast = ContrastSettings {
            mode: ContrastMode::Manual,
            display_min: 2,
            display_max: 6,
            gamma: 0.5,
            ..ContrastSettings::default()
        };
        assert_eq!(display_brightness(&contrast, 0.0), 0.0);
        assert_eq!(display_brightness(&contrast, 3.0), 0.5);
        assert_eq!(display_brightness(&contrast, 9.0), 1.0);
    }

    fn pointer(pos: egui::Pos2, pressed: Option<bool>) -> egui::RawInput {
        let mut events = vec![egui::Event::PointerMoved(pos)];
        if let Some(pressed) = pressed {
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        }
    }

    /// The old window discarded every edit: it copied the caller's settings
    /// over its own before reading them back.
    #[test]
    fn dragging_a_marker_changes_the_callers_settings() {
        let ctx = egui::Context::default();
        let mut window = HistogramWindow {
            open: true,
            anchor: Some(egui::pos2(20.0, 20.0)),
            ..Default::default()
        };
        let mut histogram = vec![0u64; 256];
        histogram[0] = 1_000;
        histogram[1] = 100;
        histogram[5] = 50;
        window.set_histogram(histogram);
        let mut contrast = ContrastSettings {
            display_max: 5,
            ..ContrastSettings::default()
        };
        let mut frame = |input: egui::RawInput, contrast: &mut ContrastSettings| {
            let _ = ctx.run_ui(input, |ui| {
                window.show(&ui.ctx().clone(), contrast, PreviewMode::RedBlue);
            });
        };
        // Two frames to lay the window out, then drag across the plot. The
        // rows above it are at most 70 px tall and the plot is 96 px.
        let start = egui::pos2(260.0, 130.0);
        let end = egui::pos2(180.0, 130.0);
        frame(pointer(start, None), &mut contrast);
        frame(pointer(start, None), &mut contrast);
        frame(pointer(start, Some(true)), &mut contrast);
        frame(pointer(end, None), &mut contrast);
        let dragged = contrast.clone();
        frame(pointer(end, Some(false)), &mut contrast);
        assert_eq!(dragged.mode, ContrastMode::Manual);
        assert!(dragged.display_max < 5, "{dragged:?}");
        assert_eq!(contrast, dragged, "releasing must keep the range");
    }
}
