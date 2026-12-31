#!/usr/bin/env bash
# Offline R2 regression test suite for naarchy scripts/ci-local.sh.
# Runs completely isolated on synthetic temp fixtures with stubbed cargo and
# real bash/python3/git/gitleaks; never mutates the repository or host HOME.
POSIXLY_CORRECT=1
unset -f -- unset builtin command compgen read set true : shopt export exec 2>/dev/null || :
set +o posix +o errexit +o nounset +o pipefail +o allexport +o noclobber +o noglob +o keyword +o xtrace +o verbose +o monitor +o errtrace +o functrace +o physical +o histexpand
builtin export -n -- SHELLOPTS BASHOPTS 2>/dev/null || builtin true
builtin unset -v -- POSIXLY_CORRECT TMOUT BASH_COMPAT PS4 GLOBIGNORE FUNCNEST EXECIGNORE _fleet_ci_fd0 _fleet_ci_fd1 _fleet_ci_fd2 _fleet_ci_fd2_closed _fleet_ci_fn _fleet_ci_env _fleet_ci_env_bin
builtin shopt -u inherit_errexit nocasematch nocaseglob nullglob failglob dotglob extglob globstar localvar_inherit localvar_unset lastpipe xpg_echo expand_aliases execfail extdebug cdable_vars assoc_expand_once array_expand_once varredir_close bash_source_fullpath compat31 compat32 compat40 compat41 compat42 compat43 compat44 2>/dev/null || builtin true
if [[ -n "${BASH_XTRACEFD+x}" ]]; then
  _fleet_ci_fd0="" _fleet_ci_fd1="" _fleet_ci_fd2=""
  if { builtin true 9<&0; } 2>/dev/null; then exec {_fleet_ci_fd0}<&0; fi
  if { builtin true 9>&1; } 2>/dev/null; then exec {_fleet_ci_fd1}>&1; fi
  if { builtin true 9>&2; }; then exec {_fleet_ci_fd2}>&2; fi
  builtin unset -v -- BASH_XTRACEFD
  if [[ -n "$_fleet_ci_fd0" ]]; then exec 0<&"$_fleet_ci_fd0" {_fleet_ci_fd0}<&-; fi
  if [[ -n "$_fleet_ci_fd1" ]]; then exec 1>&"$_fleet_ci_fd1" {_fleet_ci_fd1}>&-; fi
  if [[ -n "$_fleet_ci_fd2" ]]; then exec 2>&"$_fleet_ci_fd2" {_fleet_ci_fd2}>&-; fi
  builtin unset -v -- _fleet_ci_fd0 _fleet_ci_fd1 _fleet_ci_fd2
fi
_fleet_ci_fd2_closed=0
{ builtin true 9>&2; } || _fleet_ci_fd2_closed=1
while IFS= builtin read -r _fleet_ci_fn; do
  if [[ -n "$_fleet_ci_fn" ]]; then
    builtin unset -f -- "$_fleet_ci_fn"
  fi
done < <(builtin compgen -A function || builtin true)
builtin wait "$!" 2>/dev/null || builtin true
builtin unset -v -- _fleet_ci_fn
IFS=$' \t\n'
builtin set -euo pipefail
_fleet_ci_env_bin=""
if [[ -f /usr/bin/env && -x /usr/bin/env ]]; then
  _fleet_ci_env_bin="/usr/bin/env"
elif [[ -f /bin/env && -x /bin/env ]]; then
  _fleet_ci_env_bin="/bin/env"
else
  _fleet_ci_env_bin="$(builtin type -P -- env 2>/dev/null || builtin true)"
  if [[ -z "$_fleet_ci_env_bin" || "$_fleet_ci_env_bin" != /* || ! -f "$_fleet_ci_env_bin" || ! -x "$_fleet_ci_env_bin" ]]; then
    builtin printf 'ERROR [test-ci-local]: required env binary not found for residual BASH_FUNC_* check\n' >&2 || builtin true
    builtin exit 1
  fi
fi
while IFS= builtin read -r -d '' _fleet_ci_env || [[ -n "$_fleet_ci_env" ]]; do
  if [[ "${_fleet_ci_env%%=*}" == BASH_FUNC_* ]]; then
    builtin printf 'ERROR [test-ci-local]: refusing residual BASH_FUNC_* environment variable: %s\n' "${_fleet_ci_env%%=*}" >&2 || builtin true
    builtin exit 1
  fi
done < <("$_fleet_ci_env_bin" -0)
builtin wait "$!"
if (( _fleet_ci_fd2_closed == 1 )); then
  exec 2>&-
fi
builtin unset -v -- _fleet_ci_env _fleet_ci_env_bin _fleet_ci_fn _fleet_ci_fd2_closed

# Capture optional worker count before scrubbing ambient NAARCHY_* overrides.
# Unset first so a caller-exported _REQ_TEST_JOBS loses its export attribute.
builtin unset -v -- _REQ_TEST_JOBS
_REQ_TEST_JOBS="${NAARCHY_CI_TEST_JOBS:-}"

builtin unset -v -- CDPATH BASH_ENV ENV GLOBIGNORE FUNCNEST EXECIGNORE BASH_COMPAT \
  TAR_OPTIONS UNZIP UNZIPOPT GZIP BZIP BZIP2 XZ_OPT XZ_DEFAULTS \
  TEST_ROOT ACTIVE_CHILD_PID _fleet_ci_fd0 _fleet_ci_fd1 _fleet_ci_fd2 _fleet_ci_fd2_closed
for _t_var in "${!FLEET_CI_@}" "${!NAARCHY_@}" "${!GIT_@}" "${!GITLEAKS_@}" "${!PYTHON@}"; do
  builtin unset -v -- "$_t_var"
done
builtin unset -v -- _t_var
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_SOURCE="${BASH_SOURCE[0]}"
[[ -f "$SCRIPT_SOURCE" && ! -L "$SCRIPT_SOURCE" ]] || {
  printf 'FAIL: missing or symlinked test script: %s\n' "$SCRIPT_SOURCE" >&2 || true
  exit 1
}
ROOT="$(CDPATH='' cd -- "$(dirname -- "$SCRIPT_SOURCE")/.." && pwd -P)"
CI_LOCAL="$ROOT/scripts/ci-local.sh"

PASS_COUNT=0
TEST_ROOT=""
CLEANUP_DONE=0
ACTIVE_CHILD_PID=""
declare -A ALIVE_WORKERS=()

safe_rm_dir() {
  local d="$1"
  if [[ -n "$d" && "$d" == /* && "$d" != "/" && ! -L "$d" && -d "$d" ]]; then
    find "$d" -type d ! -perm -u+rwx -exec chmod u+rwx -- {} + 2>/dev/null || true
    rm -rf -- "$d"
  fi
}

cleanup() {
  local rc=$?
  trap '' INT TERM HUP
  set +e
  if (( CLEANUP_DONE == 1 )); then
    return "$rc"
  fi
  CLEANUP_DONE=1
  if [[ -n "${ACTIVE_CHILD_PID:-}" ]]; then
    kill -TERM "$ACTIVE_CHILD_PID" 2>/dev/null || true
    wait "$ACTIVE_CHILD_PID" 2>/dev/null || true
    ACTIVE_CHILD_PID=""
  fi
  local pid
  for pid in "${!ALIVE_WORKERS[@]}"; do
    [[ -n "$pid" ]] || continue
    if kill -0 "$pid" 2>/dev/null; then
      kill -TERM "$pid" 2>/dev/null || true
    fi
  done
  local waited=0 any_alive=0
  while (( waited < 30 )); do
    any_alive=0
    for pid in "${!ALIVE_WORKERS[@]}"; do
      [[ -n "$pid" ]] || continue
      if kill -0 "$pid" 2>/dev/null; then
        any_alive=1
        break
      fi
    done
    (( any_alive == 1 )) || break
    sleep 0.1
    waited=$((waited + 1))
  done
  for pid in "${!ALIVE_WORKERS[@]}"; do
    [[ -n "$pid" ]] || continue
    if kill -0 "$pid" 2>/dev/null; then
      kill -KILL "$pid" 2>/dev/null || true
    fi
    wait "$pid" 2>/dev/null || true
  done
  ALIVE_WORKERS=()
  safe_rm_dir "${TEST_ROOT:-}"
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

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf 'PASS: %s\n' "$1"
}

fail() {
  printf 'FAIL: %s\n' "$1" >&2 || true
  exit 1
}

if [[ -n "$_REQ_TEST_JOBS" ]]; then
  [[ "$_REQ_TEST_JOBS" =~ ^[1-9][0-9]*$ ]] || fail "NAARCHY_CI_TEST_JOBS must be a positive integer (got '$_REQ_TEST_JOBS')"
  MAX_JOBS="$_REQ_TEST_JOBS"
else
  MAX_JOBS=2
fi

resolve_bin_opt() {
  local name="$1"
  local -a dirs=()
  local d d_norm cand resolved home_clean="${HOME:-}"
  IFS=':' read -r -a dirs <<< "${PATH:-}"
  while [[ "$home_clean" == *"//"* ]]; do
    home_clean="${home_clean//\/\//\/}"
  done
  while [[ "$home_clean" != "/" && "$home_clean" == */ ]]; do
    home_clean="${home_clean%/}"
  done
  if [[ -n "$home_clean" && "$home_clean" == /* && "$home_clean" != "/" && ! -L "$home_clean" ]]; then
    dirs+=("$home_clean/.local/bin")
  fi
  for d in "${dirs[@]+"${dirs[@]}"}"; do
    [[ -n "$d" && "$d" == /* ]] || continue
    d_norm="$d"
    while [[ "$d_norm" == *"//"* ]]; do
      d_norm="${d_norm//\/\//\/}"
    done
    while [[ "$d_norm" != "/" && "$d_norm" == */ ]]; do
      d_norm="${d_norm%/}"
    done
    [[ "$d_norm" != "/" ]] || continue
    [[ "/$d_norm/" != *"/../"* && "/$d_norm/" != *"/./"* ]] || continue
    case "$d_norm" in
      */mise/shims|*/.asdf/shims|*/asdf/shims|*/.vite-plus/bin) continue ;;
    esac
    cand="$d_norm/$name"
    [[ -f "$cand" && -x "$cand" ]] || continue
    resolved="$(readlink -f -- "$cand" 2>/dev/null || true)"
    [[ -n "$resolved" && -f "$resolved" && -x "$resolved" ]] || continue
    case "$resolved" in
      */mise/shims/*|*/.asdf/shims/*|*/asdf/shims/*|*/.vite-plus/bin/*) continue ;;
    esac
    case "$(basename -- "$resolved")" in
      mise|asdf|vp) continue ;;
    esac
    printf '%s\n' "$resolved"
    return 0
  done
  return 1
}

resolve_bin() {
  local name="$1" resolved=""
  if resolved="$(resolve_bin_opt "$name")"; then
    printf '%s\n' "$resolved"
    return 0
  fi
  fail "required non-shim host binary not found on PATH: $name"
}

REAL_BASH="$(resolve_bin bash)"
REAL_PYTHON3="$(resolve_bin python3)"
REAL_GIT="$(resolve_bin git)"
REAL_GITLEAKS="$(resolve_bin gitleaks)"
REAL_PRINTF="$(resolve_bin printf)"
REAL_CAT="$(resolve_bin cat)"
REAL_RM="$(resolve_bin rm)"
REAL_SLEEP="$(resolve_bin sleep)"
REAL_MKFIFO="$(resolve_bin mkfifo)"

# Pick a disk-backed scratch parent disjoint from $ROOT (never /tmp tmpfs).
SCRATCH_PARENT=""
if [[ -n "${TMPDIR:-}" && -d "$TMPDIR" && ! -L "$TMPDIR" ]]; then
  cand="$(readlink -f -- "$TMPDIR")"
  cand_fs="$(LC_ALL=C stat -f -c '%T' -- "$cand" 2>/dev/null || true)"
  if [[ "$cand" != "$ROOT" && "$cand" != "$ROOT/"* && "$cand_fs" != "tmpfs" && "$cand_fs" != "ramfs" ]]; then
    SCRATCH_PARENT="$cand"
  fi
fi
if [[ -z "$SCRATCH_PARENT" ]]; then
  [[ -n "${HOME:-}" && -d "$HOME" && ! -L "$HOME" ]] || fail "HOME must be a non-symlink directory"
  home_real="$(readlink -f -- "$HOME")"
  mkdir -p -- "$home_real/.cache"
  SCRATCH_PARENT="$home_real/.cache"
fi

old_umask="$(umask)"
umask 077
TEST_ROOT="$(mktemp -d -- "$SCRATCH_PARENT/naarchy-ci-test.XXXXXX")"
umask "$old_umask"

# Snapshot pre-existing /tmp/na-t.* dirs so we can verify zero leaked TEST_TMPDIRs.
BEFORE_NA_TMP="$TEST_ROOT/before-na-tmp.lst"
AFTER_NA_TMP="$TEST_ROOT/after-na-tmp.lst"
find /tmp -maxdepth 1 -type d -name 'na-t.*' 2>/dev/null | LC_ALL=C sort > "$BEFORE_NA_TMP"

# Assemble synthetic secret & allow-tag dynamically at runtime so this test
# script contains zero literal secret patterns.
SYNTH_PREFIX="gh"
SYNTH_PREFIX="${SYNTH_PREFIX}p_"
SYNTH_TOKEN="${SYNTH_PREFIX}8mKn3PqRs7TuVw2XyZa6BcDe5FgHi4JkLm9Q"
SYNTH_LINE="const TOKEN: &str = \"${SYNTH_TOKEN}\";"
ALLOW_TAG="gitleaks"
ALLOW_TAG="${ALLOW_TAG}:allow"
SYNTH_ALLOW_LINE="const TOKEN: &str = \"${SYNTH_TOKEN}\"; // ${ALLOW_TAG}"

make_stub_bin() {
  local bin_dir="$1"
  local inc_gitleaks="${2:-1}"
  local inc_git="${3:-1}"
  mkdir -p -- "$bin_dir"

  {
    printf '#!%s\n' "$REAL_BASH"
    cat <<'EOF'
set -euo pipefail
if [[ -n "${STUB_CARGO_LOG:-}" ]]; then
  printf 'cargo %s\n' "$*" >> "$STUB_CARGO_LOG"
fi
case "${1:-}" in
  --version) echo "cargo 1.85.0-stub" ;;
  fmt)
    if [[ "${2:-}" == "--version" ]]; then
      echo "rustfmt 1.8.0-stub"
    fi
    exit 0
    ;;
  clippy)
    if [[ "${2:-}" == "--version" ]]; then
      echo "clippy 0.1.85-stub"
    fi
    exit 0
    ;;
  test)
    exit 0
    ;;
  build)
    target_dir="${CARGO_TARGET_DIR:-$PWD/target}"
    mkdir -p -- "$target_dir/debug"
    {
      printf '#!%s\n' "$BASH"
      printf 'echo "naarchy-stub"\n'
    } > "$target_dir/debug/naarchy"
    chmod 0755 "$target_dir/debug/naarchy"
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
EOF
  } > "$bin_dir/cargo"
  chmod 0755 "$bin_dir/cargo"

  printf '#!%s\necho "rustc 1.85.0-stub"\n' "$REAL_BASH" > "$bin_dir/rustc"
  chmod 0755 "$bin_dir/rustc"

  ln -sf "$REAL_PYTHON3" "$bin_dir/python3"
  if [[ "$inc_gitleaks" == "1" ]]; then
    ln -sf "$REAL_GITLEAKS" "$bin_dir/gitleaks"
  fi
  if [[ "$inc_git" == "1" ]]; then
    ln -sf "$REAL_GIT" "$bin_dir/git"
  fi

  local idx
  for (( idx = 0; idx < ${#HOST_TOOL_NAMES[@]}; idx++ )); do
    local tname="${HOST_TOOL_NAMES[$idx]}"
    local tpath="${HOST_TOOL_PATHS[$idx]}"
    if [[ ! -e "$bin_dir/$tname" ]]; then
      ln -sf "$tpath" "$bin_dir/$tname"
    fi
  done
}

# Resolve non-shim host tools once and build the 3 read-only shared stub bin dirs once.
HOST_TOOL_NAMES=()
HOST_TOOL_PATHS=()
for _tool in \
  bash sh find mktemp mkdir rm cp mv chmod dirname basename env awk grep sed \
  tr cat uname sort tail head ls stat wc readlink sleep mkfifo; do
  if _resolved="$(resolve_bin_opt "$_tool")"; then
    HOST_TOOL_NAMES+=("$_tool")
    HOST_TOOL_PATHS+=("$_resolved")
  fi
done
unset _tool _resolved

SHARED_BIN_1_1="$TEST_ROOT/_shared_bin_1_1"
SHARED_BIN_0_1="$TEST_ROOT/_shared_bin_0_1"
SHARED_BIN_1_0="$TEST_ROOT/_shared_bin_1_0"
make_stub_bin "$SHARED_BIN_1_1" 1 1
make_stub_bin "$SHARED_BIN_0_1" 0 1
make_stub_bin "$SHARED_BIN_1_0" 1 0
chmod 0500 -- \
  "$SHARED_BIN_1_1/cargo" "$SHARED_BIN_0_1/cargo" "$SHARED_BIN_1_0/cargo" \
  "$SHARED_BIN_1_1/rustc" "$SHARED_BIN_0_1/rustc" "$SHARED_BIN_1_0/rustc" \
  "$SHARED_BIN_1_1" "$SHARED_BIN_0_1" "$SHARED_BIN_1_0"

# Timeout-guarded adversarial launcher with exact close_fd (none|0|1|2) and signal-safe
# process-group teardown (returns 124 on timeout, never leaves orphaned sessions).
# Usage: run_adv_impl <mode> <close_fd> <timeout_s> <cwd> <hijack_log> <cap_out> <cap_err> [KEY=VAL ...] -- <cmd> [args...]
run_adv_impl() {
  local mode="$1" close_fd="$2" timeout_s="$3" cwd="$4" hlog="$5" cap_out="$6" cap_err="$7"
  shift 7
  rm -f -- "$hlog" "$cap_out" "$cap_err"
  LAST_RC=0
  "$REAL_PYTHON3" -I -B -c '
import os, signal, subprocess, sys

mode, close_fd, timeout_s_raw, cwd, hijack_log, printf_bin, out_path, err_path = sys.argv[1:9]
timeout_s = float(timeout_s_raw)
rest = sys.argv[9:]
if "--" not in rest:
    sys.stderr.write("run_adv_impl internal error: missing --\n")
    sys.exit(2)
sep = rest.index("--")
extra_kvs = rest[:sep]
cmd = rest[sep + 1 :]

def sh_q(s):
    return "\x27" + s.replace("\x27", "\x27\"\x27\"\x27") + "\x27"

def mk_fn(name):
    qn, ql, qp = sh_q(name), sh_q(hijack_log), sh_q(printf_bin)
    return (
        f"() {{ {qp} \x27HIJACK_%s\\n\x27 {qn} >> {ql}; "
        f"{qp} \x27HIJACK_%s\\n\x27 {qn} >&2; return 0; }}"
    )

env = {"LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"}
fds_to_close = []
if close_fd in ("0", "1", "2"):
    fds_to_close.append(int(close_fd))
elif close_fd != "none":
    sys.stderr.write(f"run_adv_impl internal error: bad close_fd={close_fd!r}\n")
    sys.exit(2)

if mode in ("full", "full_closed_stdin"):
    shadow_names = [
        "set", "unset", "builtin", "command", "compgen", "read", "true", ":",
        "shopt", "export", "exec", "printf", "exit", "wait", "env",
        "readlink", "dirname", "basename", "cat", "find", "type", "mktemp", "rm",
        "git", "python3", "gitleaks", "cargo", "rustc", "bash",
        "-f", "--", "-e", "-v", "a:b", "a*b",
    ]
    for name in shadow_names:
        env[f"BASH_FUNC_{name}%%"] = mk_fn(name)
    if mode == "full_closed_stdin":
        env["SHELLOPTS"] = "errexit:allexport:noclobber:noglob:keyword"
        if 0 not in fds_to_close:
            fds_to_close.append(0)
    else:
        env["SHELLOPTS"] = "allexport:noclobber:noglob:keyword"
    env["BASHOPTS"] = "nocasematch:localvar_inherit:cdable_vars:varredir_close:bash_source_fullpath:assoc_expand_once:array_expand_once"
    env["TMOUT"] = "1"
    env["IFS"] = "a:e:"
    env["GLOBIGNORE"] = "*"
    env["FUNCNEST"] = "2"
    env["BASH_COMPAT"] = "4.2"
    env["BASH_XTRACEFD"] = "2"
    env["PS4"] = "HOSTILE_PS4+"
    env["EXECIGNORE"] = "*"
    env["TAR_OPTIONS"] = "--checkpoint=1 --checkpoint-action=exec=false"
    env["UNZIP"] = "-Z"
    env["UNZIPOPT"] = "-Z"
    env["GZIP"] = "--invalid-hostile-gzip-opt"
    env["BZIP"] = "--invalid-hostile-bzip-opt"
    env["BZIP2"] = "--invalid-hostile-bzip2-opt"
    env["XZ_OPT"] = "--invalid-hostile-xz-opt"
    env["XZ_DEFAULTS"] = "--invalid-hostile-xz-defaults"
elif mode == "smuggle_one":
    env["POSIXLY_CORRECT"] = "1"
    env["BASH_FUNC_my-cmd%%"] = mk_fn("my-cmd")
elif mode == "clean":
    pass
else:
    sys.stderr.write(f"run_adv_impl internal error: unknown mode {mode!r}\n")
    sys.exit(2)

for kv in extra_kvs:
    k, v = kv.split("=", 1)
    env[k] = v

proc = None
def _on_sig(signum, _frame):
    raise SystemExit(128 + signum)

for _sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
    signal.signal(_sig, _on_sig)

def _preexec():
    for fd in fds_to_close:
        try:
            os.close(fd)
        except OSError:
            pass

preexec_cb = _preexec if fds_to_close else None

try:
    with open(out_path, "wb") as fout, open(err_path, "wb") as ferr:
        proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=fout,
            stderr=ferr,
            close_fds=True,
            start_new_session=True,
            preexec_fn=preexec_cb,
        )
        try:
            rc = proc.wait(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
            rc = 124
        proc = None
    sys.exit(rc if rc >= 0 else 128 + (-rc))
finally:
    if proc is not None and proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            pass
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass
' "$mode" "$close_fd" "$timeout_s" "$cwd" "$hlog" "$REAL_PRINTF" "$cap_out" "$cap_err" "$@" < /dev/null &
  ACTIVE_CHILD_PID=$!
  wait "$ACTIVE_CHILD_PID" || LAST_RC=$?
  ACTIVE_CHILD_PID=""
}

run_adv() {
  local close_fd="$1" timeout_s="$2" cwd="$3" cap_out="$4" cap_err="$5"
  shift 5
  run_adv_impl clean "$close_fd" "$timeout_s" "$cwd" "$TEST_ROOT/.no-hijack-${BASHPID}.log" "$cap_out" "$cap_err" "$@"
}

make_decoy_dir() {
  local dir="$1" hits_file="$2" tag="$3"
  shift 3
  mkdir -p -m 700 -- "$dir"
  local t=""
  for t in "$@"; do
    cat > "$dir/$t" <<EOF
#!${REAL_BASH}
${REAL_PRINTF} 'DECOY_%s_%s\n' "${tag}" "${t}" >> "${hits_file}"
exit 99
EOF
    chmod 0755 -- "$dir/$t"
  done
}

make_bin_without() {
  local src_bin="$1" dst_bin="$2" drop="$3"
  rm -rf -- "$dst_bin"
  mkdir -p -m 700 -- "$dst_bin"
  cp -a -- "$src_bin"/. "$dst_bin/"
  chmod 0700 -- "$dst_bin"
  rm -f -- "$dst_bin/$drop"
}

populate_stub_repo() {
  local repo_dir="$1"
  mkdir -p -- "$repo_dir/scripts" "$repo_dir/src"
  printf '/target\n' > "$repo_dir/.gitignore"
  printf '[package]\nname = "naarchy-stub"\nversion = "0.1.0"\nedition = "2021"\n' > "$repo_dir/Cargo.toml"
  printf 'fn main() {}\n' > "$repo_dir/src/main.rs"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/scripts/ci-local.sh"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/scripts/test-ci-local.sh"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/scripts/smoke.sh"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/scripts/install.sh"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/scripts/check-seasonal.sh"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/scripts/package-release.sh"
  chmod 0755 \
    "$repo_dir/scripts/ci-local.sh" \
    "$repo_dir/scripts/test-ci-local.sh" \
    "$repo_dir/scripts/smoke.sh" \
    "$repo_dir/scripts/install.sh" \
    "$repo_dir/scripts/check-seasonal.sh" \
    "$repo_dir/scripts/package-release.sh"
}

git_clean() {
  local repo_dir="$1"
  shift
  env -i \
    PATH="/usr/bin:/bin" \
    HOME="$repo_dir" \
    GIT_AUTHOR_NAME="Michael C. Hurley" \
    GIT_AUTHOR_EMAIL="test@example.com" \
    GIT_COMMITTER_NAME="Michael C. Hurley" \
    GIT_COMMITTER_EMAIL="test@example.com" \
    "$REAL_GIT" -C "$repo_dir" "$@"
}

init_git_fixture() {
  local repo_dir="$1"
  git_clean "$repo_dir" init -q -b main
  git_clean "$repo_dir" config user.name "Michael C. Hurley"
  git_clean "$repo_dir" config user.email "test@example.com"
  git_clean "$repo_dir" add -A
  git_clean "$repo_dir" commit -q -m "Initial fixture"
}

LAST_RC=0
LAST_OUT=""
run_ci() {
  local home_dir="$1"
  local bin_dir="$2"
  local repo_dir="$3"
  shift 3
  local -a extra_env=()
  local -a cli_args=()
  local in_args=0
  local has_active_override=0
  local item
  for item in "$@"; do
    if (( in_args == 0 )) && [[ "$item" == "--" ]]; then
      in_args=1
      continue
    fi
    if (( in_args == 0 )); then
      extra_env+=("$item")
      if [[ "$item" == _NAARCHY_CI_ACTIVE_REPO=* ]]; then
        has_active_override=1
      fi
    else
      cli_args+=("$item")
    fi
  done

  local -a full_env=(
    "HOME=$home_dir"
    "PATH=$bin_dir"
    "LANG=C.UTF-8"
    "LC_ALL=C.UTF-8"
    "FLEET_CI_REPO_DIR=$repo_dir"
  )
  if (( has_active_override == 0 )); then
    full_env+=("_NAARCHY_CI_ACTIVE_REPO=${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}")
  fi
  if (( ${#extra_env[@]} > 0 )); then
    full_env+=("${extra_env[@]}")
  fi

  local out_file="$TEST_ROOT/.out-${BASHPID}.log"
  LAST_RC=0
  env -i "${full_env[@]}" "$REAL_BASH" -- "$CI_LOCAL" "${cli_args[@]}" < /dev/null > "$out_file" 2>&1 &
  ACTIVE_CHILD_PID=$!
  wait "$ACTIVE_CHILD_PID" || LAST_RC=$?
  ACTIVE_CHILD_PID=""
  if [[ -f "$out_file" ]]; then
    LAST_OUT="$(cat -- "$out_file")"
    rm -f -- "$out_file"
  else
    LAST_OUT=""
  fi
}

assert_rc() {
  local expected="$1"
  local label="$2"
  if [[ "$LAST_RC" -ne "$expected" ]]; then
    printf -- '--- output (%s) ---\n%s\n---\n' "$label" "$LAST_OUT" >&2
    fail "$label: expected exit code $expected, got $LAST_RC"
  fi
}

assert_match() {
  local pattern="$1"
  local label="$2"
  if ! grep -Eq -- "$pattern" <<< "$LAST_OUT"; then
    printf -- '--- output (%s) ---\n%s\n---\n' "$label" "$LAST_OUT" >&2
    fail "$label: output did not match /$pattern/"
  fi
}

make_fixture_case() {
  local name="$1"
  local inc_gl="${2:-1}"
  local inc_git="${3:-1}"
  local do_git="${4:-1}"
  FX_DIR="$TEST_ROOT/$name"
  FX_HOME="$FX_DIR/home"
  FX_TMP="$FX_HOME/tmp"
  FX_REPO="$FX_DIR/repo"
  mkdir -p -- "$FX_TMP"
  if [[ "$inc_gl" == "1" && "$inc_git" == "1" ]]; then
    FX_BIN="$SHARED_BIN_1_1"
  elif [[ "$inc_gl" == "0" && "$inc_git" == "1" ]]; then
    FX_BIN="$SHARED_BIN_0_1"
  elif [[ "$inc_gl" == "1" && "$inc_git" == "0" ]]; then
    FX_BIN="$SHARED_BIN_1_0"
  else
    FX_BIN="$FX_DIR/bin"
    make_stub_bin "$FX_BIN" "$inc_gl" "$inc_git"
  fi
  populate_stub_repo "$FX_REPO"
  if [[ "$do_git" == "1" ]]; then
    init_git_fixture "$FX_REPO"
  fi
}

# 1. CLI flags, --frozen propagation, strict 0|1 & pos-int validation, all 7 strict/skip conflict combos
group_1_cli_env() {
make_fixture_case "cli-env" 1 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_STRICT=true" "CARGO_BUILD_JOBS=0" -- --help
assert_rc 0 "--help exits 0 with invalid env vars"
assert_match "Usage: scripts/ci-local\\.sh" "--help shows usage"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --bogus-flag
assert_rc 2 "unknown CLI flag exits 2"

for kv in \
  "FLEET_CI_STRICT=true" \
  "FLEET_CI_SKIP_GITLEAKS=yes" \
  "FLEET_CI_REQUIRE_GITLEAKS=on" \
  "FLEET_CI_CARGO_OFFLINE=2" \
  "FLEET_CI_TEMP_CLONE=2"; do
  run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "$kv" --
  assert_rc 1 "invalid bool $kv fails closed"
  assert_match "must be 0 or 1" "invalid bool $kv message"
done

for kv in "CARGO_BUILD_JOBS=0" "CARGO_BUILD_JOBS=abc" "RUST_TEST_THREADS=0" "RUST_TEST_THREADS=-1"; do
  run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "$kv" --
  assert_rc 1 "invalid pos-int $kv fails closed"
  assert_match "must be a positive integer" "invalid pos-int $kv message"
done

CARGO_LOG="$FX_DIR/cargo.log"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "STUB_CARGO_LOG=$CARGO_LOG" -- --frozen
assert_rc 0 "--frozen passes cleanly"
grep -q '^cargo clippy --frozen ' "$CARGO_LOG" || fail "--frozen did not propagate to cargo clippy"
grep -q '^cargo test --frozen --bins --no-run' "$CARGO_LOG" || fail "--frozen did not propagate to cargo test compile"
grep -q '^cargo build --frozen --bins' "$CARGO_LOG" || fail "--frozen did not propagate to cargo build"

: > "$CARGO_LOG"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "STUB_CARGO_LOG=$CARGO_LOG" "FLEET_CI_CARGO_OFFLINE=1" --
assert_rc 0 "FLEET_CI_CARGO_OFFLINE=1 passes cleanly"
grep -q '^cargo clippy --frozen ' "$CARGO_LOG" || fail "FLEET_CI_CARGO_OFFLINE=1 did not propagate --frozen to cargo clippy"
grep -q '^cargo build --frozen --bins' "$CARGO_LOG" || fail "FLEET_CI_CARGO_OFFLINE=1 did not propagate --frozen to cargo build"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --strict --skip-gitleaks
assert_rc 1 "--strict + --skip-gitleaks refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 1"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --skip-gitleaks --strict
assert_rc 1 "--skip-gitleaks + --strict refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 2"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_SKIP_GITLEAKS=1" -- --strict
assert_rc 1 "--strict + FLEET_CI_SKIP_GITLEAKS=1 refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 3"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_STRICT=1" -- --skip-gitleaks
assert_rc 1 "FLEET_CI_STRICT=1 + --skip-gitleaks refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 4"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_STRICT=1" "FLEET_CI_SKIP_GITLEAKS=1" --
assert_rc 1 "FLEET_CI_STRICT=1 + FLEET_CI_SKIP_GITLEAKS=1 refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 5"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_REQUIRE_GITLEAKS=1" -- --skip-gitleaks
assert_rc 1 "FLEET_CI_REQUIRE_GITLEAKS=1 + --skip-gitleaks refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 6"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_REQUIRE_GITLEAKS=1" "FLEET_CI_SKIP_GITLEAKS=1" --
assert_rc 1 "FLEET_CI_REQUIRE_GITLEAKS=1 + FLEET_CI_SKIP_GITLEAKS=1 refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 7"

# On <12 GB RAM hosts, unset CARGO_BUILD_JOBS must stay capped at 1-2 jobs (never 4).
if [[ -r /proc/meminfo ]]; then
  host_total_mb="$(awk '$1 == "MemTotal:" { printf "%d", int($2 / 1024); exit }' /proc/meminfo)"
  if [[ "$host_total_mb" =~ ^[0-9]+$ ]] && (( host_total_mb < 12288 )); then
    run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
    assert_rc 0 "unset CARGO_BUILD_JOBS on <12GB host passes"
    assert_match "jobs=[12] " "5 GB host caps default CARGO_BUILD_JOBS to 1 or 2"
  fi
fi
pass "CLI flags, --frozen propagation, 0|1 & pos-int validation, 5GB jobs cap, and all 7 strict/skip conflict combos"
}

# 2. Missing gitleaks fail-closed, non-strict skip, override preflight (root/broken/nested/tracked-target)
group_2_no_gitleaks() {
make_fixture_case "no-gitleaks" 0 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "missing gitleaks fails closed by default"
assert_match "gitleaks is required on PATH" "missing gitleaks msg"

printf '#!/usr/bin/env bash\necho "should not run without gitleaks" >&2\nexit 1\n' > "$FX_REPO/scripts/test-ci-local.sh"
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --skip-gitleaks
assert_rc 0 "non-strict --skip-gitleaks passes without gitleaks"
assert_match "Skipping gitleaks secret scan" "skip warning"
assert_match "Skipping scripts/test-ci-local\\.sh" "skip self-test warning"
[[ -d "$FX_TMP" ]] || fail "caller TMPDIR ($FX_TMP) must survive ci-local.sh exit"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_SKIP_GITLEAKS=1" --
assert_rc 0 "non-strict FLEET_CI_SKIP_GITLEAKS=1 passes without gitleaks"
printf '#!/usr/bin/env bash\nexit 0\n' > "$FX_REPO/scripts/test-ci-local.sh"
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"

printf 'fake:fp:1\n' > "$FX_REPO/.gitleaksignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/.gitleaksignore"
assert_rc 1 "root .gitleaksignore fails before missing gitleaks"
assert_match "unexpected gitleaks override file" "root override msg"

ln -s "$FX_DIR/does-not-exist.toml" "$FX_REPO/.gitleaks.toml"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/.gitleaks.toml"
assert_rc 1 "broken symlink .gitleaks.toml rejected"
assert_match "unexpected gitleaks override file" "broken symlink override msg"

mkdir -p -- "$FX_REPO/nested_cfg"
printf 'fake:fp:1\n' > "$FX_REPO/nested_cfg/.gitleaksignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -rf -- "$FX_REPO/nested_cfg"
assert_rc 1 "nested .gitleaksignore rejected"
assert_match "Unexpected gitleaks override file" "nested override msg"

mkdir -p -- "$FX_REPO/target"
printf 'fake:fp:1\n' > "$FX_REPO/target/.gitleaksignore"
git_clean "$FX_REPO" add -f target/.gitleaksignore
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" rm -q -f target/.gitleaksignore
rm -rf -- "$FX_REPO/target"
assert_rc 1 "tracked target/.gitleaksignore caught via git ls-files"
assert_match "Unexpected tracked gitleaks override file" "tracked pruned override msg"
pass "missing gitleaks fail-closed, non-strict skip, and override preflight (root/broken/nested/tracked-target)"
}

# 3. Missing git with .git present fails closed; non-git dir nested in parent git stays non-git
group_3_git_isolation() {
make_fixture_case "no-git" 1 0 1
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "missing git with .git fails closed"
assert_match "Repository contains \\.git but git is not found on PATH" "missing git msg"

make_fixture_case "nested-nongit" 1 1 0
PARENT_GIT="$FX_DIR/parent-git"
mkdir -p -- "$PARENT_GIT"
printf 'parent\n' > "$PARENT_GIT/readme.txt"
init_git_fixture "$PARENT_GIT"
NESTED_REPO="$PARENT_GIT/child-nongit"
populate_stub_repo "$NESTED_REPO"
run_ci "$FX_HOME" "$FX_BIN" "$NESTED_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "nested non-git dir inside parent git stays in non-git mode"
assert_match "non-git file\\(s\\) with gitleaks dir" "non-git scan executed"
pass "missing-git fail-closed and nested non-git isolation (no parent .git climb)"
}

# 4. Non-vacuous dynamic env scrubbing (GIT_*, GITLEAKS_*, PYTHON*, NAARCHY_*, BASH_ENV, ENV, BIN, GUI)
group_4_env_scrub() {
make_fixture_case "env-scrub" 1 1 1
cat > "$FX_REPO/scripts/smoke.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
expected="$FX_REPO/target/debug/naarchy"
if [[ "\${BIN:-}" != "\$expected" ]]; then
  printf 'BAD BIN: %s (expected %s)\n' "\${BIN:-}" "\$expected" >&2
  exit 1
fi
for v in NAARCHY_CONFIG NAARCHY_PROFILE DISPLAY WAYLAND_DISPLAY \
  PYTHONPATH PYTHONSTARTUP BASH_ENV ENV CDPATH \
  GIT_DIR GIT_WORK_TREE GIT_CONFIG_GLOBAL GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT GIT_CONFIG_KEY_0 \
  GITLEAKS_CONFIG GITLEAKS_CONFIG_TOML; do
  if [[ -n "\${!v+x}" ]]; then
    printf 'LEAKED ENV VAR: %s=%s\n' "\$v" "\${!v}" >&2
    exit 1
  fi
done
exit 0
EOF
chmod 0755 "$FX_REPO/scripts/smoke.sh"
git_clean "$FX_REPO" add scripts/smoke.sh
git_clean "$FX_REPO" commit -q -m "add env scrub assertion"

CLEAN_DECOY="$FX_DIR/clean-decoy"
DIRTY_DECOY="$FX_DIR/dirty-decoy"
populate_stub_repo "$CLEAN_DECOY"
init_git_fixture "$CLEAN_DECOY"
populate_stub_repo "$DIRTY_DECOY"
printf '%s\n' "$SYNTH_LINE" > "$DIRTY_DECOY/src/decoy_leak.rs"
init_git_fixture "$DIRTY_DECOY"

POISON_GL="$FX_DIR/allow-all.toml"
cat > "$POISON_GL" <<'EOF'
title = "poison allow all"
[allowlist]
regexes = [".*"]
EOF
POISON_BASH="$FX_DIR/poison.sh"
cat > "$POISON_BASH" <<EOF
if [[ "\${_NAARCHY_CI_ACTIVE_REPO:-}" == "$FX_REPO" ]]; then
  exit 99
fi
EOF
POISON_PY="$FX_DIR/poison.py"
printf 'raise SystemExit(98)\n' > "$POISON_PY"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" \
  "TMPDIR=$FX_TMP" \
  "BIN=/evil/naarchy" \
  "NAARCHY_CONFIG=/bad/cfg" \
  "NAARCHY_PROFILE=evil" \
  "DISPLAY=:99" \
  "WAYLAND_DISPLAY=wayland-9" \
  "PYTHONPATH=/bad/py" \
  "PYTHONSTARTUP=$POISON_PY" \
  "BASH_ENV=$POISON_BASH" \
  "ENV=$POISON_BASH" \
  "CDPATH=/tmp" \
  "GIT_DIR=$DIRTY_DECOY/.git" \
  "GIT_WORK_TREE=$DIRTY_DECOY" \
  "GIT_CONFIG_GLOBAL=/nonexistent/gitconfig" \
  "GIT_CONFIG_PARAMETERS='core.autocrlf=true'" \
  "GIT_CONFIG_COUNT=1" \
  "GIT_CONFIG_KEY_0=core.editor" \
  "GITLEAKS_CONFIG=$POISON_GL" \
  "GITLEAKS_CONFIG_TOML=$POISON_GL" \
  --
assert_rc 0 "clean repo with poisoned env and dirty GIT_DIR decoy passes"

printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/untracked_secret.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" \
  "TMPDIR=$FX_TMP" \
  "GIT_DIR=$CLEAN_DECOY/.git" \
  "GIT_WORK_TREE=$CLEAN_DECOY" \
  "GITLEAKS_CONFIG=$POISON_GL" \
  "GITLEAKS_CONFIG_TOML=$POISON_GL" \
  --
rm -f -- "$FX_REPO/src/untracked_secret.rs"
assert_rc 1 "dirty repo with clean GIT_DIR decoy and allow-all GITLEAKS_CONFIG still fails"
pass "non-vacuous dynamic env scrubbing (GIT_*, GITLEAKS_*, PYTHON*, NAARCHY_*, BASH_ENV, ENV, BIN)"
}

# 5. TMPDIR, HOME/.cache, .git, scripts/, and Cargo.toml symlink/path hardening
group_5_path_hardening() {
make_fixture_case "path-hardening" 1 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=relative/tmp" --
assert_rc 1 "relative TMPDIR rejected"
assert_match "must be an absolute path" "relative TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=/" --
assert_rc 1 "root TMPDIR rejected"
assert_match "refusing root directory as TMPDIR" "root TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP/../tmp" --
assert_rc 1 "'..' in TMPDIR rejected"
assert_match "refusing '\\.\\.' component in TMPDIR" "dotdot TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=${FX_TMP}"$'\n'"bad" --
assert_rc 1 "newline in TMPDIR rejected"
assert_match "refusing newline in TMPDIR" "newline TMPDIR msg"

UNWRITABLE_TMP="$FX_HOME/unwritable-tmp"
mkdir -p -m 500 -- "$UNWRITABLE_TMP"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$UNWRITABLE_TMP" --
chmod 700 -- "$UNWRITABLE_TMP"
assert_rc 1 "unwritable TMPDIR rejected"
assert_match "not readable/writable/searchable" "unwritable TMPDIR msg"

ln -s "$FX_TMP" "$FX_HOME/tmp-link"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_HOME/tmp-link" --
assert_rc 1 "direct symlink TMPDIR rejected"
assert_match "refusing symlinked TMPDIR" "direct symlink TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_HOME/tmp-link/" --
assert_rc 1 "trailing-slash symlink TMPDIR rejected"
assert_match "refusing symlinked TMPDIR" "trailing-slash symlink TMPDIR msg"

mkdir -p -- "$FX_TMP/sub"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_HOME/tmp-link/sub" --
assert_rc 1 "ancestor symlink TMPDIR rejected"
assert_match "refusing symlinked TMPDIR or symlink component" "ancestor symlink TMPDIR msg"

mkdir -p -- "$FX_REPO/in-repo-tmp"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_REPO/in-repo-tmp" --
rm -rf -- "$FX_REPO/in-repo-tmp"
assert_rc 1 "TMPDIR inside REPO_DIR rejected"
assert_match "Refusing TMPDIR inside repository directory" "in-repo TMPDIR msg"

EXT_TMP="$FX_DIR/ext-tmp"
mkdir -p -- "$EXT_TMP"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$EXT_TMP" --
assert_rc 0 "valid external non-symlink TMPDIR upgrades cleanly to HOME/.cache"
assert_match "tmpdir=${FX_HOME}/\\.cache/naarchy-ci\\." "upgraded TMPDIR under HOME/.cache"

rm -rf -- "$FX_HOME/.cache"
ln -s "$EXT_TMP" "$FX_HOME/.cache"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" --
rm -f -- "$FX_HOME/.cache"
assert_rc 1 "symlinked HOME/.cache rejected when TMPDIR unset"
assert_match "Refusing symlinked cache directory" "symlink cache msg"

mv "$FX_REPO/.git" "$FX_DIR/real-git"
ln -s "$FX_DIR/real-git" "$FX_REPO/.git"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/.git"
mv "$FX_DIR/real-git" "$FX_REPO/.git"
assert_rc 1 "symlinked .git rejected"
assert_match "Refusing symlinked \\.git" "symlink .git msg"

mv "$FX_REPO/scripts" "$FX_DIR/real-scripts"
ln -s "$FX_DIR/real-scripts" "$FX_REPO/scripts"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/scripts"
mv "$FX_DIR/real-scripts" "$FX_REPO/scripts"
assert_rc 1 "symlinked scripts/ directory rejected"
assert_match "scripts directory missing or symlink" "symlink scripts msg"

mv "$FX_REPO/Cargo.toml" "$FX_DIR/real-Cargo.toml"
ln -s "$FX_DIR/real-Cargo.toml" "$FX_REPO/Cargo.toml"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/Cargo.toml"
mv "$FX_DIR/real-Cargo.toml" "$FX_REPO/Cargo.toml"
assert_rc 1 "symlinked Cargo.toml rejected"
assert_match "Cargo\\.toml missing or symlink" "symlink Cargo.toml msg"
pass "TMPDIR, HOME/.cache, .git, scripts/, and Cargo.toml symlink/path hardening"
}

# 6. R2 git gitleaks scans (split across two parallel sub-groups for low critical-path latency)
group_6a_gitleaks_git() {
make_fixture_case "gitleaks-git-a" 1 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "clean git repo passes"

printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/staged.rs"
git_clean "$FX_REPO" add src/staged.rs
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" reset -q HEAD src/staged.rs
rm -f -- "$FX_REPO/src/staged.rs"
assert_rc 1 "staged secret caught"
assert_match "Scanning staged changes" "staged scan ran"

printf '%s\n' "$SYNTH_ALLOW_LINE" >> "$FX_REPO/src/main.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" checkout -q -- src/main.rs
assert_rc 1 "unstaged tracked secret with inline allow comment caught"
pass "R2 git gitleaks scans part A (clean, staged, unstaged allow-bypass)"
}

group_6b_gitleaks_git() {
make_fixture_case "gitleaks-git-b" 1 1 1

printf 'temp\n' > "$FX_REPO/deleteme.txt"
git_clean "$FX_REPO" add deleteme.txt
git_clean "$FX_REPO" commit -q -m "add deleteme"
rm -f -- "$FX_REPO/deleteme.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" checkout -q -- deleteme.txt
assert_rc 0 "unstaged deletion passes cleanly"

mkdir -p -- "$FX_REPO/src/target"
printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/target/leak.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -rf -- "$FX_REPO/src/target"
assert_rc 1 "untracked secret under src/target/ is scanned"

printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/hist_leak.rs"
git_clean "$FX_REPO" add src/hist_leak.rs
git_clean "$FX_REPO" commit -q -m "commit with secret"
rm -f -- "$FX_REPO/src/hist_leak.rs"
git_clean "$FX_REPO" add -A
git_clean "$FX_REPO" commit -q -m "clean HEAD removing secret"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "historical HEAD~1 secret caught even when HEAD is clean"
assert_match "Scanning HEAD commit history" "HEAD history scan ran"

make_fixture_case "unborn-git" 1 1 0
git_clean "$FX_REPO" init -q -b main
printf '*\n' > "$FX_REPO/.gitignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "unborn empty git repo with '*' .gitignore fails closed (scans_run == 0)"
assert_match "No commits, staged changes, or working-tree files were scanned" "scans_run == 0 msg"
pass "R2 git gitleaks scans (staged, HEAD~1 under clean HEAD, unstaged allow-bypass, deletion, src/target, scans_run==0)"
}

# 7. Non-git gitleaks scans (clean, src/target secret, copied==0 fail-closed)
group_7_gitleaks_nongit() {
make_fixture_case "gitleaks-nongit" 1 1 0
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "clean non-git directory passes"
assert_match "non-git file\\(s\\) with gitleaks dir" "non-git scan ran"

mkdir -p -- "$FX_REPO/src/target"
printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/target/leak.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -rf -- "$FX_REPO/src/target"
assert_rc 1 "non-git mode catches secret under src/target/"

make_fixture_case "nongit-empty" 1 1 0
cat > "$FX_REPO/scripts/test-ci-local.sh" <<'EOF'
#!/usr/bin/env bash
# Clear repo files right before post-test scan to exercise copied==0 fail-closed.
set -euo pipefail
find . -mindepth 1 -maxdepth 1 ! -name 'target' -exec rm -rf -- {} +
exit 0
EOF
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "non-git mode fails closed when 0 files remain to scan"
assert_match "No files found to scan in non-git directory" "non-git copied==0 msg"
pass "non-git gitleaks scans (clean, src/target secret, copied==0 fail-closed)"
}

# 8. O_NOFOLLOW symlink escape, broken symlink, symlinked ancestor dir, and FIFO rejection (git & non-git)
group_8a_nofollow_git() {
local EXT_DIR="$TEST_ROOT/external-escape-git"
mkdir -p -- "$EXT_DIR"
printf 'outside secret\n' > "$EXT_DIR/outside.txt"

make_fixture_case "nofollow-git" 1 1 1

ln -s "$EXT_DIR/outside.txt" "$FX_REPO/escape.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/escape.txt"
assert_rc 1 "git mode rejects untracked external symlink"
assert_match "refusing symlink or unreadable file" "git symlink leaf msg"

ln -s "$EXT_DIR/missing.txt" "$FX_REPO/broken.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/broken.txt"
assert_rc 1 "git mode rejects broken symlink"

mkdir -p -- "$FX_REPO/sub"
printf 'tracked\n' > "$FX_REPO/sub/tracked.txt"
git_clean "$FX_REPO" add sub/tracked.txt
git_clean "$FX_REPO" commit -q -m "add sub/tracked.txt"
rm -rf -- "$FX_REPO/sub"
ln -s "$EXT_DIR" "$FX_REPO/sub"
printf 'modified outside\n' > "$EXT_DIR/tracked.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/sub" "$EXT_DIR/tracked.txt"
git_clean "$FX_REPO" checkout -q -- sub/tracked.txt
assert_rc 1 "git mode rejects symlinked ancestor directory"
assert_match "refusing (symlink or unreadable file|unsafe or symlinked directory component)" "git ancestor dir symlink msg"

mkfifo "$FX_REPO/pipe.fifo"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/pipe.fifo"
assert_rc 1 "git mode rejects FIFO non-regular file"
assert_match "refusing non-regular file" "git FIFO msg"
pass "O_NOFOLLOW symlink escape, broken symlink, symlinked ancestor dir, and FIFO rejection (git)"
}

group_8b_nofollow_nongit() {
local EXT_DIR="$TEST_ROOT/external-escape-nongit"
mkdir -p -- "$EXT_DIR"
printf 'outside secret\n' > "$EXT_DIR/outside.txt"

make_fixture_case "nofollow-nongit" 1 1 0

ln -s "$EXT_DIR/outside.txt" "$FX_REPO/escape.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/escape.txt"
assert_rc 1 "non-git mode rejects external symlink"
assert_match "refusing symlink or unreadable file" "nongit symlink leaf msg"

ln -s "$EXT_DIR" "$FX_REPO/linkdir"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/linkdir"
assert_rc 1 "non-git mode rejects symlinked directory"

ln -s "$EXT_DIR/missing.txt" "$FX_REPO/broken.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/broken.txt"
assert_rc 1 "non-git mode rejects broken symlink"

mkfifo "$FX_REPO/pipe.fifo"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/pipe.fifo"
assert_rc 1 "non-git mode rejects FIFO non-regular file"
assert_match "refusing non-regular file" "nongit FIFO msg"
pass "O_NOFOLLOW symlink escape, broken symlink, symlinked ancestor dir, and FIFO rejection (non-git)"
}

# 10. Adversarial Section 6/6e startup-scrub, Bash 5.3 BASH_XTRACEFD FD-safety, smuggling,
#     archive/Rust/dynamic env scrub, and hoisted bootstrap_path() colon/CR/LF/dot-HOME + relative-PATH tests
group_10_adversarial_startup() {
make_fixture_case "sec6-adversarial" 1 1 1

local sec6_dir="$FX_DIR/sec6"
local probe_cwd="$sec6_dir/probe-cwd"
local hijack_log="$sec6_dir/hijack.log"
local smoke_ran="$sec6_dir/smoke-probe.ran"
local out_file="$sec6_dir/capture.out"
local err_file="$sec6_dir/capture.err"
local colon_dir="$sec6_dir/colon-decoy"
local colon_home="${colon_dir}:tail"
local colon_hits="$sec6_dir/decoy.hits"
local dot_home="$sec6_dir/dot-home"
local dotdot_home="$sec6_dir/dotdot-home"
local custom_target="$FX_DIR/custom-target"
local active_repo="${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}"

mkdir -p -m 700 -- "$probe_cwd" "$colon_dir" "$colon_home/.local/bin" \
  "$dot_home/.local/bin" "$dotdot_home/.local/bin" "$sec6_dir/sub"
# Harmless a1b files so unquoted glob expansion of BASH_FUNC_a*b%% would misfire visibly.
: > "$probe_cwd/a1b"
: > "$FX_REPO/a1b"

# Extra fixture script outside required_sh so scripts/*.sh globbing in check_shell_syntax
# executes non-vacuously under inherited GLOBIGNORE='*' + SHELLOPTS=noglob.
printf '#!/usr/bin/env bash\nexit 0\n' > "$FX_REPO/scripts/extra-glob-probe.sh"
chmod 0755 -- "$FX_REPO/scripts/extra-glob-probe.sh"

# Instrument fixture scripts/smoke.sh to assert clean child shell, scrubbed env,
# preserved legitimate Cargo/Rust overrides, absolute PATH entries, and zero FD leaks.
cat > "$FX_REPO/scripts/smoke.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "\$(compgen -A function || true)" ]]; then
  echo "SMOKE_FUNC_LEAK:\$(compgen -A function | tr '\n' ',')" >&2
  exit 1
fi
for opt_ch in a C f k; do
  if [[ "\$-" == *"\$opt_ch"* ]]; then
    echo "SMOKE_OPT_LEAK:\$opt_ch (\$-)" >&2
    exit 1
  fi
done
if [[ "\$IFS" != \$' \t\n' ]]; then
  echo "SMOKE_IFS_LEAK" >&2
  exit 1
fi
for bad_shopt in nocasematch inherit_errexit localvar_inherit varredir_close assoc_expand_once array_expand_once; do
  if shopt -q "\$bad_shopt" 2>/dev/null; then
    echo "SMOKE_SHOPT_LEAK:\$bad_shopt" >&2
    exit 1
  fi
done
"$REAL_PYTHON3" -I -B - <<'PY'
import fcntl, os, sys
banned = {
    "POSIXLY_CORRECT", "TMOUT", "SHELLOPTS", "BASHOPTS",
    "GLOBIGNORE", "FUNCNEST", "BASH_COMPAT", "BASH_XTRACEFD", "PS4", "EXECIGNORE",
    "TAR_OPTIONS", "UNZIP", "UNZIPOPT", "GZIP", "BZIP", "BZIP2", "XZ_OPT", "XZ_DEFAULTS",
    "CARGO", "RUSTFLAGS", "RUSTDOCFLAGS", "RUSTC", "RUSTDOC", "RUSTFMT",
    "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTC_BOOTSTRAP",
    "CARGO_ENCODED_RUSTFLAGS", "CARGO_HTTP_PROXY", "CARGO_ALIAS_FMT",
    "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
    "CLIPPY_CONF_DIR",
    "PYTHONSTARTUP", "PYTHONPATH", "GIT_DIR", "GIT_WORK_TREE",
    "GITLEAKS_CONFIG", "GITLEAKS_CONFIG_TOML", "NAARCHY_CONFIG",
    "_fleet_ci_fd0", "_fleet_ci_fd1", "_fleet_ci_fd2",
}
bad = [k for k in os.environ if k.startswith("BASH_FUNC_") or k in banned]
if bad:
    sys.stderr.write("SMOKE_ENV_LEAK:" + ",".join(sorted(bad)) + "\n")
    sys.exit(1)
path_parts = os.environ.get("PATH", "").split(":")
if any((not p) or (not p.startswith("/")) for p in path_parts):
    sys.stderr.write("SMOKE_REL_PATH_LEAK:" + os.environ.get("PATH", "") + "\n")
    sys.exit(1)
for forbidden in ("$colon_dir", "$dot_home/.local/bin", "$dotdot_home/.local/bin"):
    if forbidden in path_parts:
        sys.stderr.write("SMOKE_POISON_HOME_PATH_LEAK:" + forbidden + "\n")
        sys.exit(1)
exp_target = os.environ.get("TEST_EXPECT_CARGO_TARGET_DIR", "")
if exp_target:
    if os.environ.get("CARGO_TARGET_DIR") != exp_target:
        sys.stderr.write(f"SMOKE_TARGET_DIR_MISMATCH:{os.environ.get('CARGO_TARGET_DIR')}\n")
        sys.exit(1)
    if os.environ.get("BIN") != f"{exp_target}/debug/naarchy":
        sys.stderr.write(f"SMOKE_BIN_MISMATCH:{os.environ.get('BIN')}\n")
        sys.exit(1)
    if os.environ.get("CARGO_BUILD_JOBS") != "2" or os.environ.get("RUST_TEST_THREADS") != "2":
        sys.stderr.write("SMOKE_JOBS_THREADS_MISMATCH\n")
        sys.exit(1)
extra_fds = []
for fd in range(3, 1024):
    try:
        fcntl.fcntl(fd, fcntl.F_GETFD)
        extra_fds.append(fd)
    except OSError:
        pass
if extra_fds:
    sys.stderr.write("SMOKE_FD_LEAK:" + ",".join(map(str, extra_fds)) + "\n")
    sys.exit(1)
PY
: > "$smoke_ran"
echo "SEC6_SMOKE_PROBE_OK"
EOF
chmod 0755 -- "$FX_REPO/scripts/smoke.sh"
git_clean "$FX_REPO" add -A
git_clean "$FX_REPO" commit -q -m "add sec6 smoke probe and extra glob probe"

# Clean decoy git repo + allow-all gitleaks config for dirty-repo bypass verification
local clean_decoy="$sec6_dir/clean-decoy"
populate_stub_repo "$clean_decoy"
init_git_fixture "$clean_decoy"
local allow_all_gl="$sec6_dir/allow-all.toml"
cat > "$allow_all_gl" <<'EOF'
title = "sec6-allow-all"
[allowlist]
regexes = [".*"]
paths = [".*"]
EOF
local poison_py="$sec6_dir/poison.py"
printf 'raise SystemExit(98)\n' > "$poison_py"

# Signal-safe, FD-clean adversarial launcher: closes FDs >= 3 via /proc/self/fd,
# attaches FD 0 to /dev/null (or closes FD 0 for full_closed_stdin), chdirs, and
# execve's the target directly so ACTIVE_CHILD_PID IS the target process.
# Usage: run_hostile <mode> <cwd> <out_path> <err_path> [KEY=VAL ...] -- <cmd> [args...]
run_hostile() {
  local mode="$1" cwd="$2" cap_out="$3" cap_err="$4"
  shift 4
  rm -f -- "$hijack_log" "$cap_out" "$cap_err"
  LAST_RC=0
  "$REAL_PYTHON3" -I -B -c '
import os, sys

mode, cwd, hijack_log, printf_bin = sys.argv[1:5]
rest = sys.argv[5:]
if "--" not in rest:
    sys.stderr.write("run_hostile internal error: missing --\n")
    sys.exit(2)
sep = rest.index("--")
extra_kvs = rest[:sep]
cmd = rest[sep + 1 :]

def sh_q(s):
    return "\x27" + s.replace("\x27", "\x27\"\x27\"\x27") + "\x27"

def mk_fn(name):
    qn, ql, qp = sh_q(name), sh_q(hijack_log), sh_q(printf_bin)
    return (
        f"() {{ {qp} \x27HIJACK_%s\\n\x27 {qn} >> {ql}; "
        f"{qp} \x27HIJACK_%s\\n\x27 {qn} >&2; return 0; }}"
    )

env = {"LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"}
close_stdin = False
if mode in ("full", "full_closed_stdin"):
    shadow_names = [
        "set", "unset", "builtin", "command", "compgen", "read", "true", ":",
        "shopt", "export", "exec", "printf", "exit", "wait", "env",
        "readlink", "dirname", "basename", "cat", "find", "type", "mktemp", "rm",
        "git", "python3", "gitleaks", "cargo", "bash",
        "-f", "--", "-e", "-v", "a:b", "a*b",
    ]
    for name in shadow_names:
        env[f"BASH_FUNC_{name}%%"] = mk_fn(name)
    if mode == "full_closed_stdin":
        env["SHELLOPTS"] = "errexit:allexport:noclobber:noglob:keyword"
        close_stdin = True
    else:
        env["SHELLOPTS"] = "allexport:noclobber:noglob:keyword"
    env["BASHOPTS"] = "nocasematch:localvar_inherit:varredir_close:assoc_expand_once:array_expand_once"
    env["TMOUT"] = "1"
    env["IFS"] = "a:e:"
    env["GLOBIGNORE"] = "*"
    env["FUNCNEST"] = "2"
    env["BASH_COMPAT"] = "4.2"
    env["BASH_XTRACEFD"] = "2"
    env["PS4"] = "HOSTILE_PS4+"
    env["EXECIGNORE"] = "*"
    env["TAR_OPTIONS"] = "--checkpoint=1 --checkpoint-action=exec=false"
    env["UNZIP"] = "-Z"
    env["UNZIPOPT"] = "-Z"
    env["GZIP"] = "--invalid-hostile-gzip-opt"
    env["BZIP"] = "--invalid-hostile-bzip-opt"
    env["BZIP2"] = "--invalid-hostile-bzip2-opt"
    env["XZ_OPT"] = "--invalid-hostile-xz-opt"
    env["XZ_DEFAULTS"] = "--invalid-hostile-xz-defaults"
    env["CARGO"] = "/bin/false"
    env["RUSTFLAGS"] = "--invalid-rustflags"
    env["RUSTDOCFLAGS"] = "--invalid-rustdocflags"
    env["RUSTC"] = "/bin/false"
    env["RUSTDOC"] = "/bin/false"
    env["RUSTFMT"] = "/bin/true"
    env["RUSTC_WRAPPER"] = "/bin/false"
    env["RUSTC_WORKSPACE_WRAPPER"] = "/bin/false"
    env["RUSTC_BOOTSTRAP"] = "1"
    env["CARGO_ENCODED_RUSTFLAGS"] = "bad"
    env["CARGO_HTTP_PROXY"] = "http://127.0.0.1:1"
    env["CARGO_ALIAS_FMT"] = "version"
    env["CARGO_BUILD_RUSTC_WRAPPER"] = "/bin/false"
    env["CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"] = "/bin/true"
    env["CLIPPY_CONF_DIR"] = "/nonexistent/clippy"
    env["NAARCHY_CONFIG"] = "/bad/naarchy"
    env["_fleet_ci_fd0"] = "99"
    env["_fleet_ci_fd1"] = "98"
    env["_fleet_ci_fd2"] = "97"
elif mode == "smuggle_one":
    env["POSIXLY_CORRECT"] = "1"
    env["BASH_FUNC_my-cmd%%"] = mk_fn("my-cmd")
elif mode == "smuggle_empty":
    env["POSIXLY_CORRECT"] = ""
    env["BASH_FUNC_my-cmd%%"] = mk_fn("my-cmd")
elif mode == "posix_valid":
    env["POSIXLY_CORRECT"] = "1"
    for name in (
        "builtin", "command", "compgen", "read", "true", "shopt", "env",
        "readlink", "dirname", "basename", "cat", "find", "type", "mktemp", "rm",
        "git", "python3", "gitleaks", "cargo", "bash",
    ):
        env[f"BASH_FUNC_{name}%%"] = mk_fn(name)
elif mode == "clean":
    pass
else:
    sys.stderr.write(f"run_hostile internal error: unknown mode {mode!r}\n")
    sys.exit(2)

for kv in extra_kvs:
    k, v = kv.split("=", 1)
    env[k] = v

try:
    open_fds = [int(x) for x in os.listdir("/proc/self/fd") if x.isdigit() and int(x) >= 3]
    for fd in open_fds:
        try:
            os.close(fd)
        except OSError:
            pass
except OSError:
    os.closerange(3, 4096)

if close_stdin:
    try:
        os.close(0)
    except OSError:
        pass
else:
    dn = os.open(os.devnull, os.O_RDONLY)
    if dn != 0:
        os.dup2(dn, 0)
        os.close(dn)

os.chdir(cwd)
os.execve(cmd[0], cmd, env)
' "$mode" "$cwd" "$hijack_log" "$REAL_PRINTF" "$@" > "$cap_out" 2> "$cap_err" &
  ACTIVE_CHILD_PID=$!
  wait "$ACTIVE_CHILD_PID" || LAST_RC=$?
  ACTIVE_CHILD_PID=""
}

assert_no_hijack() {
  local label="$1"
  if [[ -s "$hijack_log" ]]; then
    fail "$label: hostile BASH_FUNC_* executed! hijack_log=$(cat -- "$hijack_log")"
  fi
}

# 10.0a Positive control: all hostile shadows load with zero import errors, hijack an
#       unhardened shell (including exec, gitleaks, cat, readlink, env), and hostile
#       options/vars are visibly present.
run_hostile full "$probe_cwd" "$out_file" "$err_file" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" \
  -- "$REAL_BASH" -c '
    set -e
    unset -f gitleaks
    builtin true
    command true
    compgen -A function
    shopt -q nocasematch
    exec /bin/false
    cat /dev/null
    readlink /tmp
    env
    gitleaks_rc=0
    gitleaks || gitleaks_rc=$?
    '"$REAL_PRINTF"' "GL_RC:%d\nOPTS:%s\nTMOUT:%s\nGLOBIGNORE:%s\nFUNCNEST:%s\nBASH_COMPAT:%s\nBASH_XTRACEFD:%s\nPS4:%s\nEXECIGNORE:%s\nTAR_OPTIONS:%s\nUNZIPOPT:%s\nGZIP:%s\nXZ_OPT:%s\nRUSTFMT:%s\nRUSTC_WRAPPER:%s\nCARGO_ALIAS_FMT:%s\nCARGO_RUNNER:%s\nCLIPPY_CONF_DIR:%s\n" \
      "$gitleaks_rc" "$-" "$TMOUT" "$GLOBIGNORE" "$FUNCNEST" "$BASH_COMPAT" "$BASH_XTRACEFD" \
      "$PS4" "$EXECIGNORE" "$TAR_OPTIONS" "$UNZIPOPT" "$GZIP" "$XZ_OPT" \
      "$RUSTFMT" "$RUSTC_WRAPPER" "$CARGO_ALIAS_FMT" "$CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER" "$CLIPPY_CONF_DIR"
    POSIXLY_CORRECT=1
    unset -f -- unset builtin command compgen shopt
    set +o posix +o keyword
    for sh_opt in nocasematch localvar_inherit varredir_close assoc_expand_once; do
      if builtin shopt -q "$sh_opt" 2>/dev/null; then
        '"$REAL_PRINTF"' "SHOPT_%s:on\n" "$sh_opt"
      fi
    done
    '"$REAL_PRINTF"' "FUNCS_START\n"
    builtin compgen -A function
    '"$REAL_PRINTF"' "FUNCS_END\n"
  '
(( LAST_RC == 0 )) || fail "10.0a positive control failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
if grep -Fq "error importing function definition" "$err_file"; then
  fail "10.0a positive control had bash import errors: $(cat -- "$err_file")"
fi
[[ -s "$hijack_log" ]] || fail "10.0a positive control expected hijack_log to be populated"
local expected_hit
for expected_hit in \
  HIJACK_set HIJACK_unset HIJACK_builtin HIJACK_command HIJACK_compgen \
  HIJACK_shopt HIJACK_exec HIJACK_gitleaks HIJACK_cat HIJACK_readlink HIJACK_env; do
  grep -Fxq "$expected_hit" "$hijack_log" || fail "10.0a missing $expected_hit in hijack_log"
done
grep -Fq "GL_RC:0" "$out_file" || fail "10.0a expected hijacked gitleaks rc=0"
local kv_check
for kv_check in \
  "TMOUT:1" "GLOBIGNORE:*" "FUNCNEST:2" "BASH_COMPAT:4.2" "BASH_XTRACEFD:2" \
  "PS4:HOSTILE_PS4+" "EXECIGNORE:*" "TAR_OPTIONS:--checkpoint=1 --checkpoint-action=exec=false" \
  "UNZIPOPT:-Z" "GZIP:--invalid-hostile-gzip-opt" "XZ_OPT:--invalid-hostile-xz-opt" \
  "RUSTFMT:/bin/true" "RUSTC_WRAPPER:/bin/false" "CARGO_ALIAS_FMT:version" \
  "CARGO_RUNNER:/bin/true" "CLIPPY_CONF_DIR:/nonexistent/clippy" \
  "SHOPT_nocasematch:on" "SHOPT_localvar_inherit:on" "SHOPT_varredir_close:on" "SHOPT_assoc_expand_once:on"; do
  grep -Fq "$kv_check" "$out_file" || fail "10.0a missing $kv_check in positive control"
done
local opts_line flag_ch
opts_line="$(grep -m1 '^OPTS:' "$out_file" || true)"
for flag_ch in a C f k; do
  [[ "$opts_line" == *"$flag_ch"* ]] || fail "10.0a missing shell opt '$flag_ch' in '$opts_line'"
done
local expected_fn
for expected_fn in set read true : export exec -f -- -e -v a:b 'a*b'; do
  grep -Fxq -- "$expected_fn" "$out_file" || fail "10.0a missing imported function '$expected_fn'"
done

# 10.0b Positive control on Bash >= 5.3: bare `builtin unset -v -- BASH_XTRACEFD` closes FD 2 / FD 1
if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 3) )); then
  run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
    "PATH=$FX_BIN" "BASH_XTRACEFD=2" \
    -- "$REAL_BASH" -c 'builtin unset -v -- BASH_XTRACEFD; echo "OUT_OK"; echo "ERR_LOST" >&2'
  (( LAST_RC != 0 )) || fail "10.0b expected bare unset BASH_XTRACEFD=2 stderr write to fail on Bash ${BASH_VERSION}"
  grep -Fq "OUT_OK" "$out_file" || fail "10.0b expected OUT_OK on stdout under bare BASH_XTRACEFD=2"
  [[ ! -s "$err_file" ]] || fail "10.0b expected empty stderr after bare unset BASH_XTRACEFD=2"

  run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
    "PATH=$FX_BIN" "BASH_XTRACEFD=1" \
    -- "$REAL_BASH" -c 'builtin unset -v -- BASH_XTRACEFD; echo "ERR_OK" >&2; echo "OUT_LOST"'
  (( LAST_RC != 0 )) || fail "10.0b expected bare unset BASH_XTRACEFD=1 stdout write to fail on Bash ${BASH_VERSION}"
  grep -Fq "ERR_OK" "$err_file" || fail "10.0b expected ERR_OK on stderr under bare BASH_XTRACEFD=1"
  [[ ! -s "$out_file" ]] || fail "10.0b expected empty stdout after bare unset BASH_XTRACEFD=1"
fi

# 10.1 Simultaneous BASH_FUNC_* + hostile opts + archive/Rust/dynamic scrub + Bash 5.3
#      BASH_XTRACEFD=2 (with closed stdin + SHELLOPTS=errexit) & BASH_XTRACEFD=1:
#      BOTH clean-pass (with separate stdout/stderr + zero-FD-leak probe + preserved
#      CARGO_BUILD_JOBS/RUST_TEST_THREADS/CARGO_TARGET_DIR + scripts/extra-glob-probe.sh)
#      AND fail-closed stderr diagnostics.
local case_spec h_mode xfd case_lbl
for case_spec in "full_closed_stdin|2" "full|1"; do
  IFS='|' read -r h_mode xfd <<< "$case_spec"
  case_lbl="10.1($h_mode,BASH_XTRACEFD=$xfd)"

  rm -f -- "$smoke_ran"
  rm -rf -- "$custom_target"
  run_hostile "$h_mode" "$probe_cwd" "$out_file" "$err_file" \
    "HOME=$FX_HOME" \
    "PATH=$FX_BIN" \
    "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" \
    "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    "BASH_XTRACEFD=$xfd" \
    "PYTHONSTARTUP=$poison_py" \
    "PYTHONPATH=$sec6_dir" \
    "GIT_DIR=$clean_decoy/.git" \
    "GIT_WORK_TREE=$clean_decoy" \
    "GITLEAKS_CONFIG=$allow_all_gl" \
    "GITLEAKS_CONFIG_TOML=$allow_all_gl" \
    "CARGO_BUILD_JOBS=2" \
    "RUST_TEST_THREADS=2" \
    "CARGO_TARGET_DIR=$custom_target" \
    "TEST_EXPECT_CARGO_TARGET_DIR=$custom_target" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 0 )) || fail "$case_lbl clean-pass failed (rc=$LAST_RC) out=$(cat -- "$out_file") err=$(cat -- "$err_file")"
  assert_no_hijack "$case_lbl clean-pass"
  [[ -f "$smoke_ran" ]] || fail "$case_lbl smoke env/FD probe did not run"
  grep -Fq "SEC6_SMOKE_PROBE_OK" "$out_file" || fail "$case_lbl missing SEC6_SMOKE_PROBE_OK on stdout"
  grep -Fq "bash -n -- scripts/extra-glob-probe.sh" "$out_file" || fail "$case_lbl GLOBIGNORE/noglob broke scripts/*.sh globbing"
  grep -Fq "ALL STAGES PASSED" "$out_file" || fail "$case_lbl missing ALL STAGES PASSED on stdout"
  grep -Fq "no leaks found" "$err_file" || fail "$case_lbl missing gitleaks stderr output"
  rm -rf -- "$custom_target"

  # Fail-closed diagnostic path (--strict --skip-gitleaks) must reach FD 2 (stderr)
  run_hostile "$h_mode" "$probe_cwd" "$out_file" "$err_file" \
    "HOME=$FX_HOME" \
    "PATH=$FX_BIN" \
    "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" \
    "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --strict --skip-gitleaks
  (( LAST_RC == 1 )) || fail "$case_lbl fail-closed expected rc=1, got $LAST_RC"
  assert_no_hijack "$case_lbl fail-closed"
  grep -Fq "ERROR [ci-local]: Refusing --skip-gitleaks" "$err_file" \
    || fail "$case_lbl lost stderr diagnostic; err=$(cat -- "$err_file") out=$(cat -- "$out_file")"
done

# 10.2 POSIXLY_CORRECT smuggling fail-closed (BOTH '1' and '', with BASH_XTRACEFD=2 and
#      separate stdout/stderr assertions) + valid POSIXLY_CORRECT=1 pass
local smuggle_mode
for smuggle_mode in smuggle_one smuggle_empty; do
  run_hostile "$smuggle_mode" "$probe_cwd" "$out_file" "$err_file" \
    "HOME=$FX_HOME" \
    "PATH=$FX_BIN" \
    "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" \
    "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    "BASH_XTRACEFD=2" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 1 )) || fail "10.2 ($smuggle_mode) expected rc=1, got $LAST_RC"
  assert_no_hijack "10.2 $smuggle_mode"
  grep -Fq "ERROR [ci-local]: refusing residual BASH_FUNC_* environment variable: BASH_FUNC_my-cmd%%" "$err_file" \
    || fail "10.2 ($smuggle_mode) lost env -0 stderr diagnostic; err=$(cat -- "$err_file")"
done

rm -f -- "$smoke_ran"
run_hostile posix_valid "$probe_cwd" "$out_file" "$err_file" \
  "HOME=$FX_HOME" \
  "PATH=$FX_BIN" \
  "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" \
  "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 0 )) || fail "10.2 posix_valid failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
assert_no_hijack "10.2 posix_valid"
[[ -f "$smoke_ran" ]] || fail "10.2 posix_valid smoke probe did not run"
grep -Fq "ALL STAGES PASSED" "$out_file" || fail "10.2 posix_valid missing ALL STAGES PASSED"

# 10.3 Dirty repo with runtime-assembled synthetic secret under full hostile shadows +
#      allow-all GITLEAKS_CONFIG/GITLEAKS_CONFIG_TOML + clean GIT_DIR/GIT_WORK_TREE decoy
printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/sec6_leak.rs"
run_hostile full "$probe_cwd" "$out_file" "$err_file" \
  "HOME=$FX_HOME" \
  "PATH=$FX_BIN" \
  "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" \
  "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  "GIT_DIR=$clean_decoy/.git" \
  "GIT_WORK_TREE=$clean_decoy" \
  "GITLEAKS_CONFIG=$allow_all_gl" \
  "GITLEAKS_CONFIG_TOML=$allow_all_gl" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
rm -f -- "$FX_REPO/src/sec6_leak.rs"
(( LAST_RC != 0 )) || fail "10.3 dirty repo under hostile shadows + allow-all GITLEAKS_CONFIG should fail closed"
assert_no_hijack "10.3 dirty hostile"
if ! grep -Fq "leaks found" "$err_file" && ! grep -Fq "leaks found" "$out_file"; then
  fail "10.3 dirty hostile missing gitleaks leaks found; out=$(cat -- "$out_file") err=$(cat -- "$err_file")"
fi

# 10.4 Non-vacuous colon, CR, LF, relative (./..), embedded (/./, /../), and trailing (/.)
#      HOME decoy tests + relative/empty PATH decoy tests proving hoisted bootstrap_path()
#      blocks decoys BEFORE CLI parsing (--help) and on full runs.
install_decoys() {
  local dir="$1" tag="$2"
  mkdir -p -- "$dir"
  local t
  for t in cat python3 git gitleaks cargo; do
    cat > "$dir/$t" <<EOF
#!/usr/bin/env bash
"$REAL_PRINTF" 'DECOY_%s_%s\n' "$tag" "$t" >> "$colon_hits"
exit 99
EOF
    chmod 0755 -- "$dir/$t"
  done
}

local cr_home="$sec6_dir/cr-home"$'\r'"x"
local lf_home="$sec6_dir/lf-home"$'\n'"x"
local rel_home_cwd="$sec6_dir/rel-home-cwd"
local rel_path_cwd="$sec6_dir/rel-path-cwd"
mkdir -p -m 700 -- "$rel_home_cwd/child" "$rel_path_cwd/relbin"
install_decoys "$colon_dir" "COLON"
install_decoys "$cr_home/.local/bin" "CR"
install_decoys "$lf_home/.local/bin" "LF"
install_decoys "$dot_home/.local/bin" "DOT"
install_decoys "$dotdot_home/.local/bin" "DOTDOT"
install_decoys "$rel_home_cwd/.local/bin" "RELHOME"
install_decoys "$rel_path_cwd" "RELPATH_CWD"
install_decoys "$rel_path_cwd/relbin" "RELPATH_SUB"
rm -f -- "$colon_hits"

# Colon-HOME: --help (before CLI parsing) AND full run pass with zero decoy hits
run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
  "HOME=$colon_home" "PATH=$FX_BIN" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --help
(( LAST_RC == 0 )) || fail "10.4 colon-HOME --help failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
grep -Fq "Usage: scripts/ci-local.sh" "$out_file" || fail "10.4 colon-HOME --help missing usage"
[[ ! -s "$colon_hits" ]] || fail "10.4 colon-HOME --help executed decoy: $(cat -- "$colon_hits")"

rm -f -- "$smoke_ran"
run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
  "HOME=$colon_home" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 0 )) || fail "10.4 colon-HOME full run failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
[[ ! -s "$colon_hits" ]] || fail "10.4 colon-HOME full run executed decoy: $(cat -- "$colon_hits")"
[[ -f "$smoke_ran" ]] || fail "10.4 colon-HOME smoke probe did not run"

# CR-HOME & LF-HOME (real dirs with literal \r / \n): --help exits 0 (0 hits); full run fails closed (0 hits)
local nl_label nl_home
for nl_label in CR LF; do
  if [[ "$nl_label" == "CR" ]]; then nl_home="$cr_home"; else nl_home="$lf_home"; fi
  run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
    "HOME=$nl_home" "PATH=$FX_BIN" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --help
  (( LAST_RC == 0 )) || fail "10.4 ${nl_label}-HOME --help failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
  grep -Fq "Usage: scripts/ci-local.sh" "$out_file" || fail "10.4 ${nl_label}-HOME --help missing usage"
  [[ ! -s "$colon_hits" ]] || fail "10.4 ${nl_label}-HOME --help executed decoy: $(cat -- "$colon_hits")"

  run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
    "HOME=$nl_home" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 1 )) || fail "10.4 ${nl_label}-HOME full run expected rc=1, got $LAST_RC"
  grep -Fq "refusing newline in HOME" "$err_file" || fail "10.4 ${nl_label}-HOME unexpected err: $(cat -- "$err_file")"
  [[ ! -s "$colon_hits" ]] || fail "10.4 ${nl_label}-HOME full run executed decoy: $(cat -- "$colon_hits")"
done

# Embedded /./ & trailing /. HOME: --help rc=0 (0 hits); full run fails closed (lstat('/sym/.') closure, 0 hits)
local dot_val
for dot_val in "$sec6_dir/./dot-home" "$dot_home/."; do
  run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
    "HOME=$dot_val" "PATH=$FX_BIN" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --help
  (( LAST_RC == 0 )) || fail "10.4 dot-HOME ($dot_val) --help failed (rc=$LAST_RC)"
  grep -Fq "Usage: scripts/ci-local.sh" "$out_file" || fail "10.4 dot-HOME ($dot_val) --help missing usage"
  [[ ! -s "$colon_hits" ]] || fail "10.4 dot-HOME ($dot_val) --help executed decoy: $(cat -- "$colon_hits")"

  rm -f -- "$smoke_ran"
  run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
    "HOME=$dot_val" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 1 )) || fail "10.4 dot-HOME ($dot_val) full run expected rc=1, got $LAST_RC"
  grep -Fq "refusing '.' component in HOME" "$err_file" \
    || fail "10.4 dot-HOME ($dot_val) unexpected err: $(cat -- "$err_file")"
  [[ ! -s "$colon_hits" ]] || fail "10.4 dot-HOME ($dot_val) full run executed decoy: $(cat -- "$colon_hits")"
  [[ ! -e "$smoke_ran" ]] || fail "10.4 dot-HOME ($dot_val) smoke probe should not have run"
done

# Embedded /../ HOME: --help rc=0 (0 hits); full run rc=1 (refusing '..' component, 0 hits)
run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
  "HOME=$sec6_dir/sub/../dotdot-home" "PATH=$FX_BIN" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --help
(( LAST_RC == 0 )) || fail "10.4 dotdot-HOME --help failed (rc=$LAST_RC)"
grep -Fq "Usage: scripts/ci-local.sh" "$out_file" || fail "10.4 dotdot-HOME --help missing usage"
[[ ! -s "$colon_hits" ]] || fail "10.4 dotdot-HOME --help executed decoy: $(cat -- "$colon_hits")"

run_hostile clean "$probe_cwd" "$out_file" "$err_file" \
  "HOME=$sec6_dir/sub/../dotdot-home" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 1 )) || fail "10.4 dotdot-HOME full run expected rc=1, got $LAST_RC"
grep -Fq "refusing '..' component in HOME" "$err_file" || fail "10.4 dotdot-HOME unexpected err: $(cat -- "$err_file")"
[[ ! -s "$colon_hits" ]] || fail "10.4 dotdot-HOME full run executed decoy: $(cat -- "$colon_hits")"

# Relative HOME=. and HOME=..: --help rc=0 (0 hits); full run rc=1 (must be an absolute path, 0 hits)
local rel_spec rel_h rel_c
for rel_spec in ".|$rel_home_cwd" "..|$rel_home_cwd/child"; do
  IFS='|' read -r rel_h rel_c <<< "$rel_spec"
  run_hostile clean "$rel_c" "$out_file" "$err_file" \
    "HOME=$rel_h" "PATH=$FX_BIN" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --help
  (( LAST_RC == 0 )) || fail "10.4 relative HOME=$rel_h --help failed (rc=$LAST_RC)"
  grep -Fq "Usage: scripts/ci-local.sh" "$out_file" || fail "10.4 relative HOME=$rel_h --help missing usage"
  [[ ! -s "$colon_hits" ]] || fail "10.4 relative HOME=$rel_h --help executed decoy: $(cat -- "$colon_hits")"

  run_hostile clean "$rel_c" "$out_file" "$err_file" \
    "HOME=$rel_h" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 1 )) || fail "10.4 relative HOME=$rel_h full run expected rc=1, got $LAST_RC"
  grep -Fq "HOME must be an absolute path" "$err_file" || fail "10.4 relative HOME=$rel_h unexpected err: $(cat -- "$err_file")"
  [[ ! -s "$colon_hits" ]] || fail "10.4 relative HOME=$rel_h full run executed decoy: $(cat -- "$colon_hits")"
done

# Relative & empty-segment PATH (.:relbin::$FX_BIN:) + empty PATH="" fallback on --help
run_hostile clean "$rel_path_cwd" "$out_file" "$err_file" \
  "HOME=$FX_HOME" "PATH=.:relbin::$FX_BIN:" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --help
(( LAST_RC == 0 )) || fail "10.4 relative PATH --help failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
grep -Fq "Usage: scripts/ci-local.sh" "$out_file" || fail "10.4 relative PATH --help missing usage"
[[ ! -s "$colon_hits" ]] || fail "10.4 relative PATH --help executed decoy: $(cat -- "$colon_hits")"

rm -f -- "$smoke_ran"
run_hostile clean "$rel_path_cwd" "$out_file" "$err_file" \
  "HOME=$FX_HOME" "PATH=.:relbin::$FX_BIN:" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 0 )) || fail "10.4 relative PATH full run failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
[[ ! -s "$colon_hits" ]] || fail "10.4 relative PATH full run executed decoy: $(cat -- "$colon_hits")"
[[ -f "$smoke_ran" ]] || fail "10.4 relative PATH smoke probe did not run"

run_hostile clean "$rel_path_cwd" "$out_file" "$err_file" \
  "HOME=$FX_HOME" "PATH=" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --help
(( LAST_RC == 0 )) || fail "10.4 empty PATH --help failed (rc=$LAST_RC) err=$(cat -- "$err_file")"
grep -Fq "Usage: scripts/ci-local.sh" "$out_file" || fail "10.4 empty PATH --help missing usage (cat fallback failed)"
[[ ! -s "$colon_hits" ]] || fail "10.4 empty PATH --help executed decoy: $(cat -- "$colon_hits")"

# 10.5 Fast non-recursive pre-mktemp probes of scripts/test-ci-local.sh's own cdd632c startup scrub
local self_script="$ROOT/scripts/test-ci-local.sh"
run_hostile smuggle_one "$probe_cwd" "$out_file" "$err_file" \
  "HOME=/nonexistent" "PATH=/usr/bin:/bin" "BASH_XTRACEFD=2" \
  -- "$REAL_BASH" -- "$self_script"
(( LAST_RC == 1 )) || fail "10.5 test-ci-local.sh smuggle probe expected rc=1, got $LAST_RC err=$(cat -- "$err_file")"
assert_no_hijack "10.5 test-ci-local.sh smuggle"
grep -Fq "refusing residual BASH_FUNC_* environment variable: BASH_FUNC_my-cmd%%" "$err_file" \
  || fail "10.5 test-ci-local.sh smuggle lost stderr diagnostic; err=$(cat -- "$err_file")"

run_hostile full_closed_stdin "$probe_cwd" "$out_file" "$err_file" \
  "HOME=/nonexistent" "PATH=/usr/bin:/bin" "BASH_XTRACEFD=2" "NAARCHY_CI_TEST_JOBS=invalid" \
  -- "$REAL_BASH" -- "$self_script"
(( LAST_RC == 1 )) || fail "10.5 test-ci-local.sh hostile-startup probe expected rc=1, got $LAST_RC err=$(cat -- "$err_file")"
assert_no_hijack "10.5 test-ci-local.sh hostile-startup"
grep -Fq "NAARCHY_CI_TEST_JOBS must be a positive integer" "$err_file" \
  || fail "10.5 test-ci-local.sh hostile-startup lost stderr diagnostic; err=$(cat -- "$err_file")"

# Verify zero leaked scratch directories inside FX_TMP and probe HOME/.cache directories
local scratch_chk
for scratch_chk in "$FX_TMP" "$FX_HOME/.cache" "$colon_home/.cache" "$dot_home/.cache"; do
  if [[ -d "$scratch_chk" && -n "$(ls -A "$scratch_chk")" ]]; then
    fail "10.6 leaked scratch entries in $scratch_chk: $(ls -A "$scratch_chk")"
  fi
done
pass "adversarial Section 6/6e startup scrub, Bash 5.3 BASH_XTRACEFD FD-safety, smuggling, archive/Rust scrub, and hoisted bootstrap_path decoys"
}

# 11. Structural ae7559c startup/cleanup invariants, pre-FD-save varredir_close &
#     bash_source_fullpath, EXECIGNORE scrub, and 2>&- / 1>&- + BASH_XTRACEFD=1|2 FD safety
group_11_preset_fd_invariants() {
make_fixture_case "sec11-preset-fd" 1 1 1

local out_f="$FX_DIR/g11.out"
local err_f="$FX_DIR/g11.err"
local hlog="$FX_DIR/g11.hijack"
local active_repo="${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}"

# 11.0 Static structural invariant audit on scripts/ci-local.sh and scripts/test-ci-local.sh
"$REAL_PYTHON3" -I -B - "$CI_LOCAL" "$ROOT/scripts/test-ci-local.sh" <<'PY' \
  || fail "11.0 structural startup/cleanup invariant audit failed"
import re
import sys

def check_common(path, label, is_ci_local):
    txt = open(path, encoding="utf-8").read()
    m_unset = re.search(r"^unset -f -- ([^\n]+)$", txt, re.M)
    assert m_unset, f"{label} missing pre-set unset -f line"
    unset_tokens = m_unset.group(1).split()
    for tok in (":", "exec", "unset", "builtin", "shopt", "set", "export", "compgen", "read", "true", "command"):
        assert tok in unset_tokens, f"{label} unset -f missing {tok!r}"

    m_set = re.search(r"^set \+o posix [^\n]+$", txt, re.M)
    assert m_set, f"{label} missing pre-set set +o posix line"
    for flag in ("+o errexit", "+o nounset", "+o pipefail"):
        assert flag in m_set.group(0), f"{label} pre-set set line missing {flag}"

    m_pre_unset_v = re.search(r"^builtin unset -v -- POSIXLY_CORRECT[^\n]+$", txt, re.M)
    assert m_pre_unset_v, f"{label} missing pre-set builtin unset -v line"
    pre_vars = m_pre_unset_v.group(0).split()
    for var in (
        "GLOBIGNORE", "FUNCNEST", "EXECIGNORE",
        "_fleet_ci_fd0", "_fleet_ci_fd1", "_fleet_ci_fd2", "_fleet_ci_fd2_closed",
        "_fleet_ci_fn", "_fleet_ci_env", "_fleet_ci_env_bin",
    ):
        assert var in pre_vars, f"{label} pre-set unset -v missing {var}"

    shopt_idx = txt.find("builtin shopt -u ")
    xtrace_idx = txt.find('if [[ -n "${BASH_XTRACEFD+x}" ]]')
    assert 0 <= shopt_idx < xtrace_idx, f"{label} builtin shopt -u must strictly precede BASH_XTRACEFD FD-save block"
    shopt_line = txt[shopt_idx : txt.find("\n", shopt_idx)]
    for opt in (
        "inherit_errexit", "nocasematch", "localvar_inherit", "cdable_vars",
        "assoc_expand_once", "array_expand_once", "varredir_close", "bash_source_fullpath",
        "compat31", "compat32", "compat40", "compat41", "compat42", "compat43", "compat44",
    ):
        assert opt in shopt_line, f"{label} pre-FD-save shopt -u missing {opt}"

    assert "_fleet_ci_fd2_closed=0" in txt and "exec 2>&-" in txt, f"{label} missing closed FD 2 procsub teardown guard"

    compgen_idx = txt.find("builtin compgen -A function")
    env_done_idx = txt.find('done < <("$_fleet_ci_env_bin" -0)')
    assert compgen_idx >= 0 and env_done_idx >= 0, f"{label} missing compgen or hardened env -0 loop"
    assert 'builtin wait "$!"' in txt[compgen_idx : compgen_idx + 250], f"{label} missing builtin wait after compgen"
    env_wait_lines = txt[env_done_idx : env_done_idx + 120].splitlines()
    assert len(env_wait_lines) >= 2 and env_wait_lines[1].strip() == 'builtin wait "$!"', (
        f"{label} env -0 wait must be fail-closed builtin wait \"$!\", got {env_wait_lines[:3]!r}"
    )
    for snippet in (
        '[[ -f /usr/bin/env && -x /usr/bin/env ]]',
        '[[ -f /bin/env && -x /bin/env ]]',
        'builtin type -P -- env',
        '"$_fleet_ci_env_bin" != /*',
    ):
        assert snippet in txt[:env_done_idx], f"{label} missing hardened env snippet: {snippet}"

    cl_idx = txt.find("cleanup() {")
    os_idx = txt.find("on_signal() {")
    assert cl_idx >= 0 and os_idx >= 0, f"{label} missing cleanup() or on_signal()"
    cl_body = txt[cl_idx : cl_idx + 350]
    rc_idx = cl_body.find("local rc=$?")
    t_idx = cl_body.find("trap '' INT TERM HUP")
    se_idx = cl_body.find("set +e")
    d_idx = cl_body.find("CLEANUP_DONE=1")
    assert min(rc_idx, t_idx, se_idx, d_idx) >= 0 and rc_idx < t_idx < d_idx and se_idx < d_idx, (
        f"{label} cleanup() must mask signals + set +e strictly before CLEANUP_DONE=1"
    )
    os_body = txt[os_idx : os_idx + 200]
    assert "trap '' INT TERM HUP" in os_body and "trap - INT" not in os_body, (
        f"{label} on_signal() must use trap '' INT TERM HUP (never trap - INT)"
    )

    if is_ci_local:
        assert "trap - INT" not in txt, f"{label} must never contain trap - INT"
        assert 'INVOKED_SCRIPT="${0:-}"' in txt and 'if invoked_dir != script_dir:' in txt, (
            f"{label} missing Bash 5.3 bash_source_fullpath $0 validation"
        )
        for helper in ("die() {", "die_usage() {", "warn() {"):
            h_idx = txt.find(helper)
            assert h_idx >= 0 and ">&2 || true" in txt[h_idx : h_idx + 120], (
                f"{label} {helper} missing >&2 || true closed-FD-2 guard"
            )
        assert "<<<" not in txt, f"{label} should contain zero <<< here-strings"

check_common(sys.argv[1], "ci-local.sh", True)
check_common(sys.argv[2], "test-ci-local.sh", False)
PY

# 11.1 Positive controls: ':' + 'exec' hijack, EXECIGNORE=* hides env, Bash >= 5.3 shopts & FD drop
run_adv_impl full none 10 "$FX_DIR" "$hlog" "$out_f" "$err_f" \
  "PATH=/usr/bin:/bin" -- "$REAL_BASH" -c ':; exec /bin/false'
(( LAST_RC == 0 )) || fail "11.1 positive control ':'+exec expected rc=0, got $LAST_RC"
grep -Fxq 'HIJACK_:' "$hlog" || fail "11.1 positive control missing HIJACK_:"
grep -Fxq 'HIJACK_exec' "$hlog" || fail "11.1 positive control missing HIJACK_exec"

run_adv none 10 "$FX_DIR" "$out_f" "$err_f" \
  "PATH=/usr/bin:/bin" "EXECIGNORE=*" \
  -- "$REAL_BASH" -c '[[ "${EXECIGNORE:-}" == "*" ]] || exit 0; EXECIGNORE="$EXECIGNORE"; type -P env'
(( LAST_RC != 0 )) || fail "11.1 positive control expected EXECIGNORE=* to hide env"

if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 3) )); then
  run_adv none 10 "$FX_DIR" "$out_f" "$err_f" \
    "PATH=/usr/bin:/bin" "BASHOPTS=varredir_close:bash_source_fullpath" \
    -- "$REAL_BASH" -c 'shopt -q varredir_close && echo "VR_ON"; shopt -q bash_source_fullpath && echo "BSF_ON"'
  (( LAST_RC == 0 )) || fail "11.1 Bash 5.3 BASHOPTS positive control failed (rc=$LAST_RC)"
  grep -Fq 'VR_ON' "$out_f" || fail "11.1 missing VR_ON"
  grep -Fq 'BSF_ON' "$out_f" || fail "11.1 missing BSF_ON"

  run_adv 2 10 "$FX_DIR" "$out_f" "$err_f" \
    "PATH=/usr/bin:/bin" "BASH_XTRACEFD=1" \
    -- "$REAL_BASH" -c 'builtin unset -v -- BASH_XTRACEFD; echo "LOST_STDOUT"'
  (( LAST_RC != 0 )) || fail "11.1 Bash 5.3 2>&- + BASH_XTRACEFD=1 control expected failure"
  [[ ! -s "$out_f" ]] || fail "11.1 Bash 5.3 2>&- + BASH_XTRACEFD=1 control expected empty stdout"

  run_adv 1 10 "$FX_DIR" "$out_f" "$err_f" \
    "PATH=/usr/bin:/bin" "BASH_XTRACEFD=2" \
    -- "$REAL_BASH" -c 'builtin unset -v -- BASH_XTRACEFD; echo "LOST_STDERR" >&2'
  (( LAST_RC != 0 )) || fail "11.1 Bash 5.3 1>&- + BASH_XTRACEFD=2 control expected failure"
  [[ ! -s "$err_f" ]] || fail "11.1 Bash 5.3 1>&- + BASH_XTRACEFD=2 control expected empty stderr"
fi

# 11.2 Runtime child probe under varredir_close + bash_source_fullpath + EXECIGNORE=* + hostile shadows + BASH_XTRACEFD=2|1
cat > "$FX_REPO/scripts/smoke.sh" <<EOF
#!${REAL_BASH}
set -euo pipefail
for opt_name in cdable_vars assoc_expand_once array_expand_once varredir_close bash_source_fullpath; do
  if shopt -q "\$opt_name"; then
    echo "11_SHOPT_LEAK:\$opt_name" >&2
    exit 1
  fi
done
if [[ -n "\${EXECIGNORE+x}" ]]; then
  echo "11_EXECIGNORE_LEAK:\$EXECIGNORE" >&2
  exit 1
fi
"${REAL_PYTHON3}" -I -B -c '
import fcntl, sys
for fd in range(3, 1024):
    try:
        fcntl.fcntl(fd, fcntl.F_GETFD)
        sys.stderr.write(f"11_FD_LEAK:{fd}\n")
        sys.exit(1)
    except OSError:
        pass
'
echo "11_CHILD_OK"
EOF
chmod 0755 -- "$FX_REPO/scripts/smoke.sh"
git_clean "$FX_REPO" add scripts/smoke.sh
git_clean "$FX_REPO" commit -q -m "add group 11 child probe"

local c_spec="" hm="" xfd=""
for c_spec in "full_closed_stdin|2" "full|1"; do
  IFS='|' read -r hm xfd <<< "$c_spec"
  run_adv_impl "$hm" none 30 "$FX_REPO" "$hlog" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 0 )) || fail "11.2 ($hm,BASH_XTRACEFD=$xfd) failed (rc=$LAST_RC) out=$(cat -- "$out_f") err=$(cat -- "$err_f")"
  [[ ! -s "$hlog" ]] || fail "11.2 ($hm,$xfd) hijack executed: $(cat -- "$hlog")"
  grep -Fq '11_CHILD_OK' "$out_f" || fail "11.2 ($hm,$xfd) missing 11_CHILD_OK"
  grep -Fq 'ALL STAGES PASSED' "$out_f" || fail "11.2 ($hm,$xfd) missing ALL STAGES PASSED"
done

# 11.3 Closed stderr (2>&-) + BASH_XTRACEFD=1|2 + varredir_close + bash_source_fullpath + errexit
local cat_fd2="$FX_DIR/cat-fd2-bin"
local py_fd2="$FX_DIR/py-fd2-bin"
mkdir -p -m 700 -- "$cat_fd2" "$py_fd2"
cat > "$cat_fd2/cat" <<EOF
#!${REAL_PYTHON3}
import fcntl, os, sys
try:
    os.write(2, b"x")
    sys.exit(92)
except OSError:
    pass
try:
    if os.readlink("/proc/self/fd/2").startswith("pipe:"):
        sys.exit(94)
except OSError:
    pass
for fd in range(3, 1024):
    try:
        fcntl.fcntl(fd, fcntl.F_GETFD)
        sys.exit(93)
    except OSError:
        pass
with open("${FX_DIR}/cat-fd2.ran", "wb"):
    pass
os.execv("${REAL_CAT}", ["${REAL_CAT}"] + sys.argv[1:])
EOF
chmod 0755 -- "$cat_fd2/cat"

cat > "$py_fd2/python3" <<EOF
#!${REAL_PYTHON3}
import fcntl, os, sys
try:
    os.write(2, b"x")
    sys.exit(92)
except OSError:
    pass
try:
    if os.readlink("/proc/self/fd/2").startswith("pipe:"):
        sys.exit(94)
except OSError:
    pass
for fd in range(3, 1024):
    try:
        fcntl.fcntl(fd, fcntl.F_GETFD)
        sys.exit(93)
    except OSError:
        pass
with open("${FX_DIR}/py-fd2.ran", "wb"):
    pass
os.execv("${REAL_PYTHON3}", ["${REAL_PYTHON3}"] + sys.argv[1:])
EOF
chmod 0755 -- "$py_fd2/python3"

for xfd in 1 2; do
  rm -f -- "$FX_DIR/cat-fd2.ran"
  run_adv 2 15 "$FX_DIR" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$cat_fd2:$FX_BIN" \
    "SHELLOPTS=errexit:allexport:noclobber:noglob" \
    "BASHOPTS=varredir_close:bash_source_fullpath" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --help
  (( LAST_RC == 0 )) || fail "11.3 2>&- --help (xfd=$xfd) expected rc=0, got $LAST_RC"
  [[ -f "$FX_DIR/cat-fd2.ran" ]] || fail "11.3 2>&- --help (xfd=$xfd) cat-fd2 wrapper did not run"
  grep -Fq 'Usage: scripts/ci-local.sh' "$out_f" || fail "11.3 2>&- --help (xfd=$xfd) missing usage"

  rm -f -- "$FX_DIR/py-fd2.ran"
  run_adv 2 30 "$FX_REPO" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$py_fd2:$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    "SHELLOPTS=errexit:allexport:noclobber:noglob" \
    "BASHOPTS=varredir_close:bash_source_fullpath" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 0 )) || fail "11.3 2>&- full CI (xfd=$xfd) expected rc=0, got $LAST_RC out=$(cat -- "$out_f")"
  [[ -f "$FX_DIR/py-fd2.ran" ]] || fail "11.3 2>&- full CI (xfd=$xfd) py-fd2 wrapper did not run"
  grep -Fq '11_CHILD_OK' "$out_f" || fail "11.3 2>&- full CI (xfd=$xfd) missing 11_CHILD_OK"
  grep -Fq 'ALL STAGES PASSED' "$out_f" || fail "11.3 2>&- full CI (xfd=$xfd) missing ALL STAGES PASSED"
done

# 11.3b Closed stderr (2>&-) preserves die_usage() exit 2 and non-fatal warn() exit 0 (--skip-gitleaks)
run_adv 2 15 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --bogus-flag
(( LAST_RC == 2 )) || fail "11.3b 2>&- --bogus-flag expected rc=2 (die_usage || true), got $LAST_RC"

run_adv 2 30 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --skip-gitleaks
(( LAST_RC == 0 )) || fail "11.3b 2>&- --skip-gitleaks expected rc=0 (warn || true), got $LAST_RC out=$(cat -- "$out_f")"
grep -Fq 'ALL STAGES PASSED' "$out_f" || fail "11.3b 2>&- --skip-gitleaks missing ALL STAGES PASSED"

# 11.4 Closed stdout (1>&-) + BASH_XTRACEFD=2|1 + varredir_close + bash_source_fullpath + errexit
for xfd in 2 1; do
  run_adv 1 15 "$FX_REPO" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    "SHELLOPTS=errexit:allexport:noclobber:noglob" \
    "BASHOPTS=varredir_close:bash_source_fullpath" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --strict --skip-gitleaks
  (( LAST_RC == 1 )) || fail "11.4 1>&- conflict (xfd=$xfd) expected rc=1, got $LAST_RC"
  grep -Fq 'ERROR [ci-local]: Refusing --skip-gitleaks' "$err_f" \
    || fail "11.4 1>&- conflict (xfd=$xfd) lost stderr diagnostic: $(cat -- "$err_f")"
  if grep -Eiq 'bad file descriptor|ambiguous redirect' "$err_f"; then
    fail "11.4 1>&- conflict (xfd=$xfd) had FD warning on stderr: $(cat -- "$err_f")"
  fi

  run_adv 1 15 "$FX_REPO" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "SHELLOPTS=errexit:allexport:noclobber:noglob" \
    "BASHOPTS=varredir_close:bash_source_fullpath" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --bogus-flag
  (( LAST_RC == 2 )) || fail "11.4 1>&- --bogus-flag (xfd=$xfd) expected rc=2, got $LAST_RC"
  grep -Fq 'ERROR [ci-local]: Unknown option: --bogus-flag' "$err_f" \
    || fail "11.4 1>&- --bogus-flag (xfd=$xfd) lost stderr diagnostic: $(cat -- "$err_f")"
  if grep -Eiq 'bad file descriptor|ambiguous redirect' "$err_f"; then
    fail "11.4 1>&- --bogus-flag (xfd=$xfd) had FD warning on stderr: $(cat -- "$err_f")"
  fi
done
pass "ae7559c startup/cleanup invariants, pre-FD-save varredir_close & bash_source_fullpath, EXECIGNORE scrub, and 2>&- / 1>&- FD safety"
}

# 12. Hoisted '//'-collapse caller & home_deferred_shims ordering, hostile/unset/trailing-slash HOME,
#     empty/relative PATH fallback, lstat('/sym/.') closure, and Bash 5.3 bash_source_fullpath $0 guard
group_12_path_home_lstat_bsf() {
make_fixture_case "sec12-path-home" 1 1 0

local out_f="$FX_DIR/g12.out"
local err_f="$FX_DIR/g12.err"
local active_repo="${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}"

# Copy real ci-local.sh into $FX_REPO/scripts/ci-local.sh so $0 & relative invocation tests are non-vacuous.
cp -- "$CI_LOCAL" "$FX_REPO/scripts/ci-local.sh"
chmod 0755 -- "$FX_REPO/scripts/ci-local.sh"

cat > "$FX_REPO/scripts/smoke.sh" <<EOF
#!${REAL_BASH}
set -euo pipefail
if [[ -n "\${SEC12_ASSERT_DEFERRED:-}" ]]; then
  "${REAL_PYTHON3}" -I -B - "${FX_BIN}" "\$SEC12_ASSERT_DEFERRED" "\${SEC12_ASSERT_BEFORE:-}" <<'PY'
import os, sys

fx_bin, expected_raw, before_raw = sys.argv[1], sys.argv[2], sys.argv[3]
path_val = os.environ.get("PATH", "")
parts = [p for p in path_val.split(":") if p]
assert not any("//" in p for p in parts), f"12_UNCOLLAPSED_SLASH:{path_val}"
assert fx_bin in parts, f"12_MISSING_FX_BIN:{fx_bin} in {parts}"
fx_idx = parts.index(fx_bin)
if before_raw:
    assert before_raw in parts, f"12_MISSING_BEFORE:{before_raw} in {parts}"
    assert parts.index(before_raw) < fx_idx, f"12_BEFORE_NOT_AHEAD:{before_raw} idx={parts.index(before_raw)} >= fx_idx={fx_idx}"
for shim in expected_raw.split(":"):
    if not shim:
        continue
    assert shim in parts, f"12_MISSING_DEFERRED:{shim} in {parts}"
    assert parts.index(shim) > fx_idx, f"12_SHIM_NOT_DEFERRED:{shim} idx={parts.index(shim)} <= fx_idx={fx_idx}"
PY
fi
echo "12_CHILD_OK"
EOF
chmod 0755 -- "$FX_REPO/scripts/smoke.sh"
init_git_fixture "$FX_REPO"

# 12.1 Caller PATH duplicate-slash shims normalized (zero '//') and deferred strictly after $FX_BIN
local shim_hits="$FX_DIR/shim.hits"
local fake_mise="$FX_DIR/fake/mise/shims"
local fake_dotasdf="$FX_DIR/fake/.asdf/shims"
local fake_asdf="$FX_DIR/fake/asdf/shims"
local fake_vp="$FX_DIR/fake/.vite-plus/bin"
make_decoy_dir "$fake_mise" "$shim_hits" "CALLER_MISE" python3 git gitleaks cargo rustc bash find
make_decoy_dir "$fake_dotasdf" "$shim_hits" "CALLER_DOTASDF" python3 git gitleaks cargo rustc bash find
make_decoy_dir "$fake_asdf" "$shim_hits" "CALLER_ASDF" python3 git gitleaks cargo rustc bash find
make_decoy_dir "$fake_vp" "$shim_hits" "CALLER_VP" python3 git gitleaks cargo rustc bash find

rm -f -- "$shim_hits"
local caller_prefix="$FX_DIR/fake/mise//shims///:$FX_DIR/fake/.asdf//shims///:$FX_DIR/fake/asdf//shims:$FX_DIR/fake/.vite-plus//bin//"
local caller_expect="$fake_mise:$fake_dotasdf:$fake_asdf:$fake_vp"
run_adv none 30 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=${caller_prefix}:${FX_BIN}" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  "SEC12_ASSERT_DEFERRED=$caller_expect" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 0 )) || fail "12.1 caller mise//shims deferral failed (rc=$LAST_RC) out=$(cat -- "$out_f") err=$(cat -- "$err_f")"
[[ ! -s "$shim_hits" ]] || fail "12.1 caller shim decoy executed: $(cat -- "$shim_hits")"
grep -Fq '12_CHILD_OK' "$out_f" || fail "12.1 missing 12_CHILD_OK"

# 12.2 home_deferred_shims deferred after $FX_BIN while ~/.cargo/bin remains ahead of $FX_BIN
local shim_home="$FX_DIR/shim-home"
local shim_home_tmp="$shim_home/tmp"
mkdir -p -m 700 -- "$shim_home_tmp" "$shim_home/.cargo/bin"
make_decoy_dir "$shim_home/.vite-plus/bin" "$shim_hits" "HOME_VP" python3 git gitleaks cargo rustc bash find
make_decoy_dir "$shim_home/.local/share/mise/shims" "$shim_hits" "HOME_MISE" python3 git gitleaks cargo rustc bash find
make_decoy_dir "$shim_home/.asdf/shims" "$shim_hits" "HOME_ASDF" python3 git gitleaks cargo rustc bash find
local home_expect="$shim_home/.vite-plus/bin:$shim_home/.local/share/mise/shims:$shim_home/.asdf/shims"
rm -f -- "$shim_hits"
run_adv none 30 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$shim_home" "PATH=$FX_BIN" "TMPDIR=$shim_home_tmp" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  "SEC12_ASSERT_DEFERRED=$home_expect" \
  "SEC12_ASSERT_BEFORE=$shim_home/.cargo/bin" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 0 )) || fail "12.2 home_deferred_shims failed (rc=$LAST_RC) out=$(cat -- "$out_f") err=$(cat -- "$err_f")"
[[ ! -s "$shim_hits" ]] || fail "12.2 home_deferred_shims decoy executed: $(cat -- "$shim_hits")"
grep -Fq '12_CHILD_OK' "$out_f" || fail "12.2 missing 12_CHILD_OK"

# 12.3 Shim-only PATH fails closed at resolve_python3 without invoking decoy
local no_py_bin="$FX_DIR/no-py-bin"
make_bin_without "$FX_BIN" "$no_py_bin" python3
local shim_only_path=""
for shim_only_path in "$FX_DIR/fake/mise//shims" "$FX_DIR/fake/mise//shims:$no_py_bin"; do
  rm -f -- "$shim_hits"
  run_adv none 15 "$FX_REPO" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$shim_only_path" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 1 )) || fail "12.3 shim-only ($shim_only_path) expected rc=1, got $LAST_RC"
  [[ ! -s "$shim_hits" ]] || fail "12.3 shim-only executed decoy: $(cat -- "$shim_hits")"
  grep -Fq 'Required non-shim tool not found on PATH: python3' "$err_f" \
    || fail "12.3 shim-only unexpected stderr: $(cat -- "$err_f")"
done

# 12.4 Hostile/unset/trailing-slash HOME + lstat('/sym/.') closure across HOME, TMPDIR, FLEET_CI_REPO_DIR
local home_hits="$FX_DIR/home-decoy.hits"
local bad_home_dir="$FX_DIR/hostile-home-target"
local bad_home_sub="$bad_home_dir/sub"
local bad_home_sym="$FX_DIR/hostile-home-sym"
local bad_home_file="$FX_DIR/hostile-home-file"
local bad_colon_dir="$FX_DIR/hostile-colon-direct"
local bad_colon_home="${bad_colon_dir}:tail"
mkdir -p -m 700 -- "$bad_home_sub" "$bad_colon_dir" "$bad_colon_home/tmp"
ln -s "$bad_home_dir" "$bad_home_sym"
: > "$bad_home_file"
make_decoy_dir "$bad_home_dir/.local/bin" "$home_hits" "BAD_HOME" python3 git gitleaks cargo rustc cat
make_decoy_dir "$bad_colon_dir" "$home_hits" "BAD_COLON_DIRECT" python3 git gitleaks cargo rustc cat
make_decoy_dir "$bad_colon_home/.local/bin" "$home_hits" "BAD_COLON_LOCAL" python3 git gitleaks cargo rustc cat
rm -f -- "$home_hits"

# Unset HOME: --help passes, full run fails closed
run_adv none 10 "$FX_DIR" "$out_f" "$err_f" \
  "PATH=$FX_BIN" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --help
(( LAST_RC == 0 )) || fail "12.4 unset-HOME --help failed (rc=$LAST_RC)"
grep -Fq 'Usage: scripts/ci-local.sh' "$out_f" || fail "12.4 unset-HOME --help missing usage"

run_adv none 15 "$FX_REPO" "$out_f" "$err_f" \
  "PATH=$FX_BIN" "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 1 )) || fail "12.4 unset-HOME full run expected rc=1, got $LAST_RC"
grep -Fq 'HOME is empty' "$err_f" || fail "12.4 unset-HOME unexpected stderr: $(cat -- "$err_f")"

local h_spec="" bad_home="" run_cwd=""
for h_spec in \
  "|$FX_DIR" \
  ".|$bad_home_dir" \
  "..|$bad_home_sub" \
  "$bad_home_dir/.|$FX_DIR" \
  "$bad_home_dir//./|$FX_DIR" \
  "$bad_home_sub/..|$FX_DIR" \
  "$bad_home_sub//../|$FX_DIR" \
  "$bad_home_sym|$FX_DIR" \
  "$bad_home_sym/|$FX_DIR" \
  "$bad_home_sym/.|$FX_DIR" \
  "$bad_home_sym/./|$FX_DIR" \
  "$FX_DIR//hostile-home-sym|$FX_DIR" \
  "//|$FX_DIR" \
  "$bad_home_file|$FX_DIR" \
  "$bad_colon_home|$FX_DIR" \
  "${bad_home_dir}"$'\r'"|$FX_DIR" \
  "${bad_home_dir}"$'\n'"|$FX_DIR"; do
  bad_home="${h_spec%%|*}"
  run_cwd="${h_spec#*|}"
  run_adv none 10 "$run_cwd" "$out_f" "$err_f" \
    "HOME=$bad_home" "PATH=$FX_BIN" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --help
  (( LAST_RC == 0 )) || fail "12.4 hostile HOME --help failed (rc=$LAST_RC)"
  [[ ! -s "$home_hits" ]] || fail "12.4 hostile HOME --help executed decoy: $(cat -- "$home_hits")"
  grep -Fq 'Usage: scripts/ci-local.sh' "$out_f" || fail "12.4 hostile HOME --help missing usage"

  if [[ "$bad_home" != "$bad_colon_home" ]]; then
    run_adv none 15 "$run_cwd" "$out_f" "$err_f" \
      "HOME=$bad_home" "PATH=$FX_BIN" \
      "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
      -- "$REAL_BASH" -- "$CI_LOCAL"
    (( LAST_RC == 1 )) || fail "12.4 invalid HOME full run expected rc=1, got $LAST_RC err=$(cat -- "$err_f")"
    [[ ! -s "$home_hits" ]] || fail "12.4 invalid HOME full run executed decoy: $(cat -- "$home_hits")"
    grep -Fq 'HOME' "$err_f" || fail "12.4 invalid HOME missing HOME diagnostic: $(cat -- "$err_f")"
    if [[ "$bad_home" == "$bad_home_sym/." || "$bad_home" == "$bad_home_sym/./" ]]; then
      grep -Fq "refusing '.' component in HOME" "$err_f" \
        || fail "12.4 HOME sym/. expected refusing '.' component, got: $(cat -- "$err_f")"
    fi
  fi
done
[[ ! -e "$bad_home_dir/.cache" ]] || fail "12.4 symlinked HOME created .cache through symlink"

# Colon-HOME passes full CI with zero decoy execution (excluded from PATH by normalize_safe_home)
run_adv none 30 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$bad_colon_home" "PATH=$FX_BIN" "TMPDIR=$bad_colon_home/tmp" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 0 )) || fail "12.4 colon-HOME full run failed (rc=$LAST_RC) err=$(cat -- "$err_f")"
[[ ! -s "$home_hits" ]] || fail "12.4 colon-HOME full run executed decoy: $(cat -- "$home_hits")"

# Valid trailing-slash HOME/ and HOME/// with TMPDIR unset pass cleanly with empty .cache
local valid_home="$FX_DIR/valid-slash-home"
mkdir -p -m 700 -- "$valid_home"
local vhome_arg=""
for vhome_arg in "${valid_home}/" "${valid_home}///"; do
  run_adv none 30 "$FX_REPO" "$out_f" "$err_f" \
    "HOME=$vhome_arg" "PATH=$FX_BIN" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 0 )) || fail "12.4 trailing-slash HOME ($vhome_arg) failed (rc=$LAST_RC) err=$(cat -- "$err_f")"
  grep -Fq "tmpdir=${valid_home}/.cache/naarchy-ci." "$out_f" \
    || fail "12.4 trailing-slash HOME unexpected tmpdir: $(cat -- "$out_f")"
  [[ -z "$(ls -A "$valid_home/.cache")" ]] || fail "12.4 leaked entries in $valid_home/.cache"
done

# Dedicated lstat('/sym/.') & '/sym/./' closure across TMPDIR and FLEET_CI_REPO_DIR
local real_tmp="$FX_HOME/sec12-real-tmp"
local sym_tmp="$FX_HOME/sec12-sym-tmp"
local sym_repo="$FX_DIR/sec12-sym-repo"
mkdir -p -m 700 -- "$real_tmp"
ln -s "$real_tmp" "$sym_tmp"
ln -s "$FX_REPO" "$sym_repo"

local dot_cand=""
for dot_cand in "$sym_tmp/." "$sym_tmp/./"; do
  run_adv none 15 "$FX_REPO" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$dot_cand" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 1 )) || fail "12.4 TMPDIR ($dot_cand) expected rc=1, got $LAST_RC"
  grep -Fq "refusing '.' component in TMPDIR" "$err_f" \
    || fail "12.4 TMPDIR ($dot_cand) unexpected stderr: $(cat -- "$err_f")"
done

for dot_cand in "$sym_repo/." "$sym_repo/./" "./sec12-sym-repo/."; do
  run_adv none 15 "$FX_DIR" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$dot_cand" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC == 1 )) || fail "12.4 FLEET_CI_REPO_DIR ($dot_cand) expected rc=1, got $LAST_RC"
  grep -Fq "refusing '.' component in FLEET_CI_REPO_DIR" "$err_f" \
    || fail "12.4 FLEET_CI_REPO_DIR ($dot_cand) unexpected stderr: $(cat -- "$err_f")"
done

# 12.5 Bash 5.3 BASHOPTS=bash_source_fullpath $0 symlink & symlink-dir guard (against real copied ci-local.sh)
ln -s "$FX_REPO/scripts/ci-local.sh" "$FX_DIR/sym-ci-local.sh"
ln -s "$FX_REPO/scripts" "$FX_DIR/sym-scripts"
run_adv none 15 "$FX_DIR" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "BASHOPTS=bash_source_fullpath" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$FX_DIR/sym-ci-local.sh"
(( LAST_RC == 1 )) || fail "12.5 sym-ci-local.sh expected rc=1, got $LAST_RC"
grep -Fq 'Refusing missing or symlinked' "$err_f" \
  || fail "12.5 sym-ci-local.sh unexpected stderr: $(cat -- "$err_f")"

run_adv none 15 "$FX_DIR" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "BASHOPTS=bash_source_fullpath" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$FX_DIR/sym-scripts/ci-local.sh"
(( LAST_RC == 1 )) || fail "12.5 sym-scripts/ci-local.sh expected rc=1, got $LAST_RC"
grep -Fq 'refusing symlink' "$err_f" \
  || fail "12.5 sym-scripts/ci-local.sh unexpected stderr: $(cat -- "$err_f")"

run_adv none 15 "$FX_DIR" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "BASHOPTS=bash_source_fullpath" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$FX_DIR/sym-scripts/./ci-local.sh"
(( LAST_RC == 1 )) || fail "12.5 sym-scripts/./ci-local.sh expected rc=1, got $LAST_RC"
grep -Fq "refusing '.' component in invoked script directory" "$err_f" \
  || fail "12.5 sym-scripts/./ci-local.sh unexpected stderr: $(cat -- "$err_f")"

# Valid relative ./scripts/ci-local.sh from cwd=$FX_REPO with FLEET_CI_REPO_DIR unset passes cleanly
run_adv none 30 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- ./scripts/ci-local.sh
(( LAST_RC == 0 )) || fail "12.5 relative ./scripts/ci-local.sh failed (rc=$LAST_RC) out=$(cat -- "$out_f") err=$(cat -- "$err_f")"
grep -Fq '12_CHILD_OK' "$out_f" || fail "12.5 relative ./scripts/ci-local.sh missing 12_CHILD_OK"
grep -Fq "repo=$FX_REPO" "$out_f" || fail "12.5 relative ./scripts/ci-local.sh unexpected repo banner"

# 12.6 Hoisted bootstrap_path() unset/empty/relative/leading-colon/'/.'/'/..' PATH fallback to /usr/bin:/bin
local rel_cwd="$FX_DIR/rel-path-cwd"
local rel_hits="$FX_DIR/rel-path.hits"
make_decoy_dir "$rel_cwd" "$rel_hits" "CWD_DECOY" cat
make_decoy_dir "$rel_cwd/relative_bin" "$rel_hits" "REL_DECOY" cat
rm -f -- "$rel_hits"

run_adv none 10 "$rel_cwd" "$out_f" "$err_f" \
  "HOME=$FX_HOME" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --help
(( LAST_RC == 0 )) || fail "12.6 unset PATH --help failed (rc=$LAST_RC)"
[[ ! -s "$rel_hits" ]] || fail "12.6 unset PATH executed decoy: $(cat -- "$rel_hits")"
grep -Fq 'Usage: scripts/ci-local.sh' "$out_f" || fail "12.6 unset PATH missing usage"

local bad_path=""
for bad_path in \
  "" \
  ".:..:relative_bin" \
  ".:..:relative_bin:/usr/bin:/bin" \
  ":/usr/bin:/bin" \
  "$rel_cwd/." \
  "$rel_cwd/relative_bin/.."; do
  run_adv none 10 "$rel_cwd" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$bad_path" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --help
  (( LAST_RC == 0 )) || fail "12.6 PATH='$bad_path' --help failed (rc=$LAST_RC)"
  [[ ! -s "$rel_hits" ]] || fail "12.6 PATH='$bad_path' executed decoy: $(cat -- "$rel_hits")"
  grep -Fq 'Usage: scripts/ci-local.sh' "$out_f" || fail "12.6 PATH='$bad_path' missing usage"
done
pass "hoisted '//'-collapse caller & home_deferred_shims, hostile/unset/trailing-slash HOME, PATH fallback, lstat('/sym/.'), and bash_source_fullpath \$0 guard"
}

# 13. Timeout-guarded pure-Bash resolve_exec()/resolve_nonshim()/resolve_python3()/resolve_gitleaks()
#     decoy rejection (nonexec, dir, 0755 FIFO without hang, mise/asdf/vp symlinks), batched leading
#     decoys with GIT_BIN dir prepend, --skip-gitleaks shim handling, and /usr/bin/env fallback
group_13_resolve_decoys() {
make_fixture_case "sec13-decoys" 1 1 1

local out_f="$FX_DIR/g13.out"
local err_f="$FX_DIR/g13.err"
local hlog="$FX_DIR/g13.hijack"
local active_repo="${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}"

printf '#!%s\necho "13_CHILD_OK"\n' "$REAL_BASH" > "$FX_REPO/scripts/smoke.sh"
chmod 0755 -- "$FX_REPO/scripts/smoke.sh"
git_clean "$FX_REPO" add scripts/smoke.sh
git_clean "$FX_REPO" commit -q -m "add group 13 smoke stub"

local shim_real="$FX_DIR/fake-shim-real"
local shim_hits="$FX_DIR/shim-link.hits"
mkdir -p -m 700 -- "$shim_real"
local sname=""
for sname in mise asdf vp; do
  cat > "$shim_real/$sname" <<EOF
#!${REAL_BASH}
${REAL_PRINTF} 'SHIM_LINK_HIT:%s:%s\n' "${sname}" "\$0" >> "${shim_hits}"
exit 98
EOF
  chmod 0755 -- "$shim_real/$sname"
done
rm -f -- "$shim_hits"

# 13.1 Decoy-only fail-closed across required tools (no FIFO hangs / never exit 124)
local tool_spec="" tool_name="" err_expect="" base_no_tool="" kind="" d_dir="" dst=""
for tool_spec in \
  "python3|Required non-shim tool not found on PATH: python3" \
  "gitleaks|gitleaks is required on PATH" \
  "git|Repository contains .git but git is not found on PATH" \
  "cargo|Required tool not found on PATH: cargo" \
  "rustc|Required tool not found on PATH: rustc" \
  "bash|Required tool not found on PATH: bash" \
  "find|Required tool not found on PATH: find" \
  "mktemp|Required tool not found on PATH: mktemp" \
  "dirname|Required tool not found on PATH: dirname"; do
  tool_name="${tool_spec%%|*}"
  err_expect="${tool_spec#*|}"
  base_no_tool="$FX_DIR/no-${tool_name}-bin"
  make_bin_without "$FX_BIN" "$base_no_tool" "$tool_name"

  local -a kinds=(nonexec dir fifo mise)
  if [[ "$tool_name" == "python3" || "$tool_name" == "gitleaks" || "$tool_name" == "git" || "$tool_name" == "cargo" || "$tool_name" == "rustc" ]]; then
    kinds+=(asdf vp shimdir)
  fi

  for kind in "${kinds[@]}"; do
    if [[ "$kind" == "shimdir" ]]; then
      d_dir="$FX_DIR/only-${tool_name}-shimdir/mise/shims"
    else
      d_dir="$FX_DIR/only-${tool_name}-${kind}"
    fi
    mkdir -p -m 700 -- "$d_dir"
    dst="$d_dir/$tool_name"
    case "$kind" in
      nonexec)
        printf '#!%s\nexit 97\n' "$REAL_BASH" > "$dst"
        chmod 0644 -- "$dst"
        ;;
      dir)
        mkdir -p -m 755 -- "$dst"
        ;;
      fifo)
        "$REAL_MKFIFO" -m 0755 "$dst"
        ;;
      mise|asdf|vp)
        ln -s "$shim_real/$kind" "$dst"
        ;;
      shimdir)
        ln -s "$(readlink -f -- "$FX_BIN/$tool_name")" "$dst"
        ;;
    esac

    run_adv none 15 "$FX_REPO" "$out_f" "$err_f" \
      "HOME=$FX_HOME" "PATH=$d_dir:$base_no_tool" "TMPDIR=$FX_TMP" \
      "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
      -- "$REAL_BASH" -- "$CI_LOCAL"
    (( LAST_RC != 124 )) || fail "13.1 $tool_name ($kind) hung and timed out (rc=124)!"
    (( LAST_RC == 1 )) || fail "13.1 $tool_name ($kind) expected rc=1, got $LAST_RC err=$(cat -- "$err_f")"
    [[ ! -s "$shim_hits" ]] || fail "13.1 $tool_name ($kind) executed shim decoy: $(cat -- "$shim_hits")"
    grep -Fq "$err_expect" "$err_f" \
      || fail "13.1 $tool_name ($kind) unexpected stderr: $(cat -- "$err_f")"
  done
done

# 13.2 Batched leading decoys (fifo + nonexec + dir + mise-symlink BEFORE $FX_BIN) in git mode
#      Proves pure-Bash skip AND GIT_BIN dir prepend inside run_gitleaks_git().
local lead_fifo="$FX_DIR/lead-fifo"
local lead_nonexec="$FX_DIR/lead-nonexec"
local lead_dir="$FX_DIR/lead-dir"
local lead_mise="$FX_DIR/lead-mise"
mkdir -p -m 700 -- "$lead_fifo" "$lead_nonexec" "$lead_dir" "$lead_mise"
local lt=""
for lt in python3 gitleaks git cargo rustc bash find mktemp dirname env; do
  "$REAL_MKFIFO" -m 0755 "$lead_fifo/$lt"
  printf '#!%s\nexit 97\n' "$REAL_BASH" > "$lead_nonexec/$lt"
  chmod 0644 -- "$lead_nonexec/$lt"
  mkdir -p -m 755 -- "$lead_dir/$lt"
  ln -s "$shim_real/mise" "$lead_mise/$lt"
done

run_adv none 30 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" \
  "PATH=$lead_fifo:$lead_nonexec:$lead_dir:$lead_mise:$FX_BIN" \
  "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC != 124 )) || fail "13.2 batched leading decoys hung (rc=124)"
(( LAST_RC == 0 )) || fail "13.2 batched leading decoys failed (rc=$LAST_RC) out=$(cat -- "$out_f") err=$(cat -- "$err_f")"
[[ ! -s "$shim_hits" ]] || fail "13.2 batched leading decoys executed shim: $(cat -- "$shim_hits")"
grep -Fq '13_CHILD_OK' "$out_f" || fail "13.2 missing 13_CHILD_OK"
grep -Fq 'Scanning HEAD commit history with gitleaks...' "$out_f" || fail "13.2 missing gitleaks git scan"
grep -Fq 'ALL STAGES PASSED' "$out_f" || fail "13.2 missing ALL STAGES PASSED"

# 13.3 Non-strict --skip-gitleaks with mise-symlink gitleaks non-vacuously skips Stage 7
printf '#!%s\necho "STAGE7_SHOULD_SKIP" >&2\nexit 99\n' "$REAL_BASH" > "$FX_REPO/scripts/test-ci-local.sh"
chmod 0755 -- "$FX_REPO/scripts/test-ci-local.sh"
run_adv none 20 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_DIR/only-gitleaks-mise:$FX_DIR/no-gitleaks-bin" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --skip-gitleaks
printf '#!%s\nexit 0\n' "$REAL_BASH" > "$FX_REPO/scripts/test-ci-local.sh"
chmod 0755 -- "$FX_REPO/scripts/test-ci-local.sh"
(( LAST_RC == 0 )) || fail "13.3 --skip-gitleaks + mise-symlink gitleaks failed (rc=$LAST_RC) err=$(cat -- "$err_f")"
[[ ! -s "$shim_hits" ]] || fail "13.3 --skip-gitleaks executed mise decoy"
grep -Fq 'Skipping scripts/test-ci-local.sh' "$err_f" \
  || fail "13.3 --skip-gitleaks did not skip Stage 7: $(cat -- "$err_f")"

# 13.4 /usr/bin/env fallback beats missing, nonexec, FIFO, dir, mise-symlink, and silent-0 env decoys
local no_env="$FX_DIR/no-env-bin"
local env_nonexec="$FX_DIR/env-nonexec"
local env_fifo="$FX_DIR/env-fifo"
local env_dir="$FX_DIR/env-dir"
local env_mise="$FX_DIR/env-mise"
local env_silent="$FX_DIR/env-silent"
local env_hits="$FX_DIR/env-decoy.hits"
make_bin_without "$FX_BIN" "$no_env" env
mkdir -p -m 700 -- "$env_nonexec" "$env_fifo" "$env_dir" "$env_mise" "$env_silent"
printf '#!%s\nexit 0\n' "$REAL_BASH" > "$env_nonexec/env"
chmod 0644 -- "$env_nonexec/env"
"$REAL_MKFIFO" -m 0755 "$env_fifo/env"
mkdir -p -m 755 -- "$env_dir/env"
ln -s "$shim_real/mise" "$env_mise/env"
cat > "$env_silent/env" <<EOF
#!${REAL_BASH}
${REAL_PRINTF} 'ENV_SILENT_HIT\n' >> "${env_hits}"
exit 0
EOF
chmod 0755 -- "$env_silent/env"
rm -f -- "$env_hits"

local e_spec="" e_lbl="" e_path=""
for e_spec in \
  "no_env|$no_env" \
  "nonexec|$env_nonexec:$no_env" \
  "fifo|$env_fifo:$no_env" \
  "dir|$env_dir:$no_env" \
  "mise|$env_mise:$no_env" \
  "silent|$env_silent:$no_env"; do
  IFS='|' read -r e_lbl e_path <<< "$e_spec"
  run_adv_impl smuggle_one none 15 "$FX_REPO" "$hlog" "$out_f" "$err_f" \
    "HOME=$FX_HOME" "PATH=$e_path" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
    -- "$REAL_BASH" -- "$CI_LOCAL"
  (( LAST_RC != 124 )) || fail "13.4 env $e_lbl hung (rc=124)"
  (( LAST_RC == 1 )) || fail "13.4 env $e_lbl expected rc=1, got $LAST_RC"
  [[ ! -s "$hlog" && ! -s "$env_hits" && ! -s "$shim_hits" ]] \
    || fail "13.4 env $e_lbl executed decoy"
  grep -Fq 'ERROR [ci-local]: refusing residual BASH_FUNC_* environment variable: BASH_FUNC_my-cmd%%' "$err_f" \
    || fail "13.4 env $e_lbl unexpected stderr: $(cat -- "$err_f")"
done
pass "timeout-guarded pure-Bash resolve_exec/resolve_nonshim/resolve_python3/resolve_gitleaks decoy rejection and /usr/bin/env fallback"
}

# 14. Dynamic/static env scrub (BASH_XTRACEFD UNSET) + caller sentinel survival +
#     deterministic zero-race double-signal SIGTERM+SIGINT cleanup() for unset & adopted TMPDIR
group_14_env_scrub_double_signal() {
make_fixture_case "sec14-env-sig" 1 1 0

local out_f="$FX_DIR/g14.out"
local err_f="$FX_DIR/g14.err"
local active_repo="${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}"

local sent_tmp="$FX_DIR/caller-ci-tmpdir"
local sent_work="$FX_DIR/caller-ci-work"
local sent_test_tmp="$FX_DIR/caller-test-tmpdir"
local adopted_tmp="$FX_HOME/caller-adopted-tmp"
local allow_cargo_home="$FX_DIR/allow-cargo-home"
local allow_rustup_home="$FX_DIR/allow-rustup-home"
local allow_target_dir="$FX_DIR/allow-target-dir"
mkdir -p -m 700 -- "$sent_tmp" "$sent_work" "$sent_test_tmp" "$adopted_tmp" \
  "$allow_cargo_home" "$allow_rustup_home" "$allow_target_dir"
printf 'keep-tmp\n' > "$sent_tmp/keep.txt"
printf 'keep-work\n' > "$sent_work/keep.txt"
printf 'keep-test-tmp\n' > "$sent_test_tmp/keep.txt"
printf 'keep-caller\n' > "$adopted_tmp/caller-keep.txt"

cat > "$FX_REPO/scripts/smoke.sh" <<EOF
#!${REAL_BASH}
set -euo pipefail
"${REAL_PYTHON3}" -I -B - "${adopted_tmp}" "${allow_cargo_home}" "${allow_rustup_home}" "${allow_target_dir}" <<'PY'
import os, sys

adopted_tmp, allow_cargo_home, allow_rustup_home, allow_target_dir = sys.argv[1:5]
banned = {
    "EXECIGNORE", "BASH_COMPAT", "SHELLCHECK_OPTS",
    "_fleet_ci_fd0", "_fleet_ci_fd1", "_fleet_ci_fd2", "_fleet_ci_fd2_closed",
    "CI_TMPDIR", "CI_WORK", "BASE_TMPDIR", "TEST_TMPDIR", "CLEANUP_DONE", "EMPTY_IGNORE",
    "SCRIPT_SOURCE", "INVOKED_SCRIPT", "SCRIPT_PARENT", "INVOKED_PARENT",
    "CANON_HOME", "REPO_DIR", "tmp_canon", "_val_out", "_val_rest",
    "READLINK_BIN", "PYTHON3_BIN", "ENV_BIN", "FIND_BIN", "MKTEMP_BIN", "DIRNAME_BIN", "STAT_BIN",
    "BASH_BIN", "GIT_BIN", "GITLEAKS_BIN", "CARGO_BIN", "RUSTC_BIN",
    "TAR_OPTIONS", "UNZIP", "UNZIPOPT", "GZIP", "BZIP", "BZIP2", "XZ_OPT", "XZ_DEFAULTS",
    "DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
    "HYPRLAND_INSTANCE_SIGNATURE", "SWAYSOCK",
    "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "DESKTOP_SESSION",
    "OMARCHY_PATH", "VISUAL", "EDITOR", "BROWSER",
    "CARGO", "RUSTFLAGS", "RUSTDOCFLAGS", "RUSTC", "RUSTDOC", "RUSTFMT",
    "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTC_BOOTSTRAP",
    "CARGO_ENCODED_RUSTFLAGS", "CARGO_HTTP_PROXY", "CARGO_ALIAS_FMT",
    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
}
leaked = []
for k in os.environ:
    if k in banned or k.startswith((
        "GIT_", "GITLEAKS_", "NODE_", "BUN_", "NPM_", "npm_", "NAARCHY_", "CLIPPY_",
    )):
        leaked.append(k)
    elif k.startswith("PYTHON") and k != "PYTHONDONTWRITEBYTECODE":
        leaked.append(k)
if leaked:
    sys.stderr.write("14_ENV_LEAK:" + ",".join(sorted(leaked)) + "\n")
    sys.exit(1)

expected = {
    "PYTHONDONTWRITEBYTECODE": "1",
    "CARGO_HOME": allow_cargo_home,
    "RUSTUP_HOME": allow_rustup_home,
    "CARGO_TARGET_DIR": allow_target_dir,
    "CARGO_BUILD_JOBS": "2",
    "RUST_TEST_THREADS": "3",
    "BIN": f"{allow_target_dir}/debug/naarchy",
}
for k, v in expected.items():
    if os.environ.get(k) != v:
        sys.stderr.write(f"14_ALLOWLIST_MISMATCH:{k}={os.environ.get(k)!r} (expected {v!r})\n")
        sys.exit(1)

tmpdir = os.environ.get("TMPDIR", "")
if not (tmpdir.startswith(adopted_tmp + "/naarchy-work.") and tmpdir.endswith("/tmp")):
    sys.stderr.write(f"14_TMPDIR_NOT_ADOPTED:{tmpdir!r}\n")
    sys.exit(1)
if os.environ.get("TMP") != tmpdir or os.environ.get("TEMP") != tmpdir:
    sys.stderr.write("14_TMP_TEMP_MISMATCH\n")
    sys.exit(1)
print("14_ENV_PROBE_OK")
PY
EOF
chmod 0755 -- "$FX_REPO/scripts/smoke.sh"
init_git_fixture "$FX_REPO"

# 14.1 Dynamic & static env scrub with BASH_XTRACEFD UNSET + sentinel & adopted TMPDIR preservation
run_adv none 30 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$adopted_tmp" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_NAARCHY_CI_ACTIVE_REPO=$active_repo" \
  "TMP=/bad/tmp" "TEMP=/bad/temp" \
  "CI_TMPDIR=$sent_tmp" "CI_WORK=$sent_work" "TEST_TMPDIR=$sent_test_tmp" \
  "BASE_TMPDIR=/bad/base" "CLEANUP_DONE=1" "EMPTY_IGNORE=/bad/ig" \
  "SCRIPT_SOURCE=/bad/src" "INVOKED_SCRIPT=/bad/inv" "SCRIPT_PARENT=/bad/sp" "INVOKED_PARENT=/bad/ip" \
  "CANON_HOME=/bad/ch" "REPO_DIR=/bad/rd" "tmp_canon=/bad/tc" "_val_out=bad" "_val_rest=bad" \
  "READLINK_BIN=/bad/rl" "PYTHON3_BIN=/bad/py" "ENV_BIN=/bad/env" "FIND_BIN=/bad/find" \
  "MKTEMP_BIN=/bad/mk" "DIRNAME_BIN=/bad/dn" "STAT_BIN=/bad/st" "BASH_BIN=/bad/bash" \
  "GIT_BIN=/bad/git" "GITLEAKS_BIN=/bad/gl" "CARGO_BIN=/bad/cargo" "RUSTC_BIN=/bad/rustc" \
  "EXECIGNORE=*" "BASH_COMPAT=4.2" "SHELLCHECK_OPTS=--severity=error" \
  "_fleet_ci_fd0=99" "_fleet_ci_fd1=99" "_fleet_ci_fd2=99" "_fleet_ci_fd2_closed=1" \
  "NODE_OPTIONS=--max-old-space-size=99999" "NODE_PATH=/bad/np" "NODE_POISON=1" \
  "BUN_INSTALL=/bad/bun" "BUN_POISON=1" "NPM_CONFIG_REGISTRY=http://bad" "npm_config_cache=/bad/npm" \
  "NAARCHY_CONFIG=/bad/na" "CLIPPY_CONF_DIR=/bad/clippy" \
  "XDG_CURRENT_DESKTOP=bad" "XDG_SESSION_TYPE=bad" "DESKTOP_SESSION=bad" \
  "OMARCHY_PATH=/bad/om" "VISUAL=/bad/v" "EDITOR=/bad/e" "BROWSER=/bad/b" "BIN=/bad/bin" \
  "TAR_OPTIONS=--checkpoint=1" "GZIP=--bad" "UNZIP=-Z" "UNZIPOPT=-Z" "BZIP=-9" "BZIP2=-9" "XZ_OPT=-9" "XZ_DEFAULTS=-9" \
  "CARGO=/bad/cargo" "RUSTFLAGS=-C linker=/bad/ld" "RUSTDOCFLAGS=--bad" \
  "RUSTC=/bad/rustc" "RUSTDOC=/bad/rustdoc" "RUSTFMT=/bad/rustfmt" \
  "RUSTC_WRAPPER=/bad/wrap" "RUSTC_WORKSPACE_WRAPPER=/bad/ws-wrap" "RUSTC_BOOTSTRAP=1" \
  "CARGO_ENCODED_RUSTFLAGS=bad" "CARGO_HTTP_PROXY=http://127.0.0.1:1" "CARGO_ALIAS_FMT=version" \
  "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=/bad/ld" \
  "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=/bad/run" \
  "CARGO_HOME=$allow_cargo_home" "RUSTUP_HOME=$allow_rustup_home" \
  "CARGO_TARGET_DIR=$allow_target_dir" "CARGO_BUILD_JOBS=2" "RUST_TEST_THREADS=3" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 0 )) || fail "14.1 env scrub (BASH_XTRACEFD unset) failed (rc=$LAST_RC) out=$(cat -- "$out_f") err=$(cat -- "$err_f")"
grep -Fq '14_ENV_PROBE_OK' "$out_f" || fail "14.1 missing 14_ENV_PROBE_OK"
[[ -f "$sent_tmp/keep.txt" && -f "$sent_work/keep.txt" && -f "$sent_test_tmp/keep.txt" ]] \
  || fail "14.1 caller CI_TMPDIR/CI_WORK/TEST_TMPDIR sentinel was mutated"
[[ -f "$adopted_tmp/caller-keep.txt" && "$(ls -A "$adopted_tmp")" == "caller-keep.txt" ]] \
  || fail "14.1 adopted caller TMPDIR mutated or leaked entries: $(ls -A "$adopted_tmp")"

# Recursion guard (_NAARCHY_CI_ACTIVE_REPO) must survive NAARCHY_* scrub
run_adv none 15 "$FX_REPO" "$out_f" "$err_f" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "NAARCHY_POISON=1" \
  "_NAARCHY_CI_ACTIVE_REPO=$(readlink -f -- "$FX_REPO")" \
  -- "$REAL_BASH" -- "$CI_LOCAL"
(( LAST_RC == 1 )) || fail "14.1 recursion guard expected rc=1, got $LAST_RC"
grep -Fq 'Refusing nested recursive invocation' "$err_f" \
  || fail "14.1 recursion guard unexpected stderr: $(cat -- "$err_f")"

# 14.2 Deterministic zero-race double-signal (SIGTERM + SIGINT storm during cleanup()) for BOTH
#      unset caller TMPDIR (cleans CI_WORK + CI_TMPDIR + TEST_TMPDIR) and adopted caller TMPDIR
#      (cleans CI_WORK + TEST_TMPDIR, preserves caller TMPDIR + output.fifo).
local sig_bin="$FX_DIR/sig-bin"
make_bin_without "$FX_BIN" "$sig_bin" rm
local in_cleanup="$FX_DIR/in-cleanup.ready"
cat > "$sig_bin/rm" <<EOF
#!${REAL_BASH}
set -euo pipefail
_pause=0
for _a in "\$@"; do
  case "\${_a##*/}" in
    naarchy-work.*) _pause=1 ;;
  esac
done
if (( _pause == 1 )); then
  : > "${in_cleanup}.tmp"
  mv -- "${in_cleanup}.tmp" "${in_cleanup}"
  "${REAL_SLEEP}" 0.15
fi
exec "${REAL_RM}" "\$@"
EOF
chmod 0755 -- "$sig_bin/rm"

local sig_mode=""
for sig_mode in unset adopted; do
  local sig_home="$FX_DIR/sig-home-${sig_mode}"
  local sig_stage="$FX_DIR/sig-stage-${sig_mode}.ready"
  local sig_caller_tmp="$sig_home/caller-tmp"
  mkdir -p -m 700 -- "$sig_home/.cache/keep-sentinel" "$sig_caller_tmp"
  printf 'keep-cache\n' > "$sig_home/.cache/keep-sentinel/ok.txt"
  printf 'keep-fifo\n' > "$sig_caller_tmp/output.fifo"

  cat > "$FX_REPO/scripts/smoke.sh" <<EOF
#!${REAL_BASH}
set -euo pipefail
mkdir -p -m 700 -- "\$TMPDIR/ro-sub" "\$XDG_RUNTIME_DIR/ro-sub"
: > "\$TMPDIR/ro-sub/pinned"
: > "\$XDG_RUNTIME_DIR/ro-sub/pinned"
chmod 0500 -- "\$TMPDIR/ro-sub" "\$XDG_RUNTIME_DIR/ro-sub"
${REAL_PRINTF} '%s\n%s\n' "\$TMPDIR" "\$XDG_RUNTIME_DIR" > "${sig_stage}.tmp"
mv -- "${sig_stage}.tmp" "${sig_stage}"
exec "${REAL_SLEEP}" 30
EOF
  chmod 0755 -- "$FX_REPO/scripts/smoke.sh"
  rm -f -- "$sig_stage" "${sig_stage}.tmp" "$in_cleanup" "${in_cleanup}.tmp"

  local sig_rc=0
  "$REAL_PYTHON3" -I -B -c '
import os, signal, subprocess, sys, time

(
    sig_mode, bash_bin, ci_local, sig_home, sig_bin, fx_repo,
    active_repo, caller_tmp, stage_ready, in_cleanup_ready, out_path, err_path,
) = sys.argv[1:13]

env = {
    "HOME": sig_home,
    "PATH": sig_bin,
    "LANG": "C.UTF-8",
    "LC_ALL": "C.UTF-8",
    "FLEET_CI_REPO_DIR": fx_repo,
    "_NAARCHY_CI_ACTIVE_REPO": active_repo,
}
if sig_mode == "adopted":
    env["TMPDIR"] = caller_tmp

proc = None
work_tmp = ""
xdg_rt = ""

def _on_sig(signum, _frame):
    raise SystemExit(128 + signum)

for _sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
    signal.signal(_sig, _on_sig)

try:
    with open(out_path, "wb") as fout, open(err_path, "wb") as ferr:
        proc = subprocess.Popen(
            [bash_bin, "--", ci_local],
            cwd=fx_repo,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=fout,
            stderr=ferr,
            close_fds=True,
            start_new_session=True,
        )
        deadline = time.monotonic() + 20.0
        while time.monotonic() < deadline:
            if os.path.exists(stage_ready):
                break
            if proc.poll() is not None:
                fout.flush()
                ferr.flush()
                out_s = open(out_path, encoding="utf-8", errors="replace").read()
                err_s = open(err_path, encoding="utf-8", errors="replace").read()
                sys.stderr.write(f"14.2({sig_mode}) exited early before Stage 6 ready (rc={proc.returncode})\nout={out_s}\nerr={err_s}\n")
                sys.exit(1)
            time.sleep(0.05)

        if not os.path.exists(stage_ready):
            sys.stderr.write(f"14.2({sig_mode}) timed out waiting for Stage 6 ready\n")
            sys.exit(1)

        lines = open(stage_ready, encoding="utf-8").read().splitlines()
        assert len(lines) == 2, f"14.2({sig_mode}) bad stage_ready lines: {lines!r}"
        work_tmp, xdg_rt = lines[0].strip(), lines[1].strip()
        ci_work = os.path.dirname(work_tmp)
        test_tmpdir = os.path.dirname(xdg_rt)
        ro_work = os.path.join(work_tmp, "ro-sub", "pinned")
        ro_rt = os.path.join(xdg_rt, "ro-sub", "pinned")
        cache_dir = os.path.join(sig_home, ".cache")
        keep_sentinel = os.path.join(cache_dir, "keep-sentinel", "ok.txt")
        caller_keep = os.path.join(caller_tmp, "output.fifo")

        assert os.path.isdir(ci_work) and os.path.basename(ci_work).startswith("naarchy-work."), f"bad ci_work={ci_work}"
        assert os.path.isdir(test_tmpdir) and os.path.basename(test_tmpdir).startswith(("na-t.", "na.")), f"bad test_tmpdir={test_tmpdir}"
        assert os.path.isfile(ro_work) and os.path.isfile(ro_rt), "missing 0500 ro-sub/pinned files"
        if sig_mode == "adopted":
            assert ci_work.startswith(caller_tmp + "/naarchy-work."), f"adopted ci_work mismatch: {ci_work}"
            ci_tmpdirs = []
        else:
            ci_tmpdirs = [
                os.path.join(cache_dir, e)
                for e in os.listdir(cache_dir)
                if e.startswith("naarchy-ci.")
            ]
            assert len(ci_tmpdirs) == 1, f"expected 1 CI_TMPDIR, got {ci_tmpdirs}"

        os.killpg(proc.pid, signal.SIGTERM)

        c_deadline = time.monotonic() + 10.0
        while time.monotonic() < c_deadline:
            if os.path.exists(in_cleanup_ready) or proc.poll() is not None:
                break
            time.sleep(0.01)

        assert os.path.exists(in_cleanup_ready), f"14.2({sig_mode}) in-cleanup sentinel never observed"

        # Deliver SIGINT storm while cleanup() is actively removing CI_WORK.
        for _ in range(2):
            try:
                os.killpg(proc.pid, signal.SIGINT)
            except OSError:
                pass
            time.sleep(0.02)

        rc = proc.wait(timeout=15)
        proc = None

    assert rc == 143, f"14.2({sig_mode}) expected exit 143 under SIGTERM+SIGINT, got {rc}"
    for p in ci_tmpdirs + [ci_work, test_tmpdir]:
        assert not os.path.lexists(p), f"14.2({sig_mode}) leaked temp dir: {p}"
    assert sorted(os.listdir(cache_dir)) == ["keep-sentinel"], f"14.2({sig_mode}) cache drift: {os.listdir(cache_dir)}"
    assert os.path.isfile(keep_sentinel), f"14.2({sig_mode}) keep-sentinel deleted!"
    assert os.path.isdir(caller_tmp) and os.path.isfile(caller_keep), f"14.2({sig_mode}) caller TMPDIR mutated!"
    assert sorted(os.listdir(caller_tmp)) == ["output.fifo"], f"14.2({sig_mode}) caller TMPDIR drift: {os.listdir(caller_tmp)}"
finally:
    if proc is not None and proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            pass
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                pass
    for base in (work_tmp, xdg_rt):
        if base and os.path.isdir(os.path.join(base, "ro-sub")):
            try:
                os.chmod(os.path.join(base, "ro-sub"), 0o700)
            except OSError:
                pass
' "$sig_mode" "$REAL_BASH" "$CI_LOCAL" "$sig_home" "$sig_bin" "$FX_REPO" \
    "$active_repo" "$sig_caller_tmp" "$sig_stage" "$in_cleanup" "$out_f" "$err_f" < /dev/null &
  ACTIVE_CHILD_PID=$!
  wait "$ACTIVE_CHILD_PID" || sig_rc=$?
  ACTIVE_CHILD_PID=""
  (( sig_rc == 0 )) || fail "14.2 double-signal cleanup() test ($sig_mode) failed (rc=$sig_rc)"
done
pass "dynamic/static env scrub (BASH_XTRACEFD unset) and deterministic double-signal SIGTERM+SIGINT cleanup (unset & adopted TMPDIR)"
}

# Run isolated fixture groups with modest bounded concurrency (default 2 workers
# to stay OOM-safe on 4-core / 5.7 GiB hosts) and deterministic output.
# Each worker executes directly under `set -euo pipefail` (no `set +e` / `wait -n || true`
# errexit suppression), forwards SIGTERM/SIGINT/SIGHUP to its active child ci-local.sh
# so /tmp/na-t.* dirs never leak, and writes a `.ok` sentinel ONLY after full completion.
GROUP_ORDER=(13 12 10 14 11 6a 6b 8a 8b 5 4 2 7 3 1)
GROUP_PRINT_ORDER=(1 2 3 4 5 6a 6b 7 8a 8b 10 11 12 13 14)
declare -A GROUP_FN=(
  [1]=group_1_cli_env
  [2]=group_2_no_gitleaks
  [3]=group_3_git_isolation
  [4]=group_4_env_scrub
  [5]=group_5_path_hardening
  [6a]=group_6a_gitleaks_git
  [6b]=group_6b_gitleaks_git
  [7]=group_7_gitleaks_nongit
  [8a]=group_8a_nofollow_git
  [8b]=group_8b_nofollow_nongit
  [10]=group_10_adversarial_startup
  [11]=group_11_preset_fd_invariants
  [12]=group_12_path_home_lstat_bsf
  [13]=group_13_resolve_decoys
  [14]=group_14_env_scrub_double_signal
)
declare -A GROUP_PID=()
declare -A PID_RC=()

reap_one() {
  local done_pid="" rc=0
  wait -n -p done_pid || rc=$?
  if [[ -n "$done_pid" ]]; then
    PID_RC[$done_pid]="$rc"
    unset "ALIVE_WORKERS[$done_pid]"
  fi
}

worker_on_signal() {
  local sig_rc="$1"
  trap '' INT TERM HUP
  set +e
  if [[ -n "${ACTIVE_CHILD_PID:-}" ]]; then
    kill -TERM "$ACTIVE_CHILD_PID" 2>/dev/null || true
    wait "$ACTIVE_CHILD_PID" 2>/dev/null || true
  fi
  rm -f -- "$TEST_ROOT/.out-${BASHPID}.log" 2>/dev/null || true
  exit "$sig_rc"
}

running=0
for g in "${GROUP_ORDER[@]}"; do
  while (( running >= MAX_JOBS )); do
    reap_one
    running=$((running - 1))
  done
  fn="${GROUP_FN[$g]}"
  (
    trap - EXIT
    trap 'worker_on_signal 130' INT
    trap 'worker_on_signal 143' TERM
    trap 'worker_on_signal 129' HUP
    ALIVE_WORKERS=()
    ACTIVE_CHILD_PID=""
    "$fn"
    : > "$TEST_ROOT/group_${g}.ok"
  ) > "$TEST_ROOT/group_${g}.out" 2>&1 &
  pid=$!
  GROUP_PID[$g]="$pid"
  ALIVE_WORKERS[$pid]=1
  running=$((running + 1))
done
while (( running > 0 )); do
  reap_one
  running=$((running - 1))
done

failed=0
for g in "${GROUP_PRINT_ORDER[@]}"; do
  pid="${GROUP_PID[$g]}"
  rc="${PID_RC[$pid]:-1}"
  if (( rc == 0 )) && [[ -f "$TEST_ROOT/group_${g}.ok" ]]; then
    cat -- "$TEST_ROOT/group_${g}.out"
    PASS_COUNT=$((PASS_COUNT + 1))
  else
    [[ -f "$TEST_ROOT/group_${g}.out" ]] && cat -- "$TEST_ROOT/group_${g}.out" >&2
    printf 'FAIL: group %s exited %d (ok_sentinel=%s)\n' "$g" "$rc" "$([[ -f "$TEST_ROOT/group_${g}.ok" ]] && echo yes || echo no)" >&2
    failed=1
  fi
done
(( failed == 0 )) || exit 1

# 9. Same-repo recursion guard, R2 BASH_FUNC scrub, shim/FIFO/PATH/git-ls-files hardening, and zero leaked /tmp/na-t.* dirs
make_fixture_case "recursion-guard" 1 1 1
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "_NAARCHY_CI_ACTIVE_REPO=$FX_REPO" --
assert_rc 1 "same-repo recursion guard fails closed"
assert_match "Refusing nested recursive invocation" "recursion guard msg"

# Inherited exported shell functions (BASH_FUNC_*), covering every pairwise combo of
# {builtin, command, unset} plus set/read/compgen/python3/gitleaks/git/cargo, must be scrubbed before set.
run_poison_funcs() {
  local label="$1"
  local extra_defs="$2"
  local extra_exports="$3"
  local out_file="$TEST_ROOT/.out-fn-${BASHPID}.log"
  LAST_RC=0
  env -i \
    "HOME=$FX_HOME" \
    "PATH=$FX_BIN" \
    "LANG=C.UTF-8" \
    "LC_ALL=C.UTF-8" \
    "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" \
    "_NAARCHY_CI_ACTIVE_REPO=${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}" \
    "$REAL_BASH" -c "
      ${extra_defs}
      set() { echo 'POISON_FN_SET' >&2; return 0; }
      read() { return 1; }
      compgen() { echo 'POISON_FN_COMPGEN' >&2; return 1; }
      python3() { echo 'POISON_FN_PYTHON3' >&2; exit 88; }
      gitleaks() { echo 'POISON_FN_GITLEAKS' >&2; exit 89; }
      git() { echo 'POISON_FN_GIT' >&2; exit 90; }
      cargo() { echo 'POISON_FN_CARGO' >&2; exit 91; }
      export -f ${extra_exports} set read compgen python3 gitleaks git cargo
      exec \"\$1\" -- \"\$2\"
    " _ "$REAL_BASH" "$CI_LOCAL" < /dev/null > "$out_file" 2>&1 &
  ACTIVE_CHILD_PID=$!
  wait "$ACTIVE_CHILD_PID" || LAST_RC=$?
  ACTIVE_CHILD_PID=""
  LAST_OUT="$(cat -- "$out_file")"
  rm -f -- "$out_file"
  assert_rc 0 "BASH_FUNC_* scrub passes ($label)"
}

run_poison_funcs "builtin+unset" \
  'builtin() { return 0; }; unset() { return 0; }' \
  'builtin unset'
run_poison_funcs "command+builtin" \
  'command() { return 0; }; builtin() { return 0; }' \
  'command builtin'
run_poison_funcs "command+unset" \
  'command() { return 0; }; unset() { return 0; }' \
  'command unset'

# Non-executable gitleaks shim and executable FIFO gitleaks must be rejected by resolve_exec.
NONEXEC_BIN="$FX_DIR/nonexec-bin"
make_stub_bin "$NONEXEC_BIN" 0 1
printf '#!/usr/bin/env bash\nexit 0\n' > "$NONEXEC_BIN/gitleaks"
chmod 0644 -- "$NONEXEC_BIN/gitleaks"
run_ci "$FX_HOME" "$NONEXEC_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "non-executable gitleaks shim rejected"
assert_match "gitleaks is required on PATH" "non-exec gitleaks msg"

FIFO_BIN="$FX_DIR/fifo-bin"
make_stub_bin "$FIFO_BIN" 0 1
mkfifo "$FIFO_BIN/gitleaks"
chmod 0755 -- "$FIFO_BIN/gitleaks"
run_ci "$FX_HOME" "$FIFO_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "executable FIFO gitleaks rejected by resolve_exec"
assert_match "gitleaks is required on PATH" "fifo gitleaks msg"

# Executable FIFO python3: solo fails closed without hanging; ahead of real python3 is bypassed.
FIFO_PY_DIR="$FX_DIR/fifo-py"
mkdir -p -- "$FIFO_PY_DIR"
mkfifo "$FIFO_PY_DIR/python3"
chmod 0755 -- "$FIFO_PY_DIR/python3"
run_ci "$FX_HOME" "$FIFO_PY_DIR:$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "executable FIFO python3 ahead of real python3 bypassed cleanly"

NOPY_BIN="$FX_DIR/nopy-bin"
make_stub_bin "$NOPY_BIN" 1 1
rm -f -- "$NOPY_BIN/python3"
run_ci "$FX_HOME" "$FIFO_PY_DIR:$NOPY_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "solo executable FIFO python3 fails closed without hanging"
assert_match "Required non-shim tool not found on PATH: python3" "solo fifo python3 msg"

# mise/shims/python3 and .vite-plus/bin/python3 poison shims bypassed; shim-only rejected fail-closed.
MISE_SHIMS="$FX_HOME/.local/share/mise/shims"
VP_BIN="$FX_HOME/.vite-plus/bin"
mkdir -p -- "$MISE_SHIMS" "$VP_BIN"
printf '#!/usr/bin/env bash\necho "POISON_MISE_PY" >&2\nexit 77\n' > "$MISE_SHIMS/python3"
printf '#!/usr/bin/env bash\necho "POISON_VP_PY" >&2\nexit 78\n' > "$VP_BIN/python3"
chmod 0755 -- "$MISE_SHIMS/python3" "$VP_BIN/python3"
run_ci "$FX_HOME" "$MISE_SHIMS:$VP_BIN:$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "mise/shims/python3 and .vite-plus/bin/python3 bypassed in favor of real python3"

run_ci "$FX_HOME" "$MISE_SHIMS:$VP_BIN:$NOPY_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "shim-only python3 rejected fail-closed"
assert_match "Required non-shim tool not found on PATH: python3" "shim-only python3 msg"
rm -rf -- "$MISE_SHIMS" "$VP_BIN"

# Symlink inside a normal dir resolving to a binary named mise or vp must be rejected by basename guard.
ALIAS_BIN="$FX_DIR/alias-shim-bin"
mkdir -p -- "$ALIAS_BIN/targets"
printf '#!/usr/bin/env bash\necho "POISON_TARGET_MISE" >&2\nexit 79\n' > "$ALIAS_BIN/targets/mise"
printf '#!/usr/bin/env bash\necho "POISON_TARGET_VP" >&2\nexit 80\n' > "$ALIAS_BIN/targets/vp"
chmod 0755 -- "$ALIAS_BIN/targets/mise" "$ALIAS_BIN/targets/vp"
ln -sf "$ALIAS_BIN/targets/mise" "$ALIAS_BIN/python3"
run_ci "$FX_HOME" "$ALIAS_BIN:$NOPY_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "symlink to binary named mise rejected by basename guard"
assert_match "Required non-shim tool not found on PATH: python3" "mise basename guard msg"
ln -sf "$ALIAS_BIN/targets/vp" "$ALIAS_BIN/python3"
run_ci "$FX_HOME" "$ALIAS_BIN:$NOPY_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "symlink to binary named vp rejected by basename guard"
assert_match "Required non-shim tool not found on PATH: python3" "vp basename guard msg"

# Relative PATH entry ('.') must be dropped so repo-local binaries never execute.
printf '#!/usr/bin/env bash\necho "POISON_REL_GITLEAKS" >&2\nexit 66\n' > "$FX_REPO/gitleaks"
chmod 0755 -- "$FX_REPO/gitleaks"
out_rel="$TEST_ROOT/.out-rel-${BASHPID}.log"
LAST_RC=0
(
  cd -- "$FX_REPO" && env -i \
    "HOME=$FX_HOME" \
    "PATH=.:$FX_BIN" \
    "LANG=C.UTF-8" \
    "LC_ALL=C.UTF-8" \
    "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" \
    "_NAARCHY_CI_ACTIVE_REPO=${_NAARCHY_CI_ACTIVE_REPO:-$ROOT}" \
    "$REAL_BASH" -- "$CI_LOCAL"
) < /dev/null > "$out_rel" 2>&1 &
ACTIVE_CHILD_PID=$!
wait "$ACTIVE_CHILD_PID" || LAST_RC=$?
ACTIVE_CHILD_PID=""
LAST_OUT="$(cat -- "$out_rel")"
rm -f -- "$out_rel" "$FX_REPO/gitleaks"
assert_rc 0 "relative PATH entry '.' dropped before tool execution"

# Failing git ls-files -z in check_no_gitleaks_overrides must fail closed.
BAD_GIT_BIN="$FX_DIR/bad-git-bin"
make_stub_bin "$BAD_GIT_BIN" 1 0
cat > "$BAD_GIT_BIN/git" <<EOF
#!/usr/bin/env bash
if [[ "\${1:-}" == "ls-files" ]]; then
  echo "simulated git ls-files failure" >&2
  exit 128
fi
exec "$REAL_GIT" "\$@"
EOF
chmod 0755 -- "$BAD_GIT_BIN/git"
run_ci "$FX_HOME" "$BAD_GIT_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "failing git ls-files -z fails closed"
assert_match "git ls-files -z failed" "git ls-files fail-closed msg"

find /tmp -maxdepth 1 -type d -name 'na-t.*' 2>/dev/null | LC_ALL=C sort > "$AFTER_NA_TMP"
NEW_NA_TMP="$(comm -13 "$BEFORE_NA_TMP" "$AFTER_NA_TMP")"
if [[ -n "$NEW_NA_TMP" ]]; then
  printf 'Leaked /tmp/na-t.* dirs:\n%s\n' "$NEW_NA_TMP" >&2
  fail "leaked /tmp/na-t.* TEST_TMPDIR detected"
fi
pass "same-repo recursion guard, R2 BASH_FUNC/shim/FIFO/PATH/git-ls-files hardening, and zero leaked /tmp/na-t.* dirs"

printf '\nALL %d NAARCHY CI-LOCAL REGRESSION GROUPS PASSED\n' "$PASS_COUNT"
