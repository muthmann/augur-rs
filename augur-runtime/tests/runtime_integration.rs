use std::{
    fs,
    sync::atomic::{AtomicU64, Ordering},
};

use augur_core::pipeline::accumulate_compact_frame;
use augur_event_types::CompactEvent;
use augur_plugin_api::{
    HostDatasetDescriptor, HostDatasetKind, Series1dLine, Series1dPoint, Series1dV1, TableColumn,
    TableColumnData, TableColumnValues, TableDatasetV1, TableSchema, TableValueType,
};
use augur_runtime::{
    decode_dataset_snapshot, HostDatasetSnapshot, PluginEventHistory, PluginManager,
};

fn unique_temp_dir(label: &str) -> std::path::PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "augur-runtime-integration-{label}-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn plugin_manager_records_failure_for_invalid_plugin_manifest_without_panicking() {
    let root = unique_temp_dir("invalid-manifest");
    let broken = root.join("broken-plugin");
    fs::create_dir_all(&broken).expect("create broken plugin folder");
    fs::write(broken.join("plugin.toml"), "this is = [not valid toml").expect("write plugin.toml");

    let mut manager = PluginManager::new(root.clone());
    manager
        .scan_and_load()
        .expect("scan_and_load should not fail");

    assert_eq!(manager.records().len(), 1);
    let record = &manager.records()[0];
    assert!(record.plugin().is_none());
    assert!(record.load_error().is_some());
    assert_eq!(record.status_label(), "error");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn decode_dataset_snapshot_handles_binary_and_json_datasets() {
    let schema = TableSchema {
        columns: vec![
            TableColumn {
                id: "id".into(),
                title: "ID".into(),
                value_type: TableValueType::U64,
            },
            TableColumn {
                id: "score".into(),
                title: "Score".into(),
                value_type: TableValueType::F64,
            },
        ],
        ..Default::default()
    };
    let table = TableDatasetV1::new(vec![
        TableColumnData {
            column_id: "id".into(),
            values: TableColumnValues::U64(vec![1, 2]),
        },
        TableColumnData {
            column_id: "score".into(),
            values: TableColumnValues::F64(vec![0.25, 0.75]),
        },
    ])
    .expect("valid table");
    let table_desc = HostDatasetDescriptor {
        id: "tbl".into(),
        title: "Table".into(),
        kind: HostDatasetKind::TableV1(schema),
        ..Default::default()
    };

    let bin_table = decode_dataset_snapshot(
        &table_desc,
        &table.to_binary().expect("binary table encode"),
    )
    .expect("binary table decode");
    let json_table = decode_dataset_snapshot(
        &table_desc,
        &serde_json::to_vec(&table).expect("json table encode"),
    )
    .expect("json table decode");
    assert_eq!(bin_table, json_table);
    assert!(matches!(bin_table, HostDatasetSnapshot::Table(ref t) if t.row_count() == 2));

    let series = Series1dV1 {
        x_label: "t".into(),
        y_label: "count".into(),
        lines: vec![Series1dLine {
            name: "rate".into(),
            points: vec![Series1dPoint { x: 1.0, y: 10.0 }],
        }],
    };
    let series_desc = HostDatasetDescriptor {
        id: "ser".into(),
        title: "Series".into(),
        kind: HostDatasetKind::Series1dV1,
        ..Default::default()
    };
    let bin_series = decode_dataset_snapshot(
        &series_desc,
        &series.to_binary().expect("binary series encode"),
    )
    .expect("binary series decode");
    let json_series = decode_dataset_snapshot(
        &series_desc,
        &serde_json::to_vec(&series).expect("json series encode"),
    )
    .expect("json series decode");
    assert_eq!(bin_series, json_series);
    assert!(matches!(bin_series, HostDatasetSnapshot::Series1d(ref s) if s.total_points() == 1));
}

#[test]
fn plugin_event_history_tracks_budget_and_clears_state() {
    let mut history = PluginEventHistory::default();
    let frame_bytes = 2 * std::mem::size_of::<CompactEvent>();
    history.set_memory_budget(frame_bytes * 2);
    assert_eq!(history.memory_budget_bytes(), frame_bytes * 2);

    let f1 = accumulate_compact_frame(
        &[
            CompactEvent::new(0, 0, 10, 1),
            CompactEvent::new(1, 0, 20, 0),
        ],
        &[],
        8,
        8,
        10,
        20,
        true,
    );
    let f2 = accumulate_compact_frame(
        &[
            CompactEvent::new(2, 0, 30, 1),
            CompactEvent::new(3, 0, 40, 0),
        ],
        &[],
        8,
        8,
        30,
        40,
        true,
    );
    history.push_frame(&f1);
    history.push_frame(&f2);

    assert_eq!(history.frame_count(), 2);
    assert_eq!(history.memory_usage_bytes(), frame_bytes * 2);

    // Enforcing a tighter budget evicts older frames.
    history.set_memory_budget(frame_bytes);
    assert_eq!(history.frame_count(), 1);
    assert_eq!(history.memory_usage_bytes(), frame_bytes);

    history.clear();
    assert_eq!(history.frame_count(), 0);
    assert_eq!(history.memory_usage_bytes(), 0);
}
