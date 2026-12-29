use std::sync::{Arc, Mutex};

use augur_plugin_api::{Series1dV1, TableDatasetV1, TableSchema};
use egui::{ColorImage, TextureHandle};

use crate::{
    colormap::Colormap,
    investigation::{InvestigationTableViewState, StableRowKey, TablePageSize},
};

use super::{
    empty_state, render_line_series_view, render_linked_table_view, render_scatter2d_view,
    Density2dRenderSettings, HostViewImageFormat, Image2dRenderSettings, LinkedTableViewOptions,
    Scatter2dViewOptions, TableCellFormatOptions,
};

#[derive(Clone, Default)]
pub struct TableWindowViewportData {
    pub dataset_id: String,
    pub generation: u64,
    pub schema: Arc<TableSchema>,
    pub dataset: Option<Arc<TableDatasetV1>>,
    pub filtered_rows: Arc<Vec<usize>>,
    pub table_state: InvestigationTableViewState,
    pub selected_row: Option<StableRowKey>,
    pub hovered_row: Option<StableRowKey>,
    pub empty_message: String,
    pub error_message: Option<String>,
    pub close_requested: bool,
    pub export_csv_requested: bool,
    pub selected_row_requested: Option<StableRowKey>,
    pub sort_column_requested: Option<String>,
    pub page_size_requested: Option<TablePageSize>,
    pub page_index_requested: Option<usize>,
    pub replay_origin_us: Option<u64>,
    pub frozen: bool,
    pub freeze_toggle_requested: bool,
}

#[derive(Clone, Default)]
pub struct DensityWindowViewportData {
    pub texture: Option<TextureHandle>,
    pub total_rows: usize,
    pub rendered_width: usize,
    pub rendered_height: usize,
    pub settings: Density2dRenderSettings,
    pub empty_message: String,
    pub error_message: Option<String>,
    pub close_requested: bool,
    pub export_csv_requested: bool,
    pub export_image_requested: Option<HostViewImageFormat>,
    pub clear_requested: bool,
    pub frozen: bool,
    pub freeze_toggle_requested: bool,
}

#[derive(Clone, Default)]
pub struct ImageWindowViewportData {
    pub texture: Option<TextureHandle>,
    pub rendered_width: usize,
    pub rendered_height: usize,
    /// Set for a picture the plugin coloured itself: replaces the contrast and
    /// colour map controls, which would do nothing.
    pub rgb_note: Option<String>,
    pub settings: Image2dRenderSettings,
    pub empty_message: String,
    pub error_message: Option<String>,
    pub close_requested: bool,
    pub export_image_requested: Option<HostViewImageFormat>,
    pub clear_requested: bool,
    pub frozen: bool,
    pub freeze_toggle_requested: bool,
}

#[derive(Clone, Default)]
pub struct ScatterWindowViewportData {
    pub schema: TableSchema,
    pub dataset: Option<Arc<TableDatasetV1>>,
    pub x_column: String,
    pub y_column: String,
    pub empty_message: String,
    pub error_message: Option<String>,
    pub close_requested: bool,
    pub export_csv_requested: bool,
    pub clear_requested: bool,
    pub frozen: bool,
    pub freeze_toggle_requested: bool,
}

#[derive(Clone, Default)]
pub struct SeriesWindowViewportData {
    pub dataset: Option<Arc<Series1dV1>>,
    pub empty_message: String,
    pub error_message: Option<String>,
    pub close_requested: bool,
    pub frozen: bool,
    pub freeze_toggle_requested: bool,
    pub export_png_requested: bool,
    /// Screenshot captured by the viewport in response to a PNG export
    /// request; the app takes it and writes the file.
    pub screenshot: Option<Arc<ColorImage>>,
}

/// Frame payload shared between the app and one popped-out host-view window.
///
/// A deferred viewport runs its UI *after* the parent frame that registered it,
/// so a request raised inside the window (close, export, freeze, sort, …) lands
/// in the shared cell once the parent has already published the next frame. The
/// app therefore keeps one long-lived cell per view and republishes into it;
/// `carry_pending_requests_from` moves requests that have not been consumed yet
/// onto the incoming payload so they survive the swap.
pub trait HostWindowFrameData {
    /// Copy not-yet-consumed requests from the payload being replaced.
    fn carry_pending_requests_from(&mut self, previous: &Self);

    /// True while at least one request is waiting for the app to consume it.
    fn has_pending_requests(&self) -> bool;

    /// Ask the app to close this window (raised when the OS close button or
    /// the embedded window's ✕ is used).
    fn request_close(&mut self);
}

impl HostWindowFrameData for TableWindowViewportData {
    fn carry_pending_requests_from(&mut self, previous: &Self) {
        self.close_requested |= previous.close_requested;
        self.export_csv_requested |= previous.export_csv_requested;
        self.freeze_toggle_requested |= previous.freeze_toggle_requested;
        self.selected_row_requested = previous.selected_row_requested.clone();
        self.sort_column_requested = previous.sort_column_requested.clone();
        self.page_size_requested = previous.page_size_requested;
        self.page_index_requested = previous.page_index_requested;
    }

    fn has_pending_requests(&self) -> bool {
        self.close_requested
            || self.export_csv_requested
            || self.freeze_toggle_requested
            || self.selected_row_requested.is_some()
            || self.sort_column_requested.is_some()
            || self.page_size_requested.is_some()
            || self.page_index_requested.is_some()
    }

    fn request_close(&mut self) {
        self.close_requested = true;
    }
}

impl HostWindowFrameData for DensityWindowViewportData {
    fn carry_pending_requests_from(&mut self, previous: &Self) {
        self.close_requested |= previous.close_requested;
        self.export_csv_requested |= previous.export_csv_requested;
        self.clear_requested |= previous.clear_requested;
        self.freeze_toggle_requested |= previous.freeze_toggle_requested;
        self.export_image_requested = previous.export_image_requested;
        // Render settings are owned by the window, not by the app frame.
        self.settings = previous.settings;
    }

    fn has_pending_requests(&self) -> bool {
        self.close_requested
            || self.export_csv_requested
            || self.clear_requested
            || self.freeze_toggle_requested
            || self.export_image_requested.is_some()
    }

    fn request_close(&mut self) {
        self.close_requested = true;
    }
}

impl HostWindowFrameData for ImageWindowViewportData {
    fn carry_pending_requests_from(&mut self, previous: &Self) {
        self.close_requested |= previous.close_requested;
        self.clear_requested |= previous.clear_requested;
        self.freeze_toggle_requested |= previous.freeze_toggle_requested;
        self.export_image_requested = previous.export_image_requested;
        self.settings = previous.settings;
    }

    fn has_pending_requests(&self) -> bool {
        self.close_requested
            || self.clear_requested
            || self.freeze_toggle_requested
            || self.export_image_requested.is_some()
    }

    fn request_close(&mut self) {
        self.close_requested = true;
    }
}

impl HostWindowFrameData for ScatterWindowViewportData {
    fn carry_pending_requests_from(&mut self, previous: &Self) {
        self.close_requested |= previous.close_requested;
        self.export_csv_requested |= previous.export_csv_requested;
        self.clear_requested |= previous.clear_requested;
        self.freeze_toggle_requested |= previous.freeze_toggle_requested;
    }

    fn has_pending_requests(&self) -> bool {
        self.close_requested
            || self.export_csv_requested
            || self.clear_requested
            || self.freeze_toggle_requested
    }

    fn request_close(&mut self) {
        self.close_requested = true;
    }
}

impl HostWindowFrameData for SeriesWindowViewportData {
    fn carry_pending_requests_from(&mut self, previous: &Self) {
        self.close_requested |= previous.close_requested;
        self.freeze_toggle_requested |= previous.freeze_toggle_requested;
        self.export_png_requested |= previous.export_png_requested;
        self.screenshot = previous.screenshot.clone();
    }

    fn has_pending_requests(&self) -> bool {
        self.close_requested
            || self.freeze_toggle_requested
            || self.export_png_requested
            || self.screenshot.is_some()
    }

    fn request_close(&mut self) {
        self.close_requested = true;
    }
}

/// Freeze/resume toggle shown in every host-view window. Returns true when
/// the user toggled it this frame. While frozen the host pins the dataset
/// snapshot for inspection/export; plugin acquisition keeps running.
pub fn freeze_toggle_button(ui: &mut egui::Ui, frozen: bool) -> bool {
    ui.selectable_label(frozen, if frozen { "❄ Frozen" } else { "❄ Freeze" })
        .on_hover_text(
            "Pause display updates to inspect or export this exact snapshot. \
             Acquisition continues in the background; resume jumps to now.",
        )
        .clicked()
}

pub fn render_table_window_viewport(
    ui: &mut egui::Ui,
    shared: &Arc<Mutex<TableWindowViewportData>>,
) {
    {
        let mut data = shared.lock().expect("table viewport mutex poisoned");
        let frozen = data.frozen;
        ui.horizontal(|ui| {
            if freeze_toggle_button(ui, frozen) {
                data.freeze_toggle_requested = true;
            }
        });
    }
    let (
        dataset_id,
        generation,
        schema,
        dataset,
        filtered_rows,
        table_state,
        selected_row,
        hovered_row,
        empty_message,
        error_message,
        replay_origin_us,
    ) = {
        let data = shared.lock().expect("table viewport mutex poisoned");
        (
            data.dataset_id.clone(),
            data.generation,
            Arc::clone(&data.schema),
            data.dataset.clone(),
            Arc::clone(&data.filtered_rows),
            data.table_state.clone(),
            data.selected_row.clone(),
            data.hovered_row.clone(),
            data.empty_message.clone(),
            data.error_message.clone(),
            data.replay_origin_us,
        )
    };

    if let Some(error) = error_message {
        ui.colored_label(ui.visuals().error_fg_color, error);
        return;
    }

    let output = render_linked_table_view(
        ui,
        &schema,
        dataset.as_deref(),
        &table_state,
        &empty_message,
        LinkedTableViewOptions {
            dataset_id: &dataset_id,
            generation,
            rows: &filtered_rows,
            selected_row: selected_row.as_ref(),
            hovered_row: hovered_row.as_ref(),
            allow_export: true,
            allow_clear: false,
            format: TableCellFormatOptions { replay_origin_us },
        },
    );
    if output.actions.export_csv {
        let mut data = shared.lock().expect("table viewport mutex poisoned");
        data.export_csv_requested = true;
    }
    if output.selected_row.is_some()
        || output.sort_column.is_some()
        || output.page_size.is_some()
        || output.page_index.is_some()
    {
        let mut data = shared.lock().expect("table viewport mutex poisoned");
        if let Some(selected_row) = output.selected_row {
            data.selected_row_requested = Some(selected_row);
        }
        if let Some(sort_column) = output.sort_column {
            data.sort_column_requested = Some(sort_column);
        }
        if let Some(page_size) = output.page_size {
            data.page_size_requested = Some(page_size);
        }
        if let Some(page_index) = output.page_index {
            data.page_index_requested = Some(page_index);
        }
    }
}

pub fn render_density_window_viewport(
    ui: &mut egui::Ui,
    view_id: &str,
    shared: &Arc<Mutex<DensityWindowViewportData>>,
) {
    let (
        texture,
        total_rows,
        rendered_width,
        rendered_height,
        settings,
        empty_message,
        error_message,
    ) = {
        let mut data = shared.lock().expect("density viewport mutex poisoned");

        crate::theme::wrap_row(ui, |ui| {
            if freeze_toggle_button(ui, data.frozen) {
                data.freeze_toggle_requested = true;
            }
            if ui.button("Export CSV").clicked() {
                data.export_csv_requested = true;
            }
            ui.menu_button("Export Image", |ui| {
                if ui.button("PNG").clicked() {
                    data.export_image_requested = Some(HostViewImageFormat::Png);
                    ui.close();
                }
                if ui.button("TIFF").clicked() {
                    data.export_image_requested = Some(HostViewImageFormat::Tiff);
                    ui.close();
                }
            });
            if ui.button("Clear").clicked() {
                data.clear_requested = true;
            }
            ui.separator();
            ui.label("Bin size");
            ui.add(
                egui::Slider::new(&mut data.settings.pixel_size, 0.5..=1000.0).logarithmic(true),
            );
            ui.label("Contrast");
            ui.add(egui::Slider::new(
                &mut data.settings.contrast_percentile,
                90.0..=100.0,
            ));
            egui::ComboBox::from_id_salt(format!("{view_id}_viewport_colormap"))
                .selected_text(data.settings.colormap.label())
                .show_ui(ui, |ui| {
                    for colormap in Colormap::ALL {
                        ui.selectable_value(
                            &mut data.settings.colormap,
                            colormap,
                            colormap.label(),
                        );
                    }
                });
            ui.label("Zoom");
            ui.add(egui::Slider::new(&mut data.settings.zoom, 0.5..=8.0).logarithmic(true));
        });

        (
            data.texture.clone(),
            data.total_rows,
            data.rendered_width,
            data.rendered_height,
            data.settings,
            data.empty_message.clone(),
            data.error_message.clone(),
        )
    };

    ui.separator();

    if let Some(error) = error_message {
        ui.colored_label(ui.visuals().error_fg_color, error);
        return;
    }

    if let Some(texture) = texture {
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let size = texture.size_vec2() * settings.zoom;
                ui.add(egui::Image::new(&texture).fit_to_exact_size(size));
            });
    } else {
        ui.centered_and_justified(|ui| {
            empty_state(ui, &empty_message);
        });
    }

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Rows: {total_rows}"));
        ui.separator();
        ui.label(format!("Image: {rendered_width} x {rendered_height} px"));
        ui.separator();
        ui.label(format!("Bin size: {:.1}", settings.pixel_size));
        ui.separator();
        ui.label(format!(
            "Contrast: {:.1}th percentile",
            settings.contrast_percentile
        ));
        ui.separator();
        ui.label(format!("Colormap: {}", settings.colormap.label()));
    });
}

pub fn render_image_window_viewport(
    ui: &mut egui::Ui,
    view_id: &str,
    shared: &Arc<Mutex<ImageWindowViewportData>>,
) {
    let (
        texture,
        rendered_width,
        rendered_height,
        rgb_note,
        settings,
        empty_message,
        error_message,
    ) = {
        let mut data = shared.lock().expect("image viewport mutex poisoned");

        crate::theme::wrap_row(ui, |ui| {
            if freeze_toggle_button(ui, data.frozen) {
                data.freeze_toggle_requested = true;
            }
            ui.menu_button("Export Image", |ui| {
                if ui.button("PNG").clicked() {
                    data.export_image_requested = Some(HostViewImageFormat::Png);
                    ui.close();
                }
                if ui.button("TIFF").clicked() {
                    data.export_image_requested = Some(HostViewImageFormat::Tiff);
                    ui.close();
                }
            });
            if ui.button("Clear").clicked() {
                data.clear_requested = true;
            }
            ui.separator();
            if data.rgb_note.is_none() {
                ui.label("Contrast");
                ui.add(egui::Slider::new(
                    &mut data.settings.contrast_percentile,
                    90.0..=100.0,
                ));
                egui::ComboBox::from_id_salt(format!("{view_id}_image_viewport_colormap"))
                    .selected_text(data.settings.colormap.label())
                    .show_ui(ui, |ui| {
                        for colormap in Colormap::ALL {
                            ui.selectable_value(
                                &mut data.settings.colormap,
                                colormap,
                                colormap.label(),
                            );
                        }
                    });
            }
            ui.label("Zoom");
            ui.add(egui::Slider::new(&mut data.settings.zoom, 0.5..=8.0).logarithmic(true));
        });

        (
            data.texture.clone(),
            data.rendered_width,
            data.rendered_height,
            data.rgb_note.clone(),
            data.settings,
            data.empty_message.clone(),
            data.error_message.clone(),
        )
    };

    ui.separator();

    if let Some(error) = error_message {
        ui.colored_label(ui.visuals().error_fg_color, error);
        return;
    }

    if let Some(texture) = texture {
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let size = texture.size_vec2() * settings.zoom;
                ui.add(egui::Image::new(&texture).fit_to_exact_size(size));
            });
    } else {
        ui.centered_and_justified(|ui| {
            empty_state(ui, &empty_message);
        });
    }

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Image: {rendered_width} x {rendered_height} px"));
        ui.separator();
        if let Some(note) = rgb_note {
            ui.label(note);
            return;
        }
        ui.label(format!(
            "Contrast: {:.1}th percentile",
            settings.contrast_percentile
        ));
        ui.separator();
        ui.label(format!("Colormap: {}", settings.colormap.label()));
    });
}

pub fn render_scatter_window_viewport(
    ui: &mut egui::Ui,
    view_id: &str,
    shared: &Arc<Mutex<ScatterWindowViewportData>>,
) {
    let (schema, dataset, x_column, y_column, empty_message, error_message) = {
        let mut data = shared.lock().expect("scatter viewport mutex poisoned");
        let frozen = data.frozen;
        ui.horizontal(|ui| {
            if freeze_toggle_button(ui, frozen) {
                data.freeze_toggle_requested = true;
            }
        });
        (
            data.schema.clone(),
            data.dataset.clone(),
            data.x_column.clone(),
            data.y_column.clone(),
            data.empty_message.clone(),
            data.error_message.clone(),
        )
    };

    if let Some(error) = error_message {
        ui.colored_label(ui.visuals().error_fg_color, error);
        return;
    }

    let actions = render_scatter2d_view(
        ui,
        &schema,
        dataset.as_deref(),
        &empty_message,
        Scatter2dViewOptions {
            view_id,
            x_column: &x_column,
            y_column: &y_column,
            allow_clear: true,
        },
    );
    let mut data = shared.lock().expect("scatter viewport mutex poisoned");
    data.export_csv_requested |= actions.export_csv;
    data.clear_requested |= actions.clear_requested;
}

pub fn render_series_window_viewport(
    ui: &mut egui::Ui,
    view_id: &str,
    shared: &Arc<Mutex<SeriesWindowViewportData>>,
) {
    let (dataset, empty_message, error_message) = {
        let mut data = shared.lock().expect("series viewport mutex poisoned");
        let frozen = data.frozen;
        ui.horizontal(|ui| {
            if freeze_toggle_button(ui, frozen) {
                data.freeze_toggle_requested = true;
            }
            if ui
                .button("Save PNG")
                .on_hover_text("Save this window as a PNG image")
                .clicked()
            {
                data.export_png_requested = true;
            }
        });
        (
            data.dataset.clone(),
            data.empty_message.clone(),
            data.error_message.clone(),
        )
    };

    if let Some(error) = error_message {
        ui.colored_label(ui.visuals().error_fg_color, error);
        return;
    }

    render_line_series_view(ui, view_id, dataset.as_deref(), &empty_message);
}
