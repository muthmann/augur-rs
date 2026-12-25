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
        pub(crate) fn start_automatic_check(&mut self) -> bool {
            false
        }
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

        /// Start the once-a-day check, if it is due and enabled. Returns
        /// whether it was started.
        pub(crate) fn start_automatic_check(&mut self) -> bool {
            if !self.prefs.check_on_startup || self.prefs.checked_recently() {
                return false;
            }
            self.automatic = true;
            self.spawn_check();
            true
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
                    "Looks for a newer release and for new plugins at most once a day. Nothing is \
                     installed without asking.",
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

        pub(crate) fn start_available_download(&mut self, _entry_dir: PathBuf) {}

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
        collections::HashMap,
        path::{Path, PathBuf},
        sync::mpsc::{self, Receiver, Sender},
        time::Duration,
    };

    use augur_runtime::PluginUiDescriptor;
    use augur_update::{
        PluginRelease, PluginUpdateSource, PluginUpdateStatus, StagedPluginUpdate, UpdateError,
    };
    use crossbeam_channel::{unbounded, Receiver as UpdateReceiver, Sender as UpdateSender};

    use super::PluginUpdateRowState;

    #[derive(Debug)]
    enum PluginUpdateState {
        Idle,
        Checking(PluginUpdateSource),
        UpToDate(PluginUpdateSource),
        Available(PluginRelease),
        Downloading(PluginUpdateSource),
        Staged(StagedPluginUpdate),
        WaitingUnload(UnloadOperation),
        ReadyApply(UnloadedPluginUpdate),
        WaitingReload(ReloadOperation),
        Error(String),
    }

    #[derive(Debug)]
    struct UnloadOperation {
        staged: StagedPluginUpdate,
        was_enabled: bool,
        outcome: Receiver<Result<(), String>>,
    }

    #[derive(Debug)]
    struct UnloadedPluginUpdate {
        staged: StagedPluginUpdate,
        was_enabled: bool,
    }

    #[derive(Debug)]
    struct ReloadOperation {
        source: PluginUpdateSource,
        version: String,
        was_enabled: bool,
        outcome: Receiver<Result<(), String>>,
        acknowledged: bool,
    }

    enum Message {
        Checked {
            entry_dir: PathBuf,
            source: PluginUpdateSource,
            result: Box<Result<PluginUpdateStatus, UpdateError>>,
        },
        Downloaded {
            entry_dir: PathBuf,
            source: PluginUpdateSource,
            result: Box<Result<StagedPluginUpdate, UpdateError>>,
        },
    }

    pub(crate) struct PluginUpdates {
        states: HashMap<PathBuf, PluginUpdateState>,
        sender: UpdateSender<Message>,
        inbox: Option<UpdateReceiver<Message>>,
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
        /// thread. Paths and exact source fingerprints identify results so a
        /// rescan or A→B replacement cannot associate old work with new files.
        pub(crate) fn check_all(&mut self, descriptors: &[PluginUiDescriptor]) {
            self.clear_stale_for_unconfigured(descriptors);
            if self.is_checking() {
                return;
            }

            let mut sources = Vec::new();
            for descriptor in descriptors {
                let Some(source) = plugin_update_source(descriptor) else {
                    continue;
                };
                if matches!(
                    self.states.get(&descriptor.entry_dir),
                    Some(
                        PluginUpdateState::Downloading(_)
                            | PluginUpdateState::Staged(_)
                            | PluginUpdateState::WaitingUnload(_)
                            | PluginUpdateState::ReadyApply(_)
                            | PluginUpdateState::WaitingReload(_)
                    )
                ) {
                    continue;
                }

                self.states.insert(
                    descriptor.entry_dir.clone(),
                    PluginUpdateState::Checking(source.clone()),
                );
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
                    let _ = sender.send(Message::Checked {
                        entry_dir,
                        source,
                        result: Box::new(result),
                    });
                    if let Some(ctx) = &repaint {
                        ctx.request_repaint();
                    }
                }
            });
        }

        pub(crate) fn start_available_download(&mut self, entry_dir: PathBuf) {
            let Some(PluginUpdateState::Available(release)) = self.states.get(&entry_dir) else {
                return;
            };
            self.start_download(entry_dir, release.clone());
        }

        fn start_download(&mut self, entry_dir: PathBuf, release: PluginRelease) {
            if matches!(
                self.states.get(&entry_dir),
                Some(
                    PluginUpdateState::Downloading(_)
                        | PluginUpdateState::Staged(_)
                        | PluginUpdateState::WaitingUnload(_)
                        | PluginUpdateState::ReadyApply(_)
                        | PluginUpdateState::WaitingReload(_)
                )
            ) {
                return;
            }
            let source = release.source.clone();
            self.states.insert(
                entry_dir.clone(),
                PluginUpdateState::Downloading(source.clone()),
            );
            let sender = self.sender.clone();
            let repaint = self.repaint.clone();
            std::thread::spawn(move || {
                let result =
                    augur_update::download_and_stage_plugin(&release, source.token_env.as_deref());
                let message = Message::Downloaded {
                    entry_dir,
                    source,
                    result: Box::new(result),
                };
                if let Err(error) = sender.send(message) {
                    // The app closed while downloading. The receiver can no
                    // longer clean the verified staging directory, so do it here.
                    if let Message::Downloaded { result, .. } = error.0 {
                        if let Ok(staged) = *result {
                            augur_update::discard_staged_plugin(&staged);
                        }
                    }
                }
                if let Some(ctx) = &repaint {
                    ctx.request_repaint();
                }
            });
        }

        /// Drain all completed background and worker operations without blocking.
        pub(crate) fn poll(&mut self, ctx: &egui::Context) {
            self.repaint = Some(ctx.clone());
            let Some(inbox) = &self.inbox else {
                return;
            };
            while let Ok(message) = inbox.try_recv() {
                match message {
                    Message::Checked {
                        entry_dir,
                        source,
                        result,
                    } => {
                        self.checking = self.checking.saturating_sub(1);
                        if !matches!(
                            self.states.get(&entry_dir),
                            Some(PluginUpdateState::Checking(expected)) if expected == &source
                        ) {
                            continue;
                        }
                        let state = match *result {
                            Ok(PluginUpdateStatus::UpToDate(_)) => {
                                PluginUpdateState::UpToDate(source)
                            }
                            Ok(PluginUpdateStatus::Available(release)) => {
                                if release.source == source {
                                    PluginUpdateState::Available(*release)
                                } else {
                                    PluginUpdateState::Error(
                                        "The release server returned an update for a different plugin or source; nothing was downloaded.".into(),
                                    )
                                }
                            }
                            Err(error) => PluginUpdateState::Error(error.to_string()),
                        };
                        self.states.insert(entry_dir, state);
                    }
                    Message::Downloaded {
                        entry_dir,
                        source,
                        result,
                    } => {
                        let current = matches!(
                            self.states.get(&entry_dir),
                            Some(PluginUpdateState::Downloading(expected)) if expected == &source
                        );
                        if !current {
                            if let Ok(staged) = *result {
                                augur_update::discard_staged_plugin(&staged);
                            }
                            continue;
                        }
                        let state = match *result {
                            Ok(staged) if staged.source == source => {
                                PluginUpdateState::Staged(staged)
                            }
                            Ok(staged) => {
                                augur_update::discard_staged_plugin(&staged);
                                PluginUpdateState::Error(
                                    "The downloaded update fingerprint changed during staging; it was discarded without replacing files.".into(),
                                )
                            }
                            Err(error) => PluginUpdateState::Error(error.to_string()),
                        };
                        self.states.insert(entry_dir, state);
                    }
                }
            }

            let lifecycle_paths: Vec<PathBuf> = self
                .states
                .iter()
                .filter(|(_, state)| {
                    matches!(
                        state,
                        PluginUpdateState::WaitingUnload(_) | PluginUpdateState::WaitingReload(_)
                    )
                })
                .map(|(entry_dir, _)| entry_dir.clone())
                .collect();
            for entry_dir in lifecycle_paths {
                self.poll_lifecycle(&entry_dir);
            }

            if self.states.values().any(|state| {
                matches!(
                    state,
                    PluginUpdateState::Staged(_)
                        | PluginUpdateState::WaitingUnload(_)
                        | PluginUpdateState::ReadyApply(_)
                        | PluginUpdateState::WaitingReload(_)
                )
            }) {
                ctx.request_repaint();
            } else if self.is_checking()
                || self
                    .states
                    .values()
                    .any(|state| matches!(state, PluginUpdateState::Downloading(_)))
            {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        fn poll_lifecycle(&mut self, entry_dir: &Path) {
            let Some(state) = self.states.get_mut(entry_dir) else {
                return;
            };
            let previous = std::mem::replace(state, PluginUpdateState::Idle);
            *state = match previous {
                PluginUpdateState::WaitingUnload(operation) => match operation.outcome.try_recv() {
                    Ok(Ok(())) => PluginUpdateState::ReadyApply(UnloadedPluginUpdate {
                        staged: operation.staged,
                        was_enabled: operation.was_enabled,
                    }),
                    Ok(Err(error)) => {
                        augur_update::discard_staged_plugin(&operation.staged);
                        PluginUpdateState::Error(format!(
                                "The plugin could not be unloaded for update: {error}. Close any open camera source owned by the plugin, then check again. Installed files were not changed."
                            ))
                    }
                    Err(mpsc::TryRecvError::Empty) => PluginUpdateState::WaitingUnload(operation),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        augur_update::discard_staged_plugin(&operation.staged);
                        PluginUpdateState::Error(
                                "The analysis worker stopped before confirming the unload. Restart AugurRS and check again; installed files were not changed.".into(),
                            )
                    }
                },
                PluginUpdateState::WaitingReload(mut operation) => {
                    match operation.outcome.try_recv() {
                        Ok(Ok(())) => {
                            operation.acknowledged = true;
                            PluginUpdateState::WaitingReload(operation)
                        }
                        Ok(Err(error)) => PluginUpdateState::Error(format!(
                            "Plugin v{} was installed, but reload failed: {error}. Inspect the plugin load error and reinstall or restore the plugin before using it.",
                            operation.version
                        )),
                        Err(mpsc::TryRecvError::Empty) => {
                            PluginUpdateState::WaitingReload(operation)
                        }
                        Err(mpsc::TryRecvError::Disconnected) => PluginUpdateState::Error(format!(
                            "Plugin v{} was installed, but the analysis worker stopped before confirming reload. Restart AugurRS and inspect the plugin before using it.",
                            operation.version
                        )),
                    }
                }
                other => other,
            };
        }

        pub(crate) fn status_for(&self, entry_dir: &Path) -> PluginUpdateRowState<'_> {
            match self.states.get(entry_dir) {
                None | Some(PluginUpdateState::Idle) => PluginUpdateRowState::Idle,
                Some(PluginUpdateState::Checking(_)) => PluginUpdateRowState::Checking,
                Some(PluginUpdateState::UpToDate(_)) => PluginUpdateRowState::UpToDate,
                Some(PluginUpdateState::Available(release)) => {
                    PluginUpdateRowState::Available(release.version.to_string())
                }
                Some(PluginUpdateState::Downloading(_)) => PluginUpdateRowState::Downloading,
                Some(
                    PluginUpdateState::Staged(_)
                    | PluginUpdateState::WaitingUnload(_)
                    | PluginUpdateState::ReadyApply(_)
                    | PluginUpdateState::WaitingReload(_),
                ) => PluginUpdateRowState::Installing,
                Some(PluginUpdateState::Error(error)) => PluginUpdateRowState::Error(error),
            }
        }

        pub(crate) fn next_ready_to_unload(&self) -> Option<PathBuf> {
            self.states.iter().find_map(|(entry_dir, state)| {
                matches!(state, PluginUpdateState::Staged(_)).then(|| entry_dir.clone())
            })
        }

        /// Revalidate immediately before unload and capture the enabled state
        /// that the eventual successful reload must restore.
        pub(crate) fn begin_unload(
            &mut self,
            entry_dir: &Path,
            descriptor: &PluginUiDescriptor,
        ) -> Option<(usize, Sender<Result<(), String>>)> {
            let current = plugin_update_source(descriptor);
            let ready = matches!(
                self.states.get(entry_dir),
                Some(PluginUpdateState::Staged(staged)) if Some(&staged.source) == current.as_ref()
            );
            if !ready {
                self.fail_apply(
                    entry_dir,
                    "The plugin identity, version, or update source changed before unload. The staged update was discarded; no files were replaced.".into(),
                );
                return None;
            }
            let Some(PluginUpdateState::Staged(staged)) = self.states.remove(entry_dir) else {
                unreachable!("staged state was checked before removal");
            };
            let (sender, outcome) = mpsc::channel();
            self.states.insert(
                entry_dir.to_path_buf(),
                PluginUpdateState::WaitingUnload(UnloadOperation {
                    staged,
                    was_enabled: descriptor.enabled,
                    outcome,
                }),
            );
            Some((descriptor.index, sender))
        }

        pub(crate) fn next_ready_to_apply(&self) -> Option<PathBuf> {
            self.states.iter().find_map(|(entry_dir, state)| {
                matches!(state, PluginUpdateState::ReadyApply(_)).then(|| entry_dir.clone())
            })
        }

        /// A successful unload acknowledgement is required, but is not enough:
        /// compare the exact fingerprint again at the last point before touching
        /// the installed library and manifest.
        pub(crate) fn take_ready_to_apply(
            &mut self,
            entry_dir: &Path,
            descriptor: &PluginUiDescriptor,
        ) -> Option<(StagedPluginUpdate, bool)> {
            let current = plugin_update_source(descriptor);
            let ready = matches!(
                self.states.get(entry_dir),
                Some(PluginUpdateState::ReadyApply(operation))
                    if Some(&operation.staged.source) == current.as_ref()
            );
            if !ready {
                self.fail_apply(
                    entry_dir,
                    "The plugin identity, version, or update source changed after unload. The staged update was discarded before file replacement.".into(),
                );
                return None;
            }
            // The acknowledgement is published with a fresh descriptor. Until
            // that descriptor arrives, keep the staged update and wait.
            if descriptor.status_label != "unloaded" {
                return None;
            }
            match self.states.remove(entry_dir) {
                Some(PluginUpdateState::ReadyApply(operation)) => {
                    Some((operation.staged, operation.was_enabled))
                }
                _ => unreachable!("ready state was checked before removal"),
            }
        }

        pub(crate) fn begin_reload(
            &mut self,
            entry_dir: &Path,
            staged: &StagedPluginUpdate,
            was_enabled: bool,
        ) -> Sender<Result<(), String>> {
            let (sender, outcome) = mpsc::channel();
            self.states.insert(
                entry_dir.to_path_buf(),
                PluginUpdateState::WaitingReload(ReloadOperation {
                    source: staged.source.clone(),
                    version: staged.version.to_string(),
                    was_enabled,
                    outcome,
                    acknowledged: false,
                }),
            );
            sender
        }

        pub(crate) fn next_ready_to_finish(&self) -> Option<PathBuf> {
            self.states.iter().find_map(|(entry_dir, state)| {
                matches!(
                    state,
                    PluginUpdateState::WaitingReload(operation) if operation.acknowledged
                )
                .then(|| entry_dir.clone())
            })
        }

        /// Finish only after the worker acknowledged reload *and* its loaded
        /// descriptor proves the expected identity, version, and enabled state.
        /// `Ok(None)` means the acknowledgement arrived before that descriptor.
        pub(crate) fn finish_reload(
            &mut self,
            entry_dir: &Path,
            descriptor: &PluginUiDescriptor,
        ) -> Result<Option<String>, String> {
            let Some(PluginUpdateState::WaitingReload(operation)) = self.states.get(entry_dir)
            else {
                return Ok(None);
            };
            if !operation.acknowledged || descriptor.status_label != "loaded" {
                return Ok(None);
            }
            let expected_id = operation.source.plugin_id.clone();
            let expected_version = operation.version.clone();
            let was_enabled = operation.was_enabled;
            let actual_id = plugin_identity(descriptor);
            // Control snapshots and the acknowledgement use separate channels.
            // A pre-replacement descriptor can legitimately arrive first; it is
            // stale evidence, not evidence that the wrong update was installed.
            if actual_id == expected_id && descriptor.version == operation.source.installed_version
            {
                return Ok(None);
            }
            let valid = actual_id == expected_id
                && descriptor.version == expected_version
                && descriptor.load_error.is_none()
                && descriptor.enabled == was_enabled;
            if !valid {
                let error = format!(
                    "Reload completed, but the loaded plugin did not match the update (expected {expected_id} v{expected_version}, enabled={was_enabled}; found {actual_id} v{}, enabled={}). Inspect the plugin directory before retrying.",
                    descriptor.version, descriptor.enabled
                );
                self.fail_apply(entry_dir, error.clone());
                return Err(error);
            }

            let source = plugin_update_source(descriptor);
            self.states.insert(
                entry_dir.to_path_buf(),
                source.map_or(PluginUpdateState::Idle, PluginUpdateState::UpToDate),
            );
            Ok(Some(expected_version))
        }

        pub(crate) fn fail_apply(&mut self, entry_dir: &Path, error: String) {
            if let Some(state) = self.states.remove(entry_dir) {
                discard_state(state);
            }
            self.states
                .insert(entry_dir.to_path_buf(), PluginUpdateState::Error(error));
        }

        pub(crate) fn discard(&mut self, entry_dir: &Path) {
            if let Some(state) = self.states.remove(entry_dir) {
                discard_state(state);
            }
        }

        pub(crate) fn clear_stale_for_unconfigured(&mut self, descriptors: &[PluginUiDescriptor]) {
            let configured: HashMap<PathBuf, PluginUpdateSource> = descriptors
                .iter()
                .filter_map(|descriptor| {
                    plugin_update_source(descriptor)
                        .map(|source| (descriptor.entry_dir.clone(), source))
                })
                .collect();
            let stale: Vec<PathBuf> = self
                .states
                .iter()
                .filter(|(entry_dir, state)| {
                    let missing = !configured.contains_key(*entry_dir);
                    let changed = configured.get(*entry_dir).is_some_and(|current| {
                        state_source(state).is_some_and(|source| source != current)
                    });
                    missing || changed
                })
                .map(|(entry_dir, _)| entry_dir.clone())
                .collect();
            for entry_dir in stale {
                if matches!(
                    self.states.get(&entry_dir),
                    Some(PluginUpdateState::WaitingUnload(_) | PluginUpdateState::ReadyApply(_))
                ) {
                    self.fail_apply(
                        &entry_dir,
                        "The plugin identity, version, or update source changed during installation. The staged update was discarded before file replacement.".into(),
                    );
                } else {
                    self.discard(&entry_dir);
                }
            }
        }

        #[cfg(test)]
        pub(crate) fn stage_for_test(&mut self, entry_dir: PathBuf, staged: StagedPluginUpdate) {
            self.states
                .insert(entry_dir, PluginUpdateState::Staged(staged));
        }
    }

    fn plugin_identity(descriptor: &PluginUiDescriptor) -> String {
        let fallback = descriptor.id.clone().or_else(|| {
            descriptor
                .entry_dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        let asset_prefix = descriptor
            .update
            .as_ref()
            .and_then(|config| config.asset_prefix.clone())
            .or_else(|| fallback.clone())
            .unwrap_or_else(|| descriptor.name.clone());
        fallback.unwrap_or(asset_prefix)
    }

    /// The complete identity of one check/download/stage operation. Every
    /// asynchronous result and destructive lifecycle boundary compares this
    /// exact value, not just the installation path.
    fn plugin_update_source(descriptor: &PluginUiDescriptor) -> Option<PluginUpdateSource> {
        let config = descriptor.update.as_ref()?;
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
        Some(PluginUpdateSource {
            plugin_id: fallback.unwrap_or_else(|| asset_prefix.clone()),
            installed_version: descriptor.version.clone(),
            github_repo: config.github_repo.clone(),
            asset_prefix,
            token_env: config.token_env.clone(),
        })
    }

    fn state_source(state: &PluginUpdateState) -> Option<&PluginUpdateSource> {
        match state {
            PluginUpdateState::Checking(source)
            | PluginUpdateState::UpToDate(source)
            | PluginUpdateState::Downloading(source) => Some(source),
            PluginUpdateState::Available(release) => Some(&release.source),
            PluginUpdateState::Staged(staged) => Some(&staged.source),
            PluginUpdateState::WaitingUnload(operation) => Some(&operation.staged.source),
            PluginUpdateState::ReadyApply(operation) => Some(&operation.staged.source),
            PluginUpdateState::Idle
            | PluginUpdateState::WaitingReload(_)
            | PluginUpdateState::Error(_) => None,
        }
    }

    fn discard_state(state: PluginUpdateState) {
        match state {
            PluginUpdateState::Staged(staged) => {
                augur_update::discard_staged_plugin(&staged);
            }
            PluginUpdateState::WaitingUnload(operation) => {
                augur_update::discard_staged_plugin(&operation.staged);
            }
            PluginUpdateState::ReadyApply(operation) => {
                augur_update::discard_staged_plugin(&operation.staged);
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
                    if let Message::Downloaded { result, .. } = message {
                        if let Ok(staged) = *result {
                            augur_update::discard_staged_plugin(&staged);
                        }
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

        use augur_plugin_api::{PluginCapabilities, PluginInput, SettingsSchema};
        use augur_runtime::PluginUpdateConfig;
        use augur_update::{PluginReleaseAsset, Version};

        use super::*;

        fn source() -> PluginUpdateSource {
            PluginUpdateSource {
                plugin_id: "org.example.demo".into(),
                installed_version: "1.0.0".into(),
                github_repo: "example/demo".into(),
                asset_prefix: "demo".into(),
                token_env: Some("DEMO_TOKEN".into()),
            }
        }

        fn descriptor(entry_dir: &Path, source: &PluginUpdateSource) -> PluginUiDescriptor {
            PluginUiDescriptor {
                index: 3,
                entry_dir: entry_dir.to_path_buf(),
                update: Some(PluginUpdateConfig {
                    github_repo: source.github_repo.clone(),
                    asset_prefix: Some(source.asset_prefix.clone()),
                    token_env: source.token_env.clone(),
                }),
                name: "Demo".into(),
                id: Some(source.plugin_id.clone()),
                description: String::new(),
                domain: String::new(),
                version: source.installed_version.clone(),
                phase_label: "test",
                status_label: "loaded",
                load_error: None,
                enabled: true,
                input_kind: PluginInput::FrameOnly,
                capabilities: PluginCapabilities::default(),
                dependencies: Vec::new(),
                declared_host_commands: Vec::new(),
                settings_schema: SettingsSchema::default(),
                setting_values: HashMap::new(),
                status_entries: Vec::new(),
                has_control_extension: false,
                has_source_extension: false,
            }
        }

        fn temp_root(label: &str) -> PathBuf {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            std::env::temp_dir().join(format!(
                "augur-gui-plugin-update-{label}-{}-{unique}",
                std::process::id()
            ))
        }

        fn staged(root: &Path, source: PluginUpdateSource) -> StagedPluginUpdate {
            let staging = root.join("staging");
            std::fs::create_dir_all(&staging).unwrap();
            let library = staging.join("plugin.dylib");
            std::fs::write(&library, b"verified test payload").unwrap();
            StagedPluginUpdate {
                source,
                staging_dir: staging,
                library_path: library,
                library_name: "plugin.dylib".into(),
                manifest_path: None,
                version: Version::parse("2.0.0").unwrap(),
            }
        }

        fn release(source: PluginUpdateSource) -> PluginRelease {
            PluginRelease {
                source,
                version: Version::parse("2.0.0").unwrap(),
                tag: "v2.0.0".into(),
                notes_url: "https://example.invalid/release".into(),
                library_asset: PluginReleaseAsset {
                    name: "demo.dylib".into(),
                    download_url: "https://example.invalid/demo.dylib".into(),
                    api_url: None,
                    size: 1,
                },
                manifest_asset: None,
                checksums_url: "https://example.invalid/SHA256SUMS".into(),
                checksums_api_url: None,
            }
        }

        #[test]
        fn source_fingerprint_contains_every_update_identity_field() {
            let root = PathBuf::from("/plugins/demo");
            let expected = source();
            let descriptor = descriptor(&root, &expected);
            assert_eq!(plugin_update_source(&descriptor), Some(expected));
        }

        #[test]
        fn every_source_change_invalidates_and_discards_staged_work() {
            let original = source();
            let mut id = original.clone();
            id.plugin_id = "org.example.other".into();
            let mut version = original.clone();
            version.installed_version = "1.0.1".into();
            let mut repo = original.clone();
            repo.github_repo = "example/other".into();
            let mut prefix = original.clone();
            prefix.asset_prefix = "other".into();
            let mut token = original.clone();
            token.token_env = Some("OTHER_TOKEN".into());

            for changed in [id, version, repo, prefix, token] {
                let root = temp_root("source-change");
                let entry_dir = root.join("installed");
                let staged = staged(&root, original.clone());
                let staging = staged.staging_dir.clone();
                let mut updates = PluginUpdates::new();
                updates.stage_for_test(entry_dir.clone(), staged);

                updates.clear_stale_for_unconfigured(&[descriptor(&entry_dir, &changed)]);

                assert!(matches!(
                    updates.status_for(&entry_dir),
                    PluginUpdateRowState::Idle
                ));
                assert!(!staging.exists());
                let _ = std::fs::remove_dir_all(root);
            }
        }

        #[test]
        fn late_check_result_cannot_complete_a_reconfigured_check() {
            let root = temp_root("check-race");
            let entry_dir = root.join("installed");
            let old = source();
            let mut new = old.clone();
            new.github_repo = "example/new".into();
            let mut updates = PluginUpdates::new();
            updates
                .states
                .insert(entry_dir.clone(), PluginUpdateState::Checking(old.clone()));
            updates.checking = 1;
            updates.clear_stale_for_unconfigured(&[descriptor(&entry_dir, &new)]);
            updates
                .states
                .insert(entry_dir.clone(), PluginUpdateState::Checking(new.clone()));
            updates.checking = 1;

            updates
                .sender
                .send(Message::Checked {
                    entry_dir: entry_dir.clone(),
                    source: old,
                    result: Box::new(Ok(PluginUpdateStatus::Available(Box::new(release(
                        source(),
                    ))))),
                })
                .unwrap();
            updates.poll(&egui::Context::default());

            assert!(matches!(
                updates.states.get(&entry_dir),
                Some(PluginUpdateState::Checking(expected)) if expected == &new
            ));
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn late_download_is_discarded_after_reconfiguration() {
            let root = temp_root("download-race");
            let entry_dir = root.join("installed");
            let old = source();
            let mut new = old.clone();
            new.asset_prefix = "new".into();
            let staged = staged(&root, old.clone());
            let staging = staged.staging_dir.clone();
            let mut updates = PluginUpdates::new();
            updates.states.insert(
                entry_dir.clone(),
                PluginUpdateState::Downloading(old.clone()),
            );
            updates.clear_stale_for_unconfigured(&[descriptor(&entry_dir, &new)]);
            updates.states.insert(
                entry_dir.clone(),
                PluginUpdateState::Downloading(new.clone()),
            );

            updates
                .sender
                .send(Message::Downloaded {
                    entry_dir: entry_dir.clone(),
                    source: old,
                    result: Box::new(Ok(staged)),
                })
                .unwrap();
            updates.poll(&egui::Context::default());

            assert!(matches!(
                updates.states.get(&entry_dir),
                Some(PluginUpdateState::Downloading(expected)) if expected == &new
            ));
            assert!(!staging.exists());
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn a_to_b_same_path_is_rejected_before_unload_and_apply() {
            for before_unload in [true, false] {
                let root = temp_root("a-to-b");
                let entry_dir = root.join("installed");
                std::fs::create_dir_all(&entry_dir).unwrap();
                let installed = entry_dir.join("plugin.dylib");
                std::fs::write(&installed, b"plugin B").unwrap();
                let staged = staged(&root, source());
                let mut b_source = source();
                b_source.plugin_id = "org.example.b".into();
                let mut b = descriptor(&entry_dir, &b_source);
                let mut updates = PluginUpdates::new();
                if before_unload {
                    updates.stage_for_test(entry_dir.clone(), staged);
                    assert!(updates.begin_unload(&entry_dir, &b).is_none());
                } else {
                    b.status_label = "unloaded";
                    updates.states.insert(
                        entry_dir.clone(),
                        PluginUpdateState::ReadyApply(UnloadedPluginUpdate {
                            staged,
                            was_enabled: true,
                        }),
                    );
                    assert!(updates.take_ready_to_apply(&entry_dir, &b).is_none());
                }

                assert_eq!(std::fs::read(&installed).unwrap(), b"plugin B");
                assert!(matches!(
                    updates.status_for(&entry_dir),
                    PluginUpdateRowState::Error(_)
                ));
                let _ = std::fs::remove_dir_all(root);
            }
        }

        #[test]
        fn a_to_b_during_unload_ignores_the_late_acknowledgement() {
            let root = temp_root("a-to-b-unloading");
            let entry_dir = root.join("installed");
            std::fs::create_dir_all(&entry_dir).unwrap();
            let installed = entry_dir.join("plugin.dylib");
            std::fs::write(&installed, b"plugin B").unwrap();
            let staged = staged(&root, source());
            let staging = staged.staging_dir.clone();
            let a = descriptor(&entry_dir, &source());
            let mut b_source = source();
            b_source.plugin_id = "org.example.b".into();
            let b = descriptor(&entry_dir, &b_source);
            let mut updates = PluginUpdates::new();
            updates.stage_for_test(entry_dir.clone(), staged);
            let (_, result) = updates.begin_unload(&entry_dir, &a).unwrap();

            updates.clear_stale_for_unconfigured(&[b]);
            // Invalidation closes the outcome receiver, so a late worker ack
            // cannot be delivered into a new operation for the same path.
            assert!(result.send(Ok(())).is_err());
            updates.poll(&egui::Context::default());

            assert!(updates.next_ready_to_apply().is_none());
            assert!(matches!(
                updates.status_for(&entry_dir),
                PluginUpdateRowState::Error(_)
            ));
            assert_eq!(std::fs::read(&installed).unwrap(), b"plugin B");
            assert!(!staging.exists());
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn unload_error_is_actionable_and_preserves_no_file_apply() {
            let root = temp_root("unload-error");
            let entry_dir = root.join("installed");
            let descriptor = descriptor(&entry_dir, &source());
            let staged = staged(&root, source());
            let staging = staged.staging_dir.clone();
            let mut updates = PluginUpdates::new();
            updates.stage_for_test(entry_dir.clone(), staged);
            let (_, result) = updates.begin_unload(&entry_dir, &descriptor).unwrap();

            result
                .send(Err("2 camera source sessions are open".into()))
                .unwrap();
            updates.poll(&egui::Context::default());

            let PluginUpdateRowState::Error(error) = updates.status_for(&entry_dir) else {
                panic!("unload failure must be visible");
            };
            assert!(error.contains("could not be unloaded"));
            assert!(error.contains("Close any open camera source"));
            assert!(error.contains("files were not changed"));
            assert!(updates.next_ready_to_apply().is_none());
            assert!(!staging.exists());
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn successful_unload_ack_is_required_before_apply() {
            let root = temp_root("unload-ack");
            let entry_dir = root.join("installed");
            let mut descriptor = descriptor(&entry_dir, &source());
            let staged = staged(&root, source());
            let mut updates = PluginUpdates::new();
            updates.stage_for_test(entry_dir.clone(), staged);
            let (_, result) = updates.begin_unload(&entry_dir, &descriptor).unwrap();
            assert!(updates.next_ready_to_apply().is_none());

            result.send(Ok(())).unwrap();
            updates.poll(&egui::Context::default());
            descriptor.status_label = "unloaded";
            let (_, was_enabled) = updates
                .take_ready_to_apply(&entry_dir, &descriptor)
                .unwrap();
            assert!(was_enabled);
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn reload_restores_enabled_and_disabled_states_before_success() {
            for was_enabled in [true, false] {
                let root = temp_root("reload-enabled");
                let entry_dir = root.join("installed");
                let staged = staged(&root, source());
                let mut updates = PluginUpdates::new();
                let result = updates.begin_reload(&entry_dir, &staged, was_enabled);
                result.send(Ok(())).unwrap();
                updates.poll(&egui::Context::default());
                assert_eq!(updates.next_ready_to_finish(), Some(entry_dir.clone()));

                let old = descriptor(&entry_dir, &source());
                assert_eq!(updates.finish_reload(&entry_dir, &old).unwrap(), None);

                let mut new_source = source();
                new_source.installed_version = "2.0.0".into();
                let mut loaded = descriptor(&entry_dir, &new_source);
                loaded.enabled = was_enabled;
                assert_eq!(
                    updates.finish_reload(&entry_dir, &loaded).unwrap(),
                    Some("2.0.0".into())
                );
                assert!(matches!(
                    updates.status_for(&entry_dir),
                    PluginUpdateRowState::UpToDate
                ));
                let _ = std::fs::remove_dir_all(root);
            }
        }

        #[test]
        fn reload_failure_never_finishes_as_up_to_date() {
            let root = temp_root("reload-error");
            let entry_dir = root.join("installed");
            let staged = staged(&root, source());
            let mut updates = PluginUpdates::new();
            let result = updates.begin_reload(&entry_dir, &staged, true);
            result.send(Err("ABI mismatch".into())).unwrap();
            updates.poll(&egui::Context::default());

            let PluginUpdateRowState::Error(error) = updates.status_for(&entry_dir) else {
                panic!("reload failure must be visible");
            };
            assert!(error.contains("was installed, but reload failed"));
            assert!(error.contains("ABI mismatch"));
            assert!(updates.next_ready_to_finish().is_none());
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn discard_removes_the_staging_directory() {
            let root = temp_root("discard");
            let entry_dir = root.join("installed");
            let staged = staged(&root, source());
            let staging = staged.staging_dir.clone();
            let mut updates = PluginUpdates::new();
            updates.stage_for_test(entry_dir.clone(), staged);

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
