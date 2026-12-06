# Draft Release Notes: `v0.5.3`

> **Draft only — do not publish until the pre-tag checklist below is completed.**
> This file is excluded from release source archives via `.gitattributes` (`drafts/ export-ignore`).

---

## Copy-paste GitHub Release Body

### Naarchy v0.5.3

This release focuses on install and first-run reliability, read-only diagnostics (including plugin package checks from [#4](https://github.com/michaelmonetized/naarchy/issues/4)), Hyprland 0.53+ compatibility, Preferences and accessibility polish, and a clearer quickstart guide.

**Full Changelog:** https://github.com/michaelmonetized/naarchy/compare/v0.5.2...v0.5.3

### Highlights

- **Clearer quickstart and screenshots:** [README.md](https://github.com/michaelmonetized/naarchy/blob/v0.5.3/README.md) now leads with copy-paste setup for prebuilt Linux binaries (Arch/Omarchy, Fedora, Debian 13+ / Ubuntu 24.10+) and source builds, a reliable start-and-verify flow, keyboard shortcuts, and screenshots of Home, Inbox, Clipboard, Calendar, and Widgets.
- **Hyprland 0.53+ blur and session environment import:** `naarchy install-binds` and [`contrib/hyprland.conf`](https://github.com/michaelmonetized/naarchy/blob/v0.5.3/contrib/hyprland.conf) now share one source of truth, include `HYPRLAND_INSTANCE_SIGNATURE` in `dbus-update-activation-environment`, use Hyprland 0.53+ `layerrule = blur on, ignore_alpha 0.2, match:namespace naarchy` (with a commented `< 0.53` fallback), and route `XF86AudioMute` through `naarchy hud volume auto`.
- **Clean systemd lifecycle:** [`contrib/naarchy.service`](https://github.com/michaelmonetized/naarchy/blob/v0.5.3/contrib/naarchy.service) switches from `Restart=on-abnormal` to `Restart=on-failure` with restart burst limits (`StartLimitIntervalSec=60`, `StartLimitBurst=5`, `RestartSec=2`), and the daemon now propagates non-zero GTK startup exit codes (while shutting down plugins and releasing the IPC socket) so fatal startup races retry cleanly within the burst limit while `naarchy quit` still stops cleanly on exit `0`.
- **`naarchy doctor` plugin diagnostics and setup checks:** Strictly read-only (always exits `0`), now checking Wayland, live Hyprland IPC, session D-Bus, `naarchy` on `PATH`, running daemon, `config.toml` syntax (without printing file contents or private feed URLs), installed plugin packages (resolving the doctor follow-up in [#4](https://github.com/michaelmonetized/naarchy/issues/4)), and optional helper tools.
- **Safer installer and first-run state handling:**
  - `scripts/install.sh` picks `bin/naarchy` reliably inside extracted release tarballs, honors `CARGO_TARGET_DIR`, normalizes trailing slashes on `PREFIX`/`DESTDIR`, applies separate Desktop Entry and systemd `ExecStart=` escaping, installs atomically via `mktemp` + `install -Dm644`, warns when the install directory is not on `PATH`, and prints exact session-import commands.
  - Default `config.toml` generation and `ConfigWatcher` startup now wait until GTK activates and first-run state is recorded, preventing pre-UI failures from consuming first-run eligibility or triggering spurious reloads.
  - Hardened IPC socket parent checks (`0o700` + `O_NOFOLLOW` lock), plugin package directory/manifest checks (`O_NOFOLLOW`, bounded read, private intermediate directories), and environment path validation.
  - **Open config** in Preferences now launches editors directly without a shell, avoids blocking GTK on disk writes, and reports missing-editor errors in the status bar.
  - Omarchy Do Not Disturb writes are now atomic (`0o600`), serialized on a background worker thread, and back up corrupt JSON before rewriting (aborting without overwriting if backup fails).
- **Preferences, CLI, and accessibility polish:**
  - Added a **Plugins** (`features.plugins`) switch in native Preferences alongside `Escape`-to-close, `Tab` traversal out of calendar feeds, GTK4 `LabelledBy`/`DescribedBy` relations, status announcements, focus outlines for switches/spinbuttons/textviews, and full reduced-motion sync with system GTK animation settings.
  - Hardened `naarchy hud` argument parsing (malformed flags/values exit `2`), added `wpctl` fallback for microphone HUD detection, and read `/sys/class/backlight` before spawning `brightnessctl`.

### Upgrade notes

- **Existing systemd and Hyprland users (`scripts/install.sh` or `cargo install`):** Refresh `~/.config/systemd/user/naarchy.service` (re-run `bash scripts/install.sh`, or regenerate from [`contrib/naarchy.service`](https://github.com/michaelmonetized/naarchy/blob/v0.5.3/contrib/naarchy.service) for `cargo install`) to pick up `Restart=on-failure` and restart rate limits; include `HYPRLAND_INSTANCE_SIGNATURE` in your `dbus-update-activation-environment` command and Hyprland `exec-once` line; then run `systemctl --user daemon-reload && systemctl --user restart naarchy.service`. On Hyprland 0.53+, update your blur rule to `layerrule = blur on, ignore_alpha 0.2, match:namespace naarchy` (see `naarchy install-binds`).
- **Plugins on `umask 0002` distributions (Fedora, Ubuntu, etc.):** Plugin manifests and intermediate directories (such as `bin/`) must not be group- or world-writable. If `naarchy doctor` or `naarchy plugin list` flags a package, run `chmod go-w` on the reported path.

### Install from release binaries

Download `naarchy-x86_64-unknown-linux-gnu.tar.gz` (or `aarch64`) and `SHA256SUMS` from this release, ensure GTK 4.14+ and `gtk4-layer-shell` 1.0+ are installed (glibc 2.39+), then run:

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf naarchy-x86_64-unknown-linux-gnu.tar.gz
cd naarchy-x86_64-unknown-linux-gnu
bash scripts/install.sh
```

See [Installation and troubleshooting](https://github.com/michaelmonetized/naarchy/blob/v0.5.3/docs/INSTALL.md) for distribution packages, systemd autostart, and Hyprland bindings.

---

## Pre-tag release checklist (for Michael before tagging `v0.5.3`)

This adoption commit intentionally keeps the repository version at `0.5.2` so `Cargo.toml`, `Cargo.lock`, `docs/PLUGINS.md`, and `contrib/PKGBUILD` remain synchronized until both release binaries are built (packaging/AUR files are untouched here).

1. **Synchronized version bump (one commit on `main`):**
   - Bump `version = "0.5.3"` in `Cargo.toml`.
   - Update `Cargo.lock` (`cargo check --offline` or `cargo update -p naarchy --offline`) and confirm `git diff Cargo.lock` keeps `version = 4` with only the `naarchy` package version bumped.
   - Update `"naarchy":"0.5.3"` in `docs/PLUGINS.md` (hello example).
   - Rename `## Unreleased` to `## 0.5.3` in `CHANGELOG.md`.
   - Update `pkgver=0.5.3` in `contrib/PKGBUILD` (per `docs/RELEASE.md`).
2. **Verify archive hygiene:**
   - Confirm `git archive HEAD | tar -tz | grep '^drafts/'` outputs nothing (enforced by `.gitattributes`).
3. **Local release builds and packaging (per `docs/RELEASE.md`):**
   - Build both `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` release binaries with Rust 1.92+.
   - Run `bash scripts/package-release.sh <arm64-bin> <x86_64-bin> <dist-dir> <full-merge-commit>`.
   - Verify `cd <dist-dir> && sha256sum -c SHA256SUMS` and test installing both extracted tarballs with `DESTDIR`.
4. **Tag and publish:**
   - `git tag -a v0.5.3 -m "naarchy v0.5.3"` and `git push origin v0.5.3`.
   - Create a draft GitHub Release for `v0.5.3`, attach both binary archives, `naarchy-0.5.3-src.tar.gz`, and `SHA256SUMS`, paste the release body above, review, and publish.

## Suggested GitHub repository metadata

- **About description:** `Free, open-source Linux dynamic island / notch for Hyprland, Omarchy, and Wayland — file shelf (Inbox), clipboard history, focus timer, media, calendar, notifications, HUDs, and plugins.`
- **Topics:** `hyprland`, `wayland`, `omarchy`, `dynamic-island`, `notch`, `gtk4`, `rust`, `clipboard-manager`

## Verification and untested coverage (for release review)

- **Verified locally** on x86-64 Arch Linux (`rustc 1.100.0`, `cargo 1.100.0`):
  - `cargo fmt --check`
  - `cargo clippy --locked --offline --all-targets -- -D warnings`
  - `cargo test --locked --offline --bins`
  - `cargo build --locked --offline --bins` and `cargo build --release --locked --offline --bins`
  - `scripts/smoke.sh` against both debug and release binaries (including `install.sh` staged source + tarball layout checks, Desktop Entry + systemd escaping, `doctor` valid/invalid plugin checks, `WAYLAND_DISPLAY=""`, HUD validation, and `t3-live` Python tests)
  - `gitleaks git` secret scan
- **Not tested in this pass (verify before publishing `v0.5.3`):**
  - `scripts/check-seasonal.sh` (requires `sway`, `grim`, and `wtype`; `sway` and `wtype` are not installed on this machine)
  - Physical Hyprland desktop rendering, fractional display scaling, multi-monitor hot-plug, and live Hyprland 0.53+ blur rules
  - Live GTK4 GUI interaction for Preferences (`Escape`, `Tab`, `Open config`, `Plugins` switch), island notification peek/focus/DND toggles, and AT-SPI screen-reader announcements
  - Live `systemd --user` restart / `StartLimitBurst` behavior and clean `naarchy quit`
  - ARM64 (`aarch64-unknown-linux-gnu`) cross-build and `scripts/package-release.sh` glibc 2.39 ceiling verification
