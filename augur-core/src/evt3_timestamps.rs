pub(crate) const EVT3_TIMESTAMP_PERIOD_US: u64 = 1 << 24;

/// Maps evt3's already-unwrapped timestamps onto a replay timeline.
///
/// A decoder started partway through a recording knows its local rollover
/// count, but not the recording's absolute epoch. The first nonempty batch
/// selects one nonnegative epoch offset from the caller's expected timestamp.
/// CD events and triggers share that offset and retain independent monotonic
/// clamps, so a trigger can precede a CD event from the same batch.
#[derive(Debug, Clone, Default)]
pub(crate) struct Evt3TimestampMapper {
    expected_timestamp_us: Option<u64>,
    epoch_offset_us: u64,
    anchored: bool,
    last_cd_timestamp_us: u64,
    last_trigger_timestamp_us: u64,
}

impl Evt3TimestampMapper {
    pub(crate) fn with_expected_timestamp(expected_timestamp_us: u64) -> Self {
        Self {
            expected_timestamp_us: Some(expected_timestamp_us),
            ..Self::default()
        }
    }

    /// Anchors once to the earliest observation in the first nonempty batch.
    /// Call this before mapping either stream from that batch.
    pub(crate) fn anchor_batch(&mut self, first_cd: Option<u64>, first_trigger: Option<u64>) {
        if self.anchored {
            return;
        }
        let first_timestamp_us = match (first_cd, first_trigger) {
            (Some(cd), Some(trigger)) => cd.min(trigger),
            (Some(timestamp), None) | (None, Some(timestamp)) => timestamp,
            (None, None) => return,
        };
        if let Some(expected_timestamp_us) = self.expected_timestamp_us.take() {
            let difference = expected_timestamp_us.saturating_sub(first_timestamp_us);
            // Round the nonnegative epoch difference to the nearest period,
            // preferring the earlier epoch on a tie. Saturation avoids overflow
            // when the expected timeline approaches u64::MAX.
            let epochs = difference.saturating_add(EVT3_TIMESTAMP_PERIOD_US / 2 - 1)
                / EVT3_TIMESTAMP_PERIOD_US;
            self.epoch_offset_us = epochs * EVT3_TIMESTAMP_PERIOD_US;
        }
        self.anchored = true;
    }

    pub(crate) fn map_cd(&mut self, native_timestamp_us: u64) -> u64 {
        debug_assert!(self.anchored, "anchor the batch before mapping its events");
        self.last_cd_timestamp_us = native_timestamp_us
            .saturating_add(self.epoch_offset_us)
            .max(self.last_cd_timestamp_us);
        self.last_cd_timestamp_us
    }

    pub(crate) fn map_trigger(&mut self, native_timestamp_us: u64) -> u64 {
        debug_assert!(self.anchored, "anchor the batch before mapping its events");
        self.last_trigger_timestamp_us = native_timestamp_us
            .saturating_add(self.epoch_offset_us)
            .max(self.last_trigger_timestamp_us);
        self.last_trigger_timestamp_us
    }
}

#[cfg(test)]
mod tests {
    use super::{Evt3TimestampMapper, EVT3_TIMESTAMP_PERIOD_US as PERIOD};

    #[test]
    fn preserves_native_timestamps_and_repeated_values_after_multiple_rollovers() {
        let mut mapper = Evt3TimestampMapper::default();
        mapper.anchor_batch(Some(2 * PERIOD + 32), Some(2 * PERIOD + 16));

        assert_eq!(mapper.map_cd(2 * PERIOD + 32), 2 * PERIOD + 32);
        assert_eq!(mapper.map_cd(2 * PERIOD + 32), 2 * PERIOD + 32);
        assert_eq!(mapper.map_cd(3 * PERIOD + 64), 3 * PERIOD + 64);
        assert_eq!(mapper.map_trigger(2 * PERIOD + 16), 2 * PERIOD + 16);
        assert_eq!(mapper.map_trigger(5 * PERIOD + 4), 5 * PERIOD + 4);
    }

    #[test]
    fn aligns_the_first_batch_to_the_nearest_expected_epoch_once() {
        let mut mapper = Evt3TimestampMapper::with_expected_timestamp(3 * PERIOD + 64);
        mapper.anchor_batch(None, None);
        mapper.anchor_batch(Some(32), None);

        assert_eq!(mapper.map_cd(32), 3 * PERIOD + 32);
        assert_eq!(mapper.map_cd(32), 3 * PERIOD + 32);
        mapper.anchor_batch(Some(PERIOD + 32), None);
        assert_eq!(mapper.map_cd(PERIOD + 32), 4 * PERIOD + 32);
    }

    #[test]
    fn anchors_to_a_trigger_before_the_batchs_first_cd_event() {
        let mut mapper = Evt3TimestampMapper::with_expected_timestamp(PERIOD + 16);
        mapper.anchor_batch(Some(PERIOD + 32), Some(16));

        assert_eq!(mapper.map_cd(PERIOD + 32), 2 * PERIOD + 32);
        assert_eq!(mapper.map_trigger(16), PERIOD + 16);
    }

    #[test]
    fn trigger_only_batches_anchor_before_the_first_cd_event() {
        let mut mapper = Evt3TimestampMapper::with_expected_timestamp(4 * PERIOD);
        mapper.anchor_batch(None, Some(PERIOD + 16));
        assert_eq!(mapper.map_trigger(PERIOD + 16), 4 * PERIOD + 16);
        assert_eq!(mapper.map_trigger(3 * PERIOD + 8), 6 * PERIOD + 8);

        mapper.anchor_batch(Some(4 * PERIOD + 32), None);
        assert_eq!(mapper.map_cd(4 * PERIOD + 32), 7 * PERIOD + 32);
    }

    #[test]
    fn clamps_regressions_independently_without_counting_another_rollover() {
        let mut mapper = Evt3TimestampMapper::default();
        mapper.anchor_batch(Some(PERIOD + 100), Some(50));

        assert_eq!(mapper.map_cd(PERIOD + 100), PERIOD + 100);
        assert_eq!(mapper.map_cd(12), PERIOD + 100);
        assert_eq!(mapper.map_trigger(50), 50);
        assert_eq!(mapper.map_trigger(20), 50);
        assert_eq!(mapper.map_cd(PERIOD + 101), PERIOD + 101);
    }

    #[test]
    fn does_not_add_an_epoch_already_present_in_native_timestamps() {
        let mut mapper = Evt3TimestampMapper::with_expected_timestamp(2 * PERIOD + 64);
        mapper.anchor_batch(Some(2 * PERIOD + 32), None);
        assert_eq!(mapper.map_cd(2 * PERIOD + 32), 2 * PERIOD + 32);
        assert_eq!(mapper.map_cd(2 * PERIOD + 33), 2 * PERIOD + 33);

        let mut earlier_hint = Evt3TimestampMapper::with_expected_timestamp(PERIOD);
        earlier_hint.anchor_batch(Some(2 * PERIOD + 32), None);
        assert_eq!(earlier_hint.map_cd(2 * PERIOD + 32), 2 * PERIOD + 32);
    }

    #[test]
    fn chooses_the_nearest_epoch_with_earlier_ties() {
        for (expected, offset) in [
            (PERIOD / 2, 0),
            (PERIOD / 2 + 1, PERIOD),
            (2 * PERIOD - 1, 2 * PERIOD),
        ] {
            let mut mapper = Evt3TimestampMapper::with_expected_timestamp(expected);
            mapper.anchor_batch(Some(0), None);
            assert_eq!(mapper.map_cd(0), offset);
        }
    }

    #[test]
    fn epoch_selection_and_mapping_do_not_overflow() {
        let mut mapper = Evt3TimestampMapper::with_expected_timestamp(u64::MAX);
        mapper.anchor_batch(Some(0), None);
        let offset = u64::MAX - (PERIOD - 1);
        assert_eq!(mapper.map_cd(0), offset);
        assert_eq!(mapper.map_cd(PERIOD), u64::MAX);
        assert_eq!(mapper.map_trigger(u64::MAX), u64::MAX);
    }
}
