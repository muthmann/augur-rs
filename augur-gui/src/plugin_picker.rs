//! "Add Plugins": choose plugins from the catalog, or from any GitHub
//! repository that follows the plugin template, and install them.
//!
//! Opens by itself once, on the first start, and stays available from the
//! Plugins menu. No plugin is downloaded before the user clicks Install.
//!
//! The project's plugin repository can gain plugins between two AugurRS
//! releases. They are looked up with the daily update check and when the window
//! opens, reported once, and marked "New" until the window was closed.

use std::collections::BTreeSet;

/// What the application has to do after a frame of the picker.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PickerOutput {
    /// Manifest ids of plugins that were just placed in the plugin folder.
    pub(crate) installed: Vec<String>,
}

/// What the picker remembers between two starts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct PickerMemory {
    /// The user has seen the picker, so it does not open by itself again.
    pub(crate) seen: bool,
    /// Plugins the user was told about. `None` if this was never stored.
    pub(crate) known: Option<BTreeSet<String>>,
    /// The part of `known` that is still marked "New".
    pub(crate) unseen: BTreeSet<String>,
}

#[cfg(feature = "self-update")]
pub(crate) use enabled::PluginPicker;

#[cfg(not(feature = "self-update"))]
pub(crate) use disabled::PluginPicker;

#[cfg(not(feature = "self-update"))]
mod disabled {
    use super::{PickerMemory, PickerOutput};

    /// Builds without the updater cannot download plugins.
    pub(crate) struct PluginPicker {
        memory: PickerMemory,
    }

    impl PluginPicker {
        pub(crate) fn new(memory: PickerMemory) -> Self {
            Self { memory }
        }

        pub(crate) const fn is_available(&self) -> bool {
            false
        }

        pub(crate) const fn memory(&self) -> &PickerMemory {
            &self.memory
        }

        pub(crate) const fn has_news(&self) -> bool {
            false
        }

        pub(crate) fn look_for_new_plugins(&mut self, _ctx: &egui::Context) {}

        pub(crate) fn news(&mut self, _present: &[String]) -> Option<String> {
            None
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

    use augur_update::{
        CatalogPlugin, RepositoryPlugin, FIRST_CATALOG, PLUGIN_CATALOG, PLUGIN_REPOSITORY,
    };
    use crossbeam_channel::{unbounded, Receiver, Sender};

    use super::{PickerMemory, PickerOutput};

    impl PickerMemory {
        /// Learn which plugins the repository offers. Returns the names of
        /// those to report, which is nothing if `silent`.
        fn learn(
            &mut self,
            listed: &[RepositoryPluginInfo<'_>],
            present: &[String],
            silent: bool,
        ) -> Vec<String> {
            let known = self.known.get_or_insert_default();
            let mut news = Vec::new();
            // One that cannot be installed here is reported once it can be.
            for plugin in listed.iter().filter(|plugin| plugin.installable) {
                let is_new = known.insert(plugin.id.to_owned());
                if is_new && !silent && !present.iter().any(|id| id == plugin.id) {
                    self.unseen.insert(plugin.id.to_owned());
                    news.push(plugin.name.to_owned());
                }
            }
            news
        }
    }

    struct RepositoryPluginInfo<'a> {
        id: &'a str,
        name: &'a str,
        installable: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum RowState {
        Offered,
        Installing,
        Installed(String),
        Failed(String),
    }

    #[derive(Clone)]
    enum Offer {
        Catalog(&'static CatalogPlugin),
        Repository(RepositoryPlugin),
    }

    impl Offer {
        fn id(&self) -> &str {
            match self {
                Self::Catalog(plugin) => plugin.id,
                Self::Repository(plugin) => &plugin.id,
            }
        }

        fn name(&self) -> &str {
            match self {
                Self::Catalog(plugin) => plugin.name,
                Self::Repository(plugin) => &plugin.name,
            }
        }

        fn summary(&self) -> &str {
            match self {
                Self::Catalog(plugin) => plugin.summary,
                Self::Repository(plugin) => &plugin.summary,
            }
        }

        fn recommended(&self) -> bool {
            matches!(self, Self::Catalog(plugin) if plugin.recommended)
        }

        fn problem(&self) -> Option<&str> {
            match self {
                Self::Catalog(_) => None,
                Self::Repository(plugin) => plugin.problem(),
            }
        }

        fn install(&self, plugins_dir: &Path) -> Result<String, String> {
            match self {
                Self::Catalog(plugin) => augur_update::install_catalog_plugin(plugin, plugins_dir),
                Self::Repository(plugin) => {
                    augur_update::install_repository_plugin(plugin, plugins_dir)
                }
            }
            .map(|version| version.to_string())
            .map_err(|error| error.to_string())
        }
    }

    struct Row {
        offer: Offer,
        /// From the project's own plugins, not from a link the user entered.
        official: bool,
        selected: bool,
        state: RowState,
    }

    /// Lookup of the project's own plugins, once per session.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Lookup {
        NotStarted,
        Running,
        Done,
        Failed(String),
    }

    /// Search for plugins in a repository.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Search {
        Idle,
        Running,
        /// Nothing new to list, with the reason.
        Empty(String),
    }

    enum Finished {
        Installation {
            id: String,
            result: Result<String, String>,
        },
        Search(Result<Vec<RepositoryPlugin>, String>),
        Lookup(Result<Vec<RepositoryPlugin>, String>),
    }

    /// What the user clicked in one frame.
    #[derive(Default)]
    struct Clicked {
        search: bool,
        install: bool,
        close: bool,
    }

    pub(crate) struct PluginPicker {
        open: bool,
        memory: PickerMemory,
        rows: Vec<Row>,
        lookup: Lookup,
        /// Result of the lookup until the installed plugins are known.
        looked_up: Option<Vec<RepositoryPlugin>>,
        link: String,
        search: Search,
        sender: Sender<Finished>,
        inbox: Receiver<Finished>,
    }

    impl PluginPicker {
        pub(crate) fn new(mut memory: PickerMemory) -> Self {
            if memory.seen && memory.known.is_none() {
                memory.known = Some(FIRST_CATALOG.iter().map(|id| (*id).to_owned()).collect());
            }
            let (sender, inbox) = unbounded();
            Self {
                open: false,
                memory,
                rows: PLUGIN_CATALOG
                    .iter()
                    .map(|plugin| Row {
                        offer: Offer::Catalog(plugin),
                        official: true,
                        selected: plugin.recommended,
                        state: RowState::Offered,
                    })
                    .collect(),
                lookup: Lookup::NotStarted,
                looked_up: None,
                link: String::new(),
                search: Search::Idle,
                sender,
                inbox,
            }
        }

        pub(crate) fn is_available(&self) -> bool {
            augur_update::downloads_enabled()
        }

        pub(crate) const fn memory(&self) -> &PickerMemory {
            &self.memory
        }

        /// Whether to mark the way to this window as "New".
        pub(crate) fn has_news(&self) -> bool {
            self.is_available() && !self.memory.unseen.is_empty()
        }

        pub(crate) fn open(&mut self) {
            self.open = true;
            if matches!(self.lookup, Lookup::Failed(_)) {
                self.lookup = Lookup::NotStarted;
            }
        }

        /// Ask the project's repository for its plugins, in the background.
        pub(crate) fn look_for_new_plugins(&mut self, ctx: &egui::Context) {
            if self.lookup != Lookup::NotStarted || !self.is_available() {
                return;
            }
            self.lookup = Lookup::Running;
            self.find_plugins(PLUGIN_REPOSITORY.to_owned(), Finished::Lookup, ctx);
        }

        /// List what the lookup found. Returns a message if there are plugins
        /// the user has not heard of. `present` must be complete.
        pub(crate) fn news(&mut self, present: &[String]) -> Option<String> {
            self.memory.unseen.retain(|id| !present.contains(id));
            let mut found = self.looked_up.take()?;
            found.retain(|plugin| !plugin.id.is_empty());

            let listed: Vec<_> = found
                .iter()
                .map(|plugin| RepositoryPluginInfo {
                    id: &plugin.id,
                    name: &plugin.name,
                    installable: plugin.problem().is_none(),
                })
                .collect();
            // On the first start every plugin is new, and the window shows them.
            let names = self.memory.learn(&listed, present, !self.memory.seen);

            for plugin in found {
                // The project's own plugin wins over one from an entered link.
                self.rows.retain(|row| {
                    row.official || row.offer.id() != plugin.id || row.state != RowState::Offered
                });
                if self.rows.iter().all(|row| row.offer.id() != plugin.id) {
                    self.rows.push(Row {
                        offer: Offer::Repository(plugin),
                        official: true,
                        selected: false,
                        state: RowState::Offered,
                    });
                }
            }
            if names.is_empty() || self.open {
                return None;
            }
            let (subject, object) = if names.len() == 1 {
                ("New plugin", "it")
            } else {
                ("New plugins", "them")
            };
            Some(format!(
                "{subject}: {}. Install {object} with Add Plugins in the Plugins menu.",
                names.join(", ")
            ))
        }

        /// Open once per computer, unless every offered plugin is there already.
        pub(crate) fn open_on_first_start(&mut self, present: &[String]) {
            if self.memory.seen || self.open || !self.is_available() {
                return;
            }
            if self.rows.iter().all(|row| is_present(&row.offer, present)) {
                self.memory.seen = true;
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
                match finished {
                    Finished::Installation { id, result } => {
                        let state = match result {
                            Ok(version) => {
                                output.installed.push(id.clone());
                                RowState::Installed(version)
                            }
                            Err(error) => RowState::Failed(error),
                        };
                        if let Some(row) = self.rows.iter_mut().find(|row| row.offer.id() == id) {
                            row.state = state;
                        }
                    }
                    Finished::Search(result) => self.list_found(result, present),
                    Finished::Lookup(Ok(found)) => {
                        self.lookup = Lookup::Done;
                        self.looked_up = Some(found);
                    }
                    Finished::Lookup(Err(error)) => self.lookup = Lookup::Failed(error),
                }
            }
            if !self.open {
                return output;
            }

            let first_time = !self.memory.seen;
            if !first_time {
                self.look_for_new_plugins(ctx);
            }
            let title = if first_time {
                "Welcome to AugurRS"
            } else {
                "Add Plugins"
            };
            let mut open = true;
            let mut clicked = Clicked::default();
            egui::Window::new(crate::theme::window_title(title))
                .id(egui::Id::new("plugin_picker"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(440.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    clicked = self.contents(ui, present, first_time);
                });
            if clicked.search {
                self.start_search(ctx);
            }
            if clicked.install {
                self.install_selected(ctx, plugins_dir, present);
            }
            if clicked.close || !open {
                self.close();
            }
            output
        }

        fn close(&mut self) {
            self.open = false;
            let shown = self.rows.iter().filter(|row| row.official);
            for id in shown.map(|row| row.offer.id()) {
                self.memory.unseen.remove(id);
                if !self.memory.seen {
                    let known = self.memory.known.get_or_insert_default();
                    known.insert(id.to_owned());
                }
            }
            self.memory.seen = true;
        }

        fn find_plugins(
            &self,
            link: String,
            finished: fn(Result<Vec<RepositoryPlugin>, String>) -> Finished,
            ctx: &egui::Context,
        ) {
            let sender = self.sender.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result =
                    augur_update::find_repository_plugins(&link).map_err(|error| error.to_string());
                let _ = sender.send(finished(result));
                ctx.request_repaint();
            });
        }

        fn start_search(&mut self, ctx: &egui::Context) {
            self.search = Search::Running;
            // Results of the previous search go, installed plugins stay.
            self.rows.retain(|row| {
                row.official || matches!(row.state, RowState::Installing | RowState::Installed(_))
            });
            self.find_plugins(self.link.clone(), Finished::Search, ctx);
        }

        fn list_found(
            &mut self,
            result: Result<Vec<RepositoryPlugin>, String>,
            present: &[String],
        ) {
            let mut found = match result {
                Ok(found) => found,
                Err(error) => {
                    self.search = Search::Empty(sentence(&error));
                    return;
                }
            };
            // Plugins from the list above keep their entry and their source.
            found.retain(|plugin| {
                plugin.id.is_empty() || self.rows.iter().all(|row| row.offer.id() != plugin.id)
            });
            self.search = if found.is_empty() {
                Search::Empty("All plugins of this repository are listed already.".into())
            } else {
                Search::Idle
            };
            let only_one = found.len() == 1;
            for plugin in found {
                let offer = Offer::Repository(plugin);
                self.rows.push(Row {
                    selected: only_one && offer.problem().is_none() && !is_present(&offer, present),
                    offer,
                    official: false,
                    state: RowState::Offered,
                });
            }
        }

        fn contents(&mut self, ui: &mut egui::Ui, present: &[String], first_time: bool) -> Clicked {
            let mut clicked = Clicked::default();
            ui.label(if first_time {
                "Which plugins would you like to use? You can add more at any time in the Plugins \
                 menu."
            } else {
                "Choose the plugins you want to install."
            });
            ui.add_space(crate::theme::sp::SP_2);

            let max_height = (ui.ctx().content_rect().height() - 220.0).max(160.0);
            egui::ScrollArea::vertical()
                .max_height(max_height)
                .show(ui, |ui| {
                    self.rows_ui(ui, present, |row| row.official);
                    if !first_time {
                        self.lookup_ui(ui);
                        clicked.search = self.repository_ui(ui);
                        self.rows_ui(ui, present, |row| !row.official);
                    }
                });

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
                    clicked.install = ui.add(crate::theme::primary_button(&label)).clicked();
                }
                let label = if installed_now {
                    "Done"
                } else if first_time && present.is_empty() {
                    "Continue Without Plugins"
                } else {
                    "Close"
                };
                clicked.close = if installed_now && selected == 0 {
                    ui.add(crate::theme::primary_button(label)).clicked()
                } else {
                    ui.button(label).clicked()
                };
            });
            clicked
        }

        fn rows_ui(&mut self, ui: &mut egui::Ui, present: &[String], shown: impl Fn(&Row) -> bool) {
            for row in self.rows.iter_mut().filter(|row| shown(row)) {
                let present = is_present(&row.offer, present);
                let new = self.memory.unseen.contains(row.offer.id());
                row_ui(ui, row, present, new);
                ui.add_space(crate::theme::sp::SP_1);
            }
        }

        fn lookup_ui(&self, ui: &mut egui::Ui) {
            match &self.lookup {
                Lookup::Running => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak("Looking for new plugins…");
                    });
                }
                Lookup::Failed(error) => {
                    ui.weak(format!(
                        "Could not look for new plugins: {}",
                        sentence(error)
                    ));
                }
                Lookup::NotStarted | Lookup::Done => {}
            }
        }

        /// The field for a repository link. Returns whether to search it.
        fn repository_ui(&mut self, ui: &mut egui::Ui) -> bool {
            let mut search = false;
            ui.add_space(crate::theme::sp::SP_2);
            ui.strong("Add from GitHub");
            ui.weak(
                "Paste the link of a repository that publishes its plugins like the AugurRS \
                 plugin template.",
            );
            let running = self.search == Search::Running;
            ui.horizontal(|ui| {
                let button = "Find Plugins";
                let width = ui.available_width()
                    - crate::theme::button_width(ui, button)
                    - ui.spacing().item_spacing.x;
                let field = ui.add_enabled(
                    !running,
                    egui::TextEdit::singleline(&mut self.link)
                        .hint_text("https://github.com/owner/repository")
                        .desired_width(width),
                );
                let entered =
                    field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let ready = !running && !self.link.trim().is_empty();
                let clicked = ui.add_enabled(ready, egui::Button::new(button)).clicked();
                search = ready && (clicked || entered);
            });
            match &self.search {
                Search::Idle => {}
                Search::Running => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking for plugins…");
                    });
                }
                Search::Empty(reason) => {
                    ui.colored_label(ui.visuals().warn_fg_color, reason);
                }
            }
            ui.weak(
                "Plugins can do anything your user account can. Only add plugins from people you \
                 trust.",
            );
            ui.add_space(crate::theme::sp::SP_1);
            search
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
                let offer = row.offer.clone();
                let plugins_dir: PathBuf = plugins_dir.to_path_buf();
                let sender = self.sender.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let _ = sender.send(Finished::Installation {
                        id: offer.id().to_owned(),
                        result: offer.install(&plugins_dir),
                    });
                    ctx.request_repaint();
                });
            }
        }
    }

    fn is_present(offer: &Offer, present: &[String]) -> bool {
        present.iter().any(|id| id == offer.id())
    }

    fn wants_install(row: &Row, present: &[String]) -> bool {
        row.selected && is_selectable(row) && !is_present(&row.offer, present)
    }

    fn is_selectable(row: &Row) -> bool {
        matches!(row.state, RowState::Offered | RowState::Failed(_))
            && row.offer.problem().is_none()
    }

    fn row_ui(ui: &mut egui::Ui, row: &mut Row, present: bool, new: bool) {
        use crate::theme::{chip, Tone};

        crate::theme::card_frame(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let problem = row.offer.problem().is_some();
                let selectable = !present && is_selectable(row);
                let mut checked = row.selected || (!selectable && !problem);
                let name = egui::RichText::new(row.offer.name()).strong();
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
                        RowState::Offered if problem => {
                            chip(ui, "Not available", Tone::Warn);
                        }
                        RowState::Offered if new => {
                            chip(ui, "New", Tone::Info);
                        }
                        RowState::Offered if row.offer.recommended() => {
                            chip(ui, "Recommended", Tone::Info);
                        }
                        RowState::Offered => {}
                    },
                );
            });
            if !row.offer.summary().is_empty() {
                ui.weak(row.offer.summary());
            }
            if let Offer::Repository(plugin) = &row.offer {
                let version = plugin
                    .version()
                    .map_or(String::new(), |version| format!(", version {version}"));
                ui.weak(format!("From {}{version}", plugin.github_repo));
            }
            let error = match &row.state {
                RowState::Failed(error) => Some(error.as_str()),
                RowState::Offered if !present => row.offer.problem(),
                _ => None,
            };
            if let Some(error) = error {
                ui.colored_label(ui.visuals().warn_fg_color, sentence(error));
            }
        });
    }

    fn sentence(text: &str) -> String {
        let mut letters = text.chars();
        let first = letters.next().map(|first| first.to_uppercase().to_string());
        let end = if text.ends_with('.') { "" } else { "." };
        format!("{}{}{end}", first.unwrap_or_default(), letters.as_str())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn seen() -> PickerMemory {
            PickerMemory {
                seen: true,
                ..Default::default()
            }
        }

        fn info(id: &str, installable: bool) -> RepositoryPluginInfo<'_> {
            RepositoryPluginInfo {
                id,
                name: id,
                installable,
            }
        }

        #[test]
        fn a_new_plugin_is_reported_once_and_marked_until_the_window_was_closed() {
            let mut picker = PluginPicker::new(seen());
            let id = PLUGIN_CATALOG
                .iter()
                .map(|plugin| plugin.id)
                .find(|id| !FIRST_CATALOG.contains(id))
                .unwrap();
            let listed = [info(FIRST_CATALOG[0], true), info(id, true)];
            assert_eq!(picker.memory.learn(&listed, &[], false), [id]);
            assert!(picker.memory.learn(&listed, &[], false).is_empty());
            assert!(picker.memory.unseen.contains(id));

            // The mark survives a restart, the message does not come again.
            let mut picker = PluginPicker::new(picker.memory().clone());
            assert!(picker.memory.learn(&listed, &[], false).is_empty());
            assert!(picker.memory.unseen.contains(id));

            picker.open();
            picker.close();
            assert!(picker.memory.unseen.is_empty());
            assert!(picker.memory.learn(&listed, &[], false).is_empty());
        }

        #[test]
        fn installed_and_unusable_plugins_are_not_reported() {
            let mut memory = seen();
            let installed = ["installed".to_owned()];
            let listed = [info("installed", true), info("later", false)];
            assert!(memory.learn(&listed, &installed, false).is_empty());
            // Removing a plugin does not make it new, an AugurRS update that
            // makes one usable does.
            let listed = [info("installed", true), info("later", true)];
            assert_eq!(memory.learn(&listed, &[], false), ["later"]);

            // Installed in another way, for example on the command line.
            let mut picker = PluginPicker::new(memory);
            picker.news(&["later".to_owned()]);
            assert!(picker.memory.unseen.is_empty());
        }

        #[test]
        fn the_first_start_reports_nothing_that_its_window_shows() {
            let mut picker = PluginPicker::new(PickerMemory::default());
            picker.open();
            let listed: Vec<_> = PLUGIN_CATALOG.iter().map(|p| info(p.id, true)).collect();
            assert!(picker.memory.learn(&listed, &[], true).is_empty());
            picker.close();
            assert!(picker.memory.learn(&listed, &[], false).is_empty());
            assert!(picker.memory.unseen.is_empty());
        }

        #[test]
        fn a_failed_lookup_is_quiet_and_repeated_when_the_window_opens() {
            let mut picker = PluginPicker::new(seen());
            picker.lookup = Lookup::Running;
            picker
                .sender
                .send(Finished::Lookup(Err("offline".into())))
                .unwrap();
            picker.show(&egui::Context::default(), Path::new("unused"), &[]);
            assert_eq!(picker.lookup, Lookup::Failed("offline".into()));
            assert_eq!(picker.news(&[]), None);
            picker.open();
            assert_eq!(picker.lookup, Lookup::NotStarted);
        }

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
                .send(Finished::Installation {
                    id: PLUGIN_CATALOG[0].id.to_owned(),
                    result: result.map(str::to_owned).map_err(str::to_owned),
                })
                .unwrap();
        }

        #[test]
        fn opens_once_and_preselects_only_the_recommended_plugin() {
            let mut picker = PluginPicker::new(PickerMemory::default());
            picker.open_on_first_start(&[]);
            assert!(picker.open);
            let selected: Vec<_> = picker
                .rows
                .iter()
                .filter(|row| wants_install(row, &[]))
                .map(|row| row.offer.id())
                .collect();
            assert_eq!(selected, [id(true)]);

            let mut later = PluginPicker::new(seen());
            later.open_on_first_start(&[]);
            assert!(!later.open);
        }

        #[test]
        fn stays_closed_when_everything_is_installed() {
            let all: Vec<_> = PLUGIN_CATALOG
                .iter()
                .map(|plugin| plugin.id.to_owned())
                .collect();
            let mut picker = PluginPicker::new(PickerMemory::default());
            picker.open_on_first_start(&all);
            assert!(!picker.open);
            assert!(picker.memory().seen);
        }

        #[test]
        fn reports_an_installation_once_and_offers_a_failed_one_again() {
            let mut picker = PluginPicker::new(seen());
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
        fn a_failed_search_is_explained_and_changes_no_offer() {
            let mut picker = PluginPicker::new(seen());
            let rows = picker.rows.len();
            picker.search = Search::Running;
            picker
                .sender
                .send(Finished::Search(Err(
                    "no public release found in owner/name".into(),
                )))
                .unwrap();
            picker.show(&egui::Context::default(), Path::new("unused"), &[]);
            assert_eq!(
                picker.search,
                Search::Empty("No public release found in owner/name.".into())
            );
            assert_eq!(picker.rows.len(), rows);
        }

        #[test]
        fn an_installed_plugin_is_never_downloaded_again() {
            let picker = PluginPicker::new(seen());
            assert!(!wants_install(&picker.rows[0], &[id(true)]));
        }
    }
}
