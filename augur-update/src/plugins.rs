//! Manifest-driven updates for independently distributed dynamic plugins.
//!
//! Plugin releases use the same strict rules as application releases: only a
//! newer stable version is offered, and every downloaded file must have a
//! matching SHA-256 entry before it can be staged or installed.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;

use crate::feed::{ApiAsset, ApiRelease};
use crate::version::Version;
use crate::{
    checksum, copy_download_body, http_err, make_agent, read_body_text, UpdateError,
    CHECKSUM_ASSET, DISABLE_ENV, MAX_TEXT_BYTES,
};

/// Environment variable checked first for a plugin release token by default.
pub const DEFAULT_PLUGIN_TOKEN_ENV: &str = "AUGUR_PLUGIN_GITHUB_TOKEN";

const FALLBACK_TOKEN_ENV: &str = "GITHUB_TOKEN";
pub(crate) const PLUGIN_MANIFEST: &str = "plugin.toml";
const MAX_PLUGIN_LIBRARY_BYTES: u64 = 512 * 1024 * 1024;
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
    /// Installed identity and release source this resolution belongs to.
    /// Callers must revalidate it before applying a later staged update.
    pub source: PluginUpdateSource,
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
    /// Identity fingerprint inherited from the checked release. Compare these
    /// fields with the installed descriptor immediately before unloading/apply.
    pub source: PluginUpdateSource,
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
    Ok(decide_update(installed, latest_plugin_release(source)?))
}

/// Resolve the latest stable release for this platform, whatever is installed.
pub(crate) fn latest_plugin_release(
    source: &PluginUpdateSource,
) -> Result<PluginRelease, UpdateError> {
    validate_source(source)?;
    let target = current_plugin_target().ok_or(UpdateError::UnsupportedPlatform)?;
    let api = latest_api_release(&source.github_repo, source.token_env.as_deref())?;
    resolve_release(api, source, target)
}

pub(crate) fn latest_api_release(
    repo: &str,
    token_env: Option<&str>,
) -> Result<ApiRelease, UpdateError> {
    let token = plugin_token(token_env);
    let url = format!("{}/repos/{repo}/releases/latest", crate::api_base());
    let body = get_api_text(&url, token.as_deref()).map_err(|error| match error {
        UpdateError::HttpStatus(404) => UpdateError::NoRelease(repo.to_owned()),
        error => error,
    })?;
    serde_json::from_str(&body).map_err(|error| UpdateError::Http(error.to_string()))
}

/// Read a manifest to show it. It is not verified, so never install from it.
pub(crate) fn manifest_text(
    asset: &ApiAsset,
    token_env: Option<&str>,
) -> Result<String, UpdateError> {
    let token = plugin_token(token_env);
    get_asset_text(
        &asset.browser_download_url,
        Some(&asset.url),
        token.as_deref(),
    )
}

/// Check a downloaded manifest and return the file name its library must have.
pub(crate) fn validated_library_name(
    manifest: &Path,
    staged: &StagedPluginUpdate,
) -> Result<String, UpdateError> {
    let text = read_supplied_manifest(manifest, MAX_TEXT_BYTES)?;
    validate_supplied_manifest(&text, &staged.source, &staged.version, None)?;
    let library = toml::from_str::<SuppliedPluginManifest>(&text)
        .ok()
        .and_then(|manifest| manifest.library)
        .filter(|library| is_plain_file_name(library))
        .ok_or(UpdateError::MalformedPayload(
            "supplied plugin manifest names no library",
        ))?;
    let suffix = std::env::consts::DLL_SUFFIX;
    if library.ends_with(suffix) {
        return Ok(library);
    }
    Ok(format!("{}{library}{suffix}", std::env::consts::DLL_PREFIX))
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

pub(crate) fn resolve_release(
    api: ApiRelease,
    source: &PluginUpdateSource,
    target: PluginTarget,
) -> Result<PluginRelease, UpdateError> {
    if api.draft || api.prerelease {
        return Err(UpdateError::NoStableRelease);
    }
    let version = Version::parse(&api.tag_name)
        .map_err(|_| UpdateError::UnreadableTag(api.tag_name.clone()))?;
    if version.is_prerelease() {
        return Err(UpdateError::NoStableRelease);
    }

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

    let library_asset = release_asset(library);
    validate_asset_size(&library_asset, MAX_PLUGIN_LIBRARY_BYTES)?;
    if let Some(asset) = &manifest {
        validate_asset_size(asset, MAX_TEXT_BYTES)?;
    }
    if checksums.size > MAX_TEXT_BYTES {
        return Err(UpdateError::AssetTooLarge {
            asset: checksums.name.clone(),
            size: checksums.size,
            limit: MAX_TEXT_BYTES,
        });
    }

    Ok(PluginRelease {
        source: source.clone(),
        version,
        tag: api.tag_name,
        notes_url: api.html_url,
        library_asset,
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

fn validate_asset_size(asset: &PluginReleaseAsset, limit: u64) -> Result<(), UpdateError> {
    if asset.size > limit {
        return Err(UpdateError::AssetTooLarge {
            asset: asset.name.clone(),
            size: asset.size,
            limit,
        });
    }
    Ok(())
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
///
/// Text assets are capped at 1 MiB and libraries at 512 MiB. A supplied
/// manifest is semantically validated before the staging directory is returned;
/// any failure removes the entire staging directory.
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
    validate_asset_download(&release.library_asset, &sums, MAX_PLUGIN_LIBRARY_BYTES)?;
    if let Some(asset) = &release.manifest_asset {
        validate_asset_download(asset, &sums, MAX_TEXT_BYTES)?;
    }
    let staging_dir = unique_temp_dir("augur-plugin-update")?;

    let result = (|| {
        let library_path = download_verified_asset(
            &release.library_asset,
            &sums,
            &staging_dir,
            token.as_deref(),
            MAX_PLUGIN_LIBRARY_BYTES,
        )?;
        let manifest_path = release
            .manifest_asset
            .as_ref()
            .map(|asset| {
                download_verified_asset(
                    asset,
                    &sums,
                    &staging_dir,
                    token.as_deref(),
                    MAX_TEXT_BYTES,
                )
            })
            .transpose()?;
        if let Some(path) = &manifest_path {
            let text = read_supplied_manifest(path, MAX_TEXT_BYTES)?;
            validate_supplied_manifest(&text, &release.source, &release.version, None)?;
        }

        Ok(StagedPluginUpdate {
            source: release.source.clone(),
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

fn validate_asset_download(
    asset: &PluginReleaseAsset,
    sums: &str,
    size_limit: u64,
) -> Result<(), UpdateError> {
    if !is_plain_file_name(&asset.name) {
        return Err(UpdateError::MalformedPayload(
            "plugin release asset name is not a plain file name",
        ));
    }
    checksum::expected_digest(sums, &asset.name)
        .ok_or_else(|| UpdateError::UnlistedAsset(asset.name.clone()))?;
    validate_asset_size(asset, size_limit)
}

fn download_verified_asset(
    asset: &PluginReleaseAsset,
    sums: &str,
    staging_dir: &Path,
    token: Option<&str>,
    size_limit: u64,
) -> Result<PathBuf, UpdateError> {
    // Validate metadata and the checksum entry before opening a connection.
    validate_asset_download(asset, sums, size_limit)?;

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
    copy_download_body(
        &mut reader,
        &mut file,
        &asset.name,
        asset.size,
        size_limit,
        |_| {},
    )?;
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
    let mut response = request.call().map_err(http_err)?;
    read_body_text(response.body_mut(), MAX_TEXT_BYTES)
}

fn get_asset_text(
    download_url: &str,
    api_url: Option<&str>,
    token: Option<&str>,
) -> Result<String, UpdateError> {
    get_asset_text_with_limit(download_url, api_url, token, MAX_TEXT_BYTES)
}

fn get_asset_text_with_limit(
    download_url: &str,
    api_url: Option<&str>,
    token: Option<&str>,
    text_limit: u64,
) -> Result<String, UpdateError> {
    let url = asset_download_url(download_url, api_url, token);
    let mut request = make_agent()
        .get(url)
        .header("Accept", "application/octet-stream");
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request.call().map_err(http_err)?;
    read_body_text(response.body_mut(), text_limit)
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

#[derive(Debug, Deserialize)]
pub(crate) struct SuppliedPluginManifest {
    pub id: Option<String>,
    pub name: String,
    version: String,
    pub description: Option<String>,
    pub min_augur_version: Option<String>,
    library: Option<String>,
    pub update: Option<SuppliedUpdateConfig>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SuppliedUpdateConfig {
    pub asset_prefix: Option<String>,
}

fn read_supplied_manifest(path: &Path, limit: u64) -> Result<String, UpdateError> {
    let file = File::open(path)?;
    let mut text = String::new();
    file.take(limit.saturating_add(1))
        .read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(UpdateError::AssetTooLarge {
            asset: PLUGIN_MANIFEST.to_owned(),
            size: text.len() as u64,
            limit,
        });
    }
    Ok(text)
}

fn validate_supplied_manifest(
    text: &str,
    source: &PluginUpdateSource,
    release_version: &Version,
    retained_library: Option<&Path>,
) -> Result<(), UpdateError> {
    let manifest: SuppliedPluginManifest = toml::from_str(text).map_err(|_| {
        UpdateError::MalformedPayload("supplied plugin manifest is not valid plugin TOML")
    })?;
    if manifest.id.as_deref() != Some(source.plugin_id.as_str()) {
        return Err(UpdateError::MalformedPayload(
            "supplied plugin manifest id does not match the installed plugin",
        ));
    }
    let manifest_version = Version::parse(&manifest.version).map_err(|_| {
        UpdateError::MalformedPayload("supplied plugin manifest version is unreadable")
    })?;
    if &manifest_version != release_version {
        return Err(UpdateError::MalformedPayload(
            "supplied plugin manifest version does not match the release",
        ));
    }
    if let Some(required) = &manifest.min_augur_version {
        let required = semver::Version::parse(required).map_err(|_| {
            UpdateError::MalformedPayload(
                "supplied plugin manifest min_augur_version is unreadable",
            )
        })?;
        let host = semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .expect("the workspace package version must be valid semver");
        if required > host {
            return Err(UpdateError::MalformedPayload(
                "supplied plugin manifest requires a newer Augur host",
            ));
        }
    }
    if let (Some(declared), Some(destination)) = (&manifest.library, retained_library) {
        if !manifest_library_matches(declared, destination) {
            return Err(UpdateError::MalformedPayload(
                "supplied plugin manifest library does not match the retained library filename",
            ));
        }
    }
    Ok(())
}

fn manifest_library_matches(declared: &str, destination: &Path) -> bool {
    let Some(retained) = destination.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let extension = if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    };
    let mut candidates = Vec::new();
    if declared.ends_with(extension) {
        candidates.push(declared.to_owned());
    } else {
        candidates.push(format!("{declared}.{extension}"));
    }
    if !declared.starts_with("lib") {
        candidates.push(format!("lib{declared}.{extension}"));
    }
    candidates.iter().any(|candidate| candidate == retained)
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

/// Transactionally replace an installed plugin library and update its manifest.
///
/// Both new files and backups of both originals are prepared before the first
/// replacement. A failure after either replacement triggers restoration of the
/// original bytes; staging and temporary transaction files are cleaned up on return.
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

    // Parse and validate every input before preparing either replacement.
    let manifest_contents = if let Some(path) = &staged.manifest_path {
        let text = read_supplied_manifest(path, MAX_TEXT_BYTES)?;
        validate_supplied_manifest(
            &text,
            &staged.source,
            &staged.version,
            Some(&installed_library),
        )?;
        text.into_bytes()
    } else {
        let text = std::fs::read_to_string(&installed_manifest)?;
        update_manifest_version(&text, &staged.version)
            .ok_or(UpdateError::MalformedPayload(
                "plugin manifest has no version line",
            ))?
            .into_bytes()
    };

    // Prepare both new sibling files and backups of both originals before the
    // first installed path changes. Only same-filesystem renames happen below.
    let mut library = PreparedReplacement::from_file(&staged.library_path, &installed_library)?;
    let mut manifest = PreparedReplacement::from_bytes(&installed_manifest, &manifest_contents)?;

    if let Err(error) = library.commit() {
        if let Err(rollback_error) = library.rollback() {
            return Err(UpdateError::CommandFailed {
                what: "roll back a failed plugin library replacement",
                detail: format!("{error}; rollback also failed: {rollback_error}"),
            });
        }
        return Err(error);
    }
    if let Err(error) = manifest.commit() {
        let mut rollback_errors = Vec::new();
        if let Err(rollback_error) = manifest.rollback() {
            rollback_errors.push(format!("manifest: {rollback_error}"));
        }
        if let Err(rollback_error) = library.rollback() {
            rollback_errors.push(format!("library: {rollback_error}"));
        }
        if !rollback_errors.is_empty() {
            return Err(UpdateError::CommandFailed {
                what: "roll back a failed plugin installation",
                detail: format!("{error}; {}", rollback_errors.join("; ")),
            });
        }
        return Err(error);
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

struct PreparedReplacement {
    destination: PathBuf,
    temporary: PathBuf,
    backup: Option<PathBuf>,
}

impl PreparedReplacement {
    fn from_file(source: &Path, destination: &Path) -> Result<Self, UpdateError> {
        let temporary = temporary_sibling(destination);
        copy_new_file(source, &temporary)?;
        Self::with_temporary(destination, temporary)
    }

    fn from_bytes(destination: &Path, contents: &[u8]) -> Result<Self, UpdateError> {
        let temporary = temporary_sibling(destination);
        write_new_file(&temporary, contents)?;
        Self::with_temporary(destination, temporary)
    }

    fn with_temporary(destination: &Path, temporary: PathBuf) -> Result<Self, UpdateError> {
        let backup = match backup_original(destination) {
            Ok(backup) => backup,
            Err(error) => {
                let _ = std::fs::remove_file(temporary);
                return Err(error);
            }
        };
        Ok(Self {
            destination: destination.to_path_buf(),
            temporary,
            backup,
        })
    }

    fn commit(&self) -> Result<(), UpdateError> {
        finish_atomic_replace(&self.temporary, &self.destination)
    }

    fn rollback(&mut self) -> Result<(), UpdateError> {
        if let Some(backup) = &self.backup {
            // Do not delete the backup if this restore fails: it is then the
            // only remaining copy of the original installation.
            if let Err(error) = replace_renamed_file(backup, &self.destination) {
                self.backup = None;
                return Err(error);
            }
        } else if let Err(error) = std::fs::remove_file(&self.destination) {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(UpdateError::Io(error));
            }
        }
        Ok(())
    }
}

impl Drop for PreparedReplacement {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.temporary);
        if let Some(backup) = &self.backup {
            let _ = std::fs::remove_file(backup);
        }
    }
}

fn copy_new_file(source: &Path, destination: &Path) -> Result<(), UpdateError> {
    let result = (|| {
        let permissions = std::fs::metadata(source)?.permissions();
        let mut source = File::open(source)?;
        let mut destination_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        io::copy(&mut source, &mut destination_file)?;
        std::fs::set_permissions(destination, permissions)?;
        destination_file.sync_all()
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(destination);
        return Err(UpdateError::Io(error));
    }
    Ok(())
}

fn write_new_file(destination: &Path, contents: &[u8]) -> Result<(), UpdateError> {
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        file.write_all(contents)?;
        file.sync_all()
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(destination);
        return Err(UpdateError::Io(error));
    }
    Ok(())
}

fn backup_original(destination: &Path) -> Result<Option<PathBuf>, UpdateError> {
    match std::fs::metadata(destination) {
        Ok(_) => {
            let backup = backup_sibling(destination);
            copy_new_file(destination, &backup)?;
            Ok(Some(backup))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(UpdateError::Io(error)),
    }
}

fn finish_atomic_replace(temporary: &Path, destination: &Path) -> Result<(), UpdateError> {
    let result = replace_renamed_file(temporary, destination);
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

fn replace_renamed_file(temporary: &Path, destination: &Path) -> Result<(), UpdateError> {
    #[cfg(test)]
    inject_replacement_failure()?;
    replace_renamed_file_platform(temporary, destination)
}

#[cfg(test)]
thread_local! {
    static FAIL_REPLACEMENT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn fail_replacement(number: usize) {
    FAIL_REPLACEMENT.with(|failure| failure.set(Some(number)));
}

#[cfg(test)]
fn inject_replacement_failure() -> Result<(), UpdateError> {
    let should_fail = FAIL_REPLACEMENT.with(|failure| {
        let remaining = failure.get()?;
        if remaining == 1 {
            failure.set(None);
            Some(true)
        } else {
            failure.set(Some(remaining - 1));
            Some(false)
        }
    });
    if should_fail == Some(true) {
        return Err(UpdateError::Io(io::Error::other(
            "injected plugin replacement failure",
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn replace_renamed_file_platform(temporary: &Path, destination: &Path) -> Result<(), UpdateError> {
    std::fs::rename(temporary, destination).map_err(UpdateError::Io)
}

#[cfg(target_os = "windows")]
fn replace_renamed_file_platform(temporary: &Path, destination: &Path) -> Result<(), UpdateError> {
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

fn backup_sibling(path: &Path) -> PathBuf {
    sibling(
        path,
        &format!(
            ".augur-plugin-update-backup-{}-{}",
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

pub(crate) fn next_temp_id() -> u64 {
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
    fn rejects_semantic_prereleases_even_when_github_marks_them_stable() {
        assert!(matches!(
            resolve_release(
                api_release(&["demo-linux-x86_64.so", CHECKSUM_ASSET], "v1.2.3-rc.1"),
                &source(),
                LINUX_X86_64
            ),
            Err(UpdateError::NoStableRelease)
        ));
    }

    #[test]
    fn resolved_release_retains_the_complete_update_identity() {
        let release = resolve(&["demo-linux-x86_64.so", CHECKSUM_ASSET], LINUX_X86_64);
        assert_eq!(release.source, source());
    }

    #[test]
    fn rejects_oversized_assets_from_release_metadata() {
        let mut api = api_release(
            &["demo-linux-x86_64.so", "demo-plugin.toml", CHECKSUM_ASSET],
            "v1.2.3",
        );
        api.assets[0].size = MAX_PLUGIN_LIBRARY_BYTES + 1;
        assert!(matches!(
            resolve_release(api.clone(), &source(), LINUX_X86_64),
            Err(UpdateError::AssetTooLarge { .. })
        ));

        let mut api = api_release(
            &["demo-linux-x86_64.so", "demo-plugin.toml", CHECKSUM_ASSET],
            "v1.2.3",
        );
        api.assets[1].size = MAX_TEXT_BYTES + 1;
        assert!(matches!(
            resolve_release(api.clone(), &source(), LINUX_X86_64),
            Err(UpdateError::AssetTooLarge { .. })
        ));

        api.assets[1].size = 7;
        api.assets[2].size = MAX_TEXT_BYTES + 1;
        assert!(matches!(
            resolve_release(api, &source(), LINUX_X86_64),
            Err(UpdateError::AssetTooLarge { .. })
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
        std::fs::write(
            &manifest,
            b"id = \"example\"\nname = \"Demo\"\nversion = \"2.0.0\"\nmin_augur_version = \"3.0.0\"\n",
        )
        .unwrap();
        std::fs::write(plugins.join("old-plugin.so"), b"old library").unwrap();
        std::fs::write(
            plugins.join(PLUGIN_MANIFEST),
            b"name = \"Demo\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        let staged = StagedPluginUpdate {
            source: source(),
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
            "id = \"example\"\nname = \"Demo\"\nversion = \"2.0.0\"\nmin_augur_version = \"3.0.0\"\n"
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
            source: source(),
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

    fn write_apply_fixture(
        label: &str,
        supplied_manifest: &str,
    ) -> (TestDir, PathBuf, PathBuf, StagedPluginUpdate) {
        let dir = TestDir::new(label);
        let staging = dir.0.join("staging");
        let plugins = dir.0.join("plugins");
        std::fs::create_dir(&staging).unwrap();
        std::fs::create_dir(&plugins).unwrap();
        let staged_library = staging.join("new-library.so");
        let manifest = staging.join("demo-plugin.toml");
        std::fs::write(&staged_library, b"new library bytes").unwrap();
        std::fs::write(&manifest, supplied_manifest).unwrap();
        let installed_library = plugins.join("old-plugin.so");
        std::fs::write(&installed_library, b"original library bytes").unwrap();
        std::fs::write(
            plugins.join(PLUGIN_MANIFEST),
            b"id = \"example\"\nname = \"Demo\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        let staged = StagedPluginUpdate {
            source: source(),
            staging_dir: staging,
            library_path: staged_library,
            library_name: "new-library.so".to_owned(),
            manifest_path: Some(manifest),
            version: Version::parse("2.0.0").unwrap(),
        };
        (dir, plugins, installed_library, staged)
    }

    #[test]
    fn rejects_invalid_supplied_manifests_without_touching_installed_files() {
        let cases = [
            ("malformed", "id = [\n"),
            (
                "wrong-id",
                "id = \"other\"\nname = \"Demo\"\nversion = \"2.0.0\"\n",
            ),
            (
                "missing-id",
                "name = \"Demo\"\nversion = \"2.0.0\"\n",
            ),
            (
                "wrong-version",
                "id = \"example\"\nname = \"Demo\"\nversion = \"2.0.1\"\n",
            ),
            (
                "unreadable-version",
                "id = \"example\"\nname = \"Demo\"\nversion = \"next\"\n",
            ),
            (
                "unreadable-host-requirement",
                "id = \"example\"\nname = \"Demo\"\nversion = \"2.0.0\"\nmin_augur_version = \"current\"\n",
            ),
            (
                "future-host-requirement",
                "id = \"example\"\nname = \"Demo\"\nversion = \"2.0.0\"\nmin_augur_version = \"999.0.0\"\n",
            ),
            (
                "wrong-library",
                "id = \"example\"\nname = \"Demo\"\nversion = \"2.0.0\"\nlibrary = \"different\"\n",
            ),
        ];

        for (label, manifest) in cases {
            let (_dir, plugins, installed_library, staged) = write_apply_fixture(label, manifest);
            let original_library = std::fs::read(&installed_library).unwrap();
            let original_manifest = std::fs::read(plugins.join(PLUGIN_MANIFEST)).unwrap();

            assert!(matches!(
                apply_staged_plugin(&staged, &plugins, Some("old-plugin.so")),
                Err(UpdateError::MalformedPayload(_))
            ));
            assert_eq!(
                std::fs::read(&installed_library).unwrap(),
                original_library,
                "{label} changed the installed library"
            );
            assert_eq!(
                std::fs::read(plugins.join(PLUGIN_MANIFEST)).unwrap(),
                original_manifest,
                "{label} changed the installed manifest"
            );
            assert!(!staged.staging_dir.exists());
            assert_eq!(std::fs::read_dir(&plugins).unwrap().count(), 2);
        }
    }

    #[test]
    fn accepts_a_supplied_manifest_compatible_with_the_retained_library() {
        let extension = if cfg!(target_os = "macos") {
            "dylib"
        } else if cfg!(target_os = "windows") {
            "dll"
        } else {
            "so"
        };
        let retained = PathBuf::from(format!("old-plugin.{extension}"));
        let manifest = format!(
            "id = \"example\"\nname = \"Demo\"\nversion = \"2.0.0\"\nmin_augur_version = \"{}\"\nlibrary = \"old-plugin\"\n",
            env!("CARGO_PKG_VERSION")
        );
        validate_supplied_manifest(
            &manifest,
            &source(),
            &Version::parse("2.0.0").unwrap(),
            Some(&retained),
        )
        .unwrap();
    }

    #[test]
    fn second_replacement_failure_rolls_back_both_original_files() {
        let (_dir, plugins, installed_library, staged) = write_apply_fixture(
            "rollback",
            "id = \"example\"\nname = \"Demo\"\nversion = \"2.0.0\"\n",
        );
        let original_library = std::fs::read(&installed_library).unwrap();
        let installed_manifest = plugins.join(PLUGIN_MANIFEST);
        let original_manifest = std::fs::read(&installed_manifest).unwrap();

        fail_replacement(2);
        assert!(matches!(
            apply_staged_plugin(&staged, &plugins, Some("old-plugin.so")),
            Err(UpdateError::Io(_))
        ));

        assert_eq!(std::fs::read(&installed_library).unwrap(), original_library);
        assert_eq!(
            std::fs::read(&installed_manifest).unwrap(),
            original_manifest
        );
        assert!(!staged.staging_dir.exists());
        let leftovers: Vec<_> = std::fs::read_dir(&plugins)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains(".augur-plugin-update-")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "transaction files were not cleaned up"
        );
    }

    #[test]
    fn asset_text_limit_is_enforced_with_a_local_http_fixture() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\n123456789",
                )
                .unwrap();
        });

        let result =
            get_asset_text_with_limit(&format!("http://{address}/SHA256SUMS"), None, None, 8);
        assert!(matches!(result, Err(UpdateError::Http(_))));
        server.join().unwrap();
    }
}
