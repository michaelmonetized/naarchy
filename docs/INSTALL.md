# Install Naarchy

## Requirements

Naarchy targets Linux with a Wayland compositor supporting the layer-shell
protocol. Hyprland is the primary desktop integration; hover and fullscreen
courtesy use its IPC. It is not a macOS application and does not run on X11.

Build requirements: Rust 1.92+, a C toolchain, `pkg-config`, GTK 4.14+, and
`gtk4-layer-shell` 1.0+. A session D-Bus is needed for media and desktop services.

On Arch Linux / Omarchy:

```bash
sudo pacman -S --needed base-devel gtk4 gtk4-layer-shell rust
git clone https://github.com/michaelmonetized/naarchy.git
cd naarchy
cargo build --release --locked
bash scripts/install.sh
```

On Fedora or Debian 13+ / Ubuntu 24.10+, install the matching development packages before building:

- **Fedora:** `sudo dnf install gcc pkgconf-pkg-config gtk4-devel gtk4-layer-shell-devel rust cargo`
- **Debian 13+ / Ubuntu 24.10+:** `sudo apt install build-essential pkg-config libgtk-4-dev libgtk4-layer-shell-dev` (plus Rust 1.92+ via `rustup`; Ubuntu 24.04 LTS and older Debian releases require building `gtk4-layer-shell` from source; GTK 4.14+ and `gtk4-layer-shell` 1.0+ are required)

`scripts/install.sh` installs `~/.local/bin/naarchy`, the desktop launcher, icon, and `~/.config/systemd/user/naarchy.service` (without starting it). Alternatively, `cargo install --path . --locked` installs only `~/.cargo/bin/naarchy`. Make sure the install directory is on your session's `PATH`, then verify with `naarchy --version` and `naarchy doctor`.

Optional packages:

| Package / command | Purpose |
|---|---|
| `pamixer` or `wpctl` | Detect the current volume for a HUD |
| `brightnessctl` | Detect brightness for a HUD |
| `pipewire-audio` (`pw-play`) | Timer alarm audio; other installed players may be used as fallbacks |
| `ttf-jetbrains-mono-nerd` | Default interface icons |
| `xdg-utils` (`xdg-open`) | Open files, meeting links, and directions |
| Spotify / cliamp | Optional media launchers; other MPRIS players also work |

## Start with your session

Choose one autostart method. The systemd unit is recommended for prebuilt binary and source installs.

For `scripts/install.sh` installs, `~/.config/systemd/user/naarchy.service` already points at the installed binary. For `cargo install`, generate a unit with the correct executable path:

```bash
mkdir -p ~/.config/systemd/user
sed 's|ExecStart=/usr/bin/naarchy run|ExecStart=%h/.cargo/bin/naarchy run|' \
  contrib/naarchy.service > ~/.config/systemd/user/naarchy.service
```

Then import your Wayland and Hyprland session variables and start the user service:

```bash
dbus-update-activation-environment --systemd \
  WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE
systemctl --user daemon-reload
systemctl --user enable --now naarchy.service
```

For a package installing `/usr/bin/naarchy` and the unit, run only
`systemctl --user enable --now naarchy.service` after importing the compositor
environment. Ensure your desktop starts `graphical-session.target`.

Add this line to Hyprland `< 0.57` (`.conf`) so future logins import the same environment:

```ini
exec-once = dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE
```

On **Hyprland 0.57+ (Lua config)**, use the `hl.on("hyprland.start", ...)` block in [contrib/hyprland.lua](../contrib/hyprland.lua) instead (Omarchy 3.x `autostart.lua` already runs `dbus-update-activation-environment --systemd --all`).

Alternatively, copy `contrib/naarchy.desktop` to `~/.config/autostart/` on a
session that supports XDG autostart. Its `Exec=naarchy run` needs the executable
on the session `PATH`. Do not enable both methods or add a second `exec-once`.

## Keyboard shortcuts and blur

For Hyprland `< 0.57` (`.conf` / hyprlang), `naarchy install-binds` prints a suggested Hyprland configuration. For **Hyprland 0.57+ (Lua config / Omarchy 3.x)**, use [contrib/hyprland.lua](../contrib/hyprland.lua) (`hl.bind(...)` and `hl.layer_rule({ name = "naarchy-blur", match = { namespace = "^naarchy$" }, blur = true, ignore_alpha = 0.2 })`), because Hyprland 0.57 removed the `.conf` parser. Review the snippet, resolve any conflicts with your current shortcuts (on Omarchy 3.x, `Super+Shift+N`, `Super+V`, `Super+comma` variants, and media keys have defaults), and copy the desired lines into a configuration file that Hyprland already sources. Reload Hyprland with `hyprctl reload`.

The supplied shortcuts include `Super+N`, `Super+Shift+N`, and `Super+V`.
Blur rules in the generated snippet target the `naarchy` layer namespace.
Hyprland syntax varies by installed version; check reload errors if a rule is
rejected. The application remains usable without compositor blur.

## Physical notch and scaling

The default island width is 370 logical pixels. Use [appearance
settings](CONFIG.md#schema-defaults) to match your display and compositor scale. For a physical
notch, adjust these values to fit your own hardware:

```toml
[appearance]
notch_mode = true
pill_width_notch = 190
margin_top = 0
```

## Release artifacts and Arch packaging

Tagged releases produce a source archive and native Linux packages for x86-64
and ARM64, including the binary, desktop launcher, icon, and user service.
[Download the latest release](https://github.com/michaelmonetized/naarchy/releases/latest)
and choose `naarchy-x86_64-unknown-linux-gnu.tar.gz` or
`naarchy-aarch64-unknown-linux-gnu.tar.gz` to match your machine.
Binaries require glibc 2.39+ and dynamically link GTK 4.14+ and gtk4-layer-shell
1.0+, so runtime dependencies must be installed:

- **Arch Linux / Omarchy:** `sudo pacman -S --needed gtk4 gtk4-layer-shell`
- **Fedora:** `sudo dnf install gtk4 gtk4-layer-shell`
- **Debian 13+ / Ubuntu 24.10+:** `sudo apt install libgtk-4-1 libgtk4-layer-shell0` (Ubuntu 24.04 LTS and older Debian releases require building `gtk4-layer-shell` from source)

Verify the accompanying SHA-256 checksums before installation:

```bash
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf naarchy-x86_64-unknown-linux-gnu.tar.gz
cd naarchy-x86_64-unknown-linux-gnu
bash scripts/install.sh
```

`scripts/install.sh` installs into `~/.local/bin`, your application menu, and the user systemd
unit directory. It does not start the service. Add `~/.local/bin` to your `PATH`,
then use the autostart steps above (the unit already contains the correct path).

The same installer works from a source checkout after
`cargo build --release --locked`. `PREFIX` changes the install prefix; `DESTDIR`
stages files for packaging without updating your desktop.

`contrib/PKGBUILD` builds from the corresponding Git tag using makepkg's VCS
source support. An unreleased checkout can be installed with the source command
above. Do not assume an AUR package or a release tag exists.

## Update or remove

For a prebuilt binary install, download the new release archive and `SHA256SUMS`, verify the checksum, unpack, re-run `bash scripts/install.sh`, and reload/restart with `systemctl --user daemon-reload && systemctl --user restart naarchy.service`. For a source checkout, update and rebuild (`cargo build --release --locked && bash scripts/install.sh`, or `cargo install --path . --locked`), then run `systemctl --user daemon-reload && systemctl --user restart naarchy.service`. Keep your configuration and data unless you intentionally want to remove them.

If you are upgrading an existing installation (`scripts/install.sh` or `cargo install`):
- Refresh `~/.config/systemd/user/naarchy.service` (re-run `bash scripts/install.sh`, or regenerate from `contrib/naarchy.service` for `cargo install`) to pick up `Restart=on-failure` and restart rate limits.
- Add `HYPRLAND_INSTANCE_SIGNATURE` to your `dbus-update-activation-environment` command and Hyprland startup hook (`exec-once` in `.conf`, or `hl.on("hyprland.start", ...)` in `hyprland.lua` on Hyprland 0.57+; Omarchy 3.x already imports `--all`), then run `systemctl --user daemon-reload && systemctl --user restart naarchy.service`.
- On Hyprland 0.57+ (Lua config / Omarchy 3.x), use [contrib/hyprland.lua](../contrib/hyprland.lua) (`hl.layer_rule({ name = "naarchy-blur", match = { namespace = "^naarchy$" }, blur = true, ignore_alpha = 0.2 })`). On Hyprland 0.53–0.56 (`.conf`), check `naarchy install-binds` for `layerrule = blur on, ignore_alpha 0.2, match:namespace naarchy`.

To stop and uninstall a `cargo install` installation:

```bash
systemctl --user disable --now naarchy.service
cargo uninstall naarchy
```

For an installation made with `scripts/install.sh`, stop the service, then remove
`~/.local/bin/naarchy`, `~/.local/share/applications/naarchy.desktop`,
`~/.local/share/icons/hicolor/scalable/apps/app.naarchy.Naarchy.svg`, and
`~/.config/systemd/user/naarchy.service` instead of running `cargo uninstall`.
Adjust these paths if you set a different `PREFIX` or `XDG_CONFIG_HOME`.

Remove the user unit or desktop autostart entry you installed, then reload
systemd with `systemctl --user daemon-reload`. The [configuration guide](CONFIG.md#files-naarchy-owns)
lists data locations if you separately choose to erase your history.

## Troubleshooting

Start with `naarchy doctor`. It checks your Wayland session, Hyprland IPC, D-Bus,
`PATH`, daemon socket, configuration syntax, installed plugin packages, and
optional helper tools without writing files or printing feed URLs or clipboard
content. For a systemd installation, inspect
`journalctl --user -u naarchy.service -b`.

| Symptom | What to check |
|---|---|
| `status=203/EXEC` | Source installs need `%h/.cargo/bin/naarchy run` (or `~/.local/bin/naarchy run`) in the user unit |
| Missing `WAYLAND_DISPLAY` | Import the compositor environment (`WAYLAND_DISPLAY`, `HYPRLAND_INSTANCE_SIGNATURE`) and start from your graphical session |
| Already running | A daemon already owns the socket; the second launch exits successfully |
| No hover | Enable `hover_open`, import `HYPRLAND_INSTANCE_SIGNATURE`, and run on Hyprland — or click / use `naarchy toggle` |
| Missing glyphs | Install the Nerd Font or configure `appearance.icon_font` |
| No clipboard capture | Enable the clipboard feature and use a compatible Wayland clipboard protocol |
| No calendar entries | Verify the ICS URL, restart after changing feeds, and check logs |
| Plugin skipped or invalid | Run `naarchy doctor` and `naarchy plugin list`; on distros with `umask 0002`, tighten permissions with `chmod go-w` |
| Another notification daemon stops working | Leave `features.notifications = false` to retain mako or dunst |
| Flat background | Check Hyprland blur rules ([contrib/hyprland.lua](../contrib/hyprland.lua) `hl.layer_rule(...)` on Hyprland 0.57+ Lua configs; `layerrule = blur on, ignore_alpha 0.2, match:namespace naarchy` on Hyprland 0.53–0.56 via `naarchy install-binds`) |

When reporting an issue, include `naarchy --version`, your compositor version,
display scale, and relevant logs with personal content and private feed URLs removed.
