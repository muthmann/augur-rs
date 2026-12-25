# Releases

## Distribution

Every tagged release publishes an installer and a plain archive per platform, plus `SHA256SUMS`.

| Channel | Audience | Asset |
|---------|----------|-------|
| **macOS installer** | Desktop users | `AugurRS-<version>-macos-universal.dmg` — drag to Applications, runs on Apple Silicon and Intel |
| **macOS archive** | Terminal users | `augur-<version>-macos-universal.tar.gz` — `augur` / `AugurRS` binaries, docs, example config |
| **Linux installer** | Desktop users | `AugurRS-<version>-linux-x86_64.AppImage` — one executable file, no install step |
| **Linux archive** | Terminal and HPC users | `augur-<version>-linux-x86_64.tar.gz` |
| **Windows installer** | Desktop users | `AugurRS-<version>-windows-x86_64-setup.exe` — Start Menu entry, icon, uninstaller |
| **Windows archive** | Portable use | `augur-<version>-windows-x86_64.zip` — includes a `AugurRS.cmd` launcher |
| **Source** | Developers | `cargo build --workspace` |

All artifacts are built in public by GitHub Actions. Verify any download against the published
digests:

```bash
sha256sum -c SHA256SUMS      # Linux
shasum -a 256 -c SHA256SUMS  # macOS
```

## Installing

**macOS** — open the DMG, drag `AugurRS.app` to Applications. The build is
ad-hoc signed rather than notarized, so Gatekeeper refuses the first launch:

- **macOS 15 and later:** open the app once and dismiss the warning, then choose
  **System Settings ▸ Privacy & Security ▸ Open Anyway**.
- **macOS 13 and 14:** right-click the app and choose **Open**.

This is needed once. If macOS claims the app is damaged, clear the quarantine flag:

```bash
xattr -dr com.apple.quarantine /Applications/AugurRS.app
```

**Linux** — `chmod +x AugurRS-*.AppImage` and run it. No install step, no root, no distro packages.

**Windows** — run the setup. It installs per user into `%LOCALAPPDATA%\Programs\AugurRS`, so no
admin rights are needed, and it appears in Add/Remove Programs like any other application.

## Staying Up To Date

AugurRS updates itself. `Help ▸ Check for updates…` in the GUI, or `augur update` on the command
line; a background check runs at most once a day and can be switched off. Downloads are verified
against `SHA256SUMS` before anything is replaced, and an update is refused while a recording or
analysis run is active. See [In-App Updates](./features/in-app-updates.md).

The `.tar.gz` and portable `.zip` archives cannot self-update — install from the DMG, AppImage, or
setup if you want that.

How a release is built is described in [Release Distribution](./features/release-distribution.md).

## Known Limitations

- Tagged binaries build without the optional `hdf5` feature, so `.h5` / `.hdf5` replay stays
  source-build-only.
- macOS artifacts are ad-hoc signed, not notarized, so Gatekeeper prompts on first launch.
- Linux builds x86_64 only.
- The Windows installer is per-user by design; machine-wide deployment uses the portable zip.
