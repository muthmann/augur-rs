use augur_plugin_api::{
    AnalysisSeverity, EventStoreHandle, HostContext, HostOutput, Plugin, PluginFrame, PluginInput,
    SettingItem, SettingKind, SettingsSchema, SettingsSection, StatusEntry,
};

const DEFAULT_MIN_BATCH_EVENTS: u64 = 1_000;
const MAX_MIN_BATCH_EVENTS: u64 = 1_000_000;

/// A minimal event-stream monitor that reports busy accumulation windows.
#[derive(Debug)]
pub struct EventActivityPlugin {
    min_batch_events: u64,
    last_window_events: u64,
    total_events: u64,
    windows_processed: u64,
    qualifying_windows: u64,
}

impl Default for EventActivityPlugin {
    fn default() -> Self {
        Self {
            min_batch_events: DEFAULT_MIN_BATCH_EVENTS,
            last_window_events: 0,
            total_events: 0,
            windows_processed: 0,
            qualifying_windows: 0,
        }
    }
}

impl EventActivityPlugin {
    /// Record one window and return whether it meets the reporting threshold.
    fn record_window(&mut self, event_count: usize) -> bool {
        let event_count = u64::try_from(event_count).unwrap_or(u64::MAX);
        self.last_window_events = event_count;
        self.total_events = self.total_events.saturating_add(event_count);
        self.windows_processed = self.windows_processed.saturating_add(1);

        let qualifies = event_count >= self.min_batch_events;
        if qualifies {
            self.qualifying_windows = self.qualifying_windows.saturating_add(1);
        }
        qualifies
    }

    fn reset_metrics(&mut self) {
        self.last_window_events = 0;
        self.total_events = 0;
        self.windows_processed = 0;
        self.qualifying_windows = 0;
    }
}

impl Plugin for EventActivityPlugin {
    fn name(&self) -> &'static str {
        "Event Activity Monitor"
    }

    fn description(&self) -> &'static str {
        "Counts events per window and reports windows that meet a configurable threshold."
    }

    fn reset(&mut self) {
        // Keep user settings while clearing stream-dependent measurements.
        self.reset_metrics();
    }

    fn input_kind(&self) -> PluginInput {
        PluginInput::RawEvents
    }

    fn process_frame(
        &mut self,
        frame: &PluginFrame<'_>,
        output: &mut HostOutput<'_>,
        _context: &mut HostContext<'_>,
        _event_store: &EventStoreHandle<'_>,
    ) {
        if self.record_window(frame.events().len()) {
            output.add_warning(
                self.name(),
                AnalysisSeverity::Info,
                &format!(
                    "{} events in window {}; {} events total",
                    self.last_window_events, self.windows_processed, self.total_events
                ),
            );
        }
    }

    fn settings_schema(&self) -> SettingsSchema {
        SettingsSchema {
            sections: vec![SettingsSection {
                label: "Activity".into(),
                description: Some("Choose when a window produces an information message.".into()),
                default_open: true,
                items: vec![SettingItem {
                    key: "min_batch_events".into(),
                    label: "Minimum events per reported window".into(),
                    tooltip: Some(
                        "Windows below this count only update the status metrics.".into(),
                    ),
                    kind: SettingKind::I64Slider {
                        min: 1,
                        max: MAX_MIN_BATCH_EVENTS as i64,
                        default: DEFAULT_MIN_BATCH_EVENTS as i64,
                        suffix: Some("events".into()),
                    },
                }],
            }],
        }
    }

    fn get_setting(&self, key: &str) -> Option<serde_json::Value> {
        match key {
            "min_batch_events" => Some(serde_json::Value::from(self.min_batch_events)),
            _ => None,
        }
    }

    fn set_setting(&mut self, key: &str, value: serde_json::Value) -> Result<(), String> {
        if key != "min_batch_events" {
            return Err(format!("unknown setting: {key}"));
        }
        let value = value
            .as_u64()
            .ok_or_else(|| "min_batch_events must be a positive integer".to_owned())?;
        if !(1..=MAX_MIN_BATCH_EVENTS).contains(&value) {
            return Err(format!(
                "min_batch_events must be between 1 and {MAX_MIN_BATCH_EVENTS}"
            ));
        }
        self.min_batch_events = value;
        Ok(())
    }

    fn status_entries(&self) -> Vec<StatusEntry> {
        [
            ("Current window events", self.last_window_events),
            ("Cumulative events", self.total_events),
            ("Windows processed", self.windows_processed),
            ("Qualifying windows", self.qualifying_windows),
            ("Reporting threshold", self.min_batch_events),
        ]
        .into_iter()
        .map(|(label, value)| StatusEntry::LabeledValue {
            label: label.into(),
            value: value.to_string(),
            color: None,
        })
        .collect()
    }
}

augur_plugin_api::export_plugin!(EventActivityPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_windows_and_reports_only_qualifying_batches() {
        let mut plugin = EventActivityPlugin {
            min_batch_events: 3,
            ..EventActivityPlugin::default()
        };

        assert!(!plugin.record_window(2));
        assert!(plugin.record_window(3));
        assert!(plugin.record_window(5));

        assert_eq!(plugin.last_window_events, 5);
        assert_eq!(plugin.total_events, 10);
        assert_eq!(plugin.windows_processed, 3);
        assert_eq!(plugin.qualifying_windows, 2);
    }

    #[test]
    fn reset_clears_metrics_but_preserves_settings() {
        let mut plugin = EventActivityPlugin {
            min_batch_events: 7,
            ..EventActivityPlugin::default()
        };
        plugin.record_window(9);

        plugin.reset();

        assert_eq!(plugin.min_batch_events, 7);
        assert_eq!(plugin.last_window_events, 0);
        assert_eq!(plugin.total_events, 0);
        assert_eq!(plugin.windows_processed, 0);
        assert_eq!(plugin.qualifying_windows, 0);
    }

    #[test]
    fn validates_and_round_trips_the_batch_threshold() {
        let mut plugin = EventActivityPlugin::default();
        assert_eq!(
            plugin.get_setting("min_batch_events"),
            Some(serde_json::Value::from(DEFAULT_MIN_BATCH_EVENTS))
        );

        plugin
            .set_setting("min_batch_events", serde_json::Value::from(25))
            .unwrap();
        assert_eq!(plugin.min_batch_events, 25);
        assert!(plugin
            .set_setting("min_batch_events", serde_json::Value::from(0))
            .is_err());
        assert!(plugin
            .set_setting("min_batch_events", serde_json::Value::from("many"))
            .is_err());
        assert!(plugin
            .set_setting("unknown", serde_json::Value::from(1))
            .is_err());
        assert_eq!(plugin.min_batch_events, 25);
    }
}
