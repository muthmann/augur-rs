//! Plugins from any GitHub repository whose releases follow the plugin
//! template: a library per platform, `<prefix>-plugin.toml`, and `SHA256SUMS`.

use std::path::Path;

use crate::catalog::{self, PLUGIN_CATALOG};
use crate::feed::{ApiAsset, ApiRelease};
use crate::plugins::{self, PluginRelease, PluginTarget, PluginUpdateSource};
use crate::version::Version;
use crate::UpdateError;

const MANIFEST_SUFFIX: &str = "-plugin.toml";

/// One plugin in the latest release of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryPlugin {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub github_repo: String,
    /// The files to install, or why this computer cannot use the plugin.
    release: Result<Box<PluginRelease>, String>,
}

impl RepositoryPlugin {
    pub fn version(&self) -> Option<&Version> {
        self.release.as_ref().ok().map(|release| &release.version)
    }

    /// Why the plugin cannot be installed here.
    pub fn problem(&self) -> Option<&str> {
        self.release.as_ref().err().map(String::as_str)
    }

    /// Folder below the plugin directory. The full ID keeps plugins of
    /// different authors apart; catalog plugins keep their short name.
    pub fn folder(&self) -> &str {
        PLUGIN_CATALOG
            .iter()
            .find(|plugin| plugin.id == self.id)
            .map_or(&self.id, |plugin| plugin.folder())
    }
}

/// Reduce a GitHub link, or `owner/name`, to `owner/name`.
pub fn parse_repository(link: &str) -> Result<String, UpdateError> {
    const HOSTS: [&str; 7] = [
        "https://github.com/",
        "https://www.github.com/",
        "http://github.com/",
        "github.com/",
        "www.github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ];
    let invalid = || UpdateError::InvalidRepository(link.trim().to_owned());
    let text = link.trim().split(['?', '#']).next().unwrap_or_default();
    let path = HOSTS.iter().find_map(|host| {
        text.get(..host.len())
            .filter(|start| start.eq_ignore_ascii_case(host))
            .map(|_| &text[host.len()..])
    });
    let mut segments = path
        .unwrap_or(text)
        .split('/')
        .filter(|part| !part.is_empty());
    let (Some(owner), Some(name)) = (segments.next(), segments.next()) else {
        return Err(invalid());
    };
    // A link may point below the repository, a short name may not.
    if path.is_none() && segments.next().is_some() {
        return Err(invalid());
    }
    let name = name.strip_suffix(".git").unwrap_or(name);
    let plain = |text: &str, extra: &[char]| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
    };
    if !plain(owner, &['-', '_']) || !plain(name, &['-', '_', '.']) || matches!(name, "." | "..") {
        return Err(invalid());
    }
    Ok(format!("{owner}/{name}"))
}

/// List the plugins in the latest release of a repository. Blocks on the
/// network and installs nothing.
pub fn find_repository_plugins(link: &str) -> Result<Vec<RepositoryPlugin>, UpdateError> {
    if !catalog::downloads_enabled() {
        return Err(UpdateError::Disabled);
    }
    let repo = parse_repository(link)?;
    let target = plugins::current_plugin_target().ok_or(UpdateError::UnsupportedPlatform)?;
    let release = plugins::latest_api_release(&repo, None)?;
    find_in_release(&release, &repo, target, |asset| {
        plugins::manifest_text(asset, None)
    })
}

/// Download, verify and place a plugin found by [`find_repository_plugins`].
pub fn install_repository_plugin(
    plugin: &RepositoryPlugin,
    plugins_dir: &Path,
) -> Result<Version, UpdateError> {
    if !catalog::downloads_enabled() {
        return Err(UpdateError::Disabled);
    }
    let release = plugin
        .release
        .as_ref()
        .map_err(|problem| UpdateError::Unusable(problem.clone()))?;
    catalog::ensure_not_installed(&plugin.id, plugins_dir)?;
    catalog::install_release(release, &plugins_dir.join(plugin.folder()))
}

fn find_in_release(
    release: &ApiRelease,
    repo: &str,
    target: PluginTarget,
    read: impl Fn(&ApiAsset) -> Result<String, UpdateError>,
) -> Result<Vec<RepositoryPlugin>, UpdateError> {
    let mut manifests: Vec<(&ApiAsset, Option<&str>)> = release
        .assets
        .iter()
        .filter_map(|asset| {
            let prefix = asset.name.strip_suffix(MANIFEST_SUFFIX)?;
            Some((asset, Some(prefix)))
        })
        .collect();
    if manifests.is_empty() {
        manifests.extend(
            release
                .assets
                .iter()
                .find(|asset| asset.name == plugins::PLUGIN_MANIFEST)
                .map(|asset| (asset, None)),
        );
    }
    if manifests.is_empty() {
        return Err(UpdateError::NoPlugins(repo.to_owned()));
    }
    manifests
        .into_iter()
        .map(|(asset, prefix)| {
            Ok(describe(
                release,
                repo,
                target,
                asset,
                prefix,
                &read(asset)?,
            ))
        })
        .collect()
}

/// Reads what the user has to know before choosing. The installation checks
/// the manifest again, against the release's checksums.
fn describe(
    release: &ApiRelease,
    repo: &str,
    target: PluginTarget,
    asset: &ApiAsset,
    prefix: Option<&str>,
    text: &str,
) -> RepositoryPlugin {
    let mut plugin = RepositoryPlugin {
        id: String::new(),
        name: prefix.unwrap_or(&asset.name).to_owned(),
        summary: String::new(),
        github_repo: repo.to_owned(),
        release: Err("its plugin.toml is not valid".to_owned()),
    };
    let Ok(manifest) = toml::from_str::<plugins::SuppliedPluginManifest>(text) else {
        return plugin;
    };
    plugin.name = manifest.name;
    plugin.summary = manifest.description.unwrap_or_default();
    let Some(id) = manifest.id.filter(|id| is_plugin_id(id)) else {
        plugin.release = Err("its plugin.toml has no valid id".to_owned());
        return plugin;
    };
    plugin.id = id.clone();

    let host = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .expect("the workspace package version must be valid semver");
    if let Some(required) = &manifest.min_augur_version {
        if semver::Version::parse(required).is_ok_and(|required| required > host) {
            plugin.release = Err(format!("it needs AugurRS {required} or later"));
            return plugin;
        }
    }
    let asset_prefix = prefix
        .map(str::to_owned)
        .or_else(|| manifest.update.and_then(|update| update.asset_prefix))
        .unwrap_or_else(|| id.clone());
    let source = PluginUpdateSource {
        plugin_id: id,
        installed_version: String::new(),
        github_repo: repo.to_owned(),
        asset_prefix,
        token_env: None,
    };
    plugin.release = plugins::resolve_release(release.clone(), &source, target)
        .map(Box::new)
        .map_err(|error| match error {
            UpdateError::NoAssetForPlatform { suffix } => {
                format!("the release has no version for this computer ({suffix})")
            }
            error => error.to_string(),
        });
    plugin
}

/// Same rule as the plugin loader. It also makes the ID a safe folder name.
fn is_plugin_id(id: &str) -> bool {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    id.starts_with(allowed)
        && id
            .chars()
            .all(|c| allowed(c) || matches!(c, '.' | '-' | '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: PluginTarget = PluginTarget {
        target_tag: "linux-x86_64",
        universal_tag: None,
        library_ext: "so",
    };

    fn release(assets: &[&str]) -> ApiRelease {
        let assets = assets
            .iter()
            .map(|name| ApiAsset {
                name: (*name).to_owned(),
                browser_download_url: format!("https://example.invalid/{name}"),
                url: String::new(),
                size: 10,
            })
            .collect();
        ApiRelease {
            tag_name: "v1.2.0".into(),
            name: None,
            html_url: String::new(),
            body: None,
            published_at: None,
            draft: false,
            prerelease: false,
            assets,
        }
    }

    fn find(
        assets: &[&str],
        manifest: impl Fn(&str) -> String,
    ) -> Result<Vec<RepositoryPlugin>, UpdateError> {
        find_in_release(&release(assets), "owner/name", TARGET, |asset| {
            Ok(manifest(&asset.name))
        })
    }

    fn manifest(id: &str, extra: &str) -> String {
        format!("id = \"{id}\"\nname = \"Test\"\nversion = \"1.2.0\"\ndescription = \"Does it.\"\nlibrary = \"x\"\n{extra}")
    }

    #[test]
    fn accepts_the_links_people_copy() {
        for link in [
            "https://github.com/owner/my.plugins",
            " https://github.com/owner/my.plugins/ ",
            "https://github.com/owner/my.plugins/releases/tag/v1.0.0",
            "https://github.com/owner/my.plugins?tab=readme#install",
            "https://GitHub.com/owner/my.plugins.git",
            "github.com/owner/my.plugins",
            "git@github.com:owner/my.plugins.git",
            "owner/my.plugins",
        ] {
            assert_eq!(
                parse_repository(link).unwrap(),
                "owner/my.plugins",
                "{link}"
            );
        }
    }

    #[test]
    fn refuses_everything_else() {
        for link in [
            "",
            "owner",
            "https://github.com/owner",
            "https://gitlab.com/owner/name",
            "gitlab.com/owner/name",
            "https://github.com.example.org/owner/name",
            "owner/name/more",
            "owner/..",
            "owner/na me",
            "ü/ü",
        ] {
            assert!(
                matches!(
                    parse_repository(link),
                    Err(UpdateError::InvalidRepository(_))
                ),
                "{link}"
            );
        }
    }

    #[test]
    fn lists_every_plugin_of_a_release() {
        let plugins = find(
            &[
                "one-linux-x86_64.so",
                "one-plugin.toml",
                "two-windows-x86_64.dll",
                "two-plugin.toml",
                "three-linux-x86_64.so",
                "three-plugin.toml",
                "SHA256SUMS",
            ],
            |name| match name {
                "one-plugin.toml" => manifest("org.example.one", ""),
                "two-plugin.toml" => manifest("org.example.two", ""),
                _ => manifest("org.example.three", "min_augur_version = \"999.0.0\"\n"),
            },
        )
        .unwrap();

        assert_eq!(plugins.len(), 3);
        assert_eq!(plugins[0].problem(), None);
        assert_eq!(plugins[0].version().unwrap().to_string(), "1.2.0");
        assert_eq!(plugins[0].summary, "Does it.");
        assert_eq!(plugins[0].folder(), "org.example.one");
        assert!(plugins[1].problem().unwrap().contains("this computer"));
        assert!(plugins[2].problem().unwrap().contains("AugurRS 999.0.0"));
    }

    #[test]
    fn a_plain_manifest_names_its_own_asset_prefix() {
        let plugins = find(
            &["tool-linux-x86_64.so", "plugin.toml", "SHA256SUMS"],
            |_| {
                manifest(
                    "org.example.tool",
                    "[update]\ngithub_repo = \"owner/name\"\nasset_prefix = \"tool\"\n",
                )
            },
        )
        .unwrap();
        assert_eq!(plugins[0].problem(), None);
    }

    #[test]
    fn explains_releases_that_do_not_follow_the_template() {
        assert!(matches!(
            find(&["source.zip"], |_| String::new()),
            Err(UpdateError::NoPlugins(_))
        ));
        let problem = |assets: &[&str], text: String| {
            let plugins = find(assets, |_| text.clone()).unwrap();
            plugins[0].problem().unwrap().to_owned()
        };
        let complete = ["a-linux-x86_64.so", "a-plugin.toml", "SHA256SUMS"];
        assert!(problem(&complete, "nonsense".into()).contains("not valid"));
        assert!(problem(&complete, manifest("../evil", "")).contains("no valid id"));
        assert!(problem(&complete[..2], manifest("a.b", "")).contains("SHA256SUMS"));
    }

    #[test]
    fn an_unusable_plugin_is_not_installed() {
        let plugins = find(&["a-plugin.toml", "SHA256SUMS"], |_| manifest("a.b", "")).unwrap();
        let error = install_repository_plugin(&plugins[0], Path::new("unused")).unwrap_err();
        assert!(error.to_string().contains("this computer"), "{error}");
    }
}
