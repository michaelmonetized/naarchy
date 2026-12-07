#!/usr/bin/env bash
set -euo pipefail

BIN="${BIN:-${CARGO_TARGET_DIR:-./target}/debug/naarchy}"
if [[ ! -x "$BIN" ]]; then
  cargo build --locked --bins
  BIN="${CARGO_TARGET_DIR:-./target}/debug/naarchy"
fi

# Isolate from a live user daemon so `toggle` is a negative test.
SMOKE_RT="$(mktemp -d /tmp/naarchy-smoke-rt.XXXXXX)"
trap 'rm -rf "$SMOKE_RT"' EXIT
export XDG_RUNTIME_DIR="$SMOKE_RT"
export XDG_CONFIG_HOME="$SMOKE_RT/config"
export XDG_DATA_HOME="$SMOKE_RT/data"
export XDG_CACHE_HOME="$SMOKE_RT/cache"
export XDG_STATE_HOME="$SMOKE_RT/state"

"$BIN" --version | grep -E '^naarchy [0-9]+\.[0-9]+\.[0-9]+'
"$BIN" doctor >/dev/null
[[ "$("$BIN" shelf list)" == '[]' ]]

# Empty WAYLAND_DISPLAY exits cleanly with recovery hint.
set +e
wayland_out="$(WAYLAND_DISPLAY="" "$BIN" run 2>&1)"
ec=$?
set -e
[[ "$ec" -eq 1 ]]
echo "$wayland_out" | grep -Fq 'WAYLAND_DISPLAY is not set'

for duration in 0 999999999999999999999999h invalid; do
  set +e
  "$BIN" timer "$duration" >/dev/null 2>&1
  ec=$?
  set -e
  [[ "$ec" -eq 2 ]]
done

# Malformed HUD arguments fail with exit 2.
for bad_hud in --help --5 +-5 - +; do
  set +e
  "$BIN" hud "$bad_hud" >/dev/null 2>&1
  ec=$?
  set -e
  [[ "$ec" -eq 2 ]]
done

# help lists the real tabs (grep the tab *usage line* so a later "media widget"
# one-liner cannot false-positive)
tab_line="$("$BIN" --help | grep -E '^  naarchy tab ')"
echo "$tab_line" | grep -F 'home|inbox|clipboard|widgets|calendar'
if echo "$tab_line" | grep -Eq 'media|settings'; then
  echo "help tab line still advertises media/settings" >&2
  exit 1
fi

# naarchy tab (no name) already exits 2
set +e
"$BIN" tab >/dev/null 2>&1
ec=$?
set -e
[[ "$ec" -eq 2 ]]

# naarchy toggle with no socket already exits 1 and prints the hint
set +e
out="$("$BIN" toggle 2>&1)"
ec=$?
set -e
[[ "$ec" -eq 1 ]]
echo "$out" | grep -q 'daemon not running'

# unknown tab → exit 2
set +e
"$BIN" tab nosuch >/dev/null 2>&1
ec=$?
set -e
[[ "$ec" -eq 2 ]]

set +e
"$BIN" tab media >/dev/null 2>&1
ec=$?
set -e
[[ "$ec" -eq 2 ]]

binds="$("$BIN" install-binds)"
echo "$binds" | grep -F 'naarchy tab inbox'
if echo "$binds" | grep -Fq 'tab shelf'; then
  echo "install-binds still prints tab shelf" >&2
  exit 1
fi
echo "$binds" | grep -F 'match:namespace naarchy'
echo "$binds" | grep -F 'HYPRLAND_INSTANCE_SIGNATURE'
echo "$binds" | grep -F 'dbus-update-activation-environment'

# Hyprland 0.57+ Lua template & release-packaging manifest parity.
[[ -f contrib/hyprland.lua ]]
grep -Fq 'naarchy tab inbox' contrib/hyprland.lua
if grep -Fq 'tab shelf' contrib/hyprland.lua; then
  echo "contrib/hyprland.lua still contains tab shelf" >&2
  exit 1
fi
grep -Fq 'hl.layer_rule' contrib/hyprland.lua
grep -Fq 'namespace = "^naarchy$"' contrib/hyprland.lua
grep -Fq 'HYPRLAND_INSTANCE_SIGNATURE' contrib/hyprland.lua
grep -Fq 'dbus-update-activation-environment' contrib/hyprland.lua
grep -Fq 'naarchy hud volume auto' contrib/hyprland.lua
if command -v luac >/dev/null; then
  luac -p contrib/hyprland.lua
fi
for pkg_file in \
  contrib/naarchy.desktop \
  contrib/naarchy.service \
  contrib/app.naarchy.Naarchy.svg \
  contrib/hyprland.conf \
  contrib/hyprland.lua \
  README.md \
  CHANGELOG.md \
  CONTRIBUTING.md \
  ROADMAP.md \
  LICENSE; do
  [[ -f "$pkg_file" ]]
done

# Exercise installation in a temporary staging tree, never the real desktop.
DESTDIR="$SMOKE_RT/install" PREFIX=/usr/ XDG_CONFIG_HOME=/home/test/.config \
  bash scripts/install.sh "$BIN" >/dev/null
[[ -x "$SMOKE_RT/install/usr/bin/naarchy" ]]
[[ -f "$SMOKE_RT/install/usr/share/icons/hicolor/scalable/apps/app.naarchy.Naarchy.svg" ]]
grep -Fq 'ExecStart="/usr/bin/naarchy" run' "$SMOKE_RT/install/home/test/.config/systemd/user/naarchy.service"
grep -Fq 'Restart=on-failure' "$SMOKE_RT/install/home/test/.config/systemd/user/naarchy.service"
grep -Fq 'StartLimitBurst=5' "$SMOKE_RT/install/home/test/.config/systemd/user/naarchy.service"
rm -rf "$SMOKE_RT/install"

# Exercise release-tarball layout (no Cargo.toml, prebuilt binary at bin/naarchy)
# and Desktop Entry / systemd escaping for special characters in PREFIX.
TARBALL_DIR="$SMOKE_RT/tarball"
mkdir -p "$TARBALL_DIR/bin" "$TARBALL_DIR/scripts" "$TARBALL_DIR/contrib"
printf '#!/bin/sh\nexit 0\n' > "$TARBALL_DIR/bin/naarchy"
chmod 755 "$TARBALL_DIR/bin/naarchy"
cp scripts/install.sh "$TARBALL_DIR/scripts/install.sh"
cp contrib/app.naarchy.Naarchy.svg contrib/naarchy.desktop contrib/naarchy.service "$TARBALL_DIR/contrib/"
DESTDIR="$SMOKE_RT/tarball-stage" PREFIX='/opt/naarchy$1%2`x/' XDG_CONFIG_HOME=/home/test/.config \
  bash "$TARBALL_DIR/scripts/install.sh" >/dev/null
[[ -x "$SMOKE_RT/tarball-stage/opt/naarchy\$1%2\`x/bin/naarchy" ]]
cmp -s "$TARBALL_DIR/bin/naarchy" "$SMOKE_RT/tarball-stage/opt/naarchy\$1%2\`x/bin/naarchy"
grep -Fq 'Exec="/opt/naarchy\\$1%%2\\`x/bin/naarchy" run' \
  "$SMOKE_RT/tarball-stage/opt/naarchy\$1%2\`x/share/applications/naarchy.desktop"
grep -Fq 'ExecStart="/opt/naarchy$$1%%2`x/bin/naarchy" run' \
  "$SMOKE_RT/tarball-stage/home/test/.config/systemd/user/naarchy.service"
rm -rf "$SMOKE_RT/tarball" "$SMOKE_RT/tarball-stage"

# Plugin packages: install, list, doctor checks, disable, remove in the isolated config.
"$BIN" plugin list | grep -F 'No plugins'
"$BIN" plugin install contrib/plugins/t3-live >/dev/null
"$BIN" plugin list | grep -E '^t3-live +0\.1\.0 +enabled +live-activity'
doctor_out="$("$BIN" doctor)"
echo "$doctor_out" | grep -E '^OK[[:space:]]+Plugins - 1 enabled'

# Group-writable plugin manifest warns in doctor with remediation and still exits 0.
BAD_PLUGIN="$XDG_CONFIG_HOME/naarchy/plugins/bad-perm"
mkdir -p "$BAD_PLUGIN/bin"
chmod 700 "$BAD_PLUGIN" "$BAD_PLUGIN/bin"
cat > "$BAD_PLUGIN/plugin.toml" <<'EOF'
name = "bad-perm"
version = "0.1.0"
description = "Bad permission fixture"
api = 1
slot = "live-activity"
exec = "bin/run"
EOF
printf '#!/bin/sh\nexit 0\n' > "$BAD_PLUGIN/bin/run"
chmod 700 "$BAD_PLUGIN/bin/run"
chmod 664 "$BAD_PLUGIN/plugin.toml"
doctor_warn="$("$BIN" doctor)"
echo "$doctor_warn" | grep -E '^WARN[[:space:]]+Plugins - 1 enabled, 0 disabled, 1 invalid'
echo "$doctor_warn" | grep -Fq 'chmod go-w'
rm -rf "$BAD_PLUGIN"

"$BIN" plugin disable t3-live >/dev/null
"$BIN" plugin list | grep -E '^t3-live .* disabled '
set +e
"$BIN" plugin remove ../etc >/dev/null 2>&1
ec=$?
set -e
[[ "$ec" -eq 2 ]]
"$BIN" plugin remove t3-live >/dev/null
"$BIN" plugin list | grep -F 'No plugins'
if command -v python3 >/dev/null; then
  PYTHONDONTWRITEBYTECODE=1 python3 contrib/plugins/t3-live/test_t3_live.py
fi

echo "smoke ok"
