# Naarchy

A free, open-source Linux dynamic island and notch for Hyprland (including Hyprland 0.57+ Lua configs), Omarchy 3.x, and Wayland — bringing a file shelf (Inbox), clipboard history, focus timer, media controls, calendar, island notifications, HUDs, and live-activity plugins to the top of your screen.

Built with Rust and GTK4 (MIT). Requires Linux on a Wayland compositor supporting `wlr-layer-shell` (Hyprland and Omarchy add hover-open, fullscreen hiding, and compositor blur; clicking the island and CLI verbs work on other layer-shell compositors). A physical display notch is optional.

![Naarchy Linux dynamic island Home view on Hyprland with focus timer presets, media launcher shortcuts, and bottom navigation tabs](docs/screenshots/v0.4/home.png)

*Captured on Hyprland with demonstration content.*

## Quickstart

### Option A: Prebuilt Linux binaries

Download the latest archive (`x86_64` or `aarch64`, glibc 2.39+) and `SHA256SUMS` from [GitHub Releases](https://github.com/michaelmonetized/naarchy/releases/latest).

Install the GTK 4.14+ and `gtk4-layer-shell` 1.0+ runtime libraries for your distribution:

- **Arch Linux / Omarchy:** `sudo pacman -S --needed gtk4 gtk4-layer-shell`
- **Fedora:** `sudo dnf install gtk4 gtk4-layer-shell`
- **Debian 13+ / Ubuntu 24.10+:** `sudo apt install libgtk-4-1 libgtk4-layer-shell0` (Ubuntu 24.04 LTS and older Debian releases require building `gtk4-layer-shell` from source; GTK 4.14+ and `gtk4-layer-shell` 1.0+ are required)

Verify the checksum, unpack, and run the installer (swap `x86_64` for `aarch64` on ARM64):

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf naarchy-x86_64-unknown-linux-gnu.tar.gz
cd naarchy-x86_64-unknown-linux-gnu
bash scripts/install.sh
```

`scripts/install.sh` installs `~/.local/bin/naarchy`, the desktop launcher, icon, and `~/.config/systemd/user/naarchy.service` without starting the service. Make sure `~/.local/bin` is on your `PATH`.

### Option B: Build from source

Building requires Rust **1.92 or newer**, a C toolchain, `pkg-config`, GTK 4.14+, and `gtk4-layer-shell` 1.0+. On Arch Linux or Omarchy:

```bash
sudo pacman -S --needed base-devel gtk4 gtk4-layer-shell rust
git clone https://github.com/michaelmonetized/naarchy.git
cd naarchy
cargo build --release --locked
bash scripts/install.sh
```

See [Installation and troubleshooting](docs/INSTALL.md) for Fedora/Debian build packages, `cargo install`, optional tools (`pamixer`/`wpctl`, `brightnessctl`, Nerd Fonts), updates, and removal.

### Start and verify

Import your Wayland and Hyprland session variables into `systemd --user` and start the service:

```bash
dbus-update-activation-environment --systemd \
  WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE
systemctl --user daemon-reload
systemctl --user enable --now naarchy.service
```

Once the island appears at the top of your screen, verify and try it from the same terminal:

```bash
naarchy doctor
naarchy timer 10s
naarchy tab clipboard
```

Prefer a quick foreground test first? Run `naarchy run` in one terminal, test `naarchy doctor` and `naarchy timer 10s` from a second terminal, and stop it with `naarchy quit` before enabling `naarchy.service`.

### Keyboard shortcuts

Print the suggested Hyprland shortcuts, blur rules, and session-environment hook:

```bash
# Hyprland 0.57+ (Lua config / Omarchy 3.x):
naarchy install-binds --lua

# Hyprland < 0.57 (.conf / hyprlang, default):
naarchy install-binds
```

*(On published `v0.5.3` binaries before `v0.5.4`, use [contrib/hyprland.lua](contrib/hyprland.lua) directly for Hyprland 0.57+ Lua configs.)*

Copy the lines you want into your Hyprland config (`Super+N` toggle, `Super+Shift+N` Inbox, `Super+V` Clipboard, plus HUD and optional notification bindings — resolving any existing shortcuts on Omarchy 3.x with `o.rebind(...)`) and run `hyprctl reload && hyprctl configerrors`.

Inside the open panel, use `Escape` to close, `Ctrl+1`–`Ctrl+6` to switch tabs, `Ctrl+F` to jump to Clipboard search, and `Tab` to move across controls.

## Features

- **Inbox.** Drag and drop files, images, links, and text into a temporary shelf. Open, reveal, copy paths, pin favorites, and drag files back into other apps. Removing items or clearing Inbox never deletes original files.
- **Clipboard.** Search local text and image history, recopy with one click, pin items you reuse, and clear unpinned entries. History persists across restarts.
- **Focus timer.** Start a countdown from Home or with `naarchy timer 25m`. Tracks progress on the collapsed island and finishes with a repeating chime and fullscreen visual bell.
- **Music.** Displays active MPRIS track art and transport controls; offers Spotify and cliamp launchers when idle.
- **Calendar.** Browse the month grid immediately and add iCalendar (ICS) feeds for your agenda, meeting links, directions, and opt-in travel estimates.
- **Island notifications.** Optionally own `org.freedesktop.Notifications` (`features.notifications = true`) to show a bell counter, one brief peek card under the notch, and shared Omarchy 3.x Do Not Disturb state (`quiet.json` with legacy fallback). See [Notifications](docs/CONFIG.md#notifications).
- **Live-activity & Home-widget plugins.** Extend the island with any-language stdio plugin packages (`api = 1` & `api = 2` click actions, `slot = "home-widget"` native GTK4 Home key/value cards, clickable `+N` multi-activity drawer view, opt-in fail-closed `bubblewrap` sandboxing via `sandbox = "strict"` and `plugins.require_sandbox`, local and commit-pinned `https://` Git-URL installs via `naarchy plugin install <url> --rev <sha> [--sha256 <hex>]`, `naarchy plugin reload`, live hot reload), including the bundled `api = 2` `t3-live` plugin for active T3 Code runs. See [Plugins](docs/PLUGINS.md) and [Plugin system design](docs/PLUGIN-SYSTEM-DESIGN.md).
- **HUDs and theming.** Trigger volume, brightness, microphone, battery, or custom HUDs from your desktop bindings (`naarchy hud`). Automatically follows your active Omarchy 3.x theme (`colors.toml`, dark and light) and supports physical-notch sizing.

## Screenshots

### Inbox

Park files, images, links, and snippets while moving between windows, then drag them straight back out.

![Naarchy Inbox file shelf showing parked files and an image thumbnail](docs/screenshots/v0.4/inbox.png)

### Clipboard history

Filter copied text and images with `Ctrl+F`, pin frequent snippets, and clear unpinned history in one click.

![Naarchy Wayland clipboard history view with search bar and copied text entries](docs/screenshots/v0.4/clipboard.png)

### Calendar

Inspect the month grid out of the box; agenda rows populate once you add one or more ICS feed URLs in Preferences or `config.toml`.

![Naarchy Calendar view displaying a monthly calendar grid beside the empty Today agenda panel](docs/screenshots/v0.4/calendar.png)

### Widgets

Choose which widgets appear on Home (Timer, Media, Clock); your layout is saved independently of feature flags.

![Naarchy Widgets view showing Media, Timer, and Clock toggles for the Home panel](docs/screenshots/v0.4/widgets.png)

## Preferences and privacy

Click the settings gear in the panel to open native Preferences (`Escape` closes it; **Open config** launches `~/.config/naarchy/config.toml` in your editor). Appearance changes, Inbox, Timer, and Plugins apply live; changes to connected services (Media, Clipboard, Calendar, Notifications) or calendar feeds take effect after restarting Naarchy.

**Motion and accessibility.** Enabling **Reduce motion** in Preferences (or turning off GTK desktop animations) removes spring and CSS transitions, replaces the timer's flashing visual bell with a steady high-contrast screen, and skips seasonal animations. All interactive controls support keyboard navigation and visible focus rings.

**Seasonal details.** Optional local October 10 first-run welcome and October 31 island silhouettes respect Reduce motion and can be turned off in Preferences; see [seasonal details](docs/CONFIG.md#seasonal-details).

**Privacy and trust.** Clipboard and Inbox data stay on your machine under owner-only permissions (`0600`/`0700`). Clipboard history is **not encrypted** — anything you copy is recorded while capture is enabled; disable Clipboard in Preferences to stop capture. Naarchy has **no telemetry**. Network requests occur only for your configured ICS calendar feeds, MPRIS artwork URLs, optional travel estimates (IPinfo/ipapi.co for approximate location, OpenStreetMap Nominatim for geocoding, and OSRM for routing), and explicit user-initiated remote plugin installs (`naarchy plugin install https://... --rev <sha> [--sha256 <hex>]`, hardened with `https://`-only bare fetches and pre-unpack SHA-256 verification). Installed plugins execute directly without a shell and must be owned by you and not group- or world-writable; packages opting into `sandbox = "strict"` (or all plugins when `plugins.require_sandbox = true`) run fail-closed inside `bubblewrap` (`bwrap`), while unsandboxed `sandbox = "none"` plugins run as your user — see [Plugin trust and safety](docs/PLUGINS.md#trust-and-safety).

## Documentation

- [Installation and troubleshooting](docs/INSTALL.md) — distro dependencies, autostart, notch sizing, updates, uninstall, and [Troubleshooting](docs/INSTALL.md#troubleshooting)
- [Configuration](docs/CONFIG.md) — `config.toml` schema, notifications setup, file locations, and seasonal details
- [CLI reference](docs/CLI.md) — every daemon and client verb, tab aliases, HUD syntax, and exit codes
- [Plugins](docs/PLUGINS.md) — plugin package layout, JSON-lines API 1 & API 2 click actions, `slot = "home-widget"`, `+N` multi-activity drawer, fail-closed `bubblewrap` sandboxing, Preferences status UI, hot reload, trust model, and `t3-live`
- [Plugin system design](docs/PLUGIN-SYSTEM-DESIGN.md) — architecture, sandbox & lifecycle invariants, accessibility, Home widget / multi-activity drawer design, pinned Git-URL RCE hardening, and planned Landlock / D-Bus roadmap
- [Theming](docs/THEMING.md) — Omarchy 3.x palette sync (dark & light), manual hex overrides, and Hyprland 0.57+ Lua / `.conf` blur rules
- [Product scope](docs/COMPARISON.md) — implemented capabilities and explicit boundaries
- [Roadmap](ROADMAP.md) — current and planned work
- [Validation](docs/VALIDATION.md) — local testing and headless verification
- [Changelog](CHANGELOG.md) — release history
- [Contributing](CONTRIBUTING.md) — local check commands and pull request expectations
- [GitHub Releases](https://github.com/michaelmonetized/naarchy/releases/latest) — prebuilt Linux tarballs and `SHA256SUMS`
