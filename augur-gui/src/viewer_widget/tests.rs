#[cfg(test)]
mod sensor_footer_tests {
    use super::super::chrome::sensor_footer_readings;
    use augur_core::{camera::SensorMonitoring, pipeline::SensorMonitoringSnapshot};

    fn snapshot(age_s: f64, error: Option<&str>) -> SensorMonitoringSnapshot {
        SensorMonitoringSnapshot {
            values: SensorMonitoring {
                pixel_dead_time_us: Some(6.35),
                illumination_lux: Some(1234.7),
                temperature_c: Some(41.24),
                biases: None,
            },
            applied_configuration_generation: 0,
            bias_configuration_generation: 0,
            age_s,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn fresh_snapshot_yields_illumination_and_die_temperature() {
        let snapshot = snapshot(0.4, None);
        assert_eq!(
            sensor_footer_readings(Some(&snapshot)),
            vec!["1235 lux".to_owned(), "41.2 °C".to_owned()]
        );
    }

    #[test]
    fn stale_snapshot_is_dropped_rather_than_shown_as_current() {
        let snapshot = snapshot(crate::settings::MONITORING_STALE_AFTER_S + 0.1, None);
        assert!(sensor_footer_readings(Some(&snapshot)).is_empty());
    }

    #[test]
    fn failed_readback_is_dropped_even_when_fresh() {
        let snapshot = snapshot(0.1, Some("i2c timeout"));
        assert!(sensor_footer_readings(Some(&snapshot)).is_empty());
    }

    #[test]
    fn absent_snapshot_adds_nothing() {
        assert!(sensor_footer_readings(None).is_empty());
    }

    #[test]
    fn missing_fields_are_skipped_without_placeholders() {
        let mut snapshot = snapshot(0.1, None);
        snapshot.values.illumination_lux = None;
        assert_eq!(
            sensor_footer_readings(Some(&snapshot)),
            vec!["41.2 °C".to_owned()]
        );
    }
}

use super::{
    canvas::{
        build_preview_viewport, build_preview_viewport_with_options, pick_overlay_candidate,
        sensor_rect_to_roi_config,
    },
    PreviewCropTarget, PreviewWorkspaceState, PREVIEW_ZOOM_MAX,
};
use crate::investigation::StableRowKey;
use crate::viewer_tools::{AnnotationManager, AnnotationShapeKind};
use augur_core::{
    analysis::{MarkerOverlayItem, MarkerShape, Overlay, Pixel},
    config::CameraConfig,
    pipeline::PreviewFrame,
};

fn test_frame() -> PreviewFrame {
    PreviewFrame {
        produced_at: std::time::Instant::now(),
        width: 1280,
        height: 720,
        pixels: vec![0; 1280 * 720],
        pixels_on: vec![0; 1280 * 720],
        pixels_off: vec![0; 1280 * 720],
        cached_total_histogram: Vec::new(),
        cached_signed_histogram: Vec::new(),
        on_count: 0,
        off_count: 0,
        events: None,
        event_range: None,
        event_source: None,
        external_triggers: Vec::new(),
        window_start_us: 0,
        window_end_us: 0,
    }
}

fn annotation_manager_with_rectangle() -> AnnotationManager {
    let mut annotations = AnnotationManager::default();
    annotations.start_drawing(AnnotationShapeKind::Rectangle, (100, 120));
    annotations.update_drawing((220, 260));
    annotations.finish_drawing();
    annotations
}

fn annotation_manager_with_ellipse() -> AnnotationManager {
    let mut annotations = AnnotationManager::default();
    annotations.start_drawing(AnnotationShapeKind::Ellipse, (200, 150));
    annotations.update_drawing((320, 270));
    annotations.finish_drawing();
    annotations
}

#[test]
fn preview_viewport_uses_hardware_roi_when_crop_is_enabled() {
    let frame = test_frame();
    let mut config = CameraConfig::default();
    config.roi.x = 120;
    config.roi.y = 90;
    config.roi.width = 320;
    config.roi.height = 180;
    let annotations = AnnotationManager::default();

    let mut workspace = PreviewWorkspaceState {
        crop_target: PreviewCropTarget::HardwareRoi,
        ..Default::default()
    };
    let viewport = build_preview_viewport(&frame, &config, &annotations, &mut workspace);

    assert_eq!(viewport.base_sensor_rect.min, egui::pos2(120.0, 90.0));
    assert_eq!(viewport.base_sensor_rect.size(), egui::vec2(320.0, 180.0));
}

#[test]
fn a_replay_shows_the_whole_sensor_wherever_the_events_are() {
    let mut frame = test_frame();
    frame.width = 200;
    frame.height = 120;
    frame.pixels = vec![0; 200 * 120];
    frame.pixels_on = vec![0; 200 * 120];
    frame.pixels_off = vec![0; 200 * 120];
    for y in 40..80 {
        for x in 70..130 {
            frame.pixels[y * 200 + x] = 1;
        }
    }
    let config = CameraConfig::default();
    let annotations = AnnotationManager::default();
    let mut workspace = PreviewWorkspaceState::default();

    let viewport =
        build_preview_viewport_with_options(&frame, &config, &annotations, &mut workspace, true);

    // A crop that follows the events would hide every movement.
    assert_eq!(viewport.base_sensor_rect.min, egui::Pos2::ZERO);
    assert_eq!(viewport.base_sensor_rect.size(), egui::vec2(200.0, 120.0));
}

#[test]
fn preview_viewport_clamps_pan_inside_base_rect() {
    let frame = test_frame();
    let config = CameraConfig::default();
    let annotations = AnnotationManager::default();
    let mut workspace = PreviewWorkspaceState {
        zoom: PREVIEW_ZOOM_MAX,
        pan: egui::vec2(10_000.0, -10_000.0),
        ..Default::default()
    };

    let viewport = build_preview_viewport(&frame, &config, &annotations, &mut workspace);

    assert!(viewport.visible_sensor_rect.min.x >= 0.0);
    assert!(viewport.visible_sensor_rect.min.y >= 0.0);
    assert!(viewport.visible_sensor_rect.max.x <= frame.width as f32);
    assert!(viewport.visible_sensor_rect.max.y <= frame.height as f32);
}

#[test]
fn preview_viewport_uses_selected_rectangle_annotation_crop_target() {
    let frame = test_frame();
    let config = CameraConfig::default();
    let annotations = annotation_manager_with_rectangle();
    let mut workspace = PreviewWorkspaceState {
        crop_target: PreviewCropTarget::Annotation(0),
        ..Default::default()
    };

    let viewport = build_preview_viewport(&frame, &config, &annotations, &mut workspace);

    assert_eq!(viewport.base_sensor_rect.min, egui::pos2(100.0, 120.0));
    assert_eq!(viewport.base_sensor_rect.max, egui::pos2(221.0, 261.0));
}

#[test]
fn preview_viewport_uses_ellipse_bounding_box_for_crop_target() {
    let frame = test_frame();
    let config = CameraConfig::default();
    let annotations = annotation_manager_with_ellipse();
    let mut workspace = PreviewWorkspaceState {
        crop_target: PreviewCropTarget::Annotation(0),
        ..Default::default()
    };

    let viewport = build_preview_viewport(&frame, &config, &annotations, &mut workspace);

    assert_eq!(viewport.base_sensor_rect.min, egui::pos2(199.0, 149.0));
    assert_eq!(viewport.base_sensor_rect.max, egui::pos2(322.0, 272.0));
}

#[test]
fn missing_annotation_crop_target_resets_to_full_frame() {
    let frame = test_frame();
    let config = CameraConfig::default();
    let annotations = AnnotationManager::default();
    let mut workspace = PreviewWorkspaceState {
        crop_target: PreviewCropTarget::Annotation(99),
        ..Default::default()
    };

    let viewport = build_preview_viewport(&frame, &config, &annotations, &mut workspace);

    assert_eq!(workspace.crop_target, PreviewCropTarget::None);
    assert_eq!(viewport.base_sensor_rect.min, egui::Pos2::ZERO);
    assert_eq!(
        viewport.base_sensor_rect.size(),
        egui::vec2(frame.width as f32, frame.height as f32)
    );
}

#[test]
fn roi_conversion_rounds_selection_to_sensor_bounds() {
    let frame = test_frame();
    let rect = egui::Rect::from_min_max(egui::pos2(10.2, 20.1), egui::pos2(25.8, 30.0));
    let roi = sensor_rect_to_roi_config(rect, &frame).expect("roi should be produced");

    assert_eq!(roi.x, 10);
    assert_eq!(roi.y, 20);
    assert_eq!(roi.width, 16);
    assert_eq!(roi.height, 10);
}

#[test]
fn overlay_picker_prefers_keyed_marker_over_closer_unkeyed_highlight() {
    let overlays = vec![
        Overlay::HighlightPixels {
            pixels: vec![Pixel::new(100, 100)],
            color: [255, 0, 0, 255],
        },
        Overlay::MarkerOverlay {
            markers: vec![MarkerOverlayItem {
                x: 102.0,
                y: 100.0,
                shape: MarkerShape::FilledCircle,
                size: 5.0,
                color: [0, 255, 0, 255],
                timestamp_us: None,
                stable_id: Some("row-7".into()),
                source_row: None,
            }],
            dataset_id: Some("dataset-a".into()),
            layer_id: None,
            source_label: None,
        },
    ];

    let candidate = pick_overlay_candidate(&overlays, (100, 100)).expect("candidate should exist");

    assert_eq!(
        candidate.item_key,
        Some(StableRowKey::new("dataset-a", "row-7"))
    );
    assert_eq!(candidate.sensor_position, egui::pos2(102.0, 100.0));
}

#[test]
fn overlay_picker_prefers_explicit_source_row_over_layer_dataset_id() {
    let overlays = vec![Overlay::MarkerOverlay {
        markers: vec![MarkerOverlayItem {
            x: 42.0,
            y: 42.0,
            shape: MarkerShape::Diamond,
            size: 5.0,
            color: [255, 90, 90, 200],
            timestamp_us: None,
            stable_id: Some("marker-3".into()),
            source_row: Some(("example.analysis.rejected_rows".into(), "row-3".into())),
        }],
        dataset_id: Some("example.analysis.rejected_rows_layer".into()),
        layer_id: None,
        source_label: None,
    }];

    let candidate = pick_overlay_candidate(&overlays, (42, 42)).expect("candidate should exist");

    assert_eq!(
        candidate.item_key,
        Some(StableRowKey::new("example.analysis.rejected_rows", "row-3"))
    );
}

#[test]
fn escape_leaves_the_tool_before_it_clears_the_selection() {
    use super::{PreviewTool, ViewerState};
    use crate::investigation::StableRowKey;

    let mut viewer = ViewerState::default();
    viewer.workspace.tool = PreviewTool::Ruler;
    viewer
        .investigation
        .set_single_selection(StableRowKey::new("dataset", "1"));
    let press = |viewer: &mut ViewerState| {
        let ctx = egui::Context::default();
        let input = crate::shortcuts::press(egui::Key::Escape, egui::Modifiers::NONE);
        let _ = ctx.run_ui(input, |ui| {
            viewer.handle_edit_shortcuts(ui.ctx());
        });
    };
    press(&mut viewer);
    assert_eq!(viewer.workspace.tool, PreviewTool::None);
    assert!(viewer.investigation.primary_selection().is_some());
    press(&mut viewer);
    assert!(viewer.investigation.primary_selection().is_none());
}
