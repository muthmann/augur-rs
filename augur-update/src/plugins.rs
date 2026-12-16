//! Manifest-driven updates for independently distributed dynamic plugins.
//!
//! Plugin releases use the same strict rules as application releases: only a
//! newer stable version is offered, and every downloaded file must have a
//! matching SHA-256 entry before it can be staged or installed.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::feed::{ApiAsset, ApiRelease};
use crate::version::Version;
use crate::{checksum, http_err, make_agent, UpdateError, CHECKSUM_ASSET, DISABLE_ENV};

/// Environment variable checked first for a plugin release token by default.
pub const DEFAULT_PLUGIN_TOKEN_ENV: &str = "AUGUR_PLUGIN_GITHUB_TOKEN";

const FALLBACK_TOKEN_ENV: &str = "GITHUB_TOKEN";
const PLUGIN_MANIFEST: &str = "plugin.toml";
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Platform naming contract for plugin release assets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginTarget {
    pub target_tag: &'static str,
    pub universal_tag: Option<&'static str>,
    pub library_ext: &'static str,
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
const MACOS_ARM: PluginTarget = PluginTarget {
    target_tag: "macos-aarch64",
    universal_tag: Some("macos-universal"),
    library_ext: "dylib",
};
#[cfg(any(test, all(target_os = "macos", target_arch = "x86_64")))]
const MACOS_X86_64: PluginTarget = PluginTarget {
    target_tag: "macos-x86_64",
    universal_tag: Some("macos-universal"),
    library_ext: "dylib",
};
#[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
const LINUX_X86_64: PluginTarget = PluginTarget {
    target_tag: "linux-x86_64",
    universal_tag: None,
    library_ext: "so",
};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const LINUX_AARCH64: PluginTarget = PluginTarget {
    target_tag: "linux-aarch64",
    universal_tag: None,
    library_ext: "so",
};
#[cfg(any(test, all(target_os = "windows", target_arch = "x86_64")))]
const WINDOWS_X86_64: PluginTarget = PluginTarget {
    target_tag: "windows-x86_64",
    universal_tag: None,
    library_ext: "dll",
};

/// The plugin asset target for this build, or `None` on unsupported targets.
pub const fn current_plugin_target() -> Option<PluginTarget> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some(MACOS_ARM)
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some(MACOS_X86_64)
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some(LINUX_X86_64)
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Some(LINUX_AARCH64)
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(WINDOWS_X86_64)
    }
    #[cfg(not(any(
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        None
    }
}

#[cfg(test)]
fn plugin_target(os: &str, arch: &str) -> Option<PluginTarget> {
    match (os, arch) {
        ("macos", "aarch64") => Some(MACOS_ARM),
        ("macos", "x86_64") => Some(MACOS_X86_64),
        ("linux", "x86_64") => Some(LINUX_X86_64),
        ("linux", "aarch64") => Some(LINUX_AARCH64),
        ("windows", "x86_64") => Some(WINDOWS_X86_64),
        _ => None,
    }
}

/// Installed plugin metadata needed to locate its release feed and assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginUpdateSource {
    pub plugin_id: String,
    pub installed_version: String,
    pub github_repo: String,
    pub asset_prefix: String,
    pub token_env: Option<String>,
}

/// A downloadable file attached to a plugin release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub api_url: Option<String>,
    pub size: u64,
}

/// A plugin release resolved to this build's library asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRelease {
    pub version: Version,
    pub tag: String,
    pub notes_url: String,
    pub library_asset: PluginReleaseAsset,
    pub manifest_asset: Option<PluginReleaseAsset>,
    pub checksums_url: String,
    pub checksums_api_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginUpdateStatus {
    UpToDate(Version),
    Available(Box<PluginRelease>),
}

/// Verified plugin files in a temporary directory, ready to be applied.
#[derive(Debug, Clone)]
pub struct StagedPluginUpdate {
    pub staging_dir: PathBuf,
    pub library_path: PathBuf,
    pub library_name: String,
    pub manifest_path: Option<PathBuf>,
    pub version: Version,
}

/// Check the latest stable GitHub release for a strictly newer plugin version.
pub fn check_plugin_update(source: &PluginUpdateSource) -> Result<PluginUpdateStatus, UpdateError> {
    if std::env::var(DISABLE_ENV).is_ok_and(|value| value == "1") {
        return Err(UpdateError::Disabled);
    }
    validate_source(source)?;

    let installed = Version::parse(&source.installed_version)
        .map_err(|_| UpdateError::UnreadableTag(source.installed_version.clone()))?;
    let target = current_plugin_target().ok_or(UpdateError::UnsupportedPlatform)?;
    let token = plugin_token(source.token_env.as_deref());
    let url = format!(
        "{}/repos/{}/releases/latest",
        crate::API_BASE,
        source.github_repo
    );
    let body = get_api_text(&url, token.as_deref())?;
    let api: ApiRelease =
        serde_json::from_str(&body).map_err(|error| UpdateError::Http(error.to_string()))?;
    let release = resolve_release(api, source, target)?;

    Ok(decide_update(installed, release))
}

fn validate_source(source: &PluginUpdateSource) -> Result<(), UpdateError> {
    let mut segments = source.github_repo.split('/');
    let valid_repo = matches!(
        (segments.next(), segments.next(), segments.next()),
        (Some(owner), Some(name), None) if !owner.is_empty() && !name.is_empty()
    ) && !source.github_repo.chars().any(char::is_whitespace);
    if !valid_repo {
        return Err(UpdateError::MalformedPayload(
            "plugin GitHub repository must have the form owner/name",
        ));
    }
    if source.asset_prefix.trim().is_empty() {
        return Err(UpdateError::MalformedPayload(
            "plugin asset prefix must not be empty",
        ));
    }
    Ok(())
}

fn resolve_release(
    api: ApiRelease,
    source: &PluginUpdateSource,
    target: PluginTarget,
) -> Result<PluginRelease, UpdateError> {
    if api.draft || api.prerelease {
        return Err(UpdateError::NoStableRelease);
    }
    let version = Version::parse(&api.tag_name)
        .map_err(|_| UpdateError::UnreadableTag(api.tag_name.clone()))?;

    let checksums = api
        .assets
        .iter()
        .find(|asset| asset.name == CHECKSUM_ASSET)
        .ok_or(UpdateError::MissingChecksums)?;
    let library = select_library(&api.assets, &source.asset_prefix, &version, target).ok_or(
        UpdateError::NoAssetForPlatform {
            suffix: target.target_tag,
        },
    )?;
    let manifest = api
        .assets
        .iter()
        .find(|asset| asset.name == format!("{}-plugin.toml", source.asset_prefix))
        .or_else(|| {
            api.assets
                .iter()
                .find(|asset| asset.name == PLUGIN_MANIFEST)
        })
        .map(release_asset);

    Ok(PluginRelease {
        version,
        tag: api.tag_name,
        notes_url: api.html_url,
        library_asset: release_asset(library),
        manifest_asset: manifest,
        checksums_url: checksums.browser_download_url.clone(),
        checksums_api_url: non_empty(checksums.url.clone()),
    })
}

fn select_library<'a>(
    assets: &'a [ApiAsset],
    prefix: &str,
    version: &Version,
    target: PluginTarget,
) -> Option<&'a ApiAsset> {
    for tag in [Some(target.target_tag), target.universal_tag]
        .into_iter()
        .flatten()
    {
        let candidates = [
            format!("{prefix}-{tag}.{}", target.library_ext),
            format!("lib{prefix}-{tag}.{}", target.library_ext),
            format!("{prefix}-{version}-{tag}.{}", target.library_ext),
            format!("lib{prefix}-{version}-{tag}.{}", target.library_ext),
        ];
        for candidate in candidates {
            if let Some(asset) = assets.iter().find(|asset| asset.name == candidate) {
                return Some(asset);
            }
        }
    }
    None
}

fn release_asset(asset: &ApiAsset) -> PluginReleaseAsset {
    PluginReleaseAsset {
        name: asset.name.clone(),
        download_url: asset.browser_download_url.clone(),
        api_url: non_empty(asset.url.clone()),
        size: asset.size,
    }
}

fn non_empty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

fn decide_update(installed: Version, release: PluginRelease) -> PluginUpdateStatus {
    if release.version > installed {
        PluginUpdateStatus::Available(Box::new(release))
    } else {
        PluginUpdateStatus::UpToDate(installed)
    }
}

/// Download and verify a release's library and optional manifest.
pub fn download_and_stage_plugin(
    release: &PluginRelease,
    token_env: Option<&str>,
) -> Result<StagedPluginUpdate, UpdateError> {
    let token = plugin_token(token_env);
    let sums = get_asset_text(
        &release.checksums_url,
        release.checksums_api_url.as_deref(),
        token.as_deref(),
    )?;
    let staging_dir = unique_temp_dir("augur-plugin-update")?;

    let result = (|| {
        let library_path = download_verified_asset(
            &release.library_asset,
            &sums,
            &staging_dir,
            token.as_deref(),
        )?;
        let manifest_path = release
            .manifest_asset
            .as_ref()
            .map(|asset| download_verified_asset(asset, &sums, &staging_dir, token.as_deref()))
            .transpose()?;

        Ok(StagedPluginUpdate {
            staging_dir: staging_dir.clone(),
            library_path,
            library_name: release.library_asset.name.clone(),
            manifest_path,
            version: release.version.clone(),
        })
    })();

    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging_dir);
    }
    result
}

fn download_verified_asset(
    asset: &PluginReleaseAsset,
    sums: &str,
    staging_dir: &Path,
    token: Option<&str>,
) -> Result<PathBuf, UpdateError> {
    if !is_plain_file_name(&asset.name) {
        return Err(UpdateError::MalformedPayload(
            "plugin release asset name is not a plain file name",
        ));
    }
    // Check for a valid entry before downloading anything. Verification is
    // repeated below through the same helper after the bytes reach disk.
    checksum::expected_digest(sums, &asset.name)
        .ok_or_else(|| UpdateError::UnlistedAsset(asset.name.clone()))?;

    let path = staging_dir.join(&asset.name);
    let url = asset_download_url(&asset.download_url, asset.api_url.as_deref(), token);
    let mut request = make_agent()
        .get(url)
        .header("Accept", "application/octet-stream");
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request.call().map_err(http_err)?;
    let mut reader = response.body_mut().as_reader();
    let mut file = File::create(&path)?;
    io::copy(&mut reader, &mut file)?;
    file.sync_all()?;
    drop(file);

    verify_file(sums, &path, &asset.name)?;
    Ok(path)
}

fn verify_file(sums: &str, path: &Path, asset_name: &str) -> Result<(), UpdateError> {
    let expected = checksum::expected_digest(sums, asset_name)
        .ok_or_else(|| UpdateError::UnlistedAsset(asset_name.to_owned()))?;
    let actual = checksum::file_digest(path)?;
    if actual != expected {
        return Err(UpdateError::ChecksumMismatch { expected, actual });
    }
    Ok(())
}

fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && Path::new(name).file_name().is_some_and(|part| part == name)
}

fn get_api_text(url: &str, token: Option<&str>) -> Result<String, UpdateError> {
    let mut request = make_agent()
        .get(url)
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    request
        .call()
        .map_err(http_err)?
        .body_mut()
        .read_to_string()
        .map_err(http_err)
}

fn get_asset_text(
    download_url: &str,
    api_url: Option<&str>,
    token: Option<&str>,
) -> Result<String, UpdateError> {
    let url = asset_download_url(download_url, api_url, token);
    let mut request = make_agent()
        .get(url)
        .header("Accept", "application/octet-stream");
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    request
        .call()
        .map_err(http_err)?
        .body_mut()
        .read_to_string()
        .map_err(http_err)
}

fn asset_download_url<'a>(
    download_url: &'a str,
    api_url: Option<&'a str>,
    token: Option<&str>,
) -> &'a str {
    match (token, api_url) {
        (Some(_), Some(api_url)) if !api_url.trim().is_empty() => api_url,
        _ => download_url,
    }
}

fn plugin_token(token_env: Option<&str>) -> Option<String> {
    if let Some(variable) = token_env.map(str::trim).filter(|name| !name.is_empty()) {
        return read_token(variable);
    }
    read_token(DEFAULT_PLUGIN_TOKEN_ENV).or_else(|| read_token(FALLBACK_TOKEN_ENV))
}

fn read_token(variable: &str) -> Option<String> {
    std::env::var(variable)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Replace an installed plugin library and update its manifest.
pub fn apply_staged_plugin(
    staged: &StagedPluginUpdate,
    plugin_dir: &Path,
    existing_library_name: Option<&str>,
) -> Result<(), UpdateError> {
    let result = apply_staged_plugin_inner(staged, plugin_dir, existing_library_name);
    let _ = std::fs::remove_dir_all(&staged.staging_dir);
    result
}

fn apply_staged_plugin_inner(
    staged: &StagedPluginUpdate,
    plugin_dir: &Path,
    existing_library_name: Option<&str>,
) -> Result<(), UpdateError> {
    probe_writable(plugin_dir)?;
    let requested_name = existing_library_name.unwrap_or(&staged.library_name);
    let library_name =
        Path::new(requested_name)
            .file_name()
            .ok_or(UpdateError::MalformedPayload(
                "installed plugin library has no file name",
            ))?;
    let installed_library = plugin_dir.join(library_name);
    let installed_manifest = plugin_dir.join(PLUGIN_MANIFEST);

    // Read and validate an in-place manifest update before touching the library.
    let updated_manifest = if staged.manifest_path.is_none() {
        let text = std::fs::read_to_string(&installed_manifest)?;
        Some(update_manifest_version(&text, &staged.version).ok_or(
            UpdateError::MalformedPayload("plugin manifest has no version line"),
        )?)
    } else {
        None
    };

    atomic_copy(&staged.library_path, &installed_library)?;
    if let Some(manifest) = &staged.manifest_path {
        atomic_copy(manifest, &installed_manifest)?;
    } else if let Some(text) = updated_manifest {
        atomic_write(&installed_manifest, text.as_bytes())?;
    }
    Ok(())
}

/// Delete a staged update without installing it.
pub fn discard_staged_plugin(staged: &StagedPluginUpdate) {
    let _ = std::fs::remove_dir_all(&staged.staging_dir);
}

fn probe_writable(dir: &Path) -> Result<(), UpdateError> {
    let metadata =
        std::fs::metadata(dir).map_err(|_| UpdateError::NotWritable(dir.to_path_buf()))?;
    if !metadata.is_dir() || metadata.permissions().readonly() {
        return Err(UpdateError::NotWritable(dir.to_path_buf()));
    }
    let probe = dir.join(format!(
        ".augur-plugin-update-probe-{}-{}",
        std::process::id(),
        next_temp_id()
    ));
    File::create(&probe).map_err(|_| UpdateError::NotWritable(dir.to_path_buf()))?;
    std::fs::remove_file(&probe).map_err(|_| UpdateError::NotWritable(dir.to_path_buf()))
}

fn atomic_copy(source: &Path, destination: &Path) -> Result<(), UpdateError> {
    let temporary = temporary_sibling(destination);
    if let Err(error) = std::fs::copy(source, &temporary) {
        let _ = std::fs::remove_file(&temporary);
        return Err(UpdateError::Io(error));
    }
    finish_atomic_replace(&temporary, destination)
}

fn atomic_write(destination: &Path, contents: &[u8]) -> Result<(), UpdateError> {
    let temporary = temporary_sibling(destination);
    if let Err(error) = std::fs::write(&temporary, contents) {
        let _ = std::fs::remove_file(&temporary);
        return Err(UpdateError::Io(error));
    }
    finish_atomic_replace(&temporary, destination)
}

fn finish_atomic_replace(temporary: &Path, destination: &Path) -> Result<(), UpdateError> {
    let result = replace_renamed_file(temporary, destination);
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

#[cfg(not(target_os = "windows"))]
fn replace_renamed_file(temporary: &Path, destination: &Path) -> Result<(), UpdateError> {
    std::fs::rename(temporary, destination).map_err(UpdateError::Io)
}

#[cfg(target_os = "windows")]
fn replace_renamed_file(temporary: &Path, destination: &Path) -> Result<(), UpdateError> {
    match std::fs::rename(temporary, destination) {
        Ok(()) => Ok(()),
        Err(overwrite_error) => {
            if !destination.exists() {
                return Err(UpdateError::Io(overwrite_error));
            }
            // Windows cannot rename over a loaded DLL. Retire the old inode and
            // retry; the host can remove the `.old` file after the plugin unloads.
            let old = sibling(destination, ".old");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(destination, &old).map_err(UpdateError::Io)?;
            if let Err(error) = std::fs::rename(temporary, destination) {
                let _ = std::fs::rename(&old, destination);
                return Err(UpdateError::Io(error));
            }
            let _ = std::fs::remove_file(&old);
            Ok(())
        }
    }
}

fn temporary_sibling(path: &Path) -> PathBuf {
    sibling(
        path,
        &format!(
            ".augur-plugin-update-new-{}-{}",
            std::process::id(),
            next_temp_id()
        ),
    )
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn update_manifest_version(text: &str, version: &Version) -> Option<String> {
    let mut updated = String::with_capacity(text.len() + 16);
    let mut found = false;
    for line in text.split_inclusive('\n') {
        if !found {
            let content_len = line.trim_end_matches(['\r', '\n']).len();
            let (content, ending) = line.split_at(content_len);
            if let Some(equals) = content.find('=') {
                if content[..equals].trim() == "version" {
                    updated.push_str(&content[..=equals]);
                    updated.push_str(&format!(" \"{version}\"{ending}"));
                    found = true;
                    continue;
                }
            }
        }
        updated.push_str(line);
    }
    found.then_some(updated)
}

fn unique_temp_dir(prefix: &str) -> Result<PathBuf, UpdateError> {
    let path = std::env::temp_dir().join(format!(
        "{prefix}-{}-{}-{}",
        std::process::id(),
        crate::monotonic_suffix(),
        next_temp_id()
    ));
    std::fs::create_dir(&path)?;
    Ok(path)
}

fn next_temp_id() -> u64 {
    NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "augur-plugin-test-{label}-{}-{}-{}",
                std::process::id(),
                crate::monotonic_suffix(),
                next_temp_id()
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

    fn source() -> PluginUpdateSource {
        PluginUpdateSource {
            plugin_id: "example".to_owned(),
            installed_version: "1.0.0".to_owned(),
            github_repo: "owner/example".to_owned(),
            asset_prefix: "demo".to_owned(),
            token_env: None,
        }
    }

    fn api_asset(name: &str) -> ApiAsset {
        ApiAsset {
            name: name.to_owned(),
            browser_download_url: format!("https://downloads.invalid/{name}"),
            url: format!("https://api.invalid/assets/{name}"),
            size: 7,
        }
    }

    fn api_release(asset_names: &[&str], tag: &str) -> ApiRelease {
        ApiRelease {
            tag_name: tag.to_owned(),
            name: None,
            html_url: "https://example.invalid/release".to_owned(),
            body: None,
            published_at: None,
            draft: false,
            prerelease: false,
            assets: asset_names.iter().map(|name| api_asset(name)).collect(),
        }
    }

    fn resolve(asset_names: &[&str], target: PluginTarget) -> PluginRelease {
        resolve_release(api_release(asset_names, "v1.2.3"), &source(), target).unwrap()
    }

    #[test]
    fn resolves_all_supported_targets() {
        assert_eq!(
            plugin_target("macos", "aarch64").unwrap().target_tag,
            "macos-aarch64"
        );
        assert_eq!(
            plugin_target("macos", "x86_64").unwrap().universal_tag,
            Some("macos-universal")
        );
        assert_eq!(plugin_target("linux", "x86_64").unwrap().library_ext, "so");
        assert_eq!(
            plugin_target("linux", "aarch64").unwrap().target_tag,
            "linux-aarch64"
        );
        assert_eq!(
            plugin_target("windows", "x86_64").unwrap().library_ext,
            "dll"
        );
        assert_eq!(plugin_target("freebsd", "x86_64"), None);
        assert_eq!(
            current_plugin_target().is_some(),
            cfg!(any(
                target_os = "macos",
                all(
                    target_os = "linux",
                    any(target_arch = "x86_64", target_arch = "aarch64")
                ),
                all(target_os = "windows", target_arch = "x86_64")
            ))
        );
    }

    #[test]
    fn macos_falls_back_to_universal_only_without_a_native_asset() {
        let universal = resolve(
            &["demo-1.2.3-macos-universal.dylib", CHECKSUM_ASSET],
            MACOS_ARM,
        );
        assert_eq!(
            universal.library_asset.name,
            "demo-1.2.3-macos-universal.dylib"
        );

        let native = resolve(
            &[
                "demo-macos-universal.dylib",
                "libdemo-macos-aarch64.dylib",
                CHECKSUM_ASSET,
            ],
            MACOS_ARM,
        );
        assert_eq!(native.library_asset.name, "libdemo-macos-aarch64.dylib");
    }

    #[test]
    fn selects_versioned_and_unversioned_library_names() {
        for name in [
            "demo-linux-x86_64.so",
            "libdemo-linux-x86_64.so",
            "demo-1.2.3-linux-x86_64.so",
            "libdemo-1.2.3-linux-x86_64.so",
        ] {
            let release = resolve(&[name, CHECKSUM_ASSET], LINUX_X86_64);
            assert_eq!(release.library_asset.name, name);
        }
    }

    #[test]
    fn refuses_downgrades_and_reinstalls() {
        for installed in ["1.2.3", "1.3.0"] {
            let release = resolve(&["demo-linux-x86_64.so", CHECKSUM_ASSET], LINUX_X86_64);
            assert!(matches!(
                decide_update(Version::parse(installed).unwrap(), release),
                PluginUpdateStatus::UpToDate(_)
            ));
        }

        let release = resolve(&["demo-linux-x86_64.so", CHECKSUM_ASSET], LINUX_X86_64);
        assert!(matches!(
            decide_update(Version::parse("1.2.2").unwrap(), release),
            PluginUpdateStatus::Available(_)
        ));
    }

    #[test]
    fn refuses_release_without_checksums() {
        assert!(matches!(
            resolve_release(
                api_release(&["demo-linux-x86_64.so"], "v1.2.3"),
                &source(),
                LINUX_X86_64
            ),
            Err(UpdateError::MissingChecksums)
        ));
    }

    #[test]
    fn authenticated_downloads_prefer_the_api_asset_url() {
        let public = "https://downloads.invalid/plugin.so";
        let api = "https://api.invalid/assets/42";
        assert_eq!(asset_download_url(public, Some(api), Some("secret")), api);
        assert_eq!(asset_download_url(public, Some(api), None), public);
        assert_eq!(asset_download_url(public, None, Some("secret")), public);
        assert_eq!(asset_download_url(public, Some(""), Some("secret")), public);
    }

    #[test]
    fn verifies_checksums_and_rejects_mismatches() {
        let dir = TestDir::new("checksums");
        let path = dir.0.join("demo.so");
        std::fs::write(&path, b"new plugin library").unwrap();
        let digest = checksum::file_digest(&path).unwrap();
        let sums = format!("{digest}  demo.so\n");
        verify_file(&sums, &path, "demo.so").unwrap();

        let wrong = format!("{}  demo.so\n", "0".repeat(64));
        assert!(matches!(
            verify_file(&wrong, &path, "demo.so"),
            Err(UpdateError::ChecksumMismatch { .. })
        ));
        assert!(matches!(
            verify_file("", &path, "demo.so"),
            Err(UpdateError::UnlistedAsset(name)) if name == "demo.so"
        ));
    }

    #[test]
    fn applies_library_and_supplied_manifest() {
        let dir = TestDir::new("apply-manifest");
        let staging = dir.0.join("staging");
        let plugins = dir.0.join("plugins");
        std::fs::create_dir(&staging).unwrap();
        std::fs::create_dir(&plugins).unwrap();
        let library = staging.join("demo-2.0.0-linux-x86_64.so");
        let manifest = staging.join("demo-plugin.toml");
        std::fs::write(&library, b"new library").unwrap();
        std::fs::write(&manifest, b"name = \"Demo\"\nversion = \"2.0.0\"\n").unwrap();
        std::fs::write(plugins.join("old-plugin.so"), b"old library").unwrap();
        std::fs::write(
            plugins.join(PLUGIN_MANIFEST),
            b"name = \"Demo\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        let staged = StagedPluginUpdate {
            staging_dir: staging.clone(),
            library_path: library,
            library_name: "demo-2.0.0-linux-x86_64.so".to_owned(),
            manifest_path: Some(manifest),
            version: Version::parse("2.0.0").unwrap(),
        };

        apply_staged_plugin(&staged, &plugins, Some("elsewhere/old-plugin.so")).unwrap();

        assert_eq!(
            std::fs::read(plugins.join("old-plugin.so")).unwrap(),
            b"new library"
        );
        assert_eq!(
            std::fs::read_to_string(plugins.join(PLUGIN_MANIFEST)).unwrap(),
            "name = \"Demo\"\nversion = \"2.0.0\"\n"
        );
        assert!(!staging.exists());
    }

    #[test]
    fn applies_library_and_updates_existing_manifest_version() {
        let dir = TestDir::new("apply-in-place");
        let staging = dir.0.join("staging");
        let plugins = dir.0.join("plugins");
        std::fs::create_dir(&staging).unwrap();
        std::fs::create_dir(&plugins).unwrap();
        let library_name = "demo-2.0.0-linux-x86_64.so";
        let library = staging.join(library_name);
        std::fs::write(&library, b"new library").unwrap();
        std::fs::write(
            plugins.join(PLUGIN_MANIFEST),
            b"name = \"Demo\"\nversion = \"1.0.0\"\ndescription = \"keep me\"\n",
        )
        .unwrap();
        let staged = StagedPluginUpdate {
            staging_dir: staging.clone(),
            library_path: library,
            library_name: library_name.to_owned(),
            manifest_path: None,
            version: Version::parse("2.0.0").unwrap(),
        };

        apply_staged_plugin(&staged, &plugins, None).unwrap();

        assert_eq!(
            std::fs::read(plugins.join(library_name)).unwrap(),
            b"new library"
        );
        let manifest = std::fs::read_to_string(plugins.join(PLUGIN_MANIFEST)).unwrap();
        assert_eq!(
            manifest,
            "name = \"Demo\"\nversion = \"2.0.0\"\ndescription = \"keep me\"\n"
        );
        assert!(!staging.exists());
    }
}
