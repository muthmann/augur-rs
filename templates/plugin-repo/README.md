# Augur plugin repository template

A standalone, domain-neutral Rust plugin using Augur's ABI v7 `Plugin` API. The example counts events per accumulation window, exposes a configurable reporting threshold and live status metrics, and emits an information message for qualifying windows.

## 1. Create your repository

Copy this `templates/plugin-repo` directory into a new standalone GitHub repository (public or private), or clone your copy locally. Rename the package, library, plugin ID, manifest `library`/`asset_prefix`, and `PLUGIN_ASSET_PREFIX` in the release workflow together when turning the example into your own plugin.

The git dependency on Augur's `v3.0.0` tag is a **release-time requirement**: that tag must exist and contain an ABI-compatible `augur-plugin-api` before the template's released workflow can resolve and publish against it. For current-source development and host CI, replace the git dependency in `Cargo.toml` with a path dependency to the current Augur checkout (the commented entry shows the shape). Keep the API version compatible with the host's plugin ABI.

Run the example tests with:

```bash
cargo test
```

## 2. Build and install locally

```bash
cargo build --release

# macOS and Linux example:
plugin_dir="$HOME/.augur/plugins/event-activity-template"
mkdir -p "$plugin_dir"
cp plugin.toml "$plugin_dir/plugin.toml"

# macOS:
cp target/release/libtemplate_plugin.dylib "$plugin_dir/"
# Linux (use instead of the macOS command):
cp target/release/libtemplate_plugin.so "$plugin_dir/"
```

On Windows, copy `target/release/template_plugin.dll` and `plugin.toml` into `%USERPROFILE%\.augur\plugins\event-activity-template\`. Restart or rescan plugins in Augur after installation.

## 3. Configure release updates

Edit `[update]` in `plugin.toml`:

```toml
[update]
github_repo = "your-org/your-augur-plugins"
asset_prefix = "template_plugin"
token_env = "AUGUR_PLUGIN_GITHUB_TOKEN"
```

- `github_repo` is the standalone repository that owns the releases.
- `asset_prefix` must match the library/release filename prefix and should be renamed with the plugin.
- `token_env` names the environment variable used to read a token for private releases.

Keep the package version in `Cargo.toml` and `plugin.toml` identical. Commit both version changes, then push a matching semantic-version tag:

```bash
git tag v0.1.0
git push origin v0.1.0
```

The included workflow builds Linux x86_64, universal macOS (ad-hoc signed), and Windows x86_64 libraries. It publishes these assets plus `template_plugin-plugin.toml` and a mandatory `SHA256SUMS` file to the tag's GitHub release. The workflow rejects tags whose versions do not match both manifests and rejects semantic prereleases such as `v0.2.0-rc.1`, because the Augur updater offers only stable semantic versions. You can run it manually without publishing on a branch. Manual publishing requires an existing, valid `vX.Y.Z` tag (with optional semantic build metadata) that matches both manifests; setting `publish=true` without that tag fails before upload.

Once the release is public, users can install the plugin with nothing but the link of your repository: in AugurRS under **Plugins ▸ Add Plugins… ▸ Add from GitHub**, or with

```bash
augur plugins install --from https://github.com/owner/repository
```

## 4. Update private-repository plugins

On each lab PC that needs private-release access, create a fine-grained GitHub personal access token with **Contents: Read** access to the plugin repository and expose it to Augur:

```bash
export AUGUR_PLUGIN_GITHUB_TOKEN="github_pat_..."
```

Set the variable persistently in the same user environment that launches Augur; do not commit it. Public repositories do not need a token. Use the GUI **Plugin Manager** or run `augur plugins update` to check for and install newer stable releases. Downloads are accepted only when their SHA-256 digest matches `SHA256SUMS`.
