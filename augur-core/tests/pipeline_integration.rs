use std::collections::VecDeque;

use augur_core::{
    config::CameraConfig,
    pipeline::{
        accumulate_compact_frame, spawn_batch_pipeline, CdEvent, EventBatchReader, LiveEventSource,
        PipelineOptions,
    },
    Result,
};
use augur_event_types::{BackpressureBehavior, CompactEvent, CursorPolicy, EventBatch};

struct MockBatchReader {
    batches: VecDeque<EventBatch>,
}

impl EventBatchReader for MockBatchReader {
    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        let Some(next) = self.batches.pop_front() else {
            return Ok(false);
        };
        *out = next;
        Ok(true)
    }
}

#[test]
fn batch_pipeline_accumulates_compact_events_into_preview_frames() {
    let reader = MockBatchReader {
        batches: VecDeque::from([
            EventBatch {
                events: vec![
                    CompactEvent::new(1, 2, 100, 1),
                    CompactEvent::new(2, 2, 500, 0),
                    CompactEvent::new(3, 4, 5_100, 1),
                ],
                triggers: Vec::new(),
            },
            EventBatch {
                events: vec![
                    CompactEvent::new(4, 4, 10_000, 0),
                    CompactEvent::new(5, 5, 16_000, 1),
                ],
                triggers: Vec::new(),
            },
        ]),
    };
    let mut cfg = CameraConfig::default();
    cfg.global.acq_time_ms = 5;
    let options = PipelineOptions::preview_only(640, 480);
    let controller =
        spawn_batch_pipeline(reader, cfg, options).expect("batch pipeline should spawn");

    let mut received = Vec::new();
    while let Ok(frame) = controller.frame_rx.recv() {
        received.push((frame.on_count, frame.off_count, frame.window_end_us));
    }
    controller
        .shutdown()
        .expect("batch pipeline should stop cleanly");

    assert_eq!(received.len(), 2);
    assert_eq!(received[0], (2, 1, 5_100));
    assert_eq!(received[1], (1, 1, 16_000));
}

#[test]
fn accumulate_compact_frame_builds_matching_polarity_planes() {
    let events = vec![
        CompactEvent::new(1, 2, 10, 1),
        CompactEvent::new(1, 2, 11, 1),
        CompactEvent::new(3, 1, 12, 0),
        CompactEvent::new(9, 9, 13, 1), // out-of-bounds for 4x4, should be ignored
    ];
    let frame = accumulate_compact_frame(&events, &[], 4, 4, 10, 20, false);
    assert_eq!(frame.on_count, 2);
    assert_eq!(frame.off_count, 1);
    assert_eq!(frame.pixels[2 * 4 + 1], 2);
    assert_eq!(frame.pixels_on[2 * 4 + 1], 2);
    assert_eq!(frame.pixels_off[4 + 3], 1);
    assert_eq!(frame.pixels[4 + 3], 1);
}

#[test]
fn live_event_source_registers_and_drains_lossless_cursor() {
    let source = LiveEventSource::with_capacity(64);
    let cursor = source.register_cursor(
        "integration-test",
        CursorPolicy::Lossless {
            backpressure: BackpressureBehavior::FailLoud,
        },
    );

    let events = [
        CdEvent {
            x: 1,
            y: 1,
            timestamp: 100,
            polarity: true,
        },
        CdEvent {
            x: 2,
            y: 2,
            timestamp: 200,
            polarity: false,
        },
    ];
    let range = source
        .append_cd_frame(&events, 100, 200)
        .expect("append should succeed");
    assert_eq!(range, 0..2);

    let drained = source
        .drain_cursor_frames(cursor)
        .expect("drain should succeed");
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].events.len(), 2);
    assert_eq!(source.cursor_next_event_idx(cursor), Some(2));
    assert!(source.unregister_cursor(cursor).is_some());
}
