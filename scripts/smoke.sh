#!/usr/bin/env bash
# Scrub any inherited exported shell functions (BASH_FUNC_*) BEFORE enabling
# shell options or invoking builtins/binaries.
unset -f command builtin 2>/dev/null || true
command unset -f builtin unset 2>/dev/null || true
builtin unset -f command unset compgen read set true 2>/dev/null || true
while IFS= builtin read -r _fn; do
  [[ -n "$_fn" ]] && builtin unset -f -- "$_fn"
done < <(builtin compgen -A function || builtin true)
builtin unset -v _fn
builtin set -euo pipefail

unset CDPATH BASH_ENV ENV GLOBIGNORE \
  WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS \
  HYPRLAND_INSTANCE_SIGNATURE SWAYSOCK \
  HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY \
  http_proxy https_proxy all_proxy no_proxy
for _na_var in "${!NAARCHY_@}" "${!PYTHON@}"; do
  unset "$_na_var"
done
unset _na_var
export PYTHONDONTWRITEBYTECODE=1

BIN="${BIN:-${CARGO_TARGET_DIR:-./target}/debug/naarchy}"
if [[ ! -f "$BIN" || ! -x "$BIN" ]]; then
  cargo build --locked --bins
  BIN="${CARGO_TARGET_DIR:-./target}/debug/naarchy"
fi
[[ -f "$BIN" && -x "$BIN" ]] || {
  printf 'ERROR [smoke]: expected executable binary at %s\n' "$BIN" >&2
  exit 1
}

# Isolate from a live user daemon so `toggle` is a negative test.
SMOKE_RT=""
CLEANUP_DONE=0
safe_rm_dir() {
  local d="$1"
  if [[ -n "$d" && "$d" == /* && "$d" != "/" && ! -L "$d" && -d "$d" ]]; then
    find "$d" -type d ! -perm -u+rwx -exec chmod u+rwx -- {} \; 2>/dev/null || true
    rm -rf -- "$d"
  fi
}
cleanup() {
  local rc=$?
  if (( CLEANUP_DONE == 1 )); then
    return "$rc"
  fi
  CLEANUP_DONE=1
  trap '' INT TERM HUP
  set +e
  safe_rm_dir "${SMOKE_RT:-}"
  return "$rc"
}
on_signal() {
  local sig_rc="$1"
  trap '' INT TERM HUP
  set +e
  cleanup
  exit "$sig_rc"
}
trap cleanup EXIT
trap 'on_signal 130' INT
trap 'on_signal 143' TERM
trap 'on_signal 129' HUP

old_umask="$(umask)"
umask 077
SMOKE_RT="$(mktemp -d -- /tmp/naarchy-smoke-rt.XXXXXX)"
umask "$old_umask"
[[ -n "$SMOKE_RT" && "$SMOKE_RT" == /* && "$SMOKE_RT" != "/" && ! -L "$SMOKE_RT" && -d "$SMOKE_RT" ]] || {
  printf 'ERROR [smoke]: failed to create isolated runtime directory\n' >&2
  exit 1
}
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

# help lists the real tabs and updated commands (grep specific usage lines)
help_out="$("$BIN" --help)"
tab_line="$(echo "$help_out" | grep -E '^  naarchy tab ')"
echo "$tab_line" | grep -F 'home|inbox|clipboard|widgets|calendar|plugins'
if echo "$tab_line" | grep -Eq 'media|settings'; then
  echo "help tab line still advertises media/settings" >&2
  exit 1
fi
echo "$help_out" | grep -Fq 'naarchy install-binds [--conf|--lua]'
echo "$help_out" | grep -Fq 'naarchy plugin enable NAME | disable NAME | reload | run NAME'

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

# naarchy tab plugins with no daemon passes CLI validation and exits 1 (daemon not running)
set +e
tab_plug_out="$("$BIN" tab plugins 2>&1)"
ec=$?
set -e
[[ "$ec" -eq 1 ]]
echo "$tab_plug_out" | grep -Fq 'daemon not running'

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
cmp -s <("$BIN" install-binds --conf) contrib/hyprland.conf
cmp -s <("$BIN" install-binds --lua) contrib/hyprland.lua
"$BIN" install-binds --help >/dev/null
for bad_binds in "--bogus" "lua" "--lua --conf" "--lua extra"; do
  set +e
  # shellcheck disable=SC2086
  "$BIN" install-binds $bad_binds >/dev/null 2>&1
  ec=$?
  set -e
  [[ "$ec" -eq 2 ]]
done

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
  "$BIN" install-binds --lua | luac -p -
fi
grep -Fq 'contrib/hyprland.lua' contrib/PKGBUILD
for pkg_file in \
  contrib/naarchy.desktop \
  contrib/naarchy.service \
  contrib/app.naarchy.Naarchy.svg \
  contrib/hyprland.conf \
  contrib/hyprland.lua \
  docs/PLUGIN-SYSTEM-DESIGN.md \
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

# Plugin packages: help, install, list, doctor checks, disable, enable, reload, remove.
plugin_help_out="$("$BIN" plugin --help)"
echo "$plugin_help_out" | grep -Fq -- '--rev'
echo "$plugin_help_out" | grep -Fq -- '--sha256'
"$BIN" plugin list | grep -F 'No plugins'

# Pinned Git-URL CLI validation fails closed offline (exit 2) without leaking credentials.
SMOKE_REV="0123456789abcdef0123456789abcdef01234567"
SMOKE_SHA256="ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
SMOKE_CRED_MARKER="redacted-cred-99"
SMOKE_CRED_URL="https://alice:${SMOKE_CRED_MARKER}@example.com/owner/repo.git"
for bad_remote_cmd in \
  "file:///tmp/repo --rev $SMOKE_REV" \
  "ext::id --rev $SMOKE_REV" \
  "http://example.com/a/b.git --rev $SMOKE_REV" \
  "ssh://git@example.com/a/b.git --rev $SMOKE_REV" \
  "git://example.com/a/b.git --rev $SMOKE_REV" \
  "git@example.com:a/b.git --rev $SMOKE_REV" \
  "--upload-pack=id --rev $SMOKE_REV" \
  "https://example.com/a/b.git" \
  "https://example.com/a/b.git --rev main" \
  "https://example.com/a/b.git --rev 0123456" \
  "https://example.com/a/b.git --rev $SMOKE_REV --sha256 deadbeef" \
  "contrib/plugins/t3-live --rev $SMOKE_REV" \
  "contrib/plugins/t3-live --sha256 $SMOKE_SHA256" \
  "$SMOKE_CRED_URL --rev $SMOKE_REV"; do
  set +e
  # shellcheck disable=SC2086
  rem_err="$("$BIN" plugin install $bad_remote_cmd 2>&1)"
  ec=$?
  set -e
  [[ "$ec" -eq 2 ]]
  if echo "$rem_err" | grep -Fq "$SMOKE_CRED_MARKER"; then
    echo "credential leaked in remote install error: $rem_err" >&2
    exit 1
  fi
done
"$BIN" plugin list | grep -F 'No plugins'
"$BIN" plugin install contrib/plugins/t3-live >/dev/null
"$BIN" plugin list | grep -E '^t3-live +0\.2\.0 +enabled +live-activity +none'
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
"$BIN" plugin enable t3-live >/dev/null
"$BIN" plugin list | grep -E '^t3-live .* enabled '
set +e
reload_out="$("$BIN" plugin reload 2>&1)"
ec=$?
set -e
[[ "$ec" -eq 1 ]]
echo "$reload_out" | grep -Fq 'daemon not running'
set +e
"$BIN" plugin reload extra >/dev/null 2>&1
ec=$?
set -e
[[ "$ec" -eq 2 ]]
set +e
"$BIN" plugin remove ../etc >/dev/null 2>&1
ec=$?
set -e
[[ "$ec" -eq 2 ]]
"$BIN" plugin remove t3-live >/dev/null
"$BIN" plugin list | grep -F 'No plugins'

# Plugin API 2 package: install, list, doctor, disable/enable, foreground run with click action, and unsupported API rejection.
API2_SRC="$SMOKE_RT/api2-src"
mkdir -p "$API2_SRC/bin"
cat > "$API2_SRC/plugin.toml" <<'EOF'
name = "api2-smoke"
version = "0.2.0"
description = "Headless API 2 click-action fixture"
api = 2
slot = "live-activity"
exec = "bin/run"
restart = "never"
EOF
cat > "$API2_SRC/bin/run" <<'EOF'
#!/bin/sh
read hello
case "$hello" in *'"api":2'*) ;; *) exit 3;; esac
[ "$NAARCHY_API" = "2" ] || exit 4
printf '{"type":"activity","id":"link-1","title":"CI check","detail":"ready","action":{"kind":"url","url":"https://example.com/status"}}\n'
EOF
chmod 700 "$API2_SRC/bin/run"
"$BIN" plugin install "$API2_SRC" >/dev/null
"$BIN" plugin list | grep -E '^api2-smoke +0\.2\.0 +enabled +live-activity +none'
"$BIN" doctor | grep -E '^OK[[:space:]]+Plugins - 1 enabled'
"$BIN" plugin disable api2-smoke >/dev/null
"$BIN" plugin list | grep -E '^api2-smoke .* disabled '
"$BIN" plugin enable api2-smoke >/dev/null
"$BIN" plugin list | grep -E '^api2-smoke .* enabled '
api2_run_out="$(timeout 15 "$BIN" plugin run api2-smoke)"
echo "$api2_run_out" | grep -Fq 'action url=https://example.com/status'

# plugins.require_sandbox = true refuses unsandboxed packages fail-closed in CLI run, list, and doctor.
mkdir -p "$XDG_CONFIG_HOME/naarchy"
cat > "$XDG_CONFIG_HOME/naarchy/config.toml" <<'EOF'
[plugins]
require_sandbox = true
EOF
"$BIN" plugin list | grep -E '^api2-smoke +0\.2\.0 +enabled +live-activity +none\(blocked\)'
doctor_req="$("$BIN" doctor)"
echo "$doctor_req" | grep -E '^WARN[[:space:]]+Plugins - 0 enabled, 0 disabled, 1 sandbox-blocked'
set +e
req_run_out="$(timeout 15 "$BIN" plugin run api2-smoke 2>&1)"
ec=$?
set -e
[[ "$ec" -eq 2 ]]
echo "$req_run_out" | grep -Fq 'require_sandbox'
rm -f "$XDG_CONFIG_HOME/naarchy/config.toml"

"$BIN" plugin remove api2-smoke >/dev/null
rm -rf "$API2_SRC"

# Strict bubblewrap sandbox package: install, list, doctor, real bwrap run, and invalid sandbox/permissions rejection.
STRICT_SRC="$SMOKE_RT/strict-src"
mkdir -p "$STRICT_SRC/bin"
cat > "$STRICT_SRC/plugin.toml" <<'EOF'
name = "strict-smoke"
version = "0.1.0"
description = "Headless strict bwrap fixture"
api = 2
slot = "live-activity"
exec = "bin/run"
restart = "never"
sandbox = "strict"
EOF
cat > "$STRICT_SRC/bin/run" <<'EOF'
#!/bin/sh
read hello
[ "$NAARCHY_PLUGIN_DIR" = "/plugin" ] || exit 3
[ "$NAARCHY_PLUGIN_DATA" = "/data" ] || exit 4
[ "$HOME" = "/data" ] || exit 5
printf '{"type":"activity","id":"sbx","title":"strict-ok","detail":"isolated"}\n'
EOF
chmod 700 "$STRICT_SRC/bin/run"
"$BIN" plugin install "$STRICT_SRC" >/dev/null
if command -v bwrap >/dev/null; then
  "$BIN" plugin list | grep -E '^strict-smoke +0\.1\.0 +enabled +live-activity +strict'
  "$BIN" doctor | grep -E '^OK[[:space:]]+Plugin sandbox - bubblewrap ready'
  strict_run_out="$(timeout 15 "$BIN" plugin run strict-smoke)"
  echo "$strict_run_out" | grep -Fq 'strict-ok'
fi
"$BIN" plugin remove strict-smoke >/dev/null
rm -rf "$STRICT_SRC"

for bad_sbx in \
  'sandbox = "bogus-secret-1"' \
  $'sandbox = "strict"\npermissions = ["unknown-secret-2"]' \
  $'sandbox = "none"\npermissions = ["network"]'; do
  BAD_SBX_SRC="$SMOKE_RT/bad-sbx-src"
  rm -rf "$BAD_SBX_SRC"
  mkdir -p "$BAD_SBX_SRC/bin"
  cat > "$BAD_SBX_SRC/plugin.toml" <<EOF
name = "bad-sbx"
version = "0.1.0"
api = 2
exec = "bin/run"
$bad_sbx
EOF
  printf '#!/bin/sh\nexit 0\n' > "$BAD_SBX_SRC/bin/run"
  chmod 700 "$BAD_SBX_SRC/bin/run"
  set +e
  bad_sbx_err="$("$BIN" plugin install "$BAD_SBX_SRC" 2>&1)"
  ec=$?
  set -e
  [[ "$ec" -eq 2 ]]
  if echo "$bad_sbx_err" | grep -Eq 'bogus-secret-1|unknown-secret-2'; then
    echo "secret leaked in sandbox manifest error: $bad_sbx_err" >&2
    exit 1
  fi
  rm -rf "$BAD_SBX_SRC"
done

# Unsupported API version (api = 99) fails install (exit 2) and warns safely in list/doctor without leaking manifest secrets.
API99_SRC="$SMOKE_RT/api99-src"
mkdir -p "$API99_SRC/bin"
cat > "$API99_SRC/plugin.toml" <<'EOF'
name = "api99-bad"
version = "0.9.0"
api = 99
exec = "bin/run"
EOF
printf '#!/bin/sh\nexit 0\n' > "$API99_SRC/bin/run"
chmod 700 "$API99_SRC/bin/run"
set +e
"$BIN" plugin install "$API99_SRC" >/dev/null 2>&1
ec=$?
set -e
[[ "$ec" -eq 2 ]]
rm -rf "$API99_SRC"

API99_DIR="$XDG_CONFIG_HOME/naarchy/plugins/api99-bad"
mkdir -p "$API99_DIR/bin"
chmod 700 "$API99_DIR" "$API99_DIR/bin"
cat > "$API99_DIR/plugin.toml" <<'EOF'
name = "api99-bad"
version = "0.9.0"
api = 99
exec = "bin/run"
EOF
printf '#!/bin/sh\nexit 0\n' > "$API99_DIR/bin/run"
chmod 600 "$API99_DIR/plugin.toml"
chmod 700 "$API99_DIR/bin/run"
"$BIN" plugin list | grep -E '^api99-bad +.*invalid'
doctor_api99="$("$BIN" doctor)"
echo "$doctor_api99" | grep -E '^WARN[[:space:]]+Plugins - 0 enabled, 0 disabled, 1 invalid'
echo "$doctor_api99" | grep -Fq 'supports api 1 or 2'
rm -rf "$API99_DIR"
"$BIN" plugin list | grep -F 'No plugins'

# Plugin API 2 home-widget slot: install, list, doctor, run (surviving mid-run clear),
# api=1 rejection, require_sandbox fail-closed refusal, and strict bwrap run.
HW_SRC="$SMOKE_RT/hw-src"
mkdir -p "$HW_SRC/bin"
cat > "$HW_SRC/plugin.toml" <<'EOF'
name = "hw-smoke"
version = "0.2.0"
description = "Headless Home widget fixture"
api = 2
slot = "home-widget"
exec = "bin/run"
restart = "never"
EOF
cat > "$HW_SRC/bin/run" <<'EOF'
#!/bin/sh
read hello
printf '{"type":"widget","title":"System","rows":[{"key":"CPU","value":"12%%"}]}\n'
printf '{"type":"clear"}\n'
printf '{"type":"widget","title":"System","rows":[{"key":"CPU","value":"18%%","action":{"kind":"url","url":"https://example.com/metrics"}}]}\n'
EOF
chmod 700 "$HW_SRC/bin/run"
"$BIN" plugin install "$HW_SRC" >/dev/null
"$BIN" plugin list | grep -E '^hw-smoke +0\.2\.0 +enabled +home-widget +none'
"$BIN" doctor | grep -E '^OK[[:space:]]+Plugins - 1 enabled'
hw_run_out="$(timeout 15 "$BIN" plugin run hw-smoke)"
echo "$hw_run_out" | grep -Fq 'CPU: 12%'
echo "$hw_run_out" | grep -Fq 'CPU: 18%, action url=https://example.com/metrics'

# plugins.require_sandbox = true refuses unsandboxed home-widget fail-closed.
mkdir -p "$XDG_CONFIG_HOME/naarchy"
cat > "$XDG_CONFIG_HOME/naarchy/config.toml" <<'EOF'
[plugins]
require_sandbox = true
EOF
"$BIN" plugin list | grep -E '^hw-smoke +0\.2\.0 +enabled +home-widget +none\(blocked\)'
"$BIN" doctor | grep -E '^WARN[[:space:]]+Plugins - 0 enabled, 0 disabled, 1 sandbox-blocked'
set +e
hw_req_out="$(timeout 15 "$BIN" plugin run hw-smoke 2>&1)"
ec=$?
set -e
[[ "$ec" -eq 2 ]]
echo "$hw_req_out" | grep -Fq 'require_sandbox'
rm -f "$XDG_CONFIG_HOME/naarchy/config.toml"
"$BIN" plugin remove hw-smoke >/dev/null
rm -rf "$HW_SRC"

# api = 1 + slot = "home-widget" fails install (exit 2) without leaking secrets and warns in doctor.
HW_V1_SRC="$SMOKE_RT/hw-v1-src"
mkdir -p "$HW_V1_SRC/bin"
cat > "$HW_V1_SRC/plugin.toml" <<'EOF'
name = "hw-v1-bad"
version = "0.1.0"
api = 1
slot = "home-widget"
exec = "bin/run"
EOF
printf '#!/bin/sh\nexit 0\n' > "$HW_V1_SRC/bin/run"
chmod 700 "$HW_V1_SRC/bin/run"
set +e
hw_v1_err="$("$BIN" plugin install "$HW_V1_SRC" 2>&1)"
ec=$?
set -e
[[ "$ec" -eq 2 ]]
echo "$hw_v1_err" | grep -Fq 'api = 2'
rm -rf "$HW_V1_SRC"

HW_V1_DIR="$XDG_CONFIG_HOME/naarchy/plugins/hw-v1-bad"
mkdir -p "$HW_V1_DIR/bin"
chmod 700 "$HW_V1_DIR" "$HW_V1_DIR/bin"
cat > "$HW_V1_DIR/plugin.toml" <<'EOF'
name = "hw-v1-bad"
version = "0.1.0"
api = 1
slot = "home-widget"
exec = "bin/run"
EOF
printf '#!/bin/sh\nexit 0\n' > "$HW_V1_DIR/bin/run"
chmod 600 "$HW_V1_DIR/plugin.toml"
chmod 700 "$HW_V1_DIR/bin/run"
"$BIN" doctor | grep -E '^WARN[[:space:]]+Plugins - 0 enabled, 0 disabled, 1 invalid'
rm -rf "$HW_V1_DIR"

# Strict bubblewrap home-widget run when bwrap is available.
if command -v bwrap >/dev/null; then
  HW_STRICT_SRC="$SMOKE_RT/hw-strict-src"
  mkdir -p "$HW_STRICT_SRC/bin"
  cat > "$HW_STRICT_SRC/plugin.toml" <<'EOF'
name = "hw-strict"
version = "0.1.0"
api = 2
slot = "home-widget"
exec = "bin/run"
restart = "never"
sandbox = "strict"
EOF
  cat > "$HW_STRICT_SRC/bin/run" <<'EOF'
#!/bin/sh
read hello
printf '{"type":"widget","title":"Isolated","rows":[{"key":"Mode","value":"strict-ok"}]}\n'
EOF
  chmod 700 "$HW_STRICT_SRC/bin/run"
  "$BIN" plugin install "$HW_STRICT_SRC" >/dev/null
  "$BIN" plugin list | grep -E '^hw-strict +0\.1\.0 +enabled +home-widget +strict'
  hw_strict_out="$(timeout 15 "$BIN" plugin run hw-strict)"
  echo "$hw_strict_out" | grep -Fq 'Mode: strict-ok'
  "$BIN" plugin remove hw-strict >/dev/null
  rm -rf "$HW_STRICT_SRC"
fi
"$BIN" plugin list | grep -F 'No plugins'
resolve_exec() {
  local name="$1" p
  p="$(type -P -- "$name" 2>/dev/null || true)"
  if [[ -n "$p" && -f "$p" && -x "$p" ]]; then
    printf '%s' "$p"
    return 0
  fi
  return 1
}

resolve_python3() {
  local -a dirs=()
  local d d_norm cand resolved has_readlink=0
  if resolve_exec readlink >/dev/null; then
    has_readlink=1
  fi
  IFS=':' read -r -a dirs <<< "${PATH:-}"
  for d in "${dirs[@]+"${dirs[@]}"}"; do
    [[ -n "$d" && "$d" == /* ]] || continue
    d_norm="$d"
    while [[ "$d_norm" != "/" && "$d_norm" == */ ]]; do
      d_norm="${d_norm%/}"
    done
    [[ "$d_norm" != "/" ]] || continue
    [[ "/$d_norm/" != *"/../"* && "/$d_norm/" != *"/./"* ]] || continue
    case "$d_norm" in
      */mise/shims|*/.asdf/shims|*/.vite-plus/bin) continue ;;
    esac
    cand="$d_norm/python3"
    [[ -f "$cand" && -x "$cand" ]] || continue
    if (( has_readlink == 1 )); then
      resolved="$(readlink -f -- "$cand" 2>/dev/null || true)"
      [[ -n "$resolved" && -f "$resolved" && -x "$resolved" ]] || continue
      case "$resolved" in
        */mise/shims/*|*/.asdf/shims/*|*/.vite-plus/bin/*) continue ;;
      esac
      case "$(basename -- "$resolved")" in
        mise|asdf|vp) continue ;;
      esac
    else
      [[ ! -L "$cand" ]] || continue
    fi
    printf '%s\n' "$cand"
    return 0
  done
  return 1
}

PYTHON_BIN="$(resolve_python3 || true)"
[[ -n "$PYTHON_BIN" ]] || {
  printf 'ERROR [smoke]: required non-shim tool not found on PATH: python3\n' >&2
  exit 1
}
PYTHONDONTWRITEBYTECODE=1 "$PYTHON_BIN" -I -B contrib/plugins/t3-live/test_t3_live.py
PYTHONDONTWRITEBYTECODE=1 "$PYTHON_BIN" -I -B - <<'PY'
import pathlib, re, sys

repo = pathlib.Path('.').resolve()
tarball_files = {
    'README.md', 'CHANGELOG.md', 'CONTRIBUTING.md', 'ROADMAP.md', 'LICENSE',
    'scripts/install.sh',
    'contrib/naarchy.desktop', 'contrib/naarchy.service', 'contrib/app.naarchy.Naarchy.svg',
    'contrib/hyprland.conf', 'contrib/hyprland.lua',
}
for p in (repo / 'docs').rglob('*'):
    if p.is_file():
        tarball_files.add(p.relative_to(repo).as_posix())

def strip_fences(text):
    out = []
    in_fence = False
    fence_char = None
    for line in text.splitlines(True):
        m = re.match(r'^\s*(`{3,}|~{3,})', line)
        if m:
            ch = m.group(1)[0]
            if not in_fence:
                in_fence = True
                fence_char = ch
            elif ch == fence_char:
                in_fence = False
                fence_char = None
            continue
        if not in_fence:
            out.append(line)
    return ''.join(out)

def strip_code(text):
    return re.sub(r'`[^`]*`', '', strip_fences(text))

def slugify(heading):
    s = heading.strip().lower()
    s = re.sub(r'`([^`]*)`', r'\1', s)
    s = re.sub(r'[^\w\s-]', '', s, flags=re.UNICODE)
    s = re.sub(r' ', '-', s)
    return s

def headings_of(path):
    counts = {}
    anchors = set()
    for line in strip_fences(path.read_text(encoding='utf-8')).splitlines():
        m = re.match(r'^#{1,6}\s+(.*?)\s*#*\s*$', line)
        if m:
            base = slugify(m.group(1))
            n = counts.get(base, 0)
            counts[base] = n + 1
            anchors.add(base if n == 0 else f'{base}-{n}')
    return anchors

md_files = [
    repo / 'README.md', repo / 'CHANGELOG.md', repo / 'CONTRIBUTING.md', repo / 'ROADMAP.md',
    *(sorted((repo / 'docs').glob('*.md'))),
    repo / 'contrib/plugins/t3-live/README.md',
]

issues = []
for src in md_files:
    rel_src = src.relative_to(repo).as_posix()
    in_tarball = rel_src in tarball_files
    cleaned = strip_code(src.read_text(encoding='utf-8'))
    for m in re.finditer(r'!?\[[^\]]+\]\(([^)]+)\)', cleaned):
        raw = m.group(1).strip().split()[0]
        if raw.startswith(('http://', 'https://', 'mailto:')):
            continue
        if '#' in raw:
            path_part, anchor = raw.split('#', 1)
        else:
            path_part, anchor = raw, None
        target = src if not path_part else (src.parent / path_part).resolve()
        try:
            rel_target = target.relative_to(repo).as_posix()
        except ValueError:
            issues.append(f'{rel_src}: escapes repo -> {raw}')
            continue
        if not target.exists():
            issues.append(f'{rel_src}: missing target -> {raw}')
            continue
        if in_tarball and rel_target not in tarball_files:
            issues.append(f'{rel_src}: missing in binary tarball -> {raw} ({rel_target})')
        if anchor is not None and target.suffix == '.md':
            if anchor not in headings_of(target):
                issues.append(f'{rel_src}: missing anchor #{anchor} in {rel_target}')

if issues:
    print('\n'.join(issues), file=sys.stderr)
    sys.exit(1)
PY

echo "smoke ok"
