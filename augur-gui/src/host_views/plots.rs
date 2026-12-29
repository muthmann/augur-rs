use std::path::Path;

use augur_plugin_api::{Image2dV1, RgbImage2dV1, Series1dV1, TableDatasetV1, TableSchema};
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use egui_plot::{CoordinatesFormatter, Corner, Legend, Line, Plot, PlotPoints, Points, VLine};
use image::{ImageFormat, RgbaImage};

use crate::colormap::Colormap;

use super::{empty_state, HostViewUiActions};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostViewImageFormat {
    Png,
    Tiff,
}

impl HostViewImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Tiff => "tiff",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Density2dRenderSettings {
    pub pixel_size: f64,
    pub contrast_percentile: f32,
    pub colormap: Colormap,
    pub zoom: f32,
}

impl Default for Density2dRenderSettings {
    fn default() -> Self {
        Self {
            pixel_size: 10.0,
            contrast_percentile: 99.5,
            colormap: Colormap::Fire,
            zoom: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Image2dRenderSettings {
    pub contrast_percentile: f32,
    pub colormap: Colormap,
    pub zoom: f32,
}

impl Default for Image2dRenderSettings {
    fn default() -> Self {
        Self {
            contrast_percentile: 99.5,
            colormap: Colormap::Fire,
            zoom: 1.0,
        }
    }
}

#[derive(Default)]
pub struct Density2dViewState {
    pub(super) image: Option<ColorImage>,
    pub(super) texture: Option<TextureHandle>,
    pub(super) rendered_size: [usize; 2],
    pub(super) rendered_generation: Option<u64>,
    pub(super) dirty: bool,
    pub(super) settings: Density2dRenderSettings,
}

impl Density2dViewState {
    pub fn clear(&mut self) {
        self.image = None;
        self.texture = None;
        self.rendered_size = [0, 0];
        self.rendered_generation = None;
        self.dirty = false;
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn settings(&self) -> Density2dRenderSettings {
        self.settings
    }

    pub fn image(&self) -> Option<&ColorImage> {
        self.image.as_ref()
    }

    pub fn texture(&self) -> Option<&TextureHandle> {
        self.texture.as_ref()
    }

    pub fn rendered_size(&self) -> [usize; 2] {
        self.rendered_size
    }

    pub fn set_settings(&mut self, settings: Density2dRenderSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.mark_dirty();
        }
    }

    pub fn render_if_needed(
        &mut self,
        ctx: &egui::Context,
        schema: &TableSchema,
        dataset: Option<&TableDatasetV1>,
        dataset_generation: u64,
        x_column: &str,
        y_column: &str,
    ) -> Result<(), String> {
        if !self.dirty && self.rendered_generation == Some(dataset_generation) {
            return Ok(());
        }

        let Some(dataset) = dataset else {
            self.clear();
            return Ok(());
        };

        let rendered = render_density_image(
            schema,
            dataset,
            x_column,
            y_column,
            self.settings.pixel_size,
            self.settings.contrast_percentile,
            self.settings.colormap,
        )?;
        self.rendered_size = rendered.size;
        if let Some(texture) = &mut self.texture {
            texture.set(rendered.image.clone(), TextureOptions::LINEAR);
        } else {
            self.texture = Some(ctx.load_texture(
                "host_view_density",
                rendered.image.clone(),
                TextureOptions::LINEAR,
            ));
        }
        self.image = Some(rendered.image);
        self.rendered_generation = Some(dataset_generation);
        self.dirty = false;
        Ok(())
    }
}

/// Either kind of image dataset an image view can show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImageDatasetRef<'a> {
    /// Coloured here, with the contrast and colour map the user picks.
    Scalar(&'a Image2dV1),
    /// Shown exactly as the plugin rendered it.
    Rgb(&'a RgbImage2dV1),
}

#[derive(Default)]
pub struct Image2dViewState {
    pub(super) image: Option<ColorImage>,
    pub(super) texture: Option<TextureHandle>,
    pub(super) rendered_size: [usize; 2],
    pub(super) rendered_generation: Option<u64>,
    pub(super) dirty: bool,
    pub(super) settings: Image2dRenderSettings,
}

impl Image2dViewState {
    pub fn clear(&mut self) {
        self.image = None;
        self.texture = None;
        self.rendered_size = [0, 0];
        self.rendered_generation = None;
        self.dirty = false;
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn settings(&self) -> Image2dRenderSettings {
        self.settings
    }

    pub fn image(&self) -> Option<&ColorImage> {
        self.image.as_ref()
    }

    pub fn texture(&self) -> Option<&TextureHandle> {
        self.texture.as_ref()
    }

    pub fn rendered_size(&self) -> [usize; 2] {
        self.rendered_size
    }

    pub fn set_settings(&mut self, settings: Image2dRenderSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.mark_dirty();
        }
    }

    pub fn render_if_needed(
        &mut self,
        ctx: &egui::Context,
        dataset: Option<ImageDatasetRef<'_>>,
        dataset_generation: u64,
    ) -> Result<(), String> {
        if !self.dirty && self.rendered_generation == Some(dataset_generation) {
            return Ok(());
        }

        let Some(dataset) = dataset else {
            self.clear();
            return Ok(());
        };

        let image = match dataset {
            ImageDatasetRef::Scalar(dataset) => render_image2d_dataset(
                dataset,
                self.settings.contrast_percentile,
                self.settings.colormap,
            )?,
            ImageDatasetRef::Rgb(dataset) => {
                dataset.validate()?;
                ColorImage::from_rgb(dataset.size(), &dataset.pixels)
            }
        };
        self.rendered_size = image.size;
        if let Some(texture) = &mut self.texture {
            texture.set(image.clone(), TextureOptions::LINEAR);
        } else {
            self.texture =
                Some(ctx.load_texture("host_view_image", image.clone(), TextureOptions::LINEAR));
        }
        self.image = Some(image);
        self.rendered_generation = Some(dataset_generation);
        self.dirty = false;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Scatter2dViewOptions<'a> {
    pub view_id: &'a str,
    pub x_column: &'a str,
    pub y_column: &'a str,
    pub allow_clear: bool,
}

pub fn render_density2d_view(
    ui: &mut egui::Ui,
    view_id: &str,
    state: &mut Density2dViewState,
    dataset: Option<&TableDatasetV1>,
    empty_message: &str,
    allow_clear: bool,
) -> HostViewUiActions {
    let mut actions = HostViewUiActions::default();

    crate::theme::wrap_row(ui, |ui| {
        if ui.button("Export CSV").clicked() {
            actions.export_csv = true;
        }
        ui.menu_button("Export Image", |ui| {
            if ui.button("PNG").clicked() {
                actions.export_image = Some(HostViewImageFormat::Png);
                ui.close();
            }
            if ui.button("TIFF").clicked() {
                actions.export_image = Some(HostViewImageFormat::Tiff);
                ui.close();
            }
        });
        if allow_clear && ui.button("Clear").clicked() {
            actions.clear_requested = true;
        }
        ui.separator();

        let mut settings = state.settings();
        ui.label("Bin size");
        ui.add(egui::Slider::new(&mut settings.pixel_size, 0.5..=1000.0).logarithmic(true));
        ui.label("Contrast");
        ui.add(egui::Slider::new(
            &mut settings.contrast_percentile,
            90.0..=100.0,
        ));
        egui::ComboBox::from_id_salt(format!("{view_id}_colormap"))
            .selected_text(settings.colormap.label())
            .show_ui(ui, |ui| {
                for colormap in Colormap::ALL {
                    ui.selectable_value(&mut settings.colormap, colormap, colormap.label());
                }
            });
        ui.label("Zoom");
        ui.add(egui::Slider::new(&mut settings.zoom, 0.5..=8.0).logarithmic(true));
        // Zoom only affects display scaling -- exclude it from the dirty check
        // so that zooming does not trigger an expensive image re-render.
        let zoom = settings.zoom;
        settings.zoom = state.settings.zoom;
        state.set_settings(settings);
        state.settings.zoom = zoom;
    });

    ui.separator();

    let Some(dataset) = dataset else {
        empty_state(ui, empty_message);
        return actions;
    };

    if let Some(texture) = &state.texture {
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let size = texture.size_vec2() * state.settings.zoom;
                ui.add(egui::Image::new(texture).fit_to_exact_size(size));
            });
    } else {
        empty_state(ui, empty_message);
    }

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Rows: {}", dataset.row_count()));
        ui.separator();
        ui.label(format!(
            "Image: {} x {} px",
            state.rendered_size[0], state.rendered_size[1]
        ));
        ui.separator();
        ui.label(format!("Bin size: {:.1}", state.settings.pixel_size));
        ui.separator();
        ui.label(format!(
            "Contrast: {:.1}th percentile",
            state.settings.contrast_percentile
        ));
        ui.separator();
        ui.label(format!("Colormap: {}", state.settings.colormap.label()));
    });

    actions
}

pub fn render_image2d_view(
    ui: &mut egui::Ui,
    view_id: &str,
    state: &mut Image2dViewState,
    dataset: Option<ImageDatasetRef<'_>>,
    coloured_by_plugin: bool,
    empty_message: &str,
    allow_clear: bool,
) -> HostViewUiActions {
    let mut actions = HostViewUiActions::default();

    crate::theme::wrap_row(ui, |ui| {
        ui.menu_button("Export Image", |ui| {
            if ui.button("PNG").clicked() {
                actions.export_image = Some(HostViewImageFormat::Png);
                ui.close();
            }
            if ui.button("TIFF").clicked() {
                actions.export_image = Some(HostViewImageFormat::Tiff);
                ui.close();
            }
        });
        if allow_clear && ui.button("Clear").clicked() {
            actions.clear_requested = true;
        }
        ui.separator();

        let mut settings = state.settings();
        if !coloured_by_plugin {
            ui.label("Contrast");
            ui.add(egui::Slider::new(
                &mut settings.contrast_percentile,
                90.0..=100.0,
            ));
            egui::ComboBox::from_id_salt(format!("{view_id}_image_colormap"))
                .selected_text(settings.colormap.label())
                .show_ui(ui, |ui| {
                    for colormap in Colormap::ALL {
                        ui.selectable_value(&mut settings.colormap, colormap, colormap.label());
                    }
                });
        }
        ui.label("Zoom");
        ui.add(egui::Slider::new(&mut settings.zoom, 0.5..=8.0).logarithmic(true));
        let zoom = settings.zoom;
        settings.zoom = state.settings.zoom;
        state.set_settings(settings);
        state.settings.zoom = zoom;
    });

    ui.separator();

    let Some(dataset) = dataset else {
        empty_state(ui, empty_message);
        return actions;
    };

    if let Some(texture) = &state.texture {
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let size = texture.size_vec2() * state.settings.zoom;
                ui.add(egui::Image::new(texture).fit_to_exact_size(size));
            });
    } else {
        empty_state(ui, empty_message);
    }

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "Image: {} x {} px",
            state.rendered_size[0], state.rendered_size[1]
        ));
        ui.separator();
        match dataset {
            ImageDatasetRef::Scalar(_) => {
                ui.label(format!(
                    "Contrast: {:.1}th percentile",
                    state.settings.contrast_percentile
                ));
                ui.separator();
                ui.label(format!("Colormap: {}", state.settings.colormap.label()));
            }
            ImageDatasetRef::Rgb(dataset) => {
                ui.label(rgb_image_note(dataset.time_span_us));
            }
        }
    });

    actions
}

pub fn render_scatter2d_view(
    ui: &mut egui::Ui,
    schema: &TableSchema,
    dataset: Option<&TableDatasetV1>,
    empty_message: &str,
    options: Scatter2dViewOptions<'_>,
) -> HostViewUiActions {
    let mut actions = HostViewUiActions::default();

    crate::theme::wrap_row(ui, |ui| {
        if ui.button("Export CSV").clicked() {
            actions.export_csv = true;
        }
        if options.allow_clear && ui.button("Clear").clicked() {
            actions.clear_requested = true;
        }
        ui.separator();
        ui.label(format!(
            "Rows: {}",
            dataset.map(TableDatasetV1::row_count).unwrap_or(0)
        ));
        ui.separator();
        ui.label(format!(
            "Axes: {} vs {}",
            options.x_column, options.y_column
        ));
    });
    ui.separator();

    let Some(dataset) = dataset else {
        empty_state(ui, empty_message);
        return actions;
    };

    let points = match scatter_plot_points(dataset, options.x_column, options.y_column) {
        Ok(points) => points,
        Err(err) => {
            ui.colored_label(ui.visuals().error_fg_color, err);
            return actions;
        }
    };

    let plot = scatter_plot_builder(options.view_id, schema, options.x_column, options.y_column);
    plot.show(ui, |plot_ui| {
        plot_ui.points(
            Points::new(
                format!("{} vs {}", options.x_column, options.y_column),
                points,
            )
            .radius(2.0_f32),
        );
    });

    actions
}

/// Measurement cursors on a series plot, kept in egui memory so they work
/// identically in the analysis panel, the dock, and deferred windows.
#[derive(Clone, Copy, Default)]
pub(super) struct SeriesCursors {
    pub(super) a: Option<f64>,
    pub(super) b: Option<f64>,
}

/// Statistics of the series points inside the visible x-range: mean of the
/// primary (first) line plus min/max across all lines. Computed from the
/// published points, so envelope lines make min/max exact even when the
/// primary trace is bucket-averaged.
pub(super) fn series_visible_stats(
    dataset: &Series1dV1,
    x_min: f64,
    x_max: f64,
) -> Option<(f64, f64, f64, usize)> {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut primary_sum = 0.0;
    let mut primary_n = 0_usize;
    for (index, line) in dataset.lines.iter().enumerate() {
        for point in &line.points {
            if point.x < x_min || point.x > x_max {
                continue;
            }
            min = min.min(point.y);
            max = max.max(point.y);
            if index == 0 {
                primary_sum += point.y;
                primary_n += 1;
            }
        }
    }
    (primary_n > 0).then(|| (primary_sum / primary_n as f64, min, max, primary_n))
}

/// y-value of the primary line at the point nearest to `x`.
pub(super) fn primary_y_near(dataset: &Series1dV1, x: f64) -> Option<f64> {
    dataset
        .lines
        .first()?
        .points
        .iter()
        .min_by(|a, b| {
            (a.x - x)
                .abs()
                .partial_cmp(&(b.x - x).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|point| point.y)
}

pub(super) fn format_si(value: f64) -> String {
    let magnitude = value.abs();
    if magnitude == 0.0 || (0.01..10_000.0).contains(&magnitude) {
        format!("{value:.4}")
    } else {
        format!("{value:.3e}")
    }
}

pub fn render_line_series_view(
    ui: &mut egui::Ui,
    view_id: &str,
    dataset: Option<&Series1dV1>,
    empty_message: &str,
) {
    let Some(dataset) = dataset else {
        empty_state(ui, empty_message);
        return;
    };
    if dataset.is_empty() {
        empty_state(ui, empty_message);
        return;
    }

    let cursor_id = egui::Id::new(("series_cursors", view_id));
    let mut cursors: SeriesCursors = ui
        .ctx()
        .data_mut(|data| data.get_temp(cursor_id))
        .unwrap_or_default();

    // Y-axis mode is remembered per view. Default anchors the range to zero, so
    // a nearly-constant signal reads as flat instead of egui auto-fitting to its
    // noise; the operator can opt into local (current-window) auto-scaling.
    let y_from_zero_id = egui::Id::new(("series_y_from_zero", view_id));
    let mut y_from_zero: bool = ui
        .ctx()
        .data_mut(|data| data.get_temp(y_from_zero_id))
        .unwrap_or(true);
    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut y_from_zero, "Y from 0")
            .on_hover_text(
                "Anchor the y-axis to zero so a constant signal looks flat. Uncheck for local \
                 auto-scaling to the current view's min/max.",
            )
            .changed()
        {
            ui.ctx()
                .data_mut(|data| data.insert_temp(y_from_zero_id, y_from_zero));
        }
    });

    let mut plot = Plot::new(format!("{view_id}_series"))
        .legend(Legend::default())
        .height(280.0)
        .x_axis_label(&dataset.x_label)
        .y_axis_label(&dataset.y_label)
        .coordinates_formatter(Corner::LeftBottom, CoordinatesFormatter::default());
    if y_from_zero {
        plot = plot.include_y(0.0);
    }
    let inner = plot.show(ui, |plot_ui| {
        for (index, series) in dataset.lines.iter().enumerate() {
            if series.points.is_empty() {
                continue;
            }
            let points =
                PlotPoints::from_iter(series.points.iter().map(|point| [point.x, point.y]));
            let name = if series.name.trim().is_empty() {
                format!("Series {}", index + 1)
            } else {
                series.name.clone()
            };
            plot_ui.line(Line::new(name, points));
        }
        if let Some(a) = cursors.a {
            plot_ui.vline(VLine::new("A", a));
        }
        if let Some(b) = cursors.b {
            plot_ui.vline(VLine::new("B", b));
        }
        if plot_ui.response().clicked() {
            if let Some(coord) = plot_ui.pointer_coordinate() {
                let shift = plot_ui.ctx().input(|input| input.modifiers.shift);
                if shift {
                    cursors.b = Some(coord.x);
                } else {
                    cursors.a = Some(coord.x);
                }
            }
        }
        plot_ui.plot_bounds()
    });
    let bounds = inner.inner;
    ui.ctx()
        .data_mut(|data| data.insert_temp(cursor_id, cursors));

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if let Some((mean, min, max, points)) =
            series_visible_stats(dataset, bounds.min()[0], bounds.max()[0])
        {
            ui.label(format!(
                "visible: mean {}  min {}  max {}  span {}  ({points} pts)",
                format_si(mean),
                format_si(min),
                format_si(max),
                format_si(max - min),
            ))
            .on_hover_text(
                "Statistics over the points inside the current x-range: mean of the \
                 primary line, min/max across all lines (envelope lines included).",
            );
            ui.separator();
        }
        match (cursors.a, cursors.b) {
            (Some(a), Some(b)) => {
                let dx = (b - a).abs();
                let dy = match (primary_y_near(dataset, a), primary_y_near(dataset, b)) {
                    (Some(ya), Some(yb)) => Some(yb - ya),
                    _ => None,
                };
                let mut readout = format!(
                    "A {}  B {}  Δx {}",
                    format_si(a),
                    format_si(b),
                    format_si(dx)
                );
                if dx > 0.0 {
                    // Only claim a frequency unit when the x-axis is seconds.
                    let unit = if dataset.x_label.contains("[s]") {
                        " Hz"
                    } else {
                        ""
                    };
                    readout.push_str(&format!("  1/Δx {}{unit}", format_si(1.0 / dx)));
                }
                if let Some(dy) = dy {
                    readout.push_str(&format!("  Δy {}", format_si(dy)));
                }
                ui.label(readout);
            }
            (Some(a), None) => {
                ui.label(format!("A {}  (shift-click sets B)", format_si(a)));
            }
            _ => {
                ui.weak("click: cursor A · shift-click: cursor B")
                    .on_hover_text(
                        "Two x-cursors with Δx, 1/Δx (inverse span), and Δy on the primary line.",
                    );
            }
        }
        if (cursors.a.is_some() || cursors.b.is_some()) && ui.small_button("Clear").clicked() {
            ui.ctx()
                .data_mut(|data| data.insert_temp(cursor_id, SeriesCursors::default()));
        }
        ui.separator();
        ui.label(format!("Lines: {}", dataset.lines.len()));
        ui.separator();
        ui.label(format!("Points: {}", dataset.total_points()));
    });
}

pub fn export_image_to_path(path: &Path, image: &ColorImage) -> Result<(), String> {
    let width = image.size[0] as u32;
    let height = image.size[1] as u32;
    let mut rgba = Vec::with_capacity(image.pixels.len() * 4);
    for pixel in &image.pixels {
        rgba.extend_from_slice(&pixel.to_array());
    }
    let rgba = RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| "failed to build RGBA export image".to_owned())?;

    let format = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => ImageFormat::Png,
        Some("tif") | Some("tiff") => ImageFormat::Tiff,
        _ => return Err("image export path must end in .png, .tif, or .tiff".into()),
    };

    rgba.save_with_format(path, format)
        .map_err(|err| format!("saving {} failed: {err}", path.display()))
}

pub(super) struct RenderedDensityImage {
    pub(super) image: ColorImage,
    pub(super) size: [usize; 2],
}

/// What the reader needs to know about a picture the plugin coloured itself.
pub fn rgb_image_note(time_span_us: Option<[u64; 2]>) -> String {
    match time_span_us {
        Some([start, end]) => format!(
            "Colours from the plugin, {:.3} ms of events up to {:.6} s",
            end.saturating_sub(start) as f64 / 1e3,
            end as f64 / 1e6
        ),
        None => "Colours from the plugin".into(),
    }
}

pub(super) fn render_image2d_dataset(
    dataset: &Image2dV1,
    contrast_percentile: f32,
    colormap: Colormap,
) -> Result<ColorImage, String> {
    dataset.validate()?;

    let min_value = dataset
        .pixels
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .reduce(f32::min)
        .unwrap_or(0.0);
    let max_value = percentile_finite(&dataset.pixels, contrast_percentile).max(min_value + 1e-6);
    let scale = (max_value - min_value).max(1e-6);
    let pixels = dataset
        .pixels
        .iter()
        .map(|value| {
            let normalized = if value.is_finite() {
                ((value - min_value) / scale).clamp(0.0, 1.0)
            } else {
                0.0
            };
            colormap.lookup(normalized)
        })
        .collect();
    Ok(ColorImage::new(dataset.size(), pixels))
}

pub(super) fn render_density_image(
    schema: &TableSchema,
    dataset: &TableDatasetV1,
    x_column: &str,
    y_column: &str,
    pixel_size: f64,
    contrast_percentile: f32,
    colormap: Colormap,
) -> Result<RenderedDensityImage, String> {
    let x_values = dataset
        .column(x_column)
        .ok_or_else(|| format!("dataset is missing x column {x_column}"))?;
    let y_values = dataset
        .column(y_column)
        .ok_or_else(|| format!("dataset is missing y column {y_column}"))?;

    let coordinate_space = schema
        .coordinate_space_2d
        .as_ref()
        .filter(|space| space.x_column == x_column && space.y_column == y_column);

    let (x_min, x_max, y_min, y_max) = if let Some(space) = coordinate_space {
        (space.x_min, space.x_max, space.y_min, space.y_max)
    } else {
        let x_bounds = numeric_column_bounds(x_values, x_column)?;
        let y_bounds = numeric_column_bounds(y_values, y_column)?;
        match (x_bounds, y_bounds) {
            (Some((x_lo, x_hi)), Some((y_lo, y_hi))) => (x_lo, x_hi, y_lo, y_hi),
            _ => (0.0, pixel_size, 0.0, pixel_size),
        }
    };

    const MAX_IMAGE_DIMENSION: usize = 8192;
    let width =
        (((x_max - x_min).max(0.0) / pixel_size).ceil() as usize).clamp(1, MAX_IMAGE_DIMENSION);
    let height =
        (((y_max - y_min).max(0.0) / pixel_size).ceil() as usize).clamp(1, MAX_IMAGE_DIMENSION);
    let mut bins = vec![0u32; width * height];

    for row in 0..dataset.row_count() {
        let Some(x) = x_values.values.numeric_value(row) else {
            return Err(format!("column {x_column} is not numeric"));
        };
        let Some(y) = y_values.values.numeric_value(row) else {
            return Err(format!("column {y_column} is not numeric"));
        };
        let x = ((x - x_min) / pixel_size).floor() as isize;
        let y = ((y - y_min) / pixel_size).floor() as isize;
        if x < 0 || y < 0 {
            continue;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= width || y >= height {
            continue;
        }
        bins[y * width + x] = bins[y * width + x].saturating_add(1);
    }

    let max_value = percentile_nonzero(&bins, contrast_percentile).max(1.0);
    let pixels: Vec<Color32> = bins
        .iter()
        .map(|&count| {
            let normalized = ((count as f32 / max_value).clamp(0.0, 1.0)).sqrt();
            colormap.lookup(normalized)
        })
        .collect();

    Ok(RenderedDensityImage {
        image: ColorImage::new([width, height], pixels),
        size: [width, height],
    })
}

pub(super) fn numeric_column_bounds(
    column: &augur_plugin_api::TableColumnData,
    column_id: &str,
) -> Result<Option<(f64, f64)>, String> {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut found = false;
    for index in 0..column.len() {
        let Some(value) = column.values.numeric_value(index) else {
            return Err(format!("column {column_id} is not numeric"));
        };
        if value < min {
            min = value;
        }
        if value > max {
            max = value;
        }
        found = true;
    }
    if found {
        Ok(Some((min, max)))
    } else {
        Ok(None)
    }
}

pub(super) fn percentile_nonzero(values: &[u32], percentile: f32) -> f32 {
    let mut values: Vec<u32> = values.iter().copied().filter(|value| *value > 0).collect();
    if values.is_empty() {
        return 1.0;
    }
    values.sort_unstable();
    let last = values.len().saturating_sub(1);
    let index = ((last as f32) * percentile.clamp(0.0, 100.0) / 100.0).round() as usize;
    values[index.min(last)] as f32
}

pub(super) fn percentile_finite(values: &[f32], percentile: f32) -> f32 {
    let mut values: Vec<f32> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    if values.is_empty() {
        return 1.0;
    }
    values.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let last = values.len().saturating_sub(1);
    let index = ((last as f32) * percentile.clamp(0.0, 100.0) / 100.0).round() as usize;
    values[index.min(last)]
}

pub(super) fn scatter_plot_builder<'a>(
    view_id: &'a str,
    schema: &'a TableSchema,
    x_column: &'a str,
    y_column: &'a str,
) -> Plot<'a> {
    let plot = Plot::new(format!("{view_id}_scatter"))
        .legend(Legend::default())
        .height(280.0)
        .x_axis_label(x_column)
        .y_axis_label(y_column);
    if schema
        .coordinate_space_2d
        .as_ref()
        .is_some_and(|space| space.x_column == x_column && space.y_column == y_column)
    {
        plot.data_aspect(1.0)
    } else {
        plot
    }
}

pub(super) fn scatter_plot_points<'a>(
    dataset: &'a TableDatasetV1,
    x_column: &'a str,
    y_column: &'a str,
) -> Result<PlotPoints<'a>, String> {
    let x_values = dataset
        .column(x_column)
        .ok_or_else(|| format!("dataset is missing x column {x_column}"))?;
    let y_values = dataset
        .column(y_column)
        .ok_or_else(|| format!("dataset is missing y column {y_column}"))?;
    let mut points = Vec::with_capacity(dataset.row_count());
    for row in 0..dataset.row_count() {
        let Some(x) = x_values.values.numeric_value(row) else {
            return Err(format!("column {x_column} is not numeric"));
        };
        let Some(y) = y_values.values.numeric_value(row) else {
            return Err(format!("column {y_column} is not numeric"));
        };
        points.push([x, y]);
    }
    Ok(PlotPoints::new(points))
}
