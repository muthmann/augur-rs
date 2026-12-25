//! Every keyboard shortcut of the application, in one place.
//!
//! The handlers, the menus, the tooltips, and the shortcut sheet in the help
//! window all read this list, so a shortcut cannot be shown without working,
//! work without being shown, or carry the wrong modifier on Windows and Linux.

use egui::{Key, Modifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shortcut {
    OpenRecording,
    StartPreview,
    Record,
    Stop,
    ToggleSettingsPanel,
    ToggleAnalysisPanel,
    Layout2d,
    LayoutSplit,
    Layout3d,
    LinkRoi,
    FocusSelection,
    Cancel,
    DeleteAnnotation,
    PlayPause,
    StepBack,
    StepForward,
    Help,
    AllKeys,
}

/// Shortcuts by the place in the help window that lists them.
pub(crate) const GROUPS: &[(&str, &[Shortcut])] = &[
    (
        "Camera and files",
        &[
            Shortcut::OpenRecording,
            Shortcut::StartPreview,
            Shortcut::Record,
            Shortcut::Stop,
        ],
    ),
    (
        "Window",
        &[
            Shortcut::ToggleSettingsPanel,
            Shortcut::ToggleAnalysisPanel,
            Shortcut::Layout2d,
            Shortcut::LayoutSplit,
            Shortcut::Layout3d,
        ],
    ),
    (
        "Selection and tools",
        &[
            Shortcut::LinkRoi,
            Shortcut::FocusSelection,
            Shortcut::Cancel,
            Shortcut::DeleteAnnotation,
        ],
    ),
    (
        "Replay",
        &[
            Shortcut::PlayPause,
            Shortcut::StepBack,
            Shortcut::StepForward,
        ],
    ),
    ("Help", &[Shortcut::Help, Shortcut::AllKeys]),
];

impl Shortcut {
    fn keys(self) -> &'static [Key] {
        match self {
            Self::OpenRecording => &[Key::O],
            Self::StartPreview => &[Key::P],
            Self::Record => &[Key::R],
            Self::Stop => &[Key::Period],
            Self::ToggleSettingsPanel => &[Key::B],
            Self::ToggleAnalysisPanel => &[Key::J],
            Self::Layout2d => &[Key::Num1],
            Self::LayoutSplit => &[Key::Num2],
            Self::Layout3d => &[Key::Num3],
            Self::LinkRoi => &[Key::L],
            Self::FocusSelection => &[Key::F],
            Self::Cancel => &[Key::Escape],
            Self::DeleteAnnotation => &[Key::Delete, Key::Backspace],
            Self::PlayPause => &[Key::Space],
            Self::StepBack => &[Key::ArrowLeft],
            Self::StepForward => &[Key::ArrowRight],
            Self::Help => &[Key::F1],
            Self::AllKeys => &[Key::Questionmark],
        }
    }

    /// `COMMAND` is the command key on macOS and Ctrl elsewhere.
    fn modifiers(self) -> Modifiers {
        match self {
            Self::OpenRecording
            | Self::StartPreview
            | Self::Record
            | Self::Stop
            | Self::ToggleSettingsPanel
            | Self::ToggleAnalysisPanel => Modifiers::COMMAND,
            _ => Modifiers::NONE,
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::OpenRecording => "Open a recording",
            Self::StartPreview => "Start the preview",
            Self::Record => "Start a recording",
            Self::Stop => "Stop",
            Self::ToggleSettingsPanel => "Show or hide the camera settings",
            Self::ToggleAnalysisPanel => "Show or hide the analysis panel",
            Self::Layout2d => "2D layout",
            Self::LayoutSplit => "Split layout",
            Self::Layout3d => "3D layout",
            Self::LinkRoi => "Link the 2D ROI to the 3D view and the tables",
            Self::FocusSelection => "Center the selected point in 3D",
            Self::Cancel => {
                "Close the front window, leave the active tool, or clear the linked selection"
            }
            Self::DeleteAnnotation => "Remove the selected annotation",
            Self::PlayPause => "Play or pause",
            Self::StepBack => "One frame back",
            Self::StepForward => "One frame forward",
            Self::Help => "Open the help",
            Self::AllKeys => "Show all shortcuts",
        }
    }

    /// The text on this computer's keyboard, such as `⌘P` or `Ctrl+P`.
    pub(crate) fn label(self, ctx: &egui::Context) -> String {
        self.label_for(ctx.os().is_mac())
    }

    pub(crate) fn label_for(self, is_mac: bool) -> String {
        let prefix = match (self.modifiers().command, is_mac) {
            (false, _) => "",
            (true, true) => "\u{2318}",
            (true, false) => "Ctrl+",
        };
        self.keys()
            .iter()
            .map(|key| format!("{prefix}{}", key_label(*key)))
            .collect::<Vec<_>>()
            .join(" / ")
    }

    /// Tooltip of a control this shortcut also triggers.
    pub(crate) fn hint(self, ctx: &egui::Context, text: &str) -> String {
        format!("{text}  ({})", self.label(ctx))
    }

    /// How often the shortcut was pressed since the last frame. Consumes it.
    ///
    /// Zero while a text field or another control has the keyboard: a key typed
    /// there belongs to that control. Help is the exception.
    pub(crate) fn press_count(self, ctx: &egui::Context) -> usize {
        if self != Self::Help && ctx.egui_wants_keyboard_input() {
            return 0;
        }
        ctx.input_mut(|input| {
            self.keys()
                .iter()
                .map(|key| input.count_and_consume_key(self.modifiers(), *key))
                .sum()
        })
    }

    pub(crate) fn pressed(self, ctx: &egui::Context) -> bool {
        self.press_count(ctx) > 0
    }
}

fn key_label(key: Key) -> &'static str {
    match key {
        Key::Escape => "Esc",
        // egui's own arrow glyphs are missing in the application font.
        Key::ArrowLeft => "\u{2190}",
        Key::ArrowRight => "\u{2192}",
        _ => key.symbol_or_name(),
    }
}

#[cfg(test)]
pub(crate) fn press(key: Key, modifiers: Modifiers) -> egui::RawInput {
    egui::RawInput {
        modifiers,
        events: vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }],
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<Shortcut> {
        GROUPS
            .iter()
            .flat_map(|(_, shortcuts)| shortcuts.iter().copied())
            .collect()
    }

    #[test]
    fn labels_name_the_modifier_of_the_platform() {
        assert_eq!(Shortcut::OpenRecording.label_for(true), "\u{2318}O");
        assert_eq!(Shortcut::OpenRecording.label_for(false), "Ctrl+O");
        assert_eq!(Shortcut::ToggleAnalysisPanel.label_for(true), "\u{2318}J");
        assert_eq!(Shortcut::LinkRoi.label_for(true), "L");
        assert_eq!(
            Shortcut::DeleteAnnotation.label_for(false),
            "Delete / Backspace"
        );
    }

    #[test]
    fn no_two_shortcuts_share_a_key() {
        let mut seen = Vec::new();
        for shortcut in all() {
            for key in shortcut.keys() {
                let combination = (shortcut.modifiers(), *key);
                assert!(!seen.contains(&combination), "{shortcut:?} is taken");
                seen.push(combination);
            }
        }
    }

    #[test]
    fn every_shortcut_reacts_to_its_keys() {
        for shortcut in all() {
            for key in shortcut.keys() {
                let ctx = egui::Context::default();
                let mut pressed = false;
                let _ = ctx.run_ui(press(*key, shortcut.modifiers()), |ui| {
                    pressed |= shortcut.pressed(ui.ctx());
                });
                assert!(pressed, "{shortcut:?} ignores {key:?}");
            }
        }
    }

    #[test]
    fn a_key_typed_into_a_text_field_is_not_a_shortcut() {
        let ctx = egui::Context::default();
        let mut text = "run1".to_owned();
        let mut deleted = false;
        let mut frame = |input: egui::RawInput, focus: bool, deleted: &mut bool| {
            let _ = ctx.run_ui(input, |ui| {
                *deleted |= Shortcut::DeleteAnnotation.pressed(ui.ctx());
                let field = ui.text_edit_singleline(&mut text);
                if focus {
                    field.request_focus();
                }
            });
        };
        frame(egui::RawInput::default(), true, &mut deleted);
        frame(egui::RawInput::default(), false, &mut deleted);
        frame(press(Key::Backspace, Modifiers::NONE), false, &mut deleted);
        assert!(!deleted);
        assert_eq!(text, "run");
    }
}
