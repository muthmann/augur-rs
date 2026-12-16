use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

use augur_plugin_api::{
    TableColumnDisplayFormat, TableColumnDisplayMetadata, TableColumnValues, TableDatasetV1,
    TableSchema,
};

use crate::investigation::{
    row_index_for_key, row_key_for_row, InvestigationSortDirection, InvestigationTableViewState,
    StableRowKey, TablePageSize,
};

use super::{empty_state, HostViewUiActions};

#[derive(Debug, Clone, Copy, Default)]
pub struct TableCellFormatOptions {
    /// Replay-origin timestamp (µs) used to render relative `mm:ss.uuu`.
    /// When `None`, `TimestampMicros` falls back to absolute µs.
    pub replay_origin_us: Option<u64>,
}

/// Render a cell value according to its display metadata. Raw values are used
/// when no metadata is present; formatting never leaks into CSV exports.
pub fn format_cell_value(
    values: &TableColumnValues,
    index: usize,
    display: Option<&TableColumnDisplayMetadata>,
    options: TableCellFormatOptions,
) -> String {
    let raw = values.display_value(index).unwrap_or_else(|| "-".into());
    let Some(meta) = display else { return raw };
    let Some(format) = meta.format.as_ref() else {
        return raw;
    };
    match format {
        TableColumnDisplayFormat::TimestampMicros => {
            format_timestamp_micros(values_as_u64(values, index), options.replay_origin_us)
                .unwrap_or(raw)
        }
        TableColumnDisplayFormat::FixedPrecision { digits } => match values {
            TableColumnValues::F64(v) => v
                .get(index)
                .map(|value| format!("{:.*}", *digits as usize, value))
                .unwrap_or(raw),
            _ => raw,
        },
        TableColumnDisplayFormat::Identifier | TableColumnDisplayFormat::Category => raw,
    }
}

pub(super) fn values_as_u64(values: &TableColumnValues, index: usize) -> Option<u64> {
    match values {
        TableColumnValues::U64(v) => v.get(index).copied(),
        TableColumnValues::I64(v) => v.get(index).copied().map(|value| value as u64),
        _ => None,
    }
}

pub(super) fn format_timestamp_micros(
    value_us: Option<u64>,
    replay_origin_us: Option<u64>,
) -> Option<String> {
    let value = value_us?;
    let relative = match replay_origin_us {
        Some(origin) => value.saturating_sub(origin),
        None => return Some(format!("{value} µs")),
    };
    let total_millis = relative / 1_000;
    let seconds = total_millis / 1_000;
    let minutes = seconds / 60;
    let secs = seconds % 60;
    let millis = (total_millis % 1_000) as u32;
    Some(format!("{minutes:02}:{secs:02}.{millis:03}"))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SummaryCardOptions<'a> {
    pub dataset_id: &'a str,
    pub generation: u64,
    pub selected_row: Option<&'a StableRowKey>,
    pub format: TableCellFormatOptions,
    pub allow_export: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryCardOutput {
    pub actions: HostViewUiActions,
    pub open_full_table: bool,
}

/// Render a summary card: row count, selected-row detail (formatted via
/// `TableColumnDisplayMetadata`, respecting `hide_in_compact` and `headline`),
/// and action buttons. Replaces the old 10-row free-text preview.
pub fn render_summary_card(
    ui: &mut egui::Ui,
    schema: &TableSchema,
    dataset: Option<&TableDatasetV1>,
    empty_message: &str,
    options: SummaryCardOptions<'_>,
) -> SummaryCardOutput {
    let mut output = SummaryCardOutput::default();
    let total_rows = dataset.map(TableDatasetV1::row_count).unwrap_or(0);

    crate::theme::wrap_row(ui, |ui| {
        ui.label(format!("Rows: {total_rows}"));
        ui.separator();
        if ui.button("Open full table").clicked() {
            output.open_full_table = true;
        }
        if options.allow_export && total_rows > 0 && ui.button("Export CSV").clicked() {
            output.actions.export_csv = true;
        }
    });

    if total_rows == 0 {
        ui.separator();
        empty_state(ui, empty_message);
        return output;
    }

    let Some(dataset) = dataset else {
        return output;
    };

    let selected_row_index = options.selected_row.and_then(|key| {
        row_index_for_key(options.dataset_id, dataset, schema, options.generation, key)
    });

    ui.separator();
    match selected_row_index {
        Some(row) => render_summary_detail(
            ui,
            schema,
            dataset,
            row,
            options.dataset_id,
            options.generation,
            options.format,
        ),
        None => {
            ui.small("Select a row in the full table to see details here.");
        }
    }

    output
}

pub(super) fn render_summary_detail(
    ui: &mut egui::Ui,
    schema: &TableSchema,
    dataset: &TableDatasetV1,
    row: usize,
    dataset_id: &str,
    generation: u64,
    format_options: TableCellFormatOptions,
) {
    let display_map: std::collections::HashMap<&str, &TableColumnDisplayMetadata> = schema
        .column_display
        .iter()
        .map(|e| (e.column_id.as_str(), &e.display))
        .collect();
    let is_headline = |column_id: &str| {
        display_map
            .get(column_id)
            .map(|d| d.headline)
            .unwrap_or(false)
    };

    if let Some(column) = schema.columns.iter().find(|c| is_headline(&c.id)) {
        if let Some(values) = dataset.column(&column.id) {
            let display = display_map.get(column.id.as_str()).copied();
            let formatted = format_cell_value(&values.values, row, display, format_options);
            ui.heading(formatted);
        }
    }

    egui::Grid::new(("summary_card_grid", dataset_id, generation, row))
        .num_columns(2)
        .spacing([16.0, 4.0])
        .show(ui, |ui| {
            for column in &schema.columns {
                let display = display_map.get(column.id.as_str()).copied();
                if display.map(|d| d.hide_in_compact).unwrap_or(false) {
                    continue;
                }
                if is_headline(&column.id) {
                    continue;
                }
                let Some(column_data) = dataset.column(&column.id) else {
                    continue;
                };
                let label = display
                    .and_then(|d| d.label.as_deref())
                    .unwrap_or(&column.title);
                ui.label(label);
                let value = format_cell_value(&column_data.values, row, display, format_options);
                ui.monospace(value);
                ui.end_row();
            }
        });
}

#[derive(Debug, Clone, Copy)]
pub struct LinkedTableViewOptions<'a> {
    pub dataset_id: &'a str,
    pub generation: u64,
    pub rows: &'a [usize],
    pub selected_row: Option<&'a StableRowKey>,
    pub hovered_row: Option<&'a StableRowKey>,
    pub allow_export: bool,
    pub allow_clear: bool,
    pub format: TableCellFormatOptions,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LinkedTableViewOutput {
    pub actions: HostViewUiActions,
    pub selected_row: Option<StableRowKey>,
    pub sort_column: Option<String>,
    pub page_size: Option<TablePageSize>,
    pub page_index: Option<usize>,
}

pub fn render_linked_table_view(
    ui: &mut egui::Ui,
    schema: &TableSchema,
    dataset: Option<&TableDatasetV1>,
    table_state: &InvestigationTableViewState,
    empty_message: &str,
    options: LinkedTableViewOptions<'_>,
) -> LinkedTableViewOutput {
    use egui_extras::{Column, TableBuilder};

    let mut output = LinkedTableViewOutput::default();
    let total_rows_in_dataset = dataset.map(TableDatasetV1::row_count).unwrap_or(0);
    let filtered_total = options.rows.len();
    let mut effective_state = table_state.clone();
    effective_state.clamp_page(filtered_total);
    let (page_start, page_end) = effective_state.visible_slice(filtered_total);

    crate::theme::wrap_row(ui, |ui| {
        if options.allow_export && ui.button("Export CSV").clicked() {
            output.actions.export_csv = true;
        }
        if options.allow_clear && ui.button("Clear").clicked() {
            output.actions.clear_requested = true;
        }
        ui.separator();
        ui.label(format!("Rows: {filtered_total} / {total_rows_in_dataset}",));
        ui.separator();
        ui.label("Page size");
        let mut selected_size = effective_state.page_size;
        egui::ComboBox::from_id_salt(("table_page_size", options.dataset_id))
            .selected_text(selected_size.label())
            .show_ui(ui, |ui| {
                for size in TablePageSize::ALL {
                    if ui
                        .selectable_value(&mut selected_size, size, size.label())
                        .changed()
                    {}
                }
            });
        if selected_size != effective_state.page_size {
            output.page_size = Some(selected_size);
            output.page_index = Some(0);
        }
        let page_count = effective_state.page_count(filtered_total);
        ui.separator();
        ui.label(format!(
            "Page {}/{}",
            effective_state.page_index + 1,
            page_count
        ));
        if ui
            .add_enabled(effective_state.page_index > 0, egui::Button::new("◀"))
            .clicked()
        {
            output.page_index = Some(effective_state.page_index - 1);
        }
        if ui
            .add_enabled(
                effective_state.page_index + 1 < page_count,
                egui::Button::new("▶"),
            )
            .clicked()
        {
            output.page_index = Some(effective_state.page_index + 1);
        }
    });
    ui.separator();

    let Some(dataset) = dataset else {
        empty_state(ui, empty_message);
        return output;
    };

    if options.rows.is_empty() {
        ui.small("No rows match the current linked ROI/filter state.");
        return output;
    }

    let page_rows: Vec<usize> = options.rows[page_start..page_end].to_vec();
    let page_keys: Vec<StableRowKey> = page_rows
        .iter()
        .map(|&row| row_key_for_row(options.dataset_id, options.generation, schema, dataset, row))
        .collect();
    let display_map: std::collections::HashMap<&str, &TableColumnDisplayMetadata> = schema
        .column_display
        .iter()
        .map(|e| (e.column_id.as_str(), &e.display))
        .collect();
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 8.0;

    let mut builder = TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
    for column in &schema.columns {
        let width_priority = display_map
            .get(column.id.as_str())
            .and_then(|d| d.width_priority);
        let initial = match width_priority {
            Some(augur_plugin_api::TableColumnWidthPriority::High) => 160.0,
            Some(augur_plugin_api::TableColumnWidthPriority::Medium) => 100.0,
            Some(augur_plugin_api::TableColumnWidthPriority::Low) => 60.0,
            None => 100.0,
        };
        builder = builder.column(Column::initial(initial).at_least(40.0).resizable(true));
    }

    builder
        .header(row_height, |mut header| {
            for column in &schema.columns {
                header.col(|ui| {
                    let sort_indicator =
                        if effective_state.sort_column.as_deref() == Some(&column.id) {
                            match effective_state.sort_direction {
                                InvestigationSortDirection::Ascending => " ↑",
                                InvestigationSortDirection::Descending => " ↓",
                            }
                        } else {
                            ""
                        };
                    let label = display_map
                        .get(column.id.as_str())
                        .and_then(|d| d.label.as_deref())
                        .unwrap_or(&column.title);
                    if ui
                        .small_button(format!("{label}{sort_indicator}"))
                        .clicked()
                    {
                        output.sort_column = Some(column.id.clone());
                    }
                });
            }
        })
        .body(|body| {
            body.rows(row_height, page_rows.len(), |mut row_ui| {
                let row_index_in_page = row_ui.index();
                let Some(row) = page_rows.get(row_index_in_page).copied() else {
                    return;
                };
                let key = &page_keys[row_index_in_page];
                let is_selected = options.selected_row == Some(key);
                let is_hovered = options.hovered_row == Some(key);
                for column in &schema.columns {
                    row_ui.col(|ui| {
                        if is_selected {
                            ui.painter().rect_filled(
                                ui.max_rect(),
                                0.0,
                                ui.visuals().selection.bg_fill,
                            );
                        } else if is_hovered {
                            ui.painter().rect_filled(
                                ui.max_rect(),
                                0.0,
                                ui.visuals().widgets.hovered.bg_fill,
                            );
                        }
                        let Some(column_data) = dataset.column(&column.id) else {
                            ui.label("-");
                            return;
                        };
                        let display = display_map.get(column.id.as_str()).copied();
                        let value =
                            format_cell_value(&column_data.values, row, display, options.format);
                        let raw = column_data
                            .values
                            .display_value(row)
                            .unwrap_or_else(|| "-".into());
                        let response = ui.add(
                            egui::Label::new(&value)
                                .sense(egui::Sense::click())
                                .truncate(),
                        );
                        let response = if raw != value {
                            response.on_hover_text(raw)
                        } else {
                            response
                        };
                        if response.clicked() {
                            output.selected_row = Some(key.clone());
                        }
                    });
                }
            });
        });

    output
}

pub fn export_table_csv_to_path(
    path: &Path,
    schema: &TableSchema,
    dataset: &TableDatasetV1,
) -> Result<(), String> {
    let file =
        File::create(path).map_err(|err| format!("creating {} failed: {err}", path.display()))?;
    let writer = BufWriter::new(file);
    write_table_csv(writer, schema, dataset)
        .map_err(|err| format!("writing {} failed: {err}", path.display()))
}

pub(super) fn write_table_csv(
    mut writer: impl Write,
    schema: &TableSchema,
    dataset: &TableDatasetV1,
) -> std::io::Result<()> {
    for (index, column) in schema.columns.iter().enumerate() {
        if index > 0 {
            write!(writer, ",")?;
        }
        write!(writer, "\"{}\"", column.title.replace('"', "\"\""))?;
    }
    writeln!(writer)?;

    for row in 0..dataset.row_count() {
        for (index, column) in schema.columns.iter().enumerate() {
            if index > 0 {
                write!(writer, ",")?;
            }
            let value = dataset
                .column(&column.id)
                .and_then(|column| raw_cell_value(&column.values, row))
                .unwrap_or_default();
            write!(writer, "\"{}\"", value.replace('"', "\"\""))?;
        }
        writeln!(writer)?;
    }
    writer.flush()
}

/// Full-precision raw cell values for exports. UI display formatting (e.g.
/// four-digit float rounding in `display_value`) must never leak into CSV
/// output.
pub(super) fn raw_cell_value(values: &TableColumnValues, row: usize) -> Option<String> {
    match values {
        TableColumnValues::U64(values) => values.get(row).map(ToString::to_string),
        TableColumnValues::I64(values) => values.get(row).map(ToString::to_string),
        TableColumnValues::F64(values) => values.get(row).map(ToString::to_string),
        TableColumnValues::String(values) => values.get(row).cloned(),
        TableColumnValues::Bool(values) => values.get(row).map(ToString::to_string),
    }
}
