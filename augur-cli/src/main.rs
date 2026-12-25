use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use augur_core::{
    camera::{
        BiasParameterSpec, BiasReadback, CameraCapabilities, CameraDriverRegistry,
        CameraParameterValue, CameraStream, OpenedCamera,
    },
    config::{CameraConfig, RoiConfig},
    metadata::{RecordingAnnotations, RecordingMetadata},
    pipeline::{free_space, seconds_until_full, sync_to_drive, PipelineOptions},
};
use augur_runtime::{
    default_plugins_dir, run_offline_analysis, OfflineAnalysisConfig, OfflineAnalysisOptions,
    PluginManager,
};
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "augur",
    version,
    about = "AugurRS — event-based vision camera and analysis CLI"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// List registered camera drivers and detected devices.
    Devices {
        /// Load camera plugins from this folder instead of ~/.augur/plugins
        #[arg(long)]
        plugins_dir: Option<PathBuf>,
    },
    /// Open a camera and print its identity, settings, and sensor readback.
    ///
    /// Does not write any settings to the camera.
    Status {
        /// Settings file to show; without it, the defaults of the camera
        #[arg(long)]
        config: Option<PathBuf>,
        /// Load camera plugins from this folder instead of ~/.augur/plugins
        #[arg(long)]
        plugins_dir: Option<PathBuf>,
        /// Camera driver, as listed by `augur devices`
        #[arg(long)]
        driver: Option<String>,
        /// Device ID, as listed by `augur devices`
        #[arg(long)]
        device: Option<String>,
    },
    /// Record a camera to a file, with its settings in a .toml file next to it.
    ///
    /// Runs until Ctrl+C, the end of the source, or --duration-s.
    Record {
        /// Recording to write: .raw, or .es / .dat for decoded event sources
        output: PathBuf,
        /// Settings file to apply; without it, the defaults of the camera
        #[arg(long)]
        config: Option<PathBuf>,
        /// Load camera plugins from this folder instead of ~/.augur/plugins
        #[arg(long)]
        plugins_dir: Option<PathBuf>,
        /// Camera driver, as listed by `augur devices`
        #[arg(long)]
        driver: Option<String>,
        /// Device ID, as listed by `augur devices`
        #[arg(long)]
        device: Option<String>,
        /// Stop after this many seconds
        #[arg(long)]
        duration_s: Option<u64>,
        /// Lab or notebook reference stored with the recording
        #[arg(long)]
        experiment_id: Option<String>,
        /// Person stored with the recording as its operator
        #[arg(long)]
        operator: Option<String>,
        /// Notes stored with the recording
        #[arg(long)]
        notes: Option<String>,
    },
    /// Run the enabled plugins over a whole recording and export their results.
    Analyze {
        /// Recording to analyze
        input: PathBuf,
        /// Analysis settings: time range, frame length, plugins
        #[arg(long)]
        config: Option<PathBuf>,
        /// Folder for the results; must not exist yet
        #[arg(long)]
        out: PathBuf,
        /// Load plugins from this folder instead of ~/.augur/plugins
        #[arg(long)]
        plugins_dir: Option<PathBuf>,
        /// Analyze from this timestamp [us] (overrides the config file)
        #[arg(long)]
        t_start_us: Option<u64>,
        /// Analyze up to, excluding, this timestamp [us] (overrides the config file)
        #[arg(long)]
        t_end_us: Option<u64>,
    },
    /// Show or edit a camera settings file.
    Config {
        #[command(subcommand)]
        cmd: ConfigCommand,
    },
    /// Inspect and update installed analysis plugins.
    Plugins {
        /// Work with this folder instead of ~/.augur/plugins
        #[arg(long)]
        plugins_dir: Option<PathBuf>,
        #[command(subcommand)]
        cmd: PluginsCommand,
    },
    /// Check for a newer release, and install it.
    #[cfg(feature = "self-update")]
    Update {
        /// Report what is available without downloading or installing.
        #[arg(long)]
        check_only: bool,
        /// Install without the confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ConfigCommand {
    /// Print a settings file, or the defaults of the built-in camera.
    Show {
        /// Settings file to print
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Set a bias, as an offset from the factory value of the sensor.
    SetBias {
        /// Bias to set: diff_on, diff_off, fo, hpf, or refr for the EVK4
        key: String,
        /// Offset from the factory value, such as 20 or -20
        #[arg(allow_negative_numbers = true)]
        value: i32,
        /// Settings file to change [default: augur.toml in this folder]
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Set the region of the sensor that is read out.
    SetRoi {
        /// Left edge in pixels
        x: u16,
        /// Top edge in pixels
        y: u16,
        /// Width in pixels
        width: u16,
        /// Height in pixels
        height: u16,
        /// Settings file to change [default: augur.toml in this folder]
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Add a pixel to the list of masked (ignored) pixels.
    SetMask {
        /// Column of the pixel
        x: u16,
        /// Row of the pixel
        y: u16,
        /// Settings file to change [default: augur.toml in this folder]
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum PluginsCommand {
    /// List installed plugins.
    List,
    /// List the plugins that `install` can download.
    #[cfg(feature = "self-update")]
    Available {
        /// List the plugins of this GitHub repository (link or owner/name).
        #[arg(long, value_name = "REPOSITORY")]
        from: Option<String>,
    },
    /// Download and install plugins by the name `available` shows.
    #[cfg(feature = "self-update")]
    Install {
        /// Names as shown by `augur plugins available`
        #[arg(required_unless_present = "from")]
        names: Vec<String>,
        /// Install from this GitHub repository (link or owner/name). Names can
        /// be left out if it has a single plugin. Plugins can do anything your
        /// user account can, so only use repositories you trust.
        #[arg(long, value_name = "REPOSITORY")]
        from: Option<String>,
    },
    /// Check configured release feeds for newer plugin versions.
    #[cfg(feature = "self-update")]
    CheckUpdates,
    /// Download and install all available plugin updates.
    #[cfg(feature = "self-update")]
    Update {
        /// Install without the confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.cmd {
        Command::Devices { plugins_dir } => devices(plugins_dir),
        Command::Status {
            config,
            plugins_dir,
            driver,
            device,
        } => status(config, plugins_dir, driver, device),
        Command::Record {
            output,
            config,
            plugins_dir,
            driver,
            device,
            duration_s,
            experiment_id,
            operator,
            notes,
        } => record(
            output,
            config,
            plugins_dir,
            driver,
            device,
            duration_s,
            RecordingAnnotations {
                experiment_id,
                operator,
                notes,
            }
            .normalized(),
        ),
        Command::Analyze {
            input,
            config,
            out,
            plugins_dir,
            t_start_us,
            t_end_us,
        } => analyze(input, config, out, plugins_dir, t_start_us, t_end_us),
        Command::Config { cmd } => config_cmd(cmd),
        Command::Plugins { plugins_dir, cmd } => plugins_cmd(plugins_dir, cmd),
        #[cfg(feature = "self-update")]
        Command::Update { check_only, yes } => update(check_only, yes),
    }
}

fn plugins_cmd(plugins_dir: Option<PathBuf>, cmd: PluginsCommand) -> Result<()> {
    let plugins_dir = plugins_dir.unwrap_or_else(default_plugins_dir);
    match cmd {
        PluginsCommand::List => plugins_list(plugins_dir),
        #[cfg(feature = "self-update")]
        PluginsCommand::Available { from: Some(link) } => repository_plugins_list(&link),
        #[cfg(feature = "self-update")]
        PluginsCommand::Available { from: None } => {
            for plugin in augur_update::PLUGIN_CATALOG {
                println!("{} ({})", plugin.folder(), plugin.name);
                println!("  {}", plugin.summary);
                println!("  from: {}", plugin.github_repo);
            }
            Ok(())
        }
        #[cfg(feature = "self-update")]
        PluginsCommand::Install {
            names,
            from: Some(link),
        } => repository_plugins_install(&plugins_dir, &link, &names),
        #[cfg(feature = "self-update")]
        PluginsCommand::Install { names, from: None } => plugins_install(&plugins_dir, &names),
        #[cfg(feature = "self-update")]
        PluginsCommand::CheckUpdates => plugins_check_updates(plugins_dir),
        #[cfg(feature = "self-update")]
        PluginsCommand::Update { yes } => plugins_update(plugins_dir, yes),
    }
}

fn scan_plugins(plugins_dir: PathBuf) -> Result<PluginManager> {
    let mut manager = PluginManager::new(plugins_dir);
    manager
        .scan_and_load()
        .map_err(anyhow::Error::msg)
        .with_context(|| {
            format!(
                "failed scanning plugins in {}",
                manager.plugins_dir().display()
            )
        })?;
    Ok(manager)
}

fn plugin_id(record: &augur_runtime::ManagedPlugin) -> Option<String> {
    if let Some(id) = record.plugin().and_then(|plugin| plugin.id()) {
        return Some(id.to_owned());
    }

    // Keep inspection and updates useful when the manifest is valid but the
    // library could not be loaded.
    let manifest = std::fs::read_to_string(record.entry_dir().join("plugin.toml")).ok()?;
    toml::from_str::<augur_runtime::PluginManifest>(&manifest)
        .ok()?
        .id
}

fn plugins_list(plugins_dir: PathBuf) -> Result<()> {
    let manager = scan_plugins(plugins_dir)?;
    if manager.records().is_empty() {
        println!(
            "no plugins installed in {}",
            manager.plugins_dir().display()
        );
        return Ok(());
    }

    for record in manager.records() {
        println!("{} {}", record.name(), record.version());
        println!("  status: {}", record.status_label());
        if let Some(id) = plugin_id(record) {
            println!("  id: {id}");
        }
        if let Some(update) = record.update_config() {
            println!("  update: {}", update.github_repo);
        }
        if let Some(error) = record.load_error() {
            println!("  error: {error}");
        }
    }
    Ok(())
}

#[cfg(feature = "self-update")]
fn plugins_install(plugins_dir: &Path, names: &[String]) -> Result<()> {
    let plugins = names
        .iter()
        .map(|name| {
            augur_update::PLUGIN_CATALOG
                .iter()
                .find(|plugin| plugin.folder() == name || plugin.id == name)
                .with_context(|| format!("unknown plugin '{name}'; see `augur plugins available`"))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut failed = false;
    for plugin in plugins {
        match augur_update::install_catalog_plugin(plugin, plugins_dir) {
            Ok(version) => println!("{}: installed {version}", plugin.name),
            Err(error) => {
                failed = true;
                eprintln!("{}: not installed: {error}", plugin.name);
            }
        }
    }
    if failed {
        anyhow::bail!("one or more plugins were not installed");
    }
    Ok(())
}

#[cfg(feature = "self-update")]
fn repository_plugins_list(link: &str) -> Result<()> {
    for plugin in augur_update::find_repository_plugins(link)? {
        println!("{} ({})", plugin.id, plugin.name);
        if !plugin.summary.is_empty() {
            println!("  {}", plugin.summary);
        }
        if let Some(version) = plugin.version() {
            println!("  version: {version}");
        }
        if let Some(problem) = plugin.problem() {
            println!("  not available: {problem}");
        }
        println!("  from: {}", plugin.github_repo);
    }
    Ok(())
}

#[cfg(feature = "self-update")]
fn repository_plugins_install(plugins_dir: &Path, link: &str, names: &[String]) -> Result<()> {
    let found = augur_update::find_repository_plugins(link)?;
    let ids = || {
        let ids: Vec<_> = found.iter().map(|plugin| plugin.id.as_str()).collect();
        ids.join(", ")
    };
    let chosen: Vec<_> = if names.is_empty() {
        anyhow::ensure!(
            found.len() == 1,
            "the repository has several plugins, name the ones to install: {}",
            ids()
        );
        found.iter().collect()
    } else {
        names
            .iter()
            .map(|name| {
                found
                    .iter()
                    .find(|plugin| {
                        plugin.id == *name || plugin.id.rsplit('.').next() == Some(name.as_str())
                    })
                    .with_context(|| format!("no plugin '{name}' in the repository: {}", ids()))
            })
            .collect::<Result<_>>()?
    };

    let mut failed = false;
    for plugin in chosen {
        match augur_update::install_repository_plugin(plugin, plugins_dir) {
            Ok(version) => println!("{}: installed {version}", plugin.name),
            Err(error) => {
                failed = true;
                eprintln!("{}: not installed: {error}", plugin.name);
            }
        }
    }
    anyhow::ensure!(!failed, "one or more plugins were not installed");
    Ok(())
}

#[cfg(feature = "self-update")]
fn plugin_update_source(
    record: &augur_runtime::ManagedPlugin,
) -> Option<augur_update::PluginUpdateSource> {
    let update = record.update_config()?;
    let fallback_id = record
        .entry_dir()
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| record.name().to_owned());
    let plugin_id = plugin_id(record).unwrap_or(fallback_id);
    Some(augur_update::PluginUpdateSource {
        installed_version: record.version().to_owned(),
        github_repo: update.github_repo.clone(),
        asset_prefix: update
            .asset_prefix
            .clone()
            .unwrap_or_else(|| plugin_id.clone()),
        token_env: update.token_env.clone(),
        plugin_id,
    })
}

#[cfg(feature = "self-update")]
fn plugins_check_updates(plugins_dir: PathBuf) -> Result<()> {
    let manager = scan_plugins(plugins_dir)?;
    let mut configured = 0;
    let mut failed = false;

    for record in manager.records() {
        let Some(source) = plugin_update_source(record) else {
            continue;
        };
        configured += 1;
        match augur_update::check_plugin_update(&source) {
            Ok(augur_update::PluginUpdateStatus::UpToDate(version)) => {
                println!("{}: up to date ({version})", record.name());
            }
            Ok(augur_update::PluginUpdateStatus::Available(release)) => {
                println!(
                    "{}: update available {} ({})",
                    record.name(),
                    release.version,
                    release.notes_url
                );
            }
            Err(error) => {
                failed = true;
                eprintln!("{}: update check failed: {error}", record.name());
            }
        }
    }

    if configured == 0 {
        println!("no installed plugins have an update source configured");
    }
    if failed {
        anyhow::bail!("one or more plugin update checks failed");
    }
    Ok(())
}

#[cfg(feature = "self-update")]
struct PendingPluginUpdate {
    name: String,
    plugin_dir: PathBuf,
    library_file_name: Option<String>,
    token_env: Option<String>,
    release: Box<augur_update::PluginRelease>,
}

#[cfg(feature = "self-update")]
fn plugins_update(plugins_dir: PathBuf, assume_yes: bool) -> Result<()> {
    let manager = scan_plugins(plugins_dir)?;
    let mut configured = 0;
    let mut failed = false;
    let mut pending = Vec::new();

    for record in manager.records() {
        let Some(source) = plugin_update_source(record) else {
            continue;
        };
        configured += 1;
        match augur_update::check_plugin_update(&source) {
            Ok(augur_update::PluginUpdateStatus::UpToDate(version)) => {
                println!("{}: up to date ({version})", record.name());
            }
            Ok(augur_update::PluginUpdateStatus::Available(release)) => {
                println!(
                    "{}: update available {} -> {} ({})",
                    record.name(),
                    source.installed_version,
                    release.version,
                    release.notes_url
                );
                pending.push(PendingPluginUpdate {
                    name: record.name().to_owned(),
                    plugin_dir: record.entry_dir().to_path_buf(),
                    library_file_name: record.library_file_name(),
                    token_env: source.token_env,
                    release,
                });
            }
            Err(error) => {
                failed = true;
                eprintln!("{}: update check failed: {error}", record.name());
            }
        }
    }

    if configured == 0 {
        println!("no installed plugins have an update source configured");
    }
    if pending.is_empty() {
        if failed {
            anyhow::bail!("one or more plugin update checks failed");
        }
        return Ok(());
    }

    if !assume_yes && !confirm(&format!("install {} plugin update(s) now?", pending.len()))? {
        println!("cancelled");
        if failed {
            anyhow::bail!("one or more plugin update checks failed");
        }
        return Ok(());
    }

    // Dynamic libraries must not remain mapped while their files are replaced.
    // Every field needed below is owned by `pending`, not borrowed from manager.
    drop(manager);

    for update in pending {
        println!(
            "downloading {} {} ({})…",
            update.name, update.release.version, update.release.library_asset.name
        );
        let staged = match augur_update::download_and_stage_plugin(
            &update.release,
            update.token_env.as_deref(),
        ) {
            Ok(staged) => staged,
            Err(error) => {
                failed = true;
                eprintln!("{}: download failed: {error}", update.name);
                continue;
            }
        };

        // Applying removes the staging directory on both success and failure.
        match augur_update::apply_staged_plugin(
            &staged,
            &update.plugin_dir,
            update.library_file_name.as_deref(),
        ) {
            Ok(()) => println!("{}: installed {}", update.name, staged.version),
            Err(error) => {
                failed = true;
                eprintln!("{}: installation failed: {error}", update.name);
            }
        }
    }

    if failed {
        anyhow::bail!("one or more plugin updates failed");
    }
    Ok(())
}

#[cfg(feature = "self-update")]
fn confirm(prompt: &str) -> Result<bool> {
    use std::io::Write as _;

    print!("{prompt} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Check for a newer release and, unless `check_only`, install it.
///
/// Prints what it is about to do at every step: this replaces the binary the
/// caller is running, so nothing here should be a surprise after the fact.
#[cfg(feature = "self-update")]
fn update(check_only: bool, assume_yes: bool) -> Result<()> {
    use std::io::Write as _;

    const CURRENT: &str = env!("CARGO_PKG_VERSION");

    println!("installed: augur {CURRENT}");

    let release = match augur_update::check(CURRENT)? {
        augur_update::UpdateStatus::UpToDate(version) => {
            println!("up to date: {version} is the latest release");
            return Ok(());
        }
        augur_update::UpdateStatus::Available(release) => release,
    };

    println!("available: {} ({})", release.version, release.notes_url);

    if check_only {
        return Ok(());
    }

    // Fail before downloading rather than after. An extracted tarball or a
    // source build has nothing this updater can replace.
    if let Err(error) = augur_update::install_kind() {
        anyhow::bail!(
            "{error}\ndownload it manually: {}",
            augur_update::releases_url()
        );
    }

    if !assume_yes && !confirm(&format!("install {} now?", release.version))? {
        println!("cancelled");
        return Ok(());
    }

    println!("downloading {}…", release.asset.name);
    let mut last_percent = u64::MAX;
    let download = augur_update::download(&release, |done, total| {
        if total == 0 {
            return;
        }
        let percent = done * 100 / total;
        if percent != last_percent {
            last_percent = percent;
            print!("\r  {percent:>3}%");
            let _ = std::io::stdout().flush();
        }
    })?;
    println!("\r  checksum verified");

    match augur_update::apply(&download)? {
        augur_update::Applied::Relaunched => println!("installed {}", download.version),
        augur_update::Applied::InstallerRunning => {
            println!("installer running; it will finish once this process exits");
        }
    }

    Ok(())
}

fn default_camera_registry() -> CameraDriverRegistry {
    let mut registry = CameraDriverRegistry::new();
    registry.register(Box::new(augur_prophesee::PropheseeDriver));
    registry
}

fn camera_registry_with_plugins(
    plugins_dir: Option<PathBuf>,
) -> Result<(CameraDriverRegistry, Option<Arc<Mutex<PluginManager>>>)> {
    let mut registry = default_camera_registry();
    let (plugins_dir, explicit) = match plugins_dir {
        Some(path) => (path, true),
        None => (default_plugins_dir(), false),
    };
    if explicit {
        anyhow::ensure!(
            plugins_dir.exists(),
            "plugin directory does not exist: {}",
            plugins_dir.display()
        );
    } else if !plugins_dir.exists() {
        return Ok((registry, None));
    }

    let manager = match scan_plugins(plugins_dir) {
        Ok(manager) => manager,
        Err(error) if !explicit => {
            eprintln!("warning: could not scan default plugin directory: {error}");
            return Ok((registry, None));
        }
        Err(error) => return Err(error),
    };
    // Without this, a camera plugin that needs a rebuild would simply be missing.
    for record in manager.records() {
        if let (true, Some(error)) = (record.provides_camera_source(), record.load_error()) {
            eprintln!(
                "warning: camera plugin in {} was not loaded: {error}",
                record.entry_dir().display()
            );
        }
    }
    #[allow(clippy::arc_with_non_send_sync)]
    // Direct CLI camera access stays on this command thread.
    let manager = Arc::new(Mutex::new(manager));
    for driver in augur_runtime::camera_drivers(Arc::clone(&manager)) {
        registry.replace_or_register(driver);
    }
    Ok((registry, Some(manager)))
}

fn normalize_recording_output_path(mut path: PathBuf, decoded_recording: bool) -> PathBuf {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_owned);
    let decoded_raw = decoded_recording
        && extension
            .as_deref()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("raw"));
    let native_non_raw = !decoded_recording
        && !extension
            .as_deref()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("raw"));
    if extension.is_none() || decoded_raw || native_non_raw {
        path.set_extension(if decoded_recording { "es" } else { "raw" });
    }
    path
}

fn open_camera(
    registry: &CameraDriverRegistry,
    driver: Option<&str>,
    device: Option<&str>,
) -> Result<OpenedCamera> {
    match (driver, device) {
        (Some(driver_id), _) => registry
            .open(driver_id, device)
            .with_context(|| format!("failed opening camera on driver '{driver_id}'")),
        (None, Some(device_id)) => {
            if let Some(desc) = registry
                .enumerate()
                .into_iter()
                .find(|d| d.device_id == device_id)
            {
                return registry
                    .open(&desc.driver_id, Some(device_id))
                    .with_context(|| {
                        format!(
                            "failed opening camera '{device_id}' on driver '{}'",
                            desc.driver_id
                        )
                    });
            }
            let mut errors = Vec::new();
            for drv in registry.drivers() {
                match drv.open(Some(device_id)) {
                    Ok(opened) => return Ok(opened),
                    Err(err) => errors.push(format!("{}: {err}", drv.driver_id())),
                }
            }
            anyhow::bail!(
                "no registered camera driver matched device '{device_id}' ({})",
                errors.join("; ")
            )
        }
        (None, None) => registry.open_first().context("failed opening camera"),
    }
}

fn devices(plugins_dir: Option<PathBuf>) -> Result<()> {
    let (registry, _manager) = camera_registry_with_plugins(plugins_dir)?;
    println!("registered drivers:");
    for driver in registry.drivers() {
        let caps = driver.default_capabilities();
        let kind = if driver.is_virtual() {
            "virtual"
        } else {
            "hardware"
        };
        println!(
            "  {} — {} [{}] ({}x{})",
            driver.driver_id(),
            driver.display_name(),
            kind,
            caps.geometry.width,
            caps.geometry.height
        );
    }

    let (descriptors, errors) = registry.enumerate_with_errors();
    println!("detected devices ({}):", descriptors.len());
    for desc in descriptors {
        println!(
            "  [{}] id={} vendor={} model={} geometry={}x{} serial={}",
            desc.driver_id,
            desc.device_id,
            desc.info.vendor,
            desc.info.model,
            desc.capabilities.geometry.width,
            desc.capabilities.geometry.height,
            desc.info.serial.as_deref().unwrap_or("<none>"),
        );
    }
    for (driver_id, err) in errors {
        println!("  enumeration warning [{driver_id}]: {err}");
    }
    Ok(())
}

fn status(
    config_path: Option<PathBuf>,
    plugins_dir: Option<PathBuf>,
    driver: Option<String>,
    device: Option<String>,
) -> Result<()> {
    require_config_file(config_path.as_deref())?;
    let (registry, _manager) = camera_registry_with_plugins(plugins_dir)?;
    let mut camera = open_camera(&registry, driver.as_deref(), device.as_deref())?;
    let info = camera.device_info().clone();
    let caps = camera.capabilities().clone();
    let file_config = read_given_config(config_path.as_deref(), &caps)?;

    println!(
        "[{} / {}] (driver: {})",
        info.model,
        info.compatible.as_deref().unwrap_or_default(),
        camera.descriptor.driver_id
    );
    println!("vendor: {}", info.vendor);
    println!("geometry: {}x{}", caps.geometry.width, caps.geometry.height);
    if let Some(serial) = info.serial {
        println!("serial: {serial}");
    }
    if let Some(fw) = info.firmware {
        println!("firmware: {fw}");
    }
    // What a recording with these arguments would use.
    let cfg = file_config.unwrap_or_else(|| CameraConfig::for_capabilities(&caps));
    println!(
        "ROI: x={} y={} w={} h={}",
        cfg.roi.x, cfg.roi.y, cfg.roi.width, cfg.roi.height
    );
    println!("masked pixels: {}", cfg.pixel_mask.masked_pixels.len());
    println!(
        "filters: STC={} trail={}",
        cfg.digital_filter.stc_enabled, cfg.digital_filter.trail_enabled
    );

    for spec in &caps.extra_parameters {
        let value = cfg
            .parameters
            .get(&spec.key)
            .cloned()
            .unwrap_or_else(|| spec.default_value());
        let value = match value {
            CameraParameterValue::Switch(value) => value.to_string(),
            CameraParameterValue::Integer(value) => value.to_string(),
            CameraParameterValue::Choice(value) => value,
        };
        println!("{}: {value}", spec.key);
    }

    print_sensor_readback(&mut camera);

    Ok(())
}

/// Absolute counterparts to the abstract settings, read straight off the
/// sensor. `status` deliberately does not apply the config file, so the bias
/// codes below are whatever the device currently holds — after a fresh open
/// that is the factory trim.
fn format_bias_readback(readback: &BiasReadback, specs: &[BiasParameterSpec]) -> String {
    specs
        .iter()
        .filter_map(|spec| {
            readback
                .code_by_key(&spec.key)
                .map(|(current, factory_default)| {
                    format!("{}={}/{}", spec.key, current, factory_default)
                })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn print_sensor_readback(camera: &mut OpenedCamera) {
    let bias_specs = camera.capabilities().parameters.biases.clone();
    let monitoring = match camera.read_monitoring() {
        Ok(monitoring) => monitoring,
        Err(err) => {
            println!("sensor readback: unavailable ({err})");
            return;
        }
    };

    println!("sensor readback (live device state, config not applied):");
    match monitoring.pixel_dead_time_us {
        Some(us) => println!("  refractory period: {us:.2} us"),
        None => println!("  refractory period: no measurement"),
    }
    match monitoring.illumination_lux {
        Some(lux) => println!("  illumination: {lux:.1} lux"),
        None => println!("  illumination: no measurement"),
    }
    match monitoring.temperature_c {
        Some(c) => println!("  die temperature: {c:.1} C"),
        None => println!("  die temperature: no measurement"),
    }
    if let Some(biases) = monitoring.biases {
        let formatted = format_bias_readback(&biases, &bias_specs);
        if !formatted.is_empty() {
            println!("  bias codes (abs/factory): {formatted}");
        }
    }
}

fn record(
    output: PathBuf,
    config_path: Option<PathBuf>,
    plugins_dir: Option<PathBuf>,
    driver: Option<String>,
    device: Option<String>,
    duration_s: Option<u64>,
    annotations: RecordingAnnotations,
) -> Result<()> {
    require_config_file(config_path.as_deref())?;
    let (registry, _manager) = camera_registry_with_plugins(plugins_dir)?;
    let camera = open_camera(&registry, driver.as_deref(), device.as_deref())?;
    let cfg = match read_given_config(config_path.as_deref(), camera.capabilities())? {
        Some(config) => config,
        None => CameraConfig::for_capabilities(camera.capabilities()),
    };
    camera
        .capabilities()
        .validate_config(&cfg)
        .context("camera configuration failed capability validation")?;

    let info = camera.device_info().clone();
    let geometry = camera.capabilities().geometry;
    let output = normalize_recording_output_path(
        output,
        matches!(&camera.stream, CameraStream::DecodedBatches { .. }),
    );
    println!(
        "[{} / {}] (driver: {})",
        info.model,
        info.compatible.as_deref().unwrap_or_default(),
        camera.descriptor.driver_id
    );
    println!("Recording -> {}", output.display());
    if cfg.external_triggers.enabled
        && matches!(&camera.stream, CameraStream::DecodedBatches { .. })
    {
        eprintln!(
            "WARNING: this recording will not contain the trigger edges. Its file format \
             stores events only."
        );
    }

    let driver_id = camera.descriptor.driver_id.clone();
    let source_is_virtual = registry
        .driver(&driver_id)
        .with_context(|| format!("opened camera returned unregistered driver '{driver_id}'"))?
        .is_virtual();
    let mut options = PipelineOptions::for_recording(&output, geometry);
    options.metadata = Some(
        RecordingMetadata::from_context(&info, &cfg)
            .with_annotations(annotations)
            .with_driver_provenance(driver_id, source_is_virtual),
    );
    let controller = camera
        .spawn_pipeline(cfg, options)
        .context("failed starting streaming pipeline")?;

    let running = Arc::new(AtomicBool::new(true));
    {
        let running_flag = Arc::clone(&running);
        ctrlc::set_handler(move || {
            running_flag.store(false, Ordering::Relaxed);
        })
        .context("failed installing Ctrl+C handler")?;
    }

    let start = Instant::now();
    let mut failure = None;
    let mut drive_warned = false;
    while running.load(Ordering::Relaxed) && !controller.is_stopped() {
        thread::sleep(Duration::from_secs(1));
        while let Some(warning) = controller.try_recv_warning() {
            eprintln!("WARNING: {warning}");
        }
        if let Some(err) = controller.try_recv_error() {
            failure = Some(err);
            break;
        }
        if controller.is_stopped() {
            break;
        }

        let stats = controller.stats_snapshot();
        println!(
            "  {:.1} Mev/s | {:.1} MB/s | {} elapsed | {} written | writer p95/p99 {:.3}/{:.3} ms",
            stats.mev_per_s,
            stats.mb_per_s,
            fmt_elapsed(stats.elapsed_s),
            fmt_bytes(stats.bytes_total),
            stats.disk_write_p95_us as f64 / 1_000.0,
            stats.disk_write_p99_us as f64 / 1_000.0,
        );
        if !drive_warned {
            if let Some(warning) = drive_space_warning(&output, stats.mb_per_s) {
                eprintln!("WARNING: {warning}");
                drive_warned = true;
            }
        }

        if let Some(max_s) = duration_s {
            if start.elapsed().as_secs() >= max_s {
                break;
            }
        }
    }

    let shutdown_started = Instant::now();
    let (stats, stopped) = controller.shutdown_with_report();
    // After a failed write some of the counted events are not in the file.
    let (bytes, counted) = if stats.recording_closed {
        (stats.bytes_total, "events")
    } else {
        let in_file = std::fs::metadata(&output).map_or(0, |file| file.len());
        (in_file, "events received, not all of them are in the file")
    };
    println!(
        "Final: {} {counted} | {bytes} bytes | disk queue high-water {} | pool starvation {} (max {:.3} ms) | writer p95/p99 {:.3}/{:.3} ms | stop drain {} packets | shutdown {:.3} ms",
        stats.events_total,
        stats.disk_queue_high_water,
        stats.raw_pool_starvation_events,
        stats.raw_pool_starvation_max_us as f64 / 1_000.0,
        stats.disk_write_p95_us as f64 / 1_000.0,
        stats.disk_write_p99_us as f64 / 1_000.0,
        stats.stop_drain_packets,
        shutdown_started.elapsed().as_secs_f64() * 1_000.0,
    );
    for warning in stats.recording_warnings() {
        eprintln!("WARNING: {warning}");
    }
    // Until here the last seconds may exist only in the memory of the computer.
    let on_drive = sync_to_drive(&output)
        .with_context(|| format!("the drive did not confirm {}", output.display()));
    if let Some(err) = failure {
        anyhow::bail!("pipeline failed: {err}");
    }
    stopped.context("pipeline shutdown failed")?;
    on_drive?;
    if !stats.recording_may_have_gaps() {
        println!("No gaps detected.");
    }
    println!("Stopped.");
    Ok(())
}

fn fmt_bytes(bytes: u64) -> String {
    if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.2} GB", bytes as f64 / 1e9)
    }
}

/// Says so when the drive fills up within ten minutes at the current rate.
fn drive_space_warning(output: &Path, mb_per_s: f64) -> Option<String> {
    let free = free_space(output)?;
    let seconds = seconds_until_full(free, mb_per_s)?;
    (seconds < 600.0).then(|| {
        format!(
            "{} are free on the drive, enough for about {} at the current rate.",
            fmt_bytes(free),
            fmt_elapsed(seconds)
        )
    })
}

fn analyze(
    input: PathBuf,
    config_path: Option<PathBuf>,
    out: PathBuf,
    plugins_dir: Option<PathBuf>,
    t_start_us: Option<u64>,
    t_end_us: Option<u64>,
) -> Result<()> {
    let mut config = match config_path {
        Some(path) => OfflineAnalysisConfig::from_toml_file(&path)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("failed loading analysis config {}", path.display()))?,
        None => OfflineAnalysisConfig::default(),
    };
    if t_start_us.is_some() {
        config.t_start_us = t_start_us;
    }
    if t_end_us.is_some() {
        config.t_end_us = t_end_us;
    }

    // `stop` is a cancellation flag: `true` aborts the run. Ctrl+C requests
    // cancellation; the runner cleans up its partial output directory.
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop_flag = Arc::clone(&stop);
        ctrlc::set_handler(move || {
            stop_flag.store(true, Ordering::Relaxed);
        })
        .context("failed installing Ctrl+C handler")?;
    }

    println!("Analyzing {} -> {}", input.display(), out.display());
    let summary = run_offline_analysis(
        OfflineAnalysisOptions {
            input_path: input,
            output_dir: out,
            plugins_dir,
            config,
            stop: Some(Arc::clone(&stop)),
            session_id: None,
        },
        |progress| {
            println!(
                "  window {}/{} [{}, {}) us",
                progress.processed_windows,
                progress.total_windows.max(1),
                progress.window_start_us,
                progress.window_end_us
            );
        },
    )
    .map_err(anyhow::Error::msg)?;

    for warning in &summary.warnings {
        eprintln!("WARNING [{}] {}", warning.source, warning.message);
    }
    println!(
        "Done. Windows: {}. Result files: {}.",
        summary.processed_windows,
        summary.exported_files.len()
    );
    if let Some(stats) = summary.raw_read_stats {
        println!(
            "RAW input: {} decoded bytes in {} blocks.",
            stats.decoded_bytes, stats.decoded_blocks
        );
    }
    for path in summary.exported_files {
        println!("  {}", path.display());
    }
    Ok(())
}

fn config_cmd(cmd: ConfigCommand) -> Result<()> {
    match cmd {
        ConfigCommand::Show { config } => {
            let cfg = load_config(config.as_deref())?;
            let encoded = toml::to_string_pretty(&cfg)?;
            println!("{encoded}");
        }
        ConfigCommand::SetBias { key, value, config } => {
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                anyhow::bail!(
                    "invalid bias key '{key}': expected non-empty ASCII alphanumeric, '_' or '-'"
                );
            }
            let path = config.unwrap_or_else(default_config_path);
            let mut cfg = load_or_create_config(&path)?;
            cfg.biases.set(&key, value);
            cfg.save_to_path(&path)?;
            println!("updated {} in {}", key, path.display());
        }
        ConfigCommand::SetRoi {
            x,
            y,
            width,
            height,
            config,
        } => {
            let path = config.unwrap_or_else(default_config_path);
            let mut cfg = load_or_create_config(&path)?;
            cfg.roi = RoiConfig {
                x,
                y,
                width,
                height,
            };
            cfg.validate(cfg.global.sensor_width, cfg.global.sensor_height)?;
            cfg.save_to_path(&path)?;
            println!("updated ROI in {}", path.display());
        }
        ConfigCommand::SetMask { x, y, config } => {
            let path = config.unwrap_or_else(default_config_path);
            let mut cfg = load_or_create_config(&path)?;
            cfg.pixel_mask.masked_pixels.push((x, y));
            cfg.validate(cfg.global.sensor_width, cfg.global.sensor_height)?;
            cfg.save_to_path(&path)?;
            println!("added masked pixel ({x},{y}) in {}", path.display());
        }
    }
    Ok(())
}

fn load_config(path: Option<&Path>) -> Result<CameraConfig> {
    match path {
        Some(path) => load_or_create_config(path),
        None => Ok(new_config()),
    }
}

/// A `--config` path that does not exist is an error: recording with other
/// settings than the ones asked for is worse than not recording. Checked before
/// the camera is opened.
fn require_config_file(path: Option<&Path>) -> Result<()> {
    match path {
        Some(path) if !path.is_file() => {
            anyhow::bail!("config file {} does not exist", path.display())
        }
        _ => Ok(()),
    }
}

/// The settings of a `--config` argument, completed for the opened camera.
fn read_given_config(
    path: Option<&Path>,
    camera: &CameraCapabilities,
) -> Result<Option<CameraConfig>> {
    path.map(|path| read_config(path, camera)).transpose()
}

fn read_config(path: &Path, camera: &CameraCapabilities) -> Result<CameraConfig> {
    let (config, completed) = CameraConfig::load_for_camera(path, camera)
        .with_context(|| format!("failed reading config {}", path.display()))?;
    if !completed.is_empty() {
        eprintln!(
            "{} has no {}; using the values of the camera ({}x{}).",
            path.display(),
            completed.join(", "),
            config.global.sensor_width,
            config.global.sensor_height
        );
    }
    Ok(config)
}

/// The settings in `path`, or those a new file starts with.
fn load_or_create_config(path: &Path) -> Result<CameraConfig> {
    if path.exists() {
        read_config(path, &default_camera_registry().default_capabilities())
    } else {
        Ok(new_config())
    }
}

/// Settings for the built-in camera driver. `CameraConfig::default()` is
/// 640x480 for want of a camera, and a file written from it made later
/// recordings keep only that corner of a larger sensor.
fn new_config() -> CameraConfig {
    CameraConfig::for_capabilities(&default_camera_registry().default_capabilities())
}

fn default_config_path() -> PathBuf {
    PathBuf::from("augur.toml")
}

fn fmt_elapsed(seconds: f64) -> String {
    let total = seconds as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_plugins_test_dir() -> PathBuf {
        // Parallel tests can read the same clock value.
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("system clock is valid")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "augur-cli-plugins-test-{}-{nanos}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn a_new_config_file_covers_the_whole_sensor() {
        let directory = unique_plugins_test_dir();
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("new.toml");
        config_cmd(ConfigCommand::SetBias {
            key: "diff_on".into(),
            value: 10,
            config: Some(path.clone()),
        })
        .unwrap();
        let written = CameraConfig::load_from_path(&path).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        let geometry = default_camera_registry().default_capabilities().geometry;
        assert_eq!(written.biases.diff_on, 10);
        assert_eq!(
            written.roi,
            RoiConfig::full_frame_for(geometry.width, geometry.height)
        );
        assert_eq!(written.global.sensor_width, geometry.width);
    }

    #[test]
    fn a_bias_can_be_negative() {
        let cli = Cli::try_parse_from(["augur", "config", "set-bias", "diff_on", "-20"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Command::Config {
                cmd: ConfigCommand::SetBias { value: -20, .. }
            }
        ));
    }

    #[test]
    fn a_mistyped_config_path_is_an_error() {
        assert!(require_config_file(None).is_ok());
        assert!(require_config_file(Some(Path::new("/nonexistent/augur.toml"))).is_err());
    }

    #[test]
    fn every_command_and_argument_has_a_help_text() {
        fn check(command: &clap::Command, path: &str) {
            for argument in command.get_arguments() {
                assert!(
                    argument.get_help().is_some(),
                    "{path} {} has no help text",
                    argument.get_id()
                );
            }
            for sub in command.get_subcommands() {
                let path = format!("{path} {}", sub.get_name());
                assert!(sub.get_about().is_some(), "{path} has no help text");
                check(sub, &path);
            }
        }
        check(&<Cli as clap::CommandFactory>::command(), "augur");
    }

    #[test]
    fn devices_parses_plugins_dir() {
        let cli =
            Cli::try_parse_from(["augur", "devices", "--plugins-dir", "/tmp/example-plugins"])
                .unwrap();
        match cli.cmd {
            Command::Devices { plugins_dir } => {
                assert_eq!(plugins_dir, Some(PathBuf::from("/tmp/example-plugins")));
            }
            other => panic!("expected devices command, got {other:?}"),
        }
    }

    #[test]
    fn status_parses_plugins_dir_with_camera_options() {
        let cli = Cli::try_parse_from([
            "augur",
            "status",
            "--driver",
            "simulated",
            "--plugins-dir",
            "/tmp/example-plugins",
        ])
        .unwrap();
        match cli.cmd {
            Command::Status {
                plugins_dir,
                driver,
                device,
                ..
            } => {
                assert_eq!(plugins_dir, Some(PathBuf::from("/tmp/example-plugins")));
                assert_eq!(driver.as_deref(), Some("simulated"));
                assert_eq!(device, None);
            }
            other => panic!("expected status command, got {other:?}"),
        }
    }

    #[test]
    fn record_parses_plugins_dir_with_recording_options() {
        let cli = Cli::try_parse_from([
            "augur",
            "record",
            "capture.es",
            "--duration-s",
            "5",
            "--plugins-dir",
            "/tmp/example-plugins",
        ])
        .unwrap();
        match cli.cmd {
            Command::Record {
                output,
                plugins_dir,
                duration_s,
                ..
            } => {
                assert_eq!(output, PathBuf::from("capture.es"));
                assert_eq!(plugins_dir, Some(PathBuf::from("/tmp/example-plugins")));
                assert_eq!(duration_s, Some(5));
            }
            other => panic!("expected record command, got {other:?}"),
        }
    }

    #[test]
    fn plugin_registry_requires_explicit_directory_and_accepts_an_empty_one() {
        let directory = unique_plugins_test_dir();
        assert!(camera_registry_with_plugins(Some(directory.clone())).is_err());

        std::fs::create_dir_all(&directory).unwrap();
        let (registry, manager) = camera_registry_with_plugins(Some(directory.clone())).unwrap();
        assert!(manager.is_some());
        assert!(registry.driver("prophesee-evk4").is_some());
        assert!(registry.driver("simulated").is_none());
        assert!(!registry.driver("prophesee-evk4").unwrap().is_virtual());

        drop(registry);
        drop(manager);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn recording_path_defaults_match_stream_kind_and_preserve_decoded_formats() {
        assert_eq!(
            normalize_recording_output_path(PathBuf::from("capture.raw"), true),
            PathBuf::from("capture.es")
        );
        assert_eq!(
            normalize_recording_output_path(PathBuf::from("capture"), true),
            PathBuf::from("capture.es")
        );
        assert_eq!(
            normalize_recording_output_path(PathBuf::from("capture.es"), true),
            PathBuf::from("capture.es")
        );
        assert_eq!(
            normalize_recording_output_path(PathBuf::from("capture.dat"), true),
            PathBuf::from("capture.dat")
        );
        assert_eq!(
            normalize_recording_output_path(PathBuf::from("capture"), false),
            PathBuf::from("capture.raw")
        );
        assert_eq!(
            normalize_recording_output_path(PathBuf::from("capture.raw"), false),
            PathBuf::from("capture.raw")
        );
        assert_eq!(
            normalize_recording_output_path(PathBuf::from("capture.RAW"), false),
            PathBuf::from("capture.RAW")
        );
        for requested in [
            "capture.es",
            "capture.dat",
            "capture.ES",
            "capture.DAT",
            "capture.aedat4",
            "capture.csv",
            "capture.h5",
            "capture.unknown",
        ] {
            assert_eq!(
                normalize_recording_output_path(PathBuf::from(requested), false),
                PathBuf::from("capture.raw"),
                "native packet bytes must not use a decoded-format extension"
            );
        }
    }

    #[test]
    fn bias_readback_formatting_uses_declared_generic_keys_only() {
        let spec = |key: &str| BiasParameterSpec {
            key: key.into(),
            label: key.into(),
            description: String::new(),
            min: -50,
            max: 50,
            default_offset: 0,
            monitored_quantity: Some("code".into()),
        };
        let mut readback = BiasReadback::default();
        readback.additional.insert("gain".into(), (201, 177));
        readback.current.diff_on = 99;

        assert_eq!(
            format_bias_readback(&readback, &[spec("gain")]),
            "gain=201/177"
        );
        assert_eq!(format_bias_readback(&readback, &[]), "");
        assert_eq!(
            format_bias_readback(&readback, &[spec("diff_on"), spec("gain")]),
            "diff_on=99/0 gain=201/177"
        );
    }
}
