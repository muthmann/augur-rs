mod plots;
mod registry;
mod table;
#[cfg(test)]
mod tests;
mod windows;

pub use augur_runtime::HostDatasetSnapshot;

pub use plots::{
    export_image_to_path, render_density2d_view, render_image2d_view, render_line_series_view,
    render_scatter2d_view, rgb_image_note, Density2dRenderSettings, Density2dViewState,
    HostViewImageFormat, Image2dRenderSettings, Image2dViewState, ImageDatasetRef,
    Scatter2dViewOptions,
};
pub use registry::{
    reset_provider_for_dataset, resolve_host_view_registry, HostRegistryContribution,
    HostViewProviderKey, ResolvedHostAction, ResolvedHostDataset, ResolvedHostView,
    ResolvedHostViewRegistry,
};
pub use table::{
    export_table_csv_to_path, format_cell_value, render_linked_table_view, render_summary_card,
    LinkedTableViewOptions, LinkedTableViewOutput, SummaryCardOptions, SummaryCardOutput,
    TableCellFormatOptions,
};
pub use windows::{
    freeze_toggle_button, render_density_window_viewport, render_image_window_viewport,
    render_scatter_window_viewport, render_series_window_viewport, render_table_window_viewport,
    DensityWindowViewportData, HostWindowFrameData, ImageWindowViewportData,
    ScatterWindowViewportData, SeriesWindowViewportData, TableWindowViewportData,
};

/// Placeholder for a view that has no data yet.
///
/// A bare `ui.label` strands the message in the top-left corner of what is
/// often a very tall empty dock. Centring it in the space the data would have
/// occupied reads as "nothing here yet" instead of "stray caption".
pub fn empty_state(ui: &mut egui::Ui, message: &str) {
    let palette = crate::theme::palette_for_visuals(ui.visuals());
    let height = ui.available_height().clamp(48.0, 160.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::centered_and_justified(egui::Direction::TopDown),
        |ui| {
            ui.label(egui::RichText::new(message).size(12.0).color(palette.fg_3));
        },
    );
}

#[derive(Default)]
pub enum HostViewRenderState {
    #[default]
    None,
    Density2d(Density2dViewState),
    Image2d(Image2dViewState),
}

impl HostViewRenderState {
    pub fn density_state(&mut self) -> &mut Density2dViewState {
        if !matches!(self, Self::Density2d(_)) {
            *self = Self::Density2d(Density2dViewState {
                dirty: true,
                ..Default::default()
            });
        }

        match self {
            Self::Density2d(state) => state,
            Self::None => unreachable!(),
            Self::Image2d(_) => unreachable!(),
        }
    }

    pub fn image_state(&mut self) -> &mut Image2dViewState {
        if !matches!(self, Self::Image2d(_)) {
            *self = Self::Image2d(Image2dViewState {
                dirty: true,
                ..Default::default()
            });
        }

        match self {
            Self::Image2d(state) => state,
            Self::None | Self::Density2d(_) => unreachable!(),
        }
    }

    pub fn mark_dirty(&mut self) {
        match self {
            Self::Density2d(state) => state.mark_dirty(),
            Self::Image2d(state) => state.mark_dirty(),
            Self::None => {}
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HostViewUiActions {
    pub export_csv: bool,
    pub export_image: Option<HostViewImageFormat>,
    pub clear_requested: bool,
}
