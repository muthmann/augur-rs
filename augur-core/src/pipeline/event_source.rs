use std::{
    ops::Range,
    sync::{Arc, Mutex},
};

use augur_event_types::{
    CompactEvent, ConsumerCursor, CursorId, CursorPolicy, EventChunk, EventRing, EventSource,
    FetchError, FrameWindowEntry, RingAppendError,
};

use super::{CdEvent, DEFAULT_EVENT_RING_CAPACITY_EVENTS};

#[derive(Debug, Clone)]
pub struct LiveEventSource {
    ring: Arc<Mutex<EventRing>>,
    capacity_events: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveEventFrameBatch {
    pub events: Vec<CompactEvent>,
    pub event_range: Range<u64>,
    pub window_start_us: u64,
    pub window_end_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorDrainError {
    MissingCursor,
    OutOfTimeline,
}

impl std::fmt::Display for CursorDrainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingCursor => f.write_str("event cursor is not registered"),
            Self::OutOfTimeline => f.write_str("event cursor points outside the resident timeline"),
        }
    }
}

impl std::error::Error for CursorDrainError {}

impl LiveEventSource {
    pub fn with_capacity(capacity_events: usize) -> Self {
        let capacity_events = capacity_events.max(1);
        Self {
            ring: Arc::new(Mutex::new(EventRing::with_capacity(capacity_events))),
            capacity_events,
        }
    }

    pub fn capacity_events(&self) -> usize {
        self.capacity_events
    }

    fn lock_ring(&self) -> std::sync::MutexGuard<'_, EventRing> {
        self.ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.ring, &other.ring)
    }

    pub fn next_event_idx(&self) -> u64 {
        self.lock_ring().next_event_idx()
    }

    pub fn append_cd_frame(
        &self,
        events: &[CdEvent],
        window_start_us: u64,
        window_end_us: u64,
    ) -> std::result::Result<Range<u64>, RingAppendError> {
        let compact_events: Vec<_> = events.iter().copied().map(CompactEvent::from).collect();
        let mut ring = self.lock_ring();
        let handle = ring.append_frame(&compact_events, window_start_us, window_end_us)?;
        debug_assert!(
            ring.resident_byte_count()
                <= self
                    .capacity_events
                    .saturating_mul(std::mem::size_of::<CompactEvent>())
        );
        Ok(handle.first_event_idx..handle.first_event_idx + u64::from(handle.event_count))
    }

    pub fn register_cursor(&self, label: impl Into<String>, policy: CursorPolicy) -> CursorId {
        self.lock_ring().register_cursor(label, policy)
    }

    pub fn unregister_cursor(&self, id: CursorId) -> Option<ConsumerCursor> {
        self.lock_ring().unregister_cursor(id)
    }

    /// Atomically snapshots resident whole frames from `first_event_idx` and
    /// registers future delivery at the same live head. No ring lock or capture
    /// allocation remains borrowed after this call. A missing prefix is reported
    /// instead of silently skipping history while a consumer starts.
    pub fn register_cursor_with_backlog(
        &self,
        label: impl Into<String>,
        policy: CursorPolicy,
        first_event_idx: u64,
    ) -> std::result::Result<(CursorId, Vec<LiveEventFrameBatch>), CursorDrainError> {
        let mut ring = self.lock_ring();
        let entries = ring
            .frame_entries_from(first_event_idx)
            .ok_or(CursorDrainError::OutOfTimeline)?;
        let mut batches = Vec::with_capacity(entries.len());
        for entry in entries {
            if first_event_idx > entry.first_event_idx {
                return Err(CursorDrainError::OutOfTimeline);
            }
            let range = entry.first_event_idx..entry.end_event_idx();
            let mut events = Vec::with_capacity(entry.event_count as usize);
            if !ring.collect_event_range(range.clone(), &mut events) {
                return Err(CursorDrainError::OutOfTimeline);
            }
            batches.push(LiveEventFrameBatch {
                events,
                event_range: range,
                window_start_us: entry.window_start_us,
                window_end_us: entry.window_end_us,
            });
        }
        let cursor = ring.register_cursor(label, policy);
        Ok((cursor, batches))
    }

    pub fn advance_cursor(&self, id: CursorId, next_event_idx: u64) -> bool {
        self.lock_ring().advance_cursor(id, next_event_idx)
    }

    pub fn cursor_next_event_idx(&self, id: CursorId) -> Option<u64> {
        self.lock_ring()
            .cursor(id)
            .map(ConsumerCursor::next_event_idx)
    }

    pub fn frame_entries_from(&self, next_event_idx: u64) -> Option<Vec<FrameWindowEntry>> {
        self.lock_ring().frame_entries_from(next_event_idx)
    }

    /// All frame windows currently resident in the ring, oldest first.
    pub fn retained_frame_entries(&self) -> Vec<FrameWindowEntry> {
        self.lock_ring().frame_index().entries().cloned().collect()
    }

    pub fn drain_cursor_frames(
        &self,
        cursor: CursorId,
    ) -> std::result::Result<Vec<LiveEventFrameBatch>, CursorDrainError> {
        let mut compact_events = Vec::new();
        let mut batches = Vec::new();
        let mut newest_drained_idx = None;
        let ring = self.lock_ring();
        let next_event_idx = ring
            .cursor(cursor)
            .ok_or(CursorDrainError::MissingCursor)?
            .next_event_idx();
        let entries = ring
            .frame_entries_from(next_event_idx)
            .ok_or(CursorDrainError::OutOfTimeline)?;

        for entry in entries {
            if next_event_idx > entry.first_event_idx {
                return Err(CursorDrainError::OutOfTimeline);
            }
            let range = entry.first_event_idx..entry.end_event_idx();
            if !ring.collect_event_range(range.clone(), &mut compact_events) {
                return Err(CursorDrainError::OutOfTimeline);
            }
            newest_drained_idx = Some(range.end);
            batches.push(LiveEventFrameBatch {
                events: std::mem::take(&mut compact_events),
                event_range: range,
                window_start_us: entry.window_start_us,
                window_end_us: entry.window_end_us,
            });
        }

        if let Some(next) = newest_drained_idx {
            ring.advance_cursor(cursor, next);
        }
        Ok(batches)
    }

    /// Visits every event in `range` under one ring lock without allocating.
    /// Returns false (visiting nothing) when the range is no longer resident.
    pub fn for_each_compact_event_in_range(
        &self,
        range: Range<u64>,
        mut visit: impl FnMut(CompactEvent),
    ) -> bool {
        self.lock_ring().for_each_slice_in_range(range, |slice| {
            for event in slice {
                visit(*event);
            }
        })
    }

    pub fn compact_events_for_range(&self, range: Range<u64>) -> Option<Vec<CompactEvent>> {
        let mut events = Vec::new();
        if !self.lock_ring().collect_event_range(range, &mut events) {
            return None;
        }
        Some(events)
    }

    pub fn events_for_range(&self, range: Range<u64>) -> Option<Vec<CdEvent>> {
        let compact_events = self.compact_events_for_range(range)?;
        Some(compact_events.into_iter().map(CdEvent::from).collect())
    }
}

impl Default for LiveEventSource {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_EVENT_RING_CAPACITY_EVENTS)
    }
}

impl EventSource for LiveEventSource {
    fn fetch_range(
        &self,
        start_us: u64,
        end_us: u64,
    ) -> std::result::Result<EventChunk, FetchError> {
        self.ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fetch_range(start_us, end_us)
    }
}
