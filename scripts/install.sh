#!/usr/bin/env bash
# Install a built binary, launcher, icon, and user unit. Never starts a service.
set -euo pipefail

source_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -f "$source_root/Cargo.toml" ]]; then
  cargo_target="${CARGO_TARGET_DIR:-$source_root/target}"
  default_binary="$cargo_target/release/naarchy"
  [[ -f "$default_binary" && -x "$default_binary" ]] || default_binary="$source_root/bin/naarchy"
else
  default_binary="$source_root/bin/naarchy"
fi

if [[ "$#" -gt 1 ]]; then
  printf 'Usage: %s [path/to/naarchy]\n' "$0" >&2
  exit 2
fi
source_binary="${1:-$default_binary}"
if [[ ! -f "$source_binary" || ! -x "$source_binary" ]]; then
  printf 'Naarchy binary not found or not executable: %s\n' "$source_binary" >&2
  if [[ -f "$source_root/Cargo.toml" ]]; then
    printf 'Build first with: cargo build --release --locked\n' >&2
  fi
  exit 2
fi

install_prefix="${PREFIX:-$HOME/.local}"
install_config="${XDG_CONFIG_HOME:-$HOME/.config}"
install_stage="${DESTDIR:-}"
staged=0
[[ -n "$install_stage" ]] && staged=1

for path in "$install_prefix" "$install_config"; do
  if [[ "$path" != /* || "$path" == *$'\n'* || "$path" == *$'\r'* ]]; then
    printf 'Installation paths must be absolute and contain no line breaks.\n' >&2
    exit 2
  fi
done
if [[ "$staged" -eq 1 && ( "$install_stage" != /* || "$install_stage" == *$'\n'* || "$install_stage" == *$'\r'* ) ]]; then
  printf 'DESTDIR must be empty or an absolute path with no line breaks.\n' >&2
  exit 2
fi

# Strip trailing slashes so PREFIX=/ or PREFIX=/usr/ never produces //bin/naarchy.
while [[ "$install_prefix" == */ ]]; do
  install_prefix="${install_prefix%/}"
done
while [[ "$install_config" == */ ]]; do
  install_config="${install_config%/}"
done
while [[ "$install_stage" == */ ]]; do
  install_stage="${install_stage%/}"
done

install_bin_dir="$install_prefix/bin"
install_bin="$install_bin_dir/naarchy"
install -Dm755 "$source_binary" "$install_stage$install_bin"
install -Dm644 "$source_root/contrib/app.naarchy.Naarchy.svg" \
  "$install_stage$install_prefix/share/icons/hicolor/scalable/apps/app.naarchy.Naarchy.svg"

# Desktop Entry values go through GKeyFile string unescaping before Exec="..." unescaping:
# 1) Exec argument quoting (\, ", `, $, and % field codes), then
# 2) GKeyFile string layer (double every backslash so GKeyFile never rejects \$, \", \`).
desktop_bin="${install_bin//\\/\\\\}"
desktop_bin="${desktop_bin//\"/\\\"}"
desktop_bin="${desktop_bin//\`/\\\`}"
desktop_bin="${desktop_bin//\$/\\\$}"
desktop_bin="${desktop_bin//%/%%}"
desktop_bin="${desktop_bin//\\/\\\\}"
tryexec_bin="${install_bin//\\/\\\\}"

# Systemd ExecStart="..." escaping (\, ", % specifiers, and $ environment variables).
systemd_bin="${install_bin//\\/\\\\}"
systemd_bin="${systemd_bin//\"/\\\"}"
systemd_bin="${systemd_bin//%/%%}"
systemd_bin="${systemd_bin//\$/\$\$}"

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

while IFS= read -r line || [[ -n "$line" ]]; do
  case "$line" in
    Exec=*) printf 'Exec="%s" run\n' "$desktop_bin" ;;
    TryExec=*) printf 'TryExec=%s\n' "$tryexec_bin" ;;
    *) printf '%s\n' "$line" ;;
  esac
done < "$source_root/contrib/naarchy.desktop" > "$tmp_dir/naarchy.desktop"
install -Dm644 "$tmp_dir/naarchy.desktop" \
  "$install_stage$install_prefix/share/applications/naarchy.desktop"

while IFS= read -r line || [[ -n "$line" ]]; do
  case "$line" in
    ExecStart=*) printf 'ExecStart="%s" run\n' "$systemd_bin" ;;
    *) printf '%s\n' "$line" ;;
  esac
done < "$source_root/contrib/naarchy.service" > "$tmp_dir/naarchy.service"
install -Dm644 "$tmp_dir/naarchy.service" \
  "$install_stage$install_config/systemd/user/naarchy.service"

if [[ "$staged" -eq 0 ]]; then
  command -v update-desktop-database >/dev/null && update-desktop-database "$install_prefix/share/applications" || true
  command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -f -t "$install_prefix/share/icons/hicolor" >/dev/null 2>&1 || true
fi
printf 'Installed Naarchy to %s\n' "$install_stage$install_bin"
if [[ "$staged" -eq 0 && ":${PATH:-}:" != *":$install_bin_dir:"* ]]; then
  printf 'Note: %s is not on your PATH. Add it to your shell profile so `naarchy` commands work.\n' "$install_bin_dir"
fi
printf 'Start now (foreground): %s run\n' "$install_bin"
printf 'Or start as a user service:\n'
printf '  dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE\n'
printf '  systemctl --user daemon-reload && systemctl --user enable --now naarchy.service\n'
