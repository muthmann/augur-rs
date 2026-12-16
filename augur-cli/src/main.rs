use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use augur_core::{
    camera::{CameraDriverRegistry, OpenedCamera},
    config::{CameraConfig, RoiConfig},
    metadata::{RecordingAnnotations, RecordingMetadata},
    pipeline::PipelineOptions,
};
use augur_runtime::{run_offline_analysis, OfflineAnalysisConfig, OfflineAnalysisOptions};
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
    Devices,
    Status {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        driver: Option<String>,
        #[arg(long)]
        device: Option<String>,
    },
    Record {
        output: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        driver: Option<String>,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        duration_s: Option<u64>,
        #[arg(long)]
        experiment_id: Option<String>,
        #[arg(long)]
        operator: Option<String>,
        #[arg(long)]
        notes: Option<String>,
    },
    Analyze {
        input: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        plugins_dir: Option<PathBuf>,
        /// Analyze from this timestamp [us] (overrides the config file)
        #[arg(long)]
        t_start_us: Option<u64>,
        /// Analyze up to, excluding, this timestamp [us] (overrides the config file)
        #[arg(long)]
        t_end_us: Option<u64>,
    },
    Config {
        #[command(subcommand)]
        cmd: ConfigCommand,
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
    Show {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    SetBias {
        key: String,
        value: i32,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    SetRoi {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    SetMask {
        x: u16,
        y: u16,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.cmd {
        Command::Devices => devices(),
        Command::Status {
            config,
            driver,
            device,
        } => status(config, driver, device),
        Command::Record {
            output,
            config,
            driver,
            device,
            duration_s,
            experiment_id,
            operator,
            notes,
        } => record(
            output,
            config,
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
        #[cfg(feature = "self-update")]
        Command::Update { check_only, yes } => update(check_only, yes),
    }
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

    if !assume_yes {
        print!("install {} now? [y/N] ", release.version);
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("cancelled");
            return Ok(());
        }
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
    registry.register(Box::new(
        augur_core::simulated_camera::SimulatedCameraDriver,
    ));
    registry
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

fn devices() -> Result<()> {
    let registry = default_camera_registry();
    println!("registered drivers:");
    for driver in registry.drivers() {
        let caps = driver.default_capabilities();
        println!(
            "  {} — {} ({}x{})",
            driver.driver_id(),
            driver.display_name(),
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
    driver: Option<String>,
    device: Option<String>,
) -> Result<()> {
    let cfg = load_config(config_path.as_deref())?;
    let registry = default_camera_registry();
    let mut camera = open_camera(&registry, driver.as_deref(), device.as_deref())?;
    let info = camera.device_info().clone();
    let caps = camera.capabilities().clone();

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
    println!(
        "ROI: x={} y={} w={} h={}",
        cfg.roi.x, cfg.roi.y, cfg.roi.width, cfg.roi.height
    );
    println!("masked pixels: {}", cfg.pixel_mask.masked_pixels.len());
    println!(
        "filters: STC={} trail={}",
        cfg.digital_filter.stc_enabled, cfg.digital_filter.trail_enabled
    );

    print_sensor_readback(&mut camera);

    Ok(())
}

/// Absolute counterparts to the abstract settings, read straight off the
/// sensor. `status` deliberately does not apply the config file, so the bias
/// codes below are whatever the device currently holds — after a fresh open
/// that is the factory trim.
fn print_sensor_readback(camera: &mut OpenedCamera) {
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
        println!(
            "  bias codes (abs/factory): diff_on={}/{} diff_off={}/{} fo={}/{} hpf={}/{} refr={}/{}",
            biases.current.diff_on,
            biases.factory_default.diff_on,
            biases.current.diff_off,
            biases.factory_default.diff_off,
            biases.current.fo,
            biases.factory_default.fo,
            biases.current.hpf,
            biases.factory_default.hpf,
            biases.current.refr,
            biases.factory_default.refr,
        );
    }
}

fn record(
    output: PathBuf,
    config_path: Option<PathBuf>,
    driver: Option<String>,
    device: Option<String>,
    duration_s: Option<u64>,
    annotations: RecordingAnnotations,
) -> Result<()> {
    let registry = default_camera_registry();
    let camera = open_camera(&registry, driver.as_deref(), device.as_deref())?;
    let cfg = match config_path.as_deref() {
        Some(path) if path.exists() => {
            CameraConfig::load_from_path(path).context("failed reading config TOML")?
        }
        _ => CameraConfig::for_capabilities(camera.capabilities()),
    };
    camera
        .capabilities()
        .validate_config(&cfg)
        .context("camera configuration failed capability validation")?;

    let info = camera.device_info().clone();
    let geometry = camera.capabilities().geometry;
    println!(
        "[{} / {}] (driver: {})",
        info.model,
        info.compatible.as_deref().unwrap_or_default(),
        camera.descriptor.driver_id
    );
    println!("Recording -> {}", output.display());

    let mut options = PipelineOptions::for_recording(&output, geometry);
    options.metadata =
        Some(RecordingMetadata::from_context(&info, &cfg).with_annotations(annotations));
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
    let mut fatal_error = None;
    while running.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_secs(1));
        if let Some(err) = controller.try_recv_error() {
            fatal_error = Some(err);
            break;
        }

        let stats = controller.stats_snapshot();
        println!(
            "  {:.1} Mev/s | {:.1} MB/s | {} elapsed | {:.2} GB written | writer p95/p99 {:.3}/{:.3} ms",
            stats.mev_per_s,
            stats.mb_per_s,
            fmt_elapsed(stats.elapsed_s),
            stats.bytes_total as f64 / (1024.0 * 1024.0 * 1024.0),
            stats.disk_write_p95_us as f64 / 1_000.0,
            stats.disk_write_p99_us as f64 / 1_000.0,
        );

        if let Some(max_s) = duration_s {
            if start.elapsed().as_secs() >= max_s {
                break;
            }
        }
    }

    let shutdown_started = Instant::now();
    let final_stats = controller
        .shutdown_with_stats()
        .context("pipeline shutdown failed")?;
    println!(
        "Final: {} bytes | disk queue high-water {} | pool starvation {} (max {:.3} ms) | writer p95/p99 {:.3}/{:.3} ms | stop drain {} packets | shutdown {:.3} ms",
        final_stats.bytes_total,
        final_stats.disk_queue_high_water,
        final_stats.raw_pool_starvation_events,
        final_stats.raw_pool_starvation_max_us as f64 / 1_000.0,
        final_stats.disk_write_p95_us as f64 / 1_000.0,
        final_stats.disk_write_p99_us as f64 / 1_000.0,
        final_stats.stop_drain_packets,
        shutdown_started.elapsed().as_secs_f64() * 1_000.0,
    );
    if let Some(err) = fatal_error {
        anyhow::bail!("pipeline failed: {err}");
    }
    if final_stats.recording_may_have_gaps() {
        eprintln!(
            "WARNING: the recording path stalled {} time(s) (longest {:.1} ms, total {:.1} ms). \
             Prolonged stalls can overflow the camera FIFO, so this file may \
             contain event gaps.",
            final_stats.raw_pool_starvation_events,
            final_stats.raw_pool_starvation_max_us as f64 / 1_000.0,
            final_stats.raw_pool_starvation_us as f64 / 1_000.0,
        );
    } else {
        println!("No host buffer starvation observed.");
    }
    println!("Stopped.");
    Ok(())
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

    println!(
        "Done. Processed {} window(s), exported {} file(s).",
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
            let mut cfg = load_config(Some(&path))?;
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
            let mut cfg = load_config(Some(&path))?;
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
            let mut cfg = load_config(Some(&path))?;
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
        Some(path) if path.exists() => {
            CameraConfig::load_from_path(path).context("failed reading config TOML")
        }
        _ => Ok(CameraConfig::default()),
    }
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
