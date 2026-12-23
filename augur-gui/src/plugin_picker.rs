//! "Add Plugins": choose plugins from the catalog and install them.
//!
//! Opens by itself once, on the first start, and stays available from the
//! Plugins menu. Nothing is downloaded before the user clicks Install.

/// What the application has to do after a frame of the picker.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PickerOutput {
    /// Manifest ids of plugins that were just placed in the plugin folder.
    pub(crate) installed: Vec<String>,
}

#[cfg(feature = "self-update")]
pub(crate) use enabled::PluginPicker;

#[cfg(not(feature = "self-update"))]
pub(crate) use disabled::PluginPicker;

#[cfg(not(feature = "self-update"))]
mod disabled {
    use super::PickerOutput;

    /// Builds without the updater cannot download plugins.
    #[derive(Default)]
    pub(crate) struct PluginPicker;

    impl PluginPicker {
        pub(crate) fn new(_seen: bool) -> Self {
            Self
        }

        pub(crate) const fn is_available(&self) -> bool {
            false
        }

        pub(crate) const fn seen(&self) -> bool {
            false
        }

        pub(crate) fn open(&mut self) {}

        pub(crate) fn open_on_first_start(&mut self, _present: &[String]) {}

        pub(crate) fn show(
            &mut self,
            _ctx: &egui::Context,
            _plugins_dir: &std::path::Path,
            _present: &[String],
        ) -> PickerOutput {
            PickerOutput::default()
        }
    }
}

#[cfg(feature = "self-update")]
mod enabled {
    use std::path::{Path, PathBuf};

    use augur_update::{CatalogPlugin, PLUGIN_CATALOG};
    use crossbeam_channel::{unbounded, Receiver, Sender};

    use super::PickerOutput;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum RowState {
        Offered,
        Installing,
        Installed(String),
        Failed(String),
    }

    struct Row {
        plugin: &'static CatalogPlugin,
        selected: bool,
        state: RowState,
    }

    struct Finished {
        id: &'static str,
        result: Result<String, String>,
    }

    pub(crate) struct PluginPicker {
        open: bool,
        /// The user has seen the picker, so it does not open by itself again.
        seen: bool,
        rows: Vec<Row>,
        sender: Sender<Finished>,
        inbox: Receiver<Finished>,
    }

    impl PluginPicker {
        pub(crate) fn new(seen: bool) -> Self {
            let (sender, inbox) = unbounded();
            Self {
                open: false,
                seen,
                rows: PLUGIN_CATALOG
                    .iter()
                    .map(|plugin| Row {
                        plugin,
                        selected: plugin.recommended,
                        state: RowState::Offered,
                    })
                    .collect(),
                sender,
                inbox,
            }
        }

        pub(crate) fn is_available(&self) -> bool {
            augur_update::downloads_enabled()
        }

        pub(crate) const fn seen(&self) -> bool {
            self.seen
        }

        pub(crate) fn open(&mut self) {
            self.open = true;
        }

        /// Open once per computer, unless every offered plugin is there already.
        pub(crate) fn open_on_first_start(&mut self, present: &[String]) {
            if self.seen || self.open || !self.is_available() {
                return;
            }
            if self.rows.iter().all(|row| is_present(row.plugin, present)) {
                self.seen = true;
            } else {
                self.open = true;
            }
        }

        /// Draw the window and collect finished installations. `present` holds
        /// the manifest ids of all plugins in the plugin folder.
        pub(crate) fn show(
            &mut self,
            ctx: &egui::Context,
            plugins_dir: &Path,
            present: &[String],
        ) -> PickerOutput {
            let mut output = PickerOutput::default();
            while let Ok(finished) = self.inbox.try_recv() {
                let Some(row) = self
                    .rows
                    .iter_mut()
                    .find(|row| row.plugin.id == finished.id)
                else {
                    continue;
                };
                row.state = match finished.result {
                    Ok(version) => {
                        output.installed.push(finished.id.to_owned());
                        RowState::Installed(version)
                    }
                    Err(error) => RowState::Failed(error),
                };
            }
            if !self.open {
                return output;
            }

            let first_time = !self.seen;
            let title = if first_time {
                "Welcome to AugurRS"
            } else {
                "Add Plugins"
            };
            let mut open = true;
            let mut close = false;
            let mut install = false;
            egui::Window::new(crate::theme::window_title(title))
                .id(egui::Id::new("plugin_picker"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(440.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    (install, close) = self.contents(ui, present, first_time);
                });
            if install {
                self.install_selected(ctx, plugins_dir, present);
            }
            if close || !open {
                self.open = false;
                self.seen = true;
            }
            output
        }

        fn contents(
            &mut self,
            ui: &mut egui::Ui,
            present: &[String],
            first_time: bool,
        ) -> (bool, bool) {
            ui.label(if first_time {
                "Which plugins would you like to use? You can add more at any time in the Plugins \
                 menu."
            } else {
                "Choose the plugins you want to install."
            });
            ui.add_space(crate::theme::sp::SP_2);

            for row in &mut self.rows {
                row_ui(ui, row, is_present(row.plugin, present));
                ui.add_space(crate::theme::sp::SP_1);
            }

            let installing = self
                .rows
                .iter()
                .any(|row| row.state == RowState::Installing);
            let selected = self
                .rows
                .iter()
                .filter(|row| wants_install(row, present))
                .count();
            let retry = self
                .rows
                .iter()
                .any(|row| wants_install(row, present) && matches!(row.state, RowState::Failed(_)));
            let installed_now = self
                .rows
                .iter()
                .any(|row| matches!(row.state, RowState::Installed(_)));

            ui.add_space(crate::theme::sp::SP_1);
            ui.weak("Downloaded from GitHub and verified before installation.");
            ui.add_space(crate::theme::sp::SP_2);
            let (mut install, mut close) = (false, false);
            ui.horizontal(|ui| {
                if installing {
                    ui.spinner();
                    ui.label("Installing…");
                    return;
                }
                if selected > 0 {
                    let label = match (retry, selected) {
                        (true, _) => "Try Again".to_owned(),
                        (false, 1) => "Install 1 Plugin".to_owned(),
                        (false, count) => format!("Install {count} Plugins"),
                    };
                    install = ui.add(crate::theme::primary_button(&label)).clicked();
                }
                let label = if installed_now {
                    "Done"
                } else if first_time && present.is_empty() {
                    "Continue Without Plugins"
                } else {
                    "Close"
                };
                close = if installed_now && selected == 0 {
                    ui.add(crate::theme::primary_button(label)).clicked()
                } else {
                    ui.button(label).clicked()
                };
            });
            (install, close)
        }

        fn install_selected(
            &mut self,
            ctx: &egui::Context,
            plugins_dir: &Path,
            present: &[String],
        ) {
            for row in &mut self.rows {
                if !wants_install(row, present) {
                    continue;
                }
                row.state = RowState::Installing;
                let plugin = row.plugin;
                let plugins_dir: PathBuf = plugins_dir.to_path_buf();
                let sender = self.sender.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let result = augur_update::install_catalog_plugin(plugin, &plugins_dir)
                        .map(|version| version.to_string())
                        .map_err(|error| error.to_string());
                    let _ = sender.send(Finished {
                        id: plugin.id,
                        result,
                    });
                    ctx.request_repaint();
                });
            }
        }
    }

    fn is_present(plugin: &CatalogPlugin, present: &[String]) -> bool {
        present.iter().any(|id| id == plugin.id)
    }

    fn wants_install(row: &Row, present: &[String]) -> bool {
        row.selected
            && matches!(row.state, RowState::Offered | RowState::Failed(_))
            && !is_present(row.plugin, present)
    }

    fn row_ui(ui: &mut egui::Ui, row: &mut Row, present: bool) {
        use crate::theme::{chip, Tone};

        crate::theme::card_frame(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let selectable =
                    !present && matches!(row.state, RowState::Offered | RowState::Failed(_));
                let mut checked = row.selected || !selectable;
                let name = egui::RichText::new(row.plugin.name).strong();
                if ui
                    .add_enabled(selectable, egui::Checkbox::new(&mut checked, name))
                    .changed()
                {
                    row.selected = checked;
                }
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| match &row.state {
                        RowState::Installing => {
                            ui.spinner();
                        }
                        RowState::Installed(version) => {
                            chip(ui, &format!("Installed {version}"), Tone::Success);
                        }
                        _ if present => {
                            chip(ui, "Installed", Tone::Success);
                        }
                        RowState::Failed(_) => {
                            chip(ui, "Not installed", Tone::Warn);
                        }
                        RowState::Offered if row.plugin.recommended => {
                            chip(ui, "Recommended", Tone::Info);
                        }
                        RowState::Offered => {}
                    },
                );
            });
            ui.weak(row.plugin.summary);
            if let RowState::Failed(error) = &row.state {
                ui.colored_label(ui.visuals().warn_fg_color, sentence(error));
            }
        });
    }

    fn sentence(text: &str) -> String {
        let mut letters = text.chars();
        let first = letters.next().map(|first| first.to_uppercase().to_string());
        format!("{}{}.", first.unwrap_or_default(), letters.as_str())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn id(recommended: bool) -> String {
            PLUGIN_CATALOG
                .iter()
                .find(|plugin| plugin.recommended == recommended)
                .unwrap()
                .id
                .to_owned()
        }

        fn finish(picker: &PluginPicker, result: Result<&str, &str>) {
            picker
                .sender
                .send(Finished {
                    id: PLUGIN_CATALOG[0].id,
                    result: result.map(str::to_owned).map_err(str::to_owned),
                })
                .unwrap();
        }

        #[test]
        fn opens_once_and_preselects_only_the_recommended_plugin() {
            let mut picker = PluginPicker::new(false);
            picker.open_on_first_start(&[]);
            assert!(picker.open);
            let selected: Vec<_> = picker
                .rows
                .iter()
                .filter(|row| wants_install(row, &[]))
                .map(|row| row.plugin.id)
                .collect();
            assert_eq!(selected, [id(true)]);

            let mut later = PluginPicker::new(true);
            later.open_on_first_start(&[]);
            assert!(!later.open);
        }

        #[test]
        fn stays_closed_when_everything_is_installed() {
            let all: Vec<_> = PLUGIN_CATALOG
                .iter()
                .map(|plugin| plugin.id.to_owned())
                .collect();
            let mut picker = PluginPicker::new(false);
            picker.open_on_first_start(&all);
            assert!(!picker.open);
            assert!(picker.seen());
        }

        #[test]
        fn reports_an_installation_once_and_offers_a_failed_one_again() {
            let mut picker = PluginPicker::new(true);
            let ctx = egui::Context::default();
            let dir = Path::new("unused");

            finish(&picker, Err("offline"));
            assert_eq!(picker.show(&ctx, dir, &[]), PickerOutput::default());
            assert!(wants_install(&picker.rows[0], &[]));

            finish(&picker, Ok("0.3.0"));
            assert_eq!(
                picker.show(&ctx, dir, &[]).installed,
                [PLUGIN_CATALOG[0].id]
            );
            assert_eq!(picker.show(&ctx, dir, &[]), PickerOutput::default());
            assert!(!wants_install(&picker.rows[0], &[]));
        }

        #[test]
        fn an_installed_plugin_is_never_downloaded_again() {
            let picker = PluginPicker::new(true);
            assert!(!wants_install(&picker.rows[0], &[id(true)]));
        }
    }
}
