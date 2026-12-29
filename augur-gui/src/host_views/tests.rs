use std::sync::Arc;

use super::{registry::*, table::*, *};
use augur_plugin_api::{
    HostActionDescriptor, HostActionScope, HostDatasetDescriptor, HostDatasetKind,
    HostViewDescriptor, HostViewKind, HostViewPlacement, HostViewRegistry, Image2dV1, Series1dLine,
    Series1dPoint, Series1dV1, TableColumn, TableColumnData, TableColumnDisplayFormat,
    TableColumnDisplayMetadata, TableColumnValues, TableDatasetV1, TableSchema, TableValueType,
};
use augur_runtime::decode_dataset_snapshot;

fn table_schema() -> TableSchema {
    TableSchema {
        columns: vec![
            TableColumn {
                id: "frame".into(),
                title: "Frame".into(),
                value_type: TableValueType::U64,
            },
            TableColumn {
                id: "x_nm".into(),
                title: "X [nm]".into(),
                value_type: TableValueType::F64,
            },
        ],
        coordinate_space_2d: None,
        coordinate_space_3d: None,
        row_id_column: None,
        time_column: None,
        layer_id: None,
        semantic_label: None,
        provenance: None,
        column_display: Vec::new(),
    }
}

fn table_dataset() -> TableDatasetV1 {
    TableDatasetV1::new(vec![
        TableColumnData {
            column_id: "frame".into(),
            values: TableColumnValues::U64(vec![1, 2, 3]),
        },
        TableColumnData {
            column_id: "x_nm".into(),
            values: TableColumnValues::F64(vec![10.0, 11.0, 12.0]),
        },
    ])
    .expect("dataset must validate")
}

fn image_dataset() -> Image2dV1 {
    Image2dV1::new(2, 2, vec![0.0, 1.0, 2.0, 3.0]).expect("image must validate")
}

fn series_dataset() -> Series1dV1 {
    Series1dV1 {
        x_label: "Frame".into(),
        y_label: "Score".into(),
        lines: vec![Series1dLine {
            name: "Focus".into(),
            points: vec![
                Series1dPoint { x: 0.0, y: 1.0 },
                Series1dPoint { x: 1.0, y: 1.5 },
            ],
        }],
    }
}

fn contribution(
    provider: HostViewProviderKey,
    provider_name: &str,
    dataset: HostDatasetDescriptor,
    view: HostViewDescriptor,
) -> HostRegistryContribution {
    HostRegistryContribution {
        provider,
        provider_name: provider_name.into(),
        registry: HostViewRegistry {
            datasets: vec![dataset],
            views: vec![view],
            actions: Vec::new(),
        },
    }
}

#[test]
fn conflicting_duplicate_ids_are_ignored() {
    let first = contribution(
        HostViewProviderKey::Runtime(0),
        "First",
        HostDatasetDescriptor {
            id: "dataset.localization".into(),
            title: "Localizations".into(),
            kind: HostDatasetKind::TableV1(table_schema()),
            empty_message: "No rows".into(),
            display: None,
            relations: Vec::new(),
        },
        HostViewDescriptor {
            id: "view.localization".into(),
            title: "Preview".into(),
            dataset_id: "dataset.localization".into(),
            placement: HostViewPlacement::AnalysisPanel,
            kind: HostViewKind::CompactTable,
        },
    );
    let second = contribution(
        HostViewProviderKey::Runtime(1),
        "Second",
        HostDatasetDescriptor {
            id: "dataset.localization".into(),
            title: "Different".into(),
            kind: HostDatasetKind::TableV1(table_schema()),
            empty_message: "No rows".into(),
            display: None,
            relations: Vec::new(),
        },
        HostViewDescriptor {
            id: "view.localization".into(),
            title: "Preview".into(),
            dataset_id: "dataset.localization".into(),
            placement: HostViewPlacement::AnalysisPanel,
            kind: HostViewKind::TableWindow,
        },
    );

    let resolved = resolve_host_view_registry([first, second]);
    assert_eq!(resolved.datasets.len(), 1);
    assert_eq!(resolved.views.len(), 1);
    assert_eq!(
        resolved
            .dataset("dataset.localization")
            .unwrap()
            .provider_name,
        "First"
    );
    assert_eq!(
        resolved.view("view.localization").unwrap().provider_name,
        "First"
    );
    assert_eq!(resolved.warnings().len(), 2);
}

#[test]
fn later_matching_descriptors_override_provider_ownership() {
    let dataset = HostDatasetDescriptor {
        id: "dataset.localization".into(),
        title: "Localizations".into(),
        kind: HostDatasetKind::TableV1(table_schema()),
        empty_message: "No rows".into(),
        display: None,
        relations: Vec::new(),
    };
    let view = HostViewDescriptor {
        id: "view.localization".into(),
        title: "Preview".into(),
        dataset_id: "dataset.localization".into(),
        placement: HostViewPlacement::Window,
        kind: HostViewKind::TableWindow,
    };

    let resolved = resolve_host_view_registry([
        contribution(
            HostViewProviderKey::Runtime(0),
            "First",
            dataset.clone(),
            view.clone(),
        ),
        contribution(HostViewProviderKey::Runtime(1), "Second", dataset, view),
    ]);

    assert_eq!(
        resolved
            .dataset("dataset.localization")
            .unwrap()
            .provider_name,
        "Second"
    );
    assert_eq!(
        resolved.view("view.localization").unwrap().provider_name,
        "Second"
    );
    assert!(resolved.warnings().is_empty());
}

#[test]
fn format_cell_value_renders_timestamp_micros_relative_to_replay_origin() {
    let values = TableColumnValues::U64(vec![1_500_000]);
    let formatted = format_cell_value(
        &values,
        0,
        Some(&TableColumnDisplayMetadata {
            format: Some(TableColumnDisplayFormat::TimestampMicros),
            ..Default::default()
        }),
        TableCellFormatOptions {
            replay_origin_us: Some(500_000),
        },
    );
    assert_eq!(formatted, "00:01.000");
}

#[test]
fn format_cell_value_respects_fixed_precision() {
    let values = TableColumnValues::F64(vec![1.23456]);
    let formatted = format_cell_value(
        &values,
        0,
        Some(&TableColumnDisplayMetadata {
            format: Some(TableColumnDisplayFormat::FixedPrecision { digits: 2 }),
            ..Default::default()
        }),
        TableCellFormatOptions::default(),
    );
    assert_eq!(formatted, "1.23");
}

#[test]
fn format_cell_value_falls_back_to_raw_without_metadata() {
    let values = TableColumnValues::U64(vec![42]);
    let formatted = format_cell_value(&values, 0, None, TableCellFormatOptions::default());
    assert_eq!(formatted, "42");
}

#[test]
fn decode_dataset_snapshot_validates_table_schema() {
    let descriptor = HostDatasetDescriptor {
        id: "dataset.localization".into(),
        title: "Localizations".into(),
        kind: HostDatasetKind::TableV1(table_schema()),
        empty_message: "No rows".into(),
        display: None,
        relations: Vec::new(),
    };
    let bytes = serde_json::to_vec(&table_dataset()).expect("dataset json");

    let snapshot = decode_dataset_snapshot(&descriptor, &bytes).expect("snapshot");
    assert_eq!(
        snapshot,
        HostDatasetSnapshot::Table(Arc::new(table_dataset()))
    );
}

#[test]
fn decode_dataset_snapshot_supports_image_and_series_datasets() {
    let image_descriptor = HostDatasetDescriptor {
        id: "dataset.image".into(),
        title: "Image".into(),
        kind: HostDatasetKind::Image2dV1,
        empty_message: "No image".into(),
        display: None,
        relations: Vec::new(),
    };
    let image_bytes = serde_json::to_vec(&image_dataset()).expect("image json");
    let image_snapshot =
        decode_dataset_snapshot(&image_descriptor, &image_bytes).expect("image snapshot");
    assert_eq!(
        image_snapshot,
        HostDatasetSnapshot::Image2d(Arc::new(image_dataset()))
    );

    let series_descriptor = HostDatasetDescriptor {
        id: "dataset.series".into(),
        title: "Series".into(),
        kind: HostDatasetKind::Series1dV1,
        empty_message: "No series".into(),
        display: None,
        relations: Vec::new(),
    };
    let series_bytes = serde_json::to_vec(&series_dataset()).expect("series json");
    let series_snapshot =
        decode_dataset_snapshot(&series_descriptor, &series_bytes).expect("series snapshot");
    assert_eq!(
        series_snapshot,
        HostDatasetSnapshot::Series1d(Arc::new(series_dataset()))
    );
}

#[test]
fn window_views_appear_only_for_window_placements() {
    let dataset = HostDatasetDescriptor {
        id: "dataset.localization".into(),
        title: "Localizations".into(),
        kind: HostDatasetKind::TableV1(table_schema()),
        empty_message: "No rows".into(),
        display: None,
        relations: Vec::new(),
    };
    let resolved = resolve_host_view_registry([
        contribution(
            HostViewProviderKey::Runtime(0),
            "Provider",
            dataset.clone(),
            HostViewDescriptor {
                id: "view.panel".into(),
                title: "Panel".into(),
                dataset_id: "dataset.localization".into(),
                placement: HostViewPlacement::AnalysisPanel,
                kind: HostViewKind::CompactTable,
            },
        ),
        contribution(
            HostViewProviderKey::Runtime(0),
            "Provider",
            dataset,
            HostViewDescriptor {
                id: "view.window".into(),
                title: "Window".into(),
                dataset_id: "dataset.localization".into(),
                placement: HostViewPlacement::Window,
                kind: HostViewKind::TableWindow,
            },
        ),
    ]);

    let window_titles: Vec<String> = resolved
        .window_views()
        .map(|view| view.descriptor.title.clone())
        .collect();
    assert_eq!(window_titles, vec!["Window".to_owned()]);

    let empty = resolve_host_view_registry(std::iter::empty::<HostRegistryContribution>());
    assert_eq!(empty.window_views().count(), 0);
}

#[test]
fn resolver_surfaces_actions_whose_scope_dataset_is_resolved() {
    let dataset = HostDatasetDescriptor {
        id: "dataset.candidates".into(),
        title: "Candidates".into(),
        kind: HostDatasetKind::TableV1(table_schema()),
        empty_message: "No rows".into(),
        display: None,
        relations: Vec::new(),
    };
    let contribution = HostRegistryContribution {
        provider: HostViewProviderKey::Runtime(0),
        provider_name: "Fitting".into(),
        registry: HostViewRegistry {
            datasets: vec![dataset],
            views: Vec::new(),
            actions: vec![
                HostActionDescriptor {
                    id: "refit_cluster".into(),
                    title: "Tune fit".into(),
                    scope: HostActionScope::Group {
                        dataset_id: "dataset.candidates".into(),
                        group_column: "cluster_id".into(),
                    },
                    param_schema: None,
                },
                HostActionDescriptor {
                    id: "orphan".into(),
                    title: "Orphan".into(),
                    scope: HostActionScope::Row {
                        dataset_id: "dataset.does_not_exist".into(),
                    },
                    param_schema: None,
                },
            ],
        },
    };

    let resolved = resolve_host_view_registry([contribution]);
    let actions: Vec<_> = resolved
        .actions()
        .map(|a| a.descriptor.id.clone())
        .collect();
    assert_eq!(actions, vec!["refit_cluster".to_owned()]);
    assert!(resolved
        .warnings()
        .iter()
        .any(|w| w.contains("orphan") && w.contains("does_not_exist")));
}

#[test]
fn incompatible_view_dataset_pairs_are_filtered_with_warning() {
    let resolved = resolve_host_view_registry([contribution(
        HostViewProviderKey::Runtime(0),
        "Provider",
        HostDatasetDescriptor {
            id: "dataset.image".into(),
            title: "Image".into(),
            kind: HostDatasetKind::Image2dV1,
            empty_message: "No image".into(),
            display: None,
            relations: Vec::new(),
        },
        HostViewDescriptor {
            id: "view.table".into(),
            title: "Table".into(),
            dataset_id: "dataset.image".into(),
            placement: HostViewPlacement::Window,
            kind: HostViewKind::TableWindow,
        },
    )]);

    assert!(resolved.window_views().next().is_none());
    assert_eq!(resolved.warnings().len(), 1);
    assert!(resolved.warnings()[0].contains("do not match dataset"));
}

#[test]
fn reset_provider_for_dataset_targets_only_the_resolved_owner() {
    let dataset = ResolvedHostDataset {
        descriptor: HostDatasetDescriptor {
            id: "dataset.localization".into(),
            title: "Localizations".into(),
            kind: HostDatasetKind::TableV1(table_schema()),
            empty_message: "No rows".into(),
            display: None,
            relations: Vec::new(),
        },
        provider: HostViewProviderKey::Runtime(2),
        provider_name: "Runtime".into(),
    };

    let mut runtime_calls = Vec::new();
    reset_provider_for_dataset(&dataset, |index| runtime_calls.push(index));

    assert_eq!(runtime_calls, vec![2]);
}

fn preview_view(kind: HostDatasetKind) -> super::ResolvedHostViewRegistry {
    resolve_host_view_registry([contribution(
        HostViewProviderKey::Runtime(0),
        "Provider",
        HostDatasetDescriptor {
            id: "dataset.picture".into(),
            title: "Picture".into(),
            kind,
            empty_message: "No image".into(),
            display: None,
            relations: Vec::new(),
        },
        HostViewDescriptor {
            id: "view.picture".into(),
            title: "Picture".into(),
            dataset_id: "dataset.picture".into(),
            placement: HostViewPlacement::Preview,
            kind: HostViewKind::ImageWindow,
        },
    )])
}

#[test]
fn an_rgb_image_can_be_the_main_preview_and_still_opens_as_a_window() {
    let resolved = preview_view(HostDatasetKind::RgbImage2dV1);
    assert_eq!(resolved.preview_views().count(), 1);
    assert_eq!(resolved.window_views().count(), 1);
    assert!(resolved.warnings().is_empty());
}

#[test]
fn a_scalar_image_offered_as_the_main_preview_stays_a_window() {
    let resolved = preview_view(HostDatasetKind::Image2dV1);
    assert_eq!(resolved.preview_views().count(), 0);
    assert_eq!(resolved.window_views().count(), 1);
    assert!(resolved.warnings()[0].contains("needs an RGB image"));
}

#[test]
fn rgb_pixels_reach_the_texture_unchanged() {
    let rgb = augur_plugin_api::RgbImage2dV1::new(2, 1, vec![10, 20, 30, 200, 100, 0]).unwrap();
    let ctx = egui::Context::default();
    let mut state = super::Image2dViewState::default();
    state
        .render_if_needed(&ctx, Some(super::ImageDatasetRef::Rgb(&rgb)), 1)
        .unwrap();
    assert_eq!(
        state.image().unwrap().pixels,
        vec![
            egui::Color32::from_rgb(10, 20, 30),
            egui::Color32::from_rgb(200, 100, 0)
        ]
    );
}
