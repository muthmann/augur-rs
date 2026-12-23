use std::{
    cell::{Cell, UnsafeCell},
    collections::{HashMap, VecDeque},
    ops::Range,
};

use augur_core::pipeline::{LiveEventFrameBatch, LiveEventSource, PreviewFrame};
use augur_event_types::{BackpressureBehavior, CursorId, CursorPolicy};
use augur_plugin_api::{ExecutionContext, FfiCdEvent};

pub(crate) const DEFAULT_EVENT_HISTORY_BUDGET_BYTES: usize = 100 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) enum PluginEventFrameData {
    Upstream {
        source: LiveEventSource,
        event_range: Range<u64>,
    },
    Inline(Box<[FfiCdEvent]>),
}

#[derive(Debug, Clone)]
pub(crate) struct PluginEventFrame {
    pub(crate) data: PluginEventFrameData,
    pub(crate) window_start_us: u64,
    pub(crate) window_end_us: u64,
    pub(crate) byte_len: usize,
}

#[derive(Debug)]
pub struct PluginEventHistory {
    pub(crate) frames: VecDeque<PluginEventFrame>,
    pub(crate) memory_budget_bytes: usize,
    pub(crate) memory_usage_bytes: usize,
    pub(crate) upstream: Option<LiveEventSource>,
    pub(crate) upstream_cursor: Option<CursorId>,
    /// True when this history registered `upstream_cursor` itself. Borrowed
    /// cursors (e.g. the pipeline controller's) stay registered on detach so
    /// their owner can re-attach without a stale id.
    pub(crate) owns_upstream_cursor: bool,
}

impl Default for PluginEventHistory {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            memory_budget_bytes: DEFAULT_EVENT_HISTORY_BUDGET_BYTES,
            memory_usage_bytes: 0,
            upstream: None,
            upstream_cursor: None,
            owns_upstream_cursor: false,
        }
    }
}

impl PluginEventHistory {
    pub fn attach_upstream(&mut self, source: LiveEventSource, cursor: Option<CursorId>) {
        if self
            .upstream
            .as_ref()
            .is_some_and(|existing| existing.ptr_eq(&source))
        {
            if self.upstream_cursor.is_none() {
                match cursor {
                    Some(cursor) => {
                        self.upstream_cursor = Some(cursor);
                        self.owns_upstream_cursor = false;
                    }
                    None => {
                        self.upstream_cursor = Some(register_plugin_cursor(&source));
                        self.owns_upstream_cursor = true;
                    }
                }
            }
            return;
        }

        let replaces_other_source = self.upstream.is_some();
        self.detach_upstream();
        // Frames retained from the previous source describe a different
        // timeline: their windows carry that session's timestamps (a restarted
        // camera or a re-opened replay starts over), and their `Upstream`
        // payloads point at a ring nobody writes to any more. Keeping them
        // would interleave two timelines in `frames`.
        if replaces_other_source {
            self.clear();
        }
        let owns_cursor = cursor.is_none();
        let cursor = cursor.unwrap_or_else(|| register_plugin_cursor(&source));
        self.upstream = Some(source);
        self.upstream_cursor = Some(cursor);
        self.owns_upstream_cursor = owns_cursor;
    }

    pub(crate) fn attach_upstream_with_backlog(
        &mut self,
        source: LiveEventSource,
        first_event_idx: u64,
    ) -> Result<(), String> {
        self.detach_upstream();
        self.clear();
        let (cursor, batches) = match source.register_cursor_with_backlog(
            "plugin-runtime",
            CursorPolicy::Lossless {
                backpressure: BackpressureBehavior::FailLoud,
            },
            first_event_idx,
        ) {
            Ok(registered) => registered,
            Err(err) => {
                self.attach_upstream(source, None);
                return Err(format!(
                    "plugin retained history fell behind upstream events at startup: {err}"
                ));
            }
        };
        self.upstream = Some(source);
        self.upstream_cursor = Some(cursor);
        self.owns_upstream_cursor = true;
        for batch in batches {
            self.push_upstream_batch(batch);
        }
        Ok(())
    }

    pub fn detach_upstream(&mut self) {
        if let (Some(source), Some(cursor)) = (&self.upstream, self.upstream_cursor) {
            if self.owns_upstream_cursor {
                source.unregister_cursor(cursor);
            }
        }
        self.upstream = None;
        self.upstream_cursor = None;
        self.owns_upstream_cursor = false;
    }

    pub fn sync_from_upstream(&mut self) -> Result<(), String> {
        let (Some(source), Some(cursor)) = (&self.upstream, self.upstream_cursor) else {
            return Ok(());
        };
        let batches = source
            .drain_cursor_frames(cursor)
            .map_err(|err| format!("plugin retained history fell behind upstream events: {err}"))?;
        for batch in batches {
            self.push_upstream_batch(batch);
        }
        Ok(())
    }

    pub fn push_frame(&mut self, frame: &PreviewFrame) {
        let Some(event_count) = frame.event_count() else {
            return;
        };
        if event_count == 0 {
            return;
        }

        let data = match (frame.event_source.as_ref(), frame.event_range.as_ref()) {
            (Some(source), Some(event_range)) => PluginEventFrameData::Upstream {
                source: source.clone(),
                event_range: event_range.clone(),
            },
            (None, None) => {
                let Some(events) = frame.events_snapshot() else {
                    return;
                };
                PluginEventFrameData::Inline(
                    events
                        .iter()
                        .copied()
                        .map(FfiCdEvent::from)
                        .collect::<Box<[FfiCdEvent]>>(),
                )
            }
            _ => {
                eprintln!("inconsistent upstream metadata: event_source and event_range must both be present or both absent");
                return;
            }
        };

        let byte_len = event_count.saturating_mul(std::mem::size_of::<FfiCdEvent>());
        self.push_retained_frame(PluginEventFrame {
            data,
            window_start_us: frame.window_start_us,
            window_end_us: frame.window_end_us,
            byte_len,
        });
    }

    pub(crate) fn push_upstream_batch(&mut self, batch: LiveEventFrameBatch) {
        if batch.events.is_empty() {
            return;
        }
        let byte_len = batch
            .events
            .len()
            .saturating_mul(std::mem::size_of::<FfiCdEvent>());
        self.push_retained_frame(PluginEventFrame {
            data: PluginEventFrameData::Inline(batch.events.into_boxed_slice()),
            window_start_us: batch.window_start_us,
            window_end_us: batch.window_end_us,
            byte_len,
        });
    }

    /// Appends a frame, keeping `frames` ordered by window.
    ///
    /// The ordering is a hard invariant: `frame_range_for_timestamps` binary
    /// searches over it and plugins walk the returned index range as a
    /// timeline. A frame whose window opens before the newest retained one
    /// belongs to a different timeline — a source switch, a backward seek, or
    /// a sensor timestamp reset — so the pre-jump history is dropped instead
    /// of being interleaved with it. Dropping unreachable history silently
    /// matches how the memory budget evicts frames.
    pub(crate) fn push_retained_frame(&mut self, frame: PluginEventFrame) {
        if self.frames.back().is_some_and(|newest| {
            frame.window_start_us < newest.window_start_us
                || frame.window_end_us < newest.window_end_us
        }) {
            self.clear();
        }
        let byte_len = frame.byte_len;
        self.frames.push_back(frame);
        self.memory_usage_bytes = self.memory_usage_bytes.saturating_add(byte_len);
        self.enforce_memory_budget();
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn oldest_timestamp_us(&self) -> Option<u64> {
        self.frames.front().map(|frame| frame.window_start_us)
    }

    pub fn frame_window(&self, index: usize) -> Option<(u64, u64)> {
        let frame = self.frames.get(index)?;
        Some((frame.window_start_us, frame.window_end_us))
    }

    pub fn materialize_frame(&self, index: usize) -> Option<Box<[FfiCdEvent]>> {
        let frame = self.frames.get(index)?;
        match &frame.data {
            PluginEventFrameData::Upstream {
                source,
                event_range,
            } => {
                let events = source.compact_events_for_range(event_range.clone())?;
                Some(events.into_boxed_slice())
            }
            PluginEventFrameData::Inline(events) => Some(events.clone()),
        }
    }

    /// Retained frames are ordered by window (see `push_retained_frame`), so
    /// the bounds can be binary searched. This runs on the plugin FFI callback
    /// path, where a panic would cross an `extern "C"` boundary and abort the
    /// process: the ordering is established on insertion, never asserted here.
    pub fn frame_range_for_timestamps(
        &self,
        start_timestamp_us: u64,
        end_timestamp_us: u64,
    ) -> Option<(usize, usize)> {
        if self.frames.is_empty() || start_timestamp_us > end_timestamp_us {
            return None;
        }

        let start_index = self.first_frame_with_window_end_at_or_after(start_timestamp_us)?;
        let end_index = self.first_frame_with_window_start_after(end_timestamp_us);
        if start_index >= end_index {
            None
        } else {
            Some((start_index, end_index))
        }
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.memory_usage_bytes = 0;
    }

    pub fn set_memory_budget(&mut self, memory_budget_bytes: usize) {
        self.memory_budget_bytes = memory_budget_bytes;
        self.enforce_memory_budget();
    }

    pub fn memory_budget_bytes(&self) -> usize {
        self.memory_budget_bytes
    }

    pub fn memory_usage_bytes(&self) -> usize {
        self.memory_usage_bytes
    }

    pub(crate) fn first_frame_with_window_end_at_or_after(
        &self,
        timestamp_us: u64,
    ) -> Option<usize> {
        let mut left = 0usize;
        let mut right = self.frames.len();
        while left < right {
            let mid = left + (right - left) / 2;
            if self.frames[mid].window_end_us < timestamp_us {
                left = mid + 1;
            } else {
                right = mid;
            }
        }

        (left < self.frames.len()).then_some(left)
    }

    pub(crate) fn first_frame_with_window_start_after(&self, timestamp_us: u64) -> usize {
        let mut left = 0usize;
        let mut right = self.frames.len();
        while left < right {
            let mid = left + (right - left) / 2;
            if self.frames[mid].window_start_us <= timestamp_us {
                left = mid + 1;
            } else {
                right = mid;
            }
        }

        left
    }

    pub(crate) fn enforce_memory_budget(&mut self) {
        while self.frames.len() > 1 && self.memory_usage_bytes > self.memory_budget_bytes {
            let Some(frame) = self.frames.pop_front() else {
                break;
            };
            self.memory_usage_bytes = self.memory_usage_bytes.saturating_sub(frame.byte_len);
        }
    }
}

impl Drop for PluginEventHistory {
    fn drop(&mut self) {
        self.detach_upstream();
    }
}

pub(crate) fn register_plugin_cursor(source: &LiveEventSource) -> CursorId {
    source.register_cursor(
        "plugin-runtime",
        CursorPolicy::Lossless {
            backpressure: BackpressureBehavior::FailLoud,
        },
    )
}

/// Caches ring-backed history frames materialized for plugin FFI reads,
/// shared by every plugin call of one analysis pass so N retained-history
/// plugins decode each frame once instead of N times.
///
/// # Safety
/// `!Sync` by construction (`UnsafeCell`); only accessed from
/// `frame_at_callback`, which runs synchronously and non-reentrantly during
/// `process_frame`. Callers must use a fresh cache per analysis pass —
/// frame indexes shift when the history evicts between passes.
#[derive(Default)]
pub struct EventHistoryMaterializationCache {
    pub(crate) frames: UnsafeCell<HashMap<usize, Box<[FfiCdEvent]>>>,
    pub(crate) borrowed_bytes: Cell<u64>,
    pub(crate) copied_bytes: Cell<u64>,
}

impl EventHistoryMaterializationCache {
    /// Call-scoped retained-history traffic, useful for copy-volume profiling.
    pub fn read_stats(&self) -> EventHistoryReadStats {
        EventHistoryReadStats {
            borrowed_bytes: self.borrowed_bytes.get(),
            copied_bytes: self.copied_bytes.get(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventHistoryReadStats {
    pub borrowed_bytes: u64,
    pub copied_bytes: u64,
}

/// Retained-history inputs shared by every plugin call of one analysis pass.
pub struct AnalysisPassContext<'a> {
    pub event_store: &'a PluginEventHistory,
    pub history_cache: &'a EventHistoryMaterializationCache,
    /// Execution mode / effects gate for this pass, delivered to plugins
    /// through `HostContext::execution()`.
    pub execution: &'a ExecutionContext,
}

pub(crate) struct EventStoreBridge<'a> {
    pub(crate) store: &'a PluginEventHistory,
    pub(crate) cache: &'a EventHistoryMaterializationCache,
}
