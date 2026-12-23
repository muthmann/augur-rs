# Manifest-Driven Plugin Auto-Update

## Summary

AugurRS v3.0 can check an installed dynamic plugin's own GitHub releases and install a strictly newer stable version. The plugin remains independently developed and distributed: `augur-runtime` reads its update source from `plugin.toml`, `augur-update` resolves and verifies release assets, and the GUI or CLI applies the result.

Update support is compiled through the `self-update` feature, which is enabled by default in both `augur-gui` and `augur-cli`. Plugins without an `[update]` table continue to load normally but are skipped by update checks.

This page covers updates of installed plugins. For the first installation, see [Plugin Catalog And First Start](./plugin-catalog.md).

## Configure `plugin.toml`

Add an `[update]` table alongside the normal manifest fields:

```toml
id = "org.example.event-activity"
name = "Event Activity"
version = "0.1.0"
min_augur_version = "3.0.0"
library = "event_activity"

[update]
github_repo = "your-org/your-augur-plugins"
asset_prefix = "event_activity"
token_env = "AUGUR_PLUGIN_GITHUB_TOKEN"
```

| Key | Required | Meaning |
|---|---|---|
| `github_repo` | yes | GitHub repository in exactly `owner/name` form. Augur queries its latest stable release. |
| `asset_prefix` | no | Prefix used in library and manifest asset names. It defaults to the stable manifest `id`, or to the plugin directory name when no ID is available. Set it explicitly when release filenames use another prefix. |
| `token_env` | no | Name of the environment variable containing the GitHub token for this plugin. This overrides the default token lookup described below. |

Keep `version` in `plugin.toml`, the Rust package version, and the release tag in sync. Augur compares the installed manifest version with the release tag as semantic versions; a `v` prefix on the release tag is accepted.

The standalone [plugin repository template](../../templates/plugin-repo/README.md) contains an ABI v7 example, this manifest configuration, local-install instructions, and a release workflow. Its [`release-plugins.yml`](../../templates/plugin-repo/.github/workflows/release-plugins.yml) builds Linux x86_64, universal macOS, and Windows x86_64 libraries, publishes `template_plugin-plugin.toml`, and generates `SHA256SUMS`. It rejects semantic prereleases and tags whose versions do not match both `Cargo.toml` and `plugin.toml`; manual publishing also requires a valid `v...` tag.

## Release asset contract

Asset resolution is implemented by `augur-update/src/plugins.rs`. A release must be non-draft and non-prerelease, have a readable **stable** semantic-version tag, provide a library for the current target, and include `SHA256SUMS`. Semantic prereleases such as `v1.1.0-rc.1` are rejected even when GitHub incorrectly marks the release as stable (`prerelease=false`).

### Platform tags and extensions

| Target | Tag | Library extension | Fallback |
|---|---|---|---|
| macOS Apple Silicon | `macos-aarch64` | `dylib` | `macos-universal` |
| macOS Intel | `macos-x86_64` | `dylib` | `macos-universal` |
| Linux x86_64 | `linux-x86_64` | `so` | none |
| Linux AArch64 | `linux-aarch64` | `so` | none |
| Windows x86_64 | `windows-x86_64` | `dll` | none |

For a selected tag, all of these library names are accepted:

```text
{prefix}-{tag}.{ext}
lib{prefix}-{tag}.{ext}
{prefix}-{version}-{tag}.{ext}
lib{prefix}-{version}-{tag}.{ext}
```

For example, `event_activity-0.2.0-macos-universal.dylib` and `libevent_activity-linux-x86_64.so` are valid. Augur tries the native macOS tag before `macos-universal`; the universal asset itself must end in `.dylib`.

A release may also publish updated manifest metadata as either:

```text
{prefix}-plugin.toml
plugin.toml
```

The prefix-qualified name takes precedence. If no manifest asset exists, Augur preserves the installed manifest except for replacing its first `version` entry with the downloaded release version.

### Verification and version policy

- `SHA256SUMS` is mandatory, even when the release has a matching library.
- Checksum and optional manifest text responses are capped at **1 MiB** each; larger responses are rejected rather than read without a bound.
- Plugin library assets are capped at **512 MiB** each; the tighter 1 MiB text cap above applies to manifests. Advertised-size checks and streamed-read limits reject oversized or length-mismatched downloads.
- Every downloaded library and optional manifest must have an entry in `SHA256SUMS`. Augur checks for the entry before downloading and verifies the downloaded file's SHA-256 digest before staging it.
- HTTP operations have response, read-stall, and overall-operation deadlines in addition to connection timeouts. Size and deadline failures discard staging state instead of hanging indefinitely or accepting a partial asset.
- Asset names must be plain file names, not paths.
- Only a release version strictly greater than the installed version is offered. Equal versions are not reinstalled and older releases are never offered as downgrades.
- Downloads are staged in a temporary directory. Installation uses sibling temporary files and atomic replacement; the staging directory is discarded after success or failure.
- When an installed library already exists, its file name is retained even if the release asset has a versioned or `lib`-prefixed name.

Setting `AUGUR_NO_UPDATE_CHECK=1` disables plugin update checks through the shared update guard.

## Public and private GitHub repositories

Public repositories need no token. For private repositories, token lookup follows this order:

1. If `token_env` is set and non-empty, Augur reads only the named variable.
2. Otherwise it tries `AUGUR_PLUGIN_GITHUB_TOKEN`.
3. If that is unset or empty, it tries `GITHUB_TOKEN`.

Because an explicit `token_env` is an override, a missing or empty custom variable does not fall back to either default variable. Tokens are read from the environment of the GUI or CLI process; they are not stored in `plugin.toml`.

For a private plugin repository, use a token with read access to that repository's contents and expose it to Augur, for example:

```bash
export AUGUR_PLUGIN_GITHUB_TOKEN="github_pat_..."
augur plugins check-updates
```

GitHub metadata requests use `Accept: application/vnd.github+json`. When a token is present, requests include `Authorization: Bearer …`, and asset downloads prefer the GitHub API asset URL. Both API and browser-download asset requests use `Accept: application/octet-stream`; authenticated API downloads are therefore suitable for private-release assets.

## GUI workflow

Open **Plugins → Plugin Manager…**:

1. Choose **Check Plugin Updates**. Augur checks all configured plugins on a background thread and shows `Checking…`, `Up to date`, an available `v…` version, or an error in each plugin's **Update** column.
2. Choose the per-plugin **Update** button for an available version. The button is disabled while the application is busy, outside `AppMode::Idle`, or during a camera-configuration workflow.
3. Augur downloads and verifies the files in the background, then displays `Downloading…` and `Installing…` as appropriate.
4. Installation proceeds only while the GUI is idle, no analysis run is active, and no camera-configuration workflow is active. It sends an unload command to the live analysis worker and waits for the worker-published descriptor to report `unloaded`; sending the command alone is not treated as proof that the library was released.
5. Only then does Augur replace the shared library on disk and update `plugin.toml`. It reloads the plugin afterward and reports success or the installation error.

A failed check, download, verification, or installation is shown without replacing an unverified library.

## CLI workflow

The default plugin directory is `~/.augur/plugins/`; pass `--plugins-dir` before the subcommand to inspect another directory.

```bash
# Show installed versions, load status, stable IDs, and configured update feeds.
augur plugins list

# Check every configured plugin without downloading anything.
augur plugins check-updates

# Check, confirm, download, verify, and install all available updates.
augur plugins update

# Non-interactive installation without the confirmation prompt.
augur plugins update --yes

# Equivalent short flag and a custom installation root.
augur plugins --plugins-dir /path/to/plugins update -y
```

`augur plugins update` drops its own loaded `PluginManager` before replacing files so the CLI does not keep dynamic libraries mapped during installation. Close AugurRS before using the CLI on the same installation, or use the GUI's guarded update flow instead; the CLI cannot unload libraries mapped by another process. Any failed check, download, or installation makes the command report failure after processing the other plugins.

## Related documents

- [Dynamic Plugin Loading](./dynamic-plugins.md)
- [Plugin Authoring Guide](./plugin-authoring-guide.md)
- [Plugin Service Control Plane](./plugin-service-control-plane.md)
