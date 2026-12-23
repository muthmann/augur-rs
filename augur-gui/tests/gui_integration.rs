use std::time::Instant;

use augur_core::pipeline::PreviewFrame;
use augur_gui::{
    colormap::Colormap,
    host_views::{resolve_host_view_registry, HostRegistryContribution, HostViewProviderKey},
    investigation::{InvestigationState, StableRowKey},
    preview::{compute_frame_histogram, frame_to_color_image, PreviewDisplaySettings, PreviewMode},
    viewer_tools::{compute_scale_bar, AnnotationManager, AnnotationShapeKind, ScaleBarSettings},
};
use augur_plugin_api::{
    HostActionDescriptor, HostActionScope, HostDatasetDescriptor, HostDatasetKind,
    HostViewDescriptor, HostViewKind, HostViewPlacement, HostViewRegistry, TableSchema,
};

#[test]
fn colormap_and_preview_cpu_render_produce_expected_rgba_dimensions() {
    let pixels = vec![0, 5, 10, 20, 40, 80, 120, 160, 180, 200, 220, 255];
    let frame = PreviewFrame {
        produced_at: Instant::now(),
        width: 4,
        height: 3,
        pixels: pixels.clone(),
        pixels_on: pixels,
        pixels_off: vec![0; 12],
        cached_total_histogram: Vec::new(),
        cached_signed_histogram: Vec::new(),
        on_count: 12,
        off_count: 0,
        events: None,
        event_range: None,
        event_source: None,
        external_triggers: Vec::new(),
        window_start_us: 0,
        window_end_us: 1_000,
    };

    let image = frame_to_color_image(
        &frame,
        PreviewDisplaySettings::default(),
        PreviewMode::Intensity(Colormap::Fire),
        10_000,
    );
    assert_eq!(image.size, [4, 3]);
    assert_eq!(image.pixels.len(), 12);
    assert_ne!(image.pixels[0], image.pixels[11]);

    let histogram = compute_frame_histogram(&frame, PreviewMode::Intensity(Colormap::Fire), 10_000);
    assert_eq!(histogram.iter().sum::<u64>(), 12);
}

#[test]
fn host_views_registry_resolves_datasets_views_and_actions() {
    let contribution = HostRegistryContribution {
        provider: HostViewProviderKey::Runtime(0),
        provider_name: "demo".into(),
        registry: HostViewRegistry {
            datasets: vec![HostDatasetDescriptor {
                id: "demo.table".into(),
                title: "Demo Table".into(),
                kind: HostDatasetKind::TableV1(TableSchema::default()),
                empty_message: "Empty".into(),
                display: None,
                relations: Vec::new(),
            }],
            views: vec![HostViewDescriptor {
                id: "demo.view".into(),
                title: "Demo View".into(),
                dataset_id: "demo.table".into(),
                placement: HostViewPlacement::Window,
                kind: HostViewKind::TableWindow,
            }],
            actions: vec![HostActionDescriptor {
                id: "demo.clear".into(),
                title: "Clear".into(),
                scope: HostActionScope::Dataset {
                    dataset_id: "demo.table".into(),
                },
                param_schema: None,
            }],
        },
    };

    let resolved = resolve_host_view_registry([contribution]);
    assert!(resolved.warnings().is_empty());
    assert_eq!(resolved.datasets().count(), 1);
    assert_eq!(resolved.views().count(), 1);
    assert_eq!(resolved.actions().count(), 1);
    assert_eq!(
        resolved
            .dataset("demo.table")
            .map(|dataset| dataset.descriptor.title.as_str()),
        Some("Demo Table")
    );
    assert_eq!(
        resolved
            .view("demo.view")
            .map(|view| view.descriptor.dataset_id.as_str()),
        Some("demo.table")
    );
    assert_eq!(
        resolved
            .actions()
            .next()
            .and_then(|action| action.dataset_id()),
        Some("demo.table")
    );
}

#[test]
fn investigation_state_tracks_layers_and_row_selection() {
    let mut state = InvestigationState::default();
    let key = StableRowKey::new("ds1", "row-1");
    state.set_single_selection(key.clone());
    assert_eq!(state.primary_selection(), Some(&key));

    state.set_layer_visible("layer.a", false);
    assert!(!state.layer_visible("layer.a", true));
    assert!(state.layer_visible("layer.b", true));

    state.clear_selection();
    assert!(state.primary_selection().is_none());
}

#[test]
fn viewer_tools_scale_bar_and_annotations_work_via_library_api() {
    assert!(!ScaleBarSettings::default().show);
    let spec = compute_scale_bar(100.0, 2.0).expect("positive scale produces a scale bar");
    assert!(spec.length_um > 0.0);
    assert!(!spec.label.is_empty());

    let mut manager = AnnotationManager::default();
    manager.start_drawing(AnnotationShapeKind::Rectangle, (2, 2));
    manager.update_drawing((10, 8));
    let id = manager.finish_drawing().expect("rectangle finished");

    assert_eq!(manager.annotations().len(), 1);
    assert_eq!(manager.selected_id(), Some(id));
    assert_eq!(manager.annotation_id_at((5, 5)), Some(id));
    assert_eq!(manager.delete_selected(), Some(id));
    assert!(manager.annotations().is_empty());
}
