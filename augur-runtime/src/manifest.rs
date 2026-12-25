use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use augur_plugin_api::PluginInput;
use serde::Deserialize;

use crate::{loader::DynPlugin, manager::ManagedPlugin};

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct PluginUpdateConfig {
    pub github_repo: String,
    #[serde(default)]
    pub asset_prefix: Option<String>,
    #[serde(default)]
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PluginManifest {
    /// Stable machine identity used for service routing and capability grants.
    /// Plugins that participate in the control plane must declare it.
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub version: String,
    /// Oldest Augur host release this plugin supports. Hosts reject newer
    /// requirements before loading the dynamic library instead of silently
    /// running a plugin without the context or host services it expects.
    #[serde(default)]
    pub min_augur_version: Option<String>,
    pub description: Option<String>,
    /// How to use the plugin, as Markdown. The host shows it behind a `?` on
    /// the plugin's card.
    #[serde(default)]
    pub help: Option<String>,
    pub domain: Option<String>,
    pub library: Option<String>,
    /// Closed host-command verbs this plugin may emit. Declaration is only
    /// the first gate; the GUI applies its own persisted user consent.
    #[serde(default)]
    pub host_commands: Vec<String>,
    #[serde(default)]
    pub provides_camera_source: bool,
    #[serde(default)]
    pub update: Option<PluginUpdateConfig>,
}

#[derive(Debug, Clone)]
pub(crate) struct PluginSpec {
    pub(crate) entry_dir: PathBuf,
    pub(crate) manifest: Option<PluginManifest>,
    pub(crate) display_name: String,
}

impl PluginSpec {
    pub(crate) fn manifest(&self) -> Result<&PluginManifest, String> {
        self.manifest
            .as_ref()
            .ok_or_else(|| format!("plugin manifest missing for {}", self.entry_dir.display()))
    }
}

pub(crate) fn load_record(entry_dir: PathBuf) -> ManagedPlugin {
    let display_name = entry_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Unknown Plugin".into());
    let manifest = match read_manifest(&entry_dir) {
        Ok(manifest) => Some(manifest),
        Err(err) => {
            return ManagedPlugin {
                spec: PluginSpec {
                    entry_dir,
                    manifest: None,
                    display_name,
                },
                plugin: None,
                load_error: Some(err),
                enabled: false,
            };
        }
    };

    let spec = PluginSpec {
        entry_dir,
        manifest,
        display_name,
    };
    match DynPlugin::load(&spec) {
        Ok(plugin) => ManagedPlugin {
            spec,
            plugin: Some(plugin),
            load_error: None,
            enabled: false,
        },
        Err(err) => ManagedPlugin {
            spec,
            plugin: None,
            load_error: Some(err),
            enabled: false,
        },
    }
}

pub(crate) fn read_manifest(entry_dir: &Path) -> Result<PluginManifest, String> {
    let manifest_path = entry_dir.join("plugin.toml");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("reading {} failed: {err}", manifest_path.display()))?;
    let manifest: PluginManifest = toml::from_str(&text)
        .map_err(|err| format!("parsing {} failed: {err}", manifest_path.display()))?;
    if let Some(id) = manifest.id.as_deref() {
        validate_plugin_id(id).map_err(|err| format!("{}: {err}", manifest_path.display()))?;
    }
    validate_minimum_augur_version(&manifest, &manifest_path)?;
    Ok(manifest)
}

pub(crate) fn validate_minimum_augur_version(
    manifest: &PluginManifest,
    manifest_path: &Path,
) -> Result<(), String> {
    let Some(required) = manifest.min_augur_version.as_deref() else {
        return Ok(());
    };
    let required = semver::Version::parse(required).map_err(|error| {
        format!(
            "{}: invalid min_augur_version `{required}`: {error}",
            manifest_path.display()
        )
    })?;
    let current = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .expect("the workspace package version must be valid semver");
    if current < required {
        return Err(format!(
            "{} requires Augur {required} or newer, but this host is {current}; update Augur before loading the plugin",
            manifest_path.display()
        ));
    }
    Ok(())
}

pub(crate) fn validate_plugin_id(id: &str) -> Result<(), String> {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return Err("plugin id must not be empty".into());
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "plugin id `{id}` must start with a lowercase ASCII letter or digit"
        ));
    }
    if !chars
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '-' | '_'))
    {
        return Err(format!(
            "plugin id `{id}` may contain only lowercase ASCII letters, digits, `.`, `-`, and `_`"
        ));
    }
    Ok(())
}

pub(crate) fn find_library_file(
    entry_dir: &Path,
    manifest: &PluginManifest,
) -> Result<PathBuf, String> {
    if let Some(library) = manifest.library.as_deref() {
        for candidate in candidate_library_names(library) {
            let path = entry_dir.join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
    }

    let extension = library_extension();
    let mut candidates = Vec::new();
    let entries = fs::read_dir(entry_dir).map_err(|err| {
        format!(
            "reading plugin directory {} failed: {err}",
            entry_dir.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("reading plugin file failed: {err}"))?;
        let is_file = entry.file_type().map(|ft| ft.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some(extension) {
            candidates.push(path);
        }
    }

    match candidates.len() {
        0 => Err(format!(
            "no .{extension} library found in {}",
            entry_dir.display()
        )),
        1 => Ok(candidates.remove(0)),
        _ => Err(format!(
            "multiple .{extension} libraries found in {}; specify `library` in plugin.toml",
            entry_dir.display()
        )),
    }
}

pub(crate) fn candidate_library_names(base: &str) -> Vec<String> {
    let extension = library_extension();
    let mut names = Vec::new();
    if base.ends_with(extension) {
        names.push(base.to_owned());
    } else {
        names.push(format!("{base}.{extension}"));
    }
    if !base.starts_with("lib") {
        names.push(format!("lib{base}.{extension}"));
    }
    names
}

pub(crate) fn library_extension() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    }
}

pub fn default_plugins_dir() -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".augur")
        .join("plugins")
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                Some(PathBuf::from(format!(
                    "{}{}",
                    drive.to_string_lossy(),
                    path.to_string_lossy()
                )))
            })
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Shows a folder in the file manager of the desktop.
pub fn open_directory(path: &Path) -> Result<(), String> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let failed = |reason: String| format!("Could not open {}: {reason}", path.display());
    let mut child = Command::new(program)
        .arg(path)
        .spawn()
        .map_err(|err| failed(format!("{program}: {err}")))?;
    // `explorer` reports a failure even when the folder opens.
    if !cfg!(windows) {
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(failed(format!("{program} ended with {status}"))),
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(err) => return Err(failed(err.to_string())),
            }
        }
    }
    // On some Linux desktops the command runs until the window closes.
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub fn plugin_phase_label(input: PluginInput) -> &'static str {
    match input {
        PluginInput::FrameOnly => "Images",
        PluginInput::RawEvents => "Events",
        PluginInput::DerivedData => "Results of other plugins",
    }
}
