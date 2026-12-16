//! In-app update checking and installation.
//!
//! The check runs on a background thread and never blocks startup or a frame.
//! Applying an update is always an explicit choice: the app offers, the person
//! at the keyboard decides.
//!
//! That is not politeness. `augur-core` writes the running version into every
//! recording sidecar, so which binary produced a dataset is part of the
//! record — an update that happened silently mid-session would leave that
//! provenance quietly wrong. For the same reason [`Updates::busy_reason`]
//! blocks installation while a recording or analysis run is in flight.

use crate::toast::ToastTone;

/// How long a successful check is trusted before the app looks again.
#[cfg(feature = "self-update")]
const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// What the update UI should do next.
#[allow(dead_code)] // `Toast`/`Quit` are unreachable without `self-update`.
pub(crate) enum UpdateAction {
    None,
    Toast(String, ToastTone),
    /// The new build is installed or an installer is running; shut down now.
    Quit,
}

#[cfg(feature = "self-update")]
pub(crate) use enabled::Updates;

#[cfg(not(feature = "self-update"))]
pub(crate) use disabled::Updates;

#[cfg(feature = "self-update")]
pub(crate) use plugin_updates_enabled::PluginUpdates;

#[cfg(not(feature = "self-update"))]
pub(crate) use plugin_updates_disabled::PluginUpdates;

/// Feature-independent projection of one plugin's update state for the UI.
///
/// The available version is owned so rendering never needs to name the optional
/// `augur-update` crate. Errors borrow the updater's stored message.
#[allow(dead_code)] // Each feature configuration constructs a different subset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PluginUpdateRowState<'a> {
    Disabled,
    Idle,
    Checking,
    UpToDate,
    Available(String),
    Downloading,
    Installing,
    Error(&'a str),
}

/// Stub used when the crate is built without `self-update`, so packagers who
/// manage upgrades themselves can compile the updater out entirely without
/// `app.rs` needing to know.
#[cfg(not(feature = "self-update"))]
mod disabled {
    use super::UpdateAction;

    #[derive(Default)]
    pub(crate) struct Updates;

    impl Updates {
        pub(crate) fn new() -> Self {
            Self
        }
        pub(crate) fn start_automatic_check(&mut self) {}
        pub(crate) fn poll(&mut self, _ctx: &egui::Context) -> UpdateAction {
            UpdateAction::None
        }
        pub(crate) fn menu(&mut self, ui: &mut egui::Ui) {
            ui.add_enabled(false, egui::Button::new("Check for updates…"))
                .on_disabled_hover_text("This build was compiled without the in-app updater.");
        }
        pub(crate) fn window(&mut self, _ctx: &egui::Context, _busy: Option<&str>) -> UpdateAction {
            UpdateAction::None
        }
    }
}

#[cfg(feature = "self-update")]
mod enabled {
    use super::{UpdateAction, CHECK_INTERVAL_SECS};
    use crate::toast::ToastTone;

    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use augur_update::{Download, Release, UpdateError, UpdateStatus, Version};
    use crossbeam_channel::{bounded, Receiver};

    const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

    enum Phase {
        Idle,
        Checking,
        UpToDate(Version),
        Available(Box<Release>),
        Downloading {
            release: Box<Release>,
            received: Arc<AtomicU64>,
            total: u64,
        },
        Installing,
        Done,
        Failed(String),
    }

    enum Message {
        Checked(Result<UpdateStatus, UpdateError>),
        Downloaded(Result<Download, UpdateError>),
    }

    pub(crate) struct Updates {
        prefs: Prefs,
        phase: Phase,
        inbox: Option<Receiver<Message>>,
        /// Set when the check ran on its own rather than being asked for, so a
        /// background "you are up to date" does not steal focus.
        automatic: bool,
        pub(crate) window_open: bool,
    }

    impl Updates {
        pub(crate) fn new() -> Self {
            Self {
                prefs: Prefs::load(),
                phase: Phase::Idle,
                inbox: None,
                automatic: false,
                window_open: false,
            }
        }

        /// Start the once-a-day check, if it is due and enabled.
        pub(crate) fn start_automatic_check(&mut self) {
            if !self.prefs.check_on_startup || self.prefs.checked_recently() {
                return;
            }
            self.automatic = true;
            self.spawn_check();
        }

        /// Start a check the user explicitly asked for, ignoring the interval.
        pub(crate) fn check_now(&mut self) {
            self.automatic = false;
            self.window_open = true;
            self.spawn_check();
        }

        fn spawn_check(&mut self) {
            if matches!(self.phase, Phase::Checking | Phase::Downloading { .. }) {
                return;
            }
            self.phase = Phase::Checking;

            let (tx, rx) = bounded(1);
            self.inbox = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send(Message::Checked(augur_update::check(CURRENT_VERSION)));
            });
        }

        fn spawn_download(&mut self, release: Box<Release>) {
            let received = Arc::new(AtomicU64::new(0));
            let total = release.asset.size;

            let (tx, rx) = bounded(1);
            self.inbox = Some(rx);

            let counter = Arc::clone(&received);
            let payload = release.clone();
            std::thread::spawn(move || {
                let result = augur_update::download(&payload, |done, _| {
                    counter.store(done, Ordering::Relaxed);
                });
                let _ = tx.send(Message::Downloaded(result));
            });

            self.phase = Phase::Downloading {
                release,
                received,
                total,
            };
        }

        /// Drain the background thread. Call once per frame.
        pub(crate) fn poll(&mut self, ctx: &egui::Context) -> UpdateAction {
            // A download in flight needs repaints to animate the progress bar;
            // the GUI is otherwise happy to idle.
            if matches!(self.phase, Phase::Checking | Phase::Downloading { .. }) {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }

            let Some(inbox) = &self.inbox else {
                return UpdateAction::None;
            };
            let Ok(message) = inbox.try_recv() else {
                return UpdateAction::None;
            };
            self.inbox = None;

            match message {
                Message::Checked(Ok(UpdateStatus::UpToDate(version))) => {
                    self.prefs.mark_checked();
                    self.phase = Phase::UpToDate(version.clone());
                    if self.automatic {
                        UpdateAction::None
                    } else {
                        UpdateAction::Toast(
                            format!("AugurRS {version} is the latest release."),
                            ToastTone::Success,
                        )
                    }
                }
                Message::Checked(Ok(UpdateStatus::Available(release))) => {
                    self.prefs.mark_checked();
                    let version = release.version.clone();
                    let skipped = self.prefs.skipped.as_deref() == Some(&version.to_string());
                    self.phase = Phase::Available(release);

                    if self.automatic && skipped {
                        UpdateAction::None
                    } else {
                        self.window_open = true;
                        UpdateAction::Toast(
                            format!("AugurRS {version} is available."),
                            ToastTone::Info,
                        )
                    }
                }
                Message::Checked(Err(error)) => {
                    let message = error.to_string();
                    self.phase = Phase::Failed(message.clone());
                    // A failed background check is not the user's problem: the
                    // machine may simply be offline in a lab.
                    if self.automatic {
                        UpdateAction::None
                    } else {
                        UpdateAction::Toast(message, ToastTone::Warn)
                    }
                }
                Message::Downloaded(Ok(download)) => {
                    self.phase = Phase::Installing;
                    match augur_update::apply(&download) {
                        Ok(_) => {
                            self.phase = Phase::Done;
                            UpdateAction::Quit
                        }
                        Err(error) => {
                            augur_update::discard(&download);
                            let message = error.to_string();
                            self.phase = Phase::Failed(message.clone());
                            UpdateAction::Toast(message, ToastTone::Error)
                        }
                    }
                }
                Message::Downloaded(Err(error)) => {
                    let message = error.to_string();
                    self.phase = Phase::Failed(message.clone());
                    UpdateAction::Toast(message, ToastTone::Error)
                }
            }
        }

        pub(crate) fn menu(&mut self, ui: &mut egui::Ui) {
            let busy = matches!(self.phase, Phase::Checking | Phase::Downloading { .. });
            let label = if busy {
                "Checking for updates…"
            } else {
                "Check for updates…"
            };
            if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                self.check_now();
                ui.close();
            }

            let mut auto = self.prefs.check_on_startup;
            if ui
                .checkbox(&mut auto, "Check on startup")
                .on_hover_text(
                    "Looks for a newer release at most once a day. Updates are never installed \
                     without asking.",
                )
                .changed()
            {
                self.prefs.check_on_startup = auto;
                self.prefs.save();
            }

            if ui.button("Release notes").clicked() {
                ui.ctx()
                    .open_url(egui::OpenUrl::new_tab(augur_update::releases_url()));
                ui.close();
            }
        }

        pub(crate) fn window(&mut self, ctx: &egui::Context, busy: Option<&str>) -> UpdateAction {
            if !self.window_open {
                return UpdateAction::None;
            }

            let mut action = UpdateAction::None;
            let mut open = self.window_open;

            egui::Window::new("Software update")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(420.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    action = self.window_body(ui, busy);
                });

            self.window_open = open;
            action
        }

        fn window_body(&mut self, ui: &mut egui::Ui, busy: Option<&str>) -> UpdateAction {
            ui.label(format!("Installed version: {CURRENT_VERSION}"));
            ui.separator();

            let mut start_download = None;
            let mut action = UpdateAction::None;

            match &self.phase {
                Phase::Idle => {
                    ui.label("No check has run yet.");
                    if ui.button("Check now").clicked() {
                        self.check_now();
                    }
                }
                Phase::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Contacting the release server…");
                    });
                }
                Phase::UpToDate(version) => {
                    ui.label(format!("AugurRS {version} is the latest release."));
                }
                Phase::Available(release) => {
                    ui.heading(format!("AugurRS {} is available", release.version));
                    if !release.published_at.is_empty() {
                        ui.weak(format!("Published {}", release.published_at));
                    }
                    ui.add_space(4.0);

                    if !release.notes.is_empty() {
                        egui::ScrollArea::vertical()
                            .max_height(160.0)
                            .show(ui, |ui| {
                                ui.label(release.notes.trim());
                            });
                        ui.add_space(4.0);
                    }
                    if ui.link("Open the full release notes").clicked() {
                        ui.ctx()
                            .open_url(egui::OpenUrl::new_tab(release.notes_url.clone()));
                    }
                    ui.add_space(8.0);

                    match install_blocker(busy) {
                        Some(reason) => {
                            ui.colored_label(ui.visuals().warn_fg_color, reason);
                        }
                        None => {
                            ui.horizontal(|ui| {
                                if ui.button("Download and install").clicked() {
                                    start_download = Some(release.clone());
                                }
                                if ui.button("Skip this version").clicked() {
                                    self.prefs.skipped = Some(release.version.to_string());
                                    self.prefs.save();
                                    self.window_open = false;
                                }
                            });
                            ui.add_space(4.0);
                            ui.weak(
                                "The download is verified against the release checksums before \
                                 anything is replaced. AugurRS restarts when it is done.",
                            );
                        }
                    }
                }
                Phase::Downloading {
                    release,
                    received,
                    total,
                } => {
                    let done = received.load(Ordering::Relaxed);
                    ui.label(format!("Downloading AugurRS {}…", release.version));
                    let bar = if *total > 0 {
                        egui::ProgressBar::new(done as f32 / *total as f32).text(format!(
                            "{} / {}",
                            mib(done),
                            mib(*total)
                        ))
                    } else {
                        egui::ProgressBar::new(0.0).animate(true).text(mib(done))
                    };
                    ui.add(bar);
                }
                Phase::Installing => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Installing…");
                    });
                }
                Phase::Done => {
                    ui.label("Update installed. AugurRS is restarting.");
                }
                Phase::Failed(message) => {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Try again").clicked() {
                            self.check_now();
                        }
                        if ui.button("Open the releases page").clicked() {
                            ui.ctx()
                                .open_url(egui::OpenUrl::new_tab(augur_update::releases_url()));
                        }
                    });
                }
            }

            if let Some(release) = start_download {
                self.spawn_download(release);
                action = UpdateAction::None;
            }

            action
        }
    }

    /// Reasons an update must not start right now.
    fn install_blocker(busy: Option<&str>) -> Option<String> {
        if let Some(what) = busy {
            return Some(format!(
                "{what} is still running. AugurRS stamps its version into every recording, so \
                 finish or stop it before updating."
            ));
        }

        // Ask before downloading rather than after: there is no point pulling
        // 15 MB only to discover this copy cannot be replaced.
        match augur_update::install_kind() {
            Ok(_) => None,
            Err(error) => Some(format!(
                "{error}. Download the new release manually instead."
            )),
        }
    }

    fn mib(bytes: u64) -> String {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }

    /// Update preferences, kept in the platform config directory.
    ///
    /// Deliberately not part of `CameraConfig`: that struct is serialised into
    /// recording sidecars, and how often this machine phones home for updates
    /// is not experiment metadata.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Prefs {
        #[serde(default = "default_true")]
        check_on_startup: bool,
        #[serde(default)]
        last_check_unix: u64,
        #[serde(default)]
        skipped: Option<String>,
    }

    fn default_true() -> bool {
        true
    }

    impl Default for Prefs {
        fn default() -> Self {
            Self {
                check_on_startup: true,
                last_check_unix: 0,
                skipped: None,
            }
        }
    }

    impl Prefs {
        fn path() -> Option<std::path::PathBuf> {
            Some(dirs::config_dir()?.join("augur").join("updates.json"))
        }

        fn load() -> Self {
            let Some(path) = Self::path() else {
                return Self::default();
            };
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                // A corrupt or unreadable prefs file must not stop the app from
                // starting; defaults are always safe here.
                .unwrap_or_default()
        }

        fn save(&self) {
            let Some(path) = Self::path() else {
                return;
            };
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(text) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(path, text);
            }
        }

        fn checked_recently(&self) -> bool {
            now_unix().saturating_sub(self.last_check_unix) < CHECK_INTERVAL_SECS
        }

        fn mark_checked(&mut self) {
            self.last_check_unix = now_unix();
            self.save();
        }
    }

    fn now_unix() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_secs())
            .unwrap_or_default()
    }
}

#[cfg(not(feature = "self-update"))]
mod plugin_updates_disabled {
    use std::path::{Path, PathBuf};

    use augur_runtime::PluginUiDescriptor;

    use super::PluginUpdateRowState;

    /// Zero-cost updater stub: no channels, threads, or per-plugin map.
    #[derive(Default)]
    pub(crate) struct PluginUpdates;

    impl PluginUpdates {
        pub(crate) fn new() -> Self {
            Self
        }

        pub(crate) const fn is_enabled(&self) -> bool {
            false
        }

        pub(crate) const fn is_checking(&self) -> bool {
            false
        }

        pub(crate) fn check_all(&mut self, _descriptors: &[PluginUiDescriptor]) {}

        pub(crate) fn start_available_download(
            &mut self,
            _entry_dir: PathBuf,
            _token_env: Option<String>,
        ) {
        }

        pub(crate) fn poll(&mut self, _ctx: &egui::Context) {}

        pub(crate) fn status_for(&self, _entry_dir: &Path) -> PluginUpdateRowState<'_> {
            PluginUpdateRowState::Disabled
        }

        pub(crate) fn clear_stale_for_unconfigured(&mut self, _descriptors: &[PluginUiDescriptor]) {
        }
    }
}

#[cfg(feature = "self-update")]
mod plugin_updates_enabled {
    use std::{
        collections::{HashMap, HashSet},
        path::{Path, PathBuf},
        time::Duration,
    };

    use augur_runtime::PluginUiDescriptor;
    use augur_update::{
        PluginRelease, PluginUpdateSource, PluginUpdateStatus, StagedPluginUpdate, UpdateError,
    };
    use crossbeam_channel::{unbounded, Receiver, Sender};

    use super::PluginUpdateRowState;

    #[derive(Debug)]
    enum PluginUpdateState {
        Idle,
        Checking,
        UpToDate,
        Available(PluginRelease),
        Downloading,
        Staged(StagedPluginUpdate),
        WaitingUnload(StagedPluginUpdate),
        Error(String),
    }

    enum Message {
        Checked {
            entry_dir: PathBuf,
            result: Result<PluginUpdateStatus, UpdateError>,
        },
        Downloaded {
            entry_dir: PathBuf,
            result: Result<StagedPluginUpdate, UpdateError>,
        },
    }

    pub(crate) struct PluginUpdates {
        states: HashMap<PathBuf, PluginUpdateState>,
        sender: Sender<Message>,
        inbox: Option<Receiver<Message>>,
        checking: usize,
        repaint: Option<egui::Context>,
    }

    impl PluginUpdates {
        pub(crate) fn new() -> Self {
            let (sender, inbox) = unbounded();
            Self {
                states: HashMap::new(),
                sender,
                inbox: Some(inbox),
                checking: 0,
                repaint: None,
            }
        }

        pub(crate) const fn is_enabled(&self) -> bool {
            true
        }

        pub(crate) fn is_checking(&self) -> bool {
            self.checking > 0
        }

        /// Check every configured, non-installing plugin on one background
        /// thread. Paths, rather than descriptor indices, identify results so a
        /// runtime rescan cannot apply a result to the wrong plugin.
        pub(crate) fn check_all(&mut self, descriptors: &[PluginUiDescriptor]) {
            self.clear_stale_for_unconfigured(descriptors);
            if self.is_checking() {
                return;
            }

            let mut sources = Vec::new();
            for descriptor in descriptors {
                let Some(config) = descriptor.update.as_ref() else {
                    continue;
                };
                if matches!(
                    self.states.get(&descriptor.entry_dir),
                    Some(
                        PluginUpdateState::Downloading
                            | PluginUpdateState::Staged(_)
                            | PluginUpdateState::WaitingUnload(_)
                    )
                ) {
                    continue;
                }

                let fallback = descriptor.id.clone().or_else(|| {
                    descriptor
                        .entry_dir
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                });
                let asset_prefix = config
                    .asset_prefix
                    .clone()
                    .or_else(|| fallback.clone())
                    .unwrap_or_else(|| descriptor.name.clone());
                let source = PluginUpdateSource {
                    plugin_id: fallback.unwrap_or_else(|| asset_prefix.clone()),
                    installed_version: descriptor.version.clone(),
                    github_repo: config.github_repo.clone(),
                    asset_prefix,
                    token_env: config.token_env.clone(),
                };
                self.states
                    .insert(descriptor.entry_dir.clone(), PluginUpdateState::Checking);
                sources.push((descriptor.entry_dir.clone(), source));
            }

            self.checking = sources.len();
            if sources.is_empty() {
                return;
            }
            let sender = self.sender.clone();
            let repaint = self.repaint.clone();
            std::thread::spawn(move || {
                for (entry_dir, source) in sources {
                    let result = augur_update::check_plugin_update(&source);
                    let _ = sender.send(Message::Checked { entry_dir, result });
                    if let Some(ctx) = &repaint {
                        ctx.request_repaint();
                    }
                }
            });
        }

        pub(crate) fn start_available_download(
            &mut self,
            entry_dir: PathBuf,
            token_env: Option<String>,
        ) {
            let Some(PluginUpdateState::Available(release)) = self.states.get(&entry_dir) else {
                return;
            };
            self.start_download(entry_dir, release.clone(), token_env);
        }

        pub(crate) fn start_download(
            &mut self,
            entry_dir: PathBuf,
            release: PluginRelease,
            token_env: Option<String>,
        ) {
            if matches!(
                self.states.get(&entry_dir),
                Some(
                    PluginUpdateState::Downloading
                        | PluginUpdateState::Staged(_)
                        | PluginUpdateState::WaitingUnload(_)
                )
            ) {
                return;
            }
            self.states
                .insert(entry_dir.clone(), PluginUpdateState::Downloading);
            let sender = self.sender.clone();
            let repaint = self.repaint.clone();
            std::thread::spawn(move || {
                let result =
                    augur_update::download_and_stage_plugin(&release, token_env.as_deref());
                let message = Message::Downloaded { entry_dir, result };
                if let Err(error) = sender.send(message) {
                    // The app closed while downloading. The receiver can no
                    // longer clean the verified staging directory, so do it here.
                    if let Message::Downloaded {
                        result: Ok(staged), ..
                    } = error.0
                    {
                        augur_update::discard_staged_plugin(&staged);
                    }
                }
                if let Some(ctx) = &repaint {
                    ctx.request_repaint();
                }
            });
        }

        /// Drain all completed background operations without blocking.
        pub(crate) fn poll(&mut self, ctx: &egui::Context) {
            self.repaint = Some(ctx.clone());
            let Some(inbox) = &self.inbox else {
                return;
            };
            while let Ok(message) = inbox.try_recv() {
                match message {
                    Message::Checked { entry_dir, result } => {
                        self.checking = self.checking.saturating_sub(1);
                        // Ignore results for plugins removed or reconfigured
                        // while this request was in flight.
                        if !matches!(
                            self.states.get(&entry_dir),
                            Some(PluginUpdateState::Checking)
                        ) {
                            continue;
                        }
                        let state = match result {
                            Ok(PluginUpdateStatus::UpToDate(_)) => PluginUpdateState::UpToDate,
                            Ok(PluginUpdateStatus::Available(release)) => {
                                PluginUpdateState::Available(*release)
                            }
                            Err(error) => PluginUpdateState::Error(error.to_string()),
                        };
                        self.states.insert(entry_dir, state);
                    }
                    Message::Downloaded { entry_dir, result } => {
                        if !matches!(
                            self.states.get(&entry_dir),
                            Some(PluginUpdateState::Downloading)
                        ) {
                            if let Ok(staged) = result {
                                augur_update::discard_staged_plugin(&staged);
                            }
                            continue;
                        }
                        let state = match result {
                            Ok(staged) => PluginUpdateState::Staged(staged),
                            Err(error) => PluginUpdateState::Error(error.to_string()),
                        };
                        self.states.insert(entry_dir, state);
                    }
                }
            }

            if self.states.values().any(|state| {
                matches!(
                    state,
                    PluginUpdateState::Staged(_) | PluginUpdateState::WaitingUnload(_)
                )
            }) {
                ctx.request_repaint();
            } else if self.is_checking()
                || self
                    .states
                    .values()
                    .any(|state| matches!(state, PluginUpdateState::Downloading))
            {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        pub(crate) fn status_for(&self, entry_dir: &Path) -> PluginUpdateRowState<'_> {
            match self.states.get(entry_dir) {
                None | Some(PluginUpdateState::Idle) => PluginUpdateRowState::Idle,
                Some(PluginUpdateState::Checking) => PluginUpdateRowState::Checking,
                Some(PluginUpdateState::UpToDate) => PluginUpdateRowState::UpToDate,
                Some(PluginUpdateState::Available(release)) => {
                    PluginUpdateRowState::Available(release.version.to_string())
                }
                Some(PluginUpdateState::Downloading) => PluginUpdateRowState::Downloading,
                Some(PluginUpdateState::Staged(_) | PluginUpdateState::WaitingUnload(_)) => {
                    PluginUpdateRowState::Installing
                }
                Some(PluginUpdateState::Error(error)) => PluginUpdateRowState::Error(error),
            }
        }

        pub(crate) fn next_ready_to_unload(&self) -> Option<PathBuf> {
            self.states.iter().find_map(|(entry_dir, state)| {
                matches!(state, PluginUpdateState::Staged(_)).then(|| entry_dir.clone())
            })
        }

        pub(crate) fn mark_waiting_unload(&mut self, entry_dir: &Path) {
            let Some(state) = self.states.get_mut(entry_dir) else {
                return;
            };
            if matches!(state, PluginUpdateState::Staged(_)) {
                let PluginUpdateState::Staged(staged) =
                    std::mem::replace(state, PluginUpdateState::Idle)
                else {
                    unreachable!("state was just matched as staged");
                };
                *state = PluginUpdateState::WaitingUnload(staged);
            }
        }

        pub(crate) fn take_waiting_unload_if(
            &mut self,
            entry_dir: &Path,
            predicate: impl FnOnce(&StagedPluginUpdate) -> bool,
        ) -> Option<StagedPluginUpdate> {
            let ready = match self.states.get(entry_dir) {
                Some(PluginUpdateState::WaitingUnload(staged)) => predicate(staged),
                _ => false,
            };
            if !ready {
                return None;
            }
            match self.states.remove(entry_dir) {
                Some(PluginUpdateState::WaitingUnload(staged)) => Some(staged),
                _ => unreachable!("waiting state was checked before removal"),
            }
        }

        pub(crate) fn finish_apply(&mut self, entry_dir: &Path) {
            self.states
                .insert(entry_dir.to_path_buf(), PluginUpdateState::UpToDate);
        }

        pub(crate) fn fail_apply(&mut self, entry_dir: &Path, error: String) {
            self.states
                .insert(entry_dir.to_path_buf(), PluginUpdateState::Error(error));
        }

        pub(crate) fn discard(&mut self, entry_dir: &Path) {
            if let Some(state) = self.states.remove(entry_dir) {
                discard_state(state);
            }
        }

        pub(crate) fn clear_stale_for_unconfigured(&mut self, descriptors: &[PluginUiDescriptor]) {
            let configured: HashSet<PathBuf> = descriptors
                .iter()
                .filter(|descriptor| descriptor.update.is_some())
                .map(|descriptor| descriptor.entry_dir.clone())
                .collect();
            let stale: Vec<PathBuf> = self
                .states
                .keys()
                .filter(|entry_dir| !configured.contains(*entry_dir))
                .cloned()
                .collect();
            for entry_dir in stale {
                self.discard(&entry_dir);
            }
        }
    }

    fn discard_state(state: PluginUpdateState) {
        match state {
            PluginUpdateState::Staged(staged) | PluginUpdateState::WaitingUnload(staged) => {
                augur_update::discard_staged_plugin(&staged);
            }
            _ => {}
        }
    }

    impl Drop for PluginUpdates {
        fn drop(&mut self) {
            // Close the receiver first so a download finishing during teardown
            // takes the sender's cleanup path instead of leaving a staged
            // directory in a channel nobody will poll again.
            if let Some(inbox) = self.inbox.take() {
                while let Ok(message) = inbox.try_recv() {
                    if let Message::Downloaded {
                        result: Ok(staged), ..
                    } = message
                    {
                        augur_update::discard_staged_plugin(&staged);
                    }
                }
            }
            for (_, state) in self.states.drain() {
                discard_state(state);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::time::{SystemTime, UNIX_EPOCH};

        use augur_update::Version;

        use super::*;

        #[test]
        fn discard_removes_the_staging_directory() {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "augur-gui-plugin-update-test-{}-{unique}",
                std::process::id()
            ));
            let staging = root.join("staging");
            std::fs::create_dir_all(&staging).unwrap();
            let library = staging.join("plugin.dylib");
            std::fs::write(&library, b"verified test payload").unwrap();
            let staged = StagedPluginUpdate {
                staging_dir: staging.clone(),
                library_path: library,
                library_name: "plugin.dylib".into(),
                manifest_path: None,
                version: Version::parse("2.0.0").unwrap(),
            };
            let entry_dir = root.join("installed");
            let mut updates = PluginUpdates::new();
            updates
                .states
                .insert(entry_dir.clone(), PluginUpdateState::Staged(staged));

            updates.discard(&entry_dir);

            assert!(!staging.exists());
            assert!(matches!(
                updates.status_for(&entry_dir),
                PluginUpdateRowState::Idle
            ));
            let _ = std::fs::remove_dir_all(root);
        }
    }
}
