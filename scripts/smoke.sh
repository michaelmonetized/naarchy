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

# help lists the real tabs and updated commands (grep specific usage lines)
help_out="$("$BIN" --help)"
tab_line="$(echo "$help_out" | grep -E '^  naarchy tab ')"
echo "$tab_line" | grep -F 'home|inbox|clipboard|widgets|calendar'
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
"$BIN" plugin --help >/dev/null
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
if command -v python3 >/dev/null; then
  PYTHONDONTWRITEBYTECODE=1 python3 contrib/plugins/t3-live/test_t3_live.py
  PYTHONDONTWRITEBYTECODE=1 python3 - <<'PY'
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
fi

echo "smoke ok"
