//! The plugins AugurRS offers for installation, and their first installation.
//!
//! The catalog is only a list of names and release feeds. A plugin installed
//! from it is an ordinary external plugin: it lives in the plugin folder and
//! gets no treatment that a manually copied plugin would not get.

use std::path::{Path, PathBuf};

use crate::plugins::{
    self, download_and_stage_plugin, latest_plugin_release, PluginRelease, PluginUpdateSource,
    StagedPluginUpdate,
};
use crate::version::Version;
use crate::{UpdateError, DISABLE_ENV};

/// One plugin that can be installed from its public release feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogPlugin {
    /// Stable manifest id. Its last segment names the installation folder.
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    pub github_repo: &'static str,
    pub asset_prefix: &'static str,
    /// Selected by default when the user is asked for the first time.
    pub recommended: bool,
}

/// The project's own plugins. Its latest release can hold plugins that are
/// newer than [`PLUGIN_CATALOG`].
pub const PLUGIN_REPOSITORY: &str = "muthmann/augur-plugins";

/// What AugurRS 3.0 offered. That version did not store which plugins it had
/// shown, so this list stands in for it.
pub const FIRST_CATALOG: &[&str] = &["org.augur.hot-pixels", "org.augur.imagej-bridge"];

pub const PLUGIN_CATALOG: &[CatalogPlugin] = &[
    CatalogPlugin {
        id: "org.augur.hot-pixels",
        name: "Hot-Pixel Detection",
        summary: "Highlights pixels that keep firing and adds them to the camera's pixel mask.",
        github_repo: PLUGIN_REPOSITORY,
        asset_prefix: "augur_plugin_hot_pixels",
        recommended: true,
    },
    CatalogPlugin {
        id: "org.augur.event-cameras",
        name: "Event Cameras",
        summary: "Beta: connects cameras from iniVation, Prophesee, CenturyArks, IDS and Lucid. \
                  The Prophesee EVK4 works without it.",
        github_repo: PLUGIN_REPOSITORY,
        asset_prefix: "augur_plugin_event_cameras",
        recommended: false,
    },
    CatalogPlugin {
        id: "org.augur.imagej-bridge",
        name: "ImageJ Bridge",
        summary: "Sends live preview frames to ImageJ or Fiji as an image stack.",
        github_repo: PLUGIN_REPOSITORY,
        asset_prefix: "augur_plugin_imagej_bridge",
        recommended: false,
    },
];

impl CatalogPlugin {
    /// Short name, also the folder below the plugin directory.
    pub fn folder(&self) -> &'static str {
        self.id.rsplit('.').next().unwrap_or(self.id)
    }
}

/// Whether this process may contact the release server at all.
pub fn downloads_enabled() -> bool {
    !std::env::var(DISABLE_ENV).is_ok_and(|value| value == "1")
}

/// Download the latest release of a catalog plugin, verify it, and place it
/// below `plugins_dir`. Returns the installed version. Blocks on the network.
///
/// An existing folder is never touched; updating is a separate operation.
pub fn install_catalog_plugin(
    plugin: &CatalogPlugin,
    plugins_dir: &Path,
) -> Result<Version, UpdateError> {
    if !downloads_enabled() {
        return Err(UpdateError::Disabled);
    }
    ensure_not_installed(plugin.id, plugins_dir)?;
    let release = latest_plugin_release(&PluginUpdateSource {
        plugin_id: plugin.id.to_owned(),
        installed_version: String::new(),
        github_repo: plugin.github_repo.to_owned(),
        asset_prefix: plugin.asset_prefix.to_owned(),
        token_env: None,
    })?;
    install_release(&release, &plugins_dir.join(plugin.folder()))
}

/// Download and verify a release and place it at `destination`, which must not
/// exist yet.
pub(crate) fn install_release(
    release: &PluginRelease,
    destination: &Path,
) -> Result<Version, UpdateError> {
    if destination.exists() {
        return Err(UpdateError::AlreadyInstalled(destination.to_path_buf()));
    }
    let staged = download_and_stage_plugin(release, None)?;
    let result = place_staged_plugin(&staged, destination);
    plugins::discard_staged_plugin(&staged);
    result.map(|()| staged.version)
}

/// A plugin copied by hand can be in a folder of any name.
pub(crate) fn ensure_not_installed(id: &str, plugins_dir: &Path) -> Result<(), UpdateError> {
    #[derive(serde::Deserialize)]
    struct Identity {
        id: Option<String>,
    }
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return Ok(());
    };
    for folder in entries.flatten().map(|entry| entry.path()) {
        let installed = std::fs::read_to_string(folder.join("plugin.toml"))
            .ok()
            .and_then(|text| toml::from_str::<Identity>(&text).ok())
            .and_then(|manifest| manifest.id);
        if installed.as_deref() == Some(id) {
            return Err(UpdateError::AlreadyInstalled(folder));
        }
    }
    Ok(())
}

/// Move verified files to `destination`. The folder appears complete or not at
/// all, so a scan never sees half a plugin.
fn place_staged_plugin(staged: &StagedPluginUpdate, destination: &Path) -> Result<(), UpdateError> {
    let manifest = staged
        .manifest_path
        .as_deref()
        .ok_or(UpdateError::MalformedPayload(
            "the plugin release has no manifest",
        ))?;
    let library_name = plugins::validated_library_name(manifest, staged)?;

    let parent = destination
        .parent()
        .ok_or(UpdateError::MalformedPayload("no plugin directory"))?;
    std::fs::create_dir_all(parent)?;
    let incoming = IncomingDir::create(parent)?;
    std::fs::copy(manifest, incoming.0.join("plugin.toml"))?;
    std::fs::copy(&staged.library_path, incoming.0.join(library_name))?;
    if destination.exists() {
        return Err(UpdateError::AlreadyInstalled(destination.to_path_buf()));
    }
    std::fs::rename(&incoming.0, destination)?;
    Ok(())
}

/// Hidden sibling folder, removed again unless it was renamed into place.
struct IncomingDir(PathBuf);

impl IncomingDir {
    fn create(parent: &Path) -> Result<Self, UpdateError> {
        let path = parent.join(format!(
            ".incoming-{}-{}-{}",
            std::process::id(),
            crate::monotonic_suffix(),
            plugins::next_temp_id()
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for IncomingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "augur-catalog-test-{}-{}-{}",
                std::process::id(),
                crate::monotonic_suffix(),
                plugins::next_temp_id()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn staged(dir: &Path, manifest_id: &str) -> StagedPluginUpdate {
        let plugin = &PLUGIN_CATALOG[0];
        let library_path = dir.join("download.bin");
        let manifest_path = dir.join("download.toml");
        std::fs::write(&library_path, b"library").unwrap();
        std::fs::write(
            &manifest_path,
            format!(
                "id = \"{manifest_id}\"\nname = \"Test\"\nversion = \"1.2.0\"\nlibrary = \"{}\"\n",
                plugin.asset_prefix
            ),
        )
        .unwrap();
        StagedPluginUpdate {
            source: PluginUpdateSource {
                plugin_id: plugin.id.to_owned(),
                installed_version: String::new(),
                github_repo: plugin.github_repo.to_owned(),
                asset_prefix: plugin.asset_prefix.to_owned(),
                token_env: None,
            },
            staging_dir: dir.to_path_buf(),
            library_path,
            library_name: "download.bin".to_owned(),
            manifest_path: Some(manifest_path),
            version: Version::parse("1.2.0").unwrap(),
        }
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |entries| entries.count())
    }

    #[test]
    fn catalog_entries_are_unique_and_one_is_recommended() {
        for (index, plugin) in PLUGIN_CATALOG.iter().enumerate() {
            assert!(!plugin.folder().is_empty());
            assert!(PLUGIN_CATALOG[index + 1..]
                .iter()
                .all(|other| other.id != plugin.id && other.folder() != plugin.folder()));
        }
        assert!(PLUGIN_CATALOG.iter().any(|plugin| plugin.recommended));
    }

    #[test]
    fn a_first_installation_creates_a_loadable_folder() {
        let (download, home) = (TestDir::new(), TestDir::new());
        let plugin = &PLUGIN_CATALOG[0];
        let destination = home.0.join("plugins").join(plugin.folder());

        place_staged_plugin(&staged(&download.0, plugin.id), &destination).unwrap();

        let library = format!(
            "{}{}{}",
            std::env::consts::DLL_PREFIX,
            plugin.asset_prefix,
            std::env::consts::DLL_SUFFIX
        );
        assert_eq!(
            std::fs::read(destination.join(library)).unwrap(),
            b"library"
        );
        assert!(destination.join("plugin.toml").is_file());
        assert_eq!(entries(&home.0.join("plugins")), 1, "no leftovers");
    }

    #[test]
    fn a_plugin_is_recognized_in_a_folder_of_any_name() {
        let home = TestDir::new();
        let copied = home.0.join("copied-by-hand");
        std::fs::create_dir(&copied).unwrap();
        std::fs::write(copied.join("plugin.toml"), "id = \"org.example.one\"").unwrap();
        assert!(matches!(
            ensure_not_installed("org.example.one", &home.0),
            Err(UpdateError::AlreadyInstalled(folder)) if folder == copied
        ));
        assert!(ensure_not_installed("org.example.two", &home.0).is_ok());
        assert!(ensure_not_installed("org.example.two", &home.0.join("missing")).is_ok());
    }

    #[test]
    fn a_wrong_or_existing_plugin_leaves_the_folder_untouched() {
        let (download, home) = (TestDir::new(), TestDir::new());
        let plugin = &PLUGIN_CATALOG[0];
        let destination = home.0.join(plugin.folder());

        assert!(matches!(
            place_staged_plugin(&staged(&download.0, "org.example.other"), &destination),
            Err(UpdateError::MalformedPayload(_))
        ));
        assert_eq!(entries(&home.0), 0);

        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("mine.txt"), b"keep").unwrap();
        assert!(matches!(
            place_staged_plugin(&staged(&download.0, plugin.id), &destination),
            Err(UpdateError::AlreadyInstalled(_))
        ));
        assert_eq!(entries(&home.0), 1);
        assert_eq!(entries(&destination), 1);
    }
}
