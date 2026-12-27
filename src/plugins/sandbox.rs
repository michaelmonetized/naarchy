//! Fail-closed opt-in `bubblewrap` (`bwrap`) process sandboxing (Section 3.2).
//!
//! Design invariants:
//! - **Fail closed, never silently downgrade.** If a plugin declares `sandbox = "strict"`
//!   or user config sets `plugins.require_sandbox = true` and `bwrap` is absent, unsafe,
//!   or unable to create unprivileged user namespaces, Naarchy refuses to launch the plugin.
//! - **System-first `bwrap` lookup.** Checks `/usr/bin/bwrap` and `/bin/bwrap` before
//!   searching absolute `PATH` segments, validating ownership (`root` or current UID) and
//!   no `go-w` permissions on both the canonical binary and its parent directories, and
//!   re-validating before every spawn.
//! - **Minimal filesystem, namespace, FD, and environment surface:**
//!   - `--unshare-all` (plus `--unshare-user --disable-userns` when supported to block
//!     nested user-namespace LPE surface), `--die-with-parent`, `--new-session`,
//!     `--cap-drop ALL`, `--hostname naarchy-sandbox`.
//!   - `--share-net` (plus read-only DNS & TLS roots without `/etc/ssl/private`) **only**
//!     when `Permission::Network` is explicitly declared in `plugin.toml`. Note: `--share-net`
//!     shares the host network namespace (including loopback `127.0.0.1` and abstract Unix
//!     sockets), while filesystem `$XDG_RUNTIME_DIR/naarchy.sock` remains unmounted and
//!     unreachable.
//!   - Fixed in-sandbox mount points `/plugin` (read-only package dir) and `/data` (writable
//!     private plugin data dir) plus a 64 MiB `--tmpfs /tmp`, never exposing host `$HOME`,
//!     `~/.config/naarchy/`, `clipboard.json`, `shelf.json`, `$XDG_RUNTIME_DIR/naarchy.sock`,
//!     `~/.ssh`, or `~/.gnupg`.
//!   - Async-signal-safe `pre_exec` `close_range(3, u32::MAX, CLOSE_RANGE_CLOEXEC)` (with
//!     bounded `fcntl(FD_CLOEXEC)` fallback on `ENOSYS | EINVAL | EPERM`) so GTK4/Wayland/
//!     D-Bus/IPC file descriptors `>= 3` never leak into `bwrap`.

use super::manifest::{self, Package, Permission, SandboxMode};
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Fixed in-sandbox mount point for `NAARCHY_PLUGIN_DIR` (read-only).
pub const SANDBOX_PLUGIN_DIR: &str = "/plugin";
/// Fixed in-sandbox mount point for `NAARCHY_PLUGIN_DATA` and `HOME` (writable).
pub const SANDBOX_DATA_DIR: &str = "/data";
/// Hard memory cap on sandbox `/tmp` tmpfs (64 MiB) to prevent `/tmp` OOM DoS.
pub const SANDBOX_TMPFS_BYTES: &str = "67108864";
/// Static `PATH` exposed inside strict sandboxes.
pub const SANDBOX_PATH: &str = "/usr/bin:/bin";
/// UTS hostname inside strict sandboxes.
pub const SANDBOX_HOSTNAME: &str = "naarchy-sandbox";

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ENV_PASSTHROUGH_BYTES: usize = 64;
const CLOSE_RANGE_CLOEXEC: u32 = 1 << 2;
const FALLBACK_MAX_FD_SCAN: i32 = 65_536;
const F_GETFD: i32 = 1;
const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;
const ENOSYS: i32 = 38;
const EINVAL: i32 = 22;
const EPERM: i32 = 1;
const SIGKILL: i32 = 9;

const SYSTEM_BWRAP_PATHS: &[&str] = &["/usr/bin/bwrap", "/bin/bwrap"];
const SYSTEM_MOUNT_ROOTS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/dev", "/proc",
];

/// Verified host `bubblewrap` availability and capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxRuntime {
    Available {
        bwrap: PathBuf,
        disable_userns: bool,
    },
    Unavailable {
        reason: String,
    },
}

impl SandboxRuntime {
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }

    pub fn unavailable_reason(&self) -> Option<&str> {
        match self {
            Self::Unavailable { reason } => Some(reason.as_str()),
            Self::Available { .. } => None,
        }
    }
}

/// Fail-closed execution decision for one plugin package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxDecision {
    Unsandboxed,
    Sandboxed {
        bwrap: PathBuf,
        disable_userns: bool,
    },
    Refused(String),
}

/// Injectable probe handle so tests can deterministically simulate missing, broken,
/// or unsafe `bwrap` without mutating process-global environment variables.
#[derive(Clone)]
pub struct SandboxProbe {
    inner: Arc<dyn Fn() -> SandboxRuntime + Send + Sync>,
}

impl std::fmt::Debug for SandboxProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SandboxProbe(..)")
    }
}

impl Default for SandboxProbe {
    fn default() -> Self {
        Self::system()
    }
}

impl SandboxProbe {
    pub fn system() -> Self {
        Self {
            inner: Arc::new(probe_system),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_fn(f: impl Fn() -> SandboxRuntime + Send + Sync + 'static) -> Self {
        Self { inner: Arc::new(f) }
    }

    #[cfg(test)]
    pub(crate) fn fixed(runtime: SandboxRuntime) -> Self {
        Self::from_fn(move || runtime.clone())
    }

    #[cfg(test)]
    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self::fixed(SandboxRuntime::Unavailable { reason })
    }

    pub fn probe(&self) -> SandboxRuntime {
        (self.inner)()
    }
}

/// Evaluate whether a plugin may start under the active `plugins.require_sandbox`
/// setting and probed `bwrap` runtime.
///
/// Always checks `(SandboxMode::None, require_sandbox = true)` before `Unavailable`
/// so unsandboxed packages report the accurate policy refusal rather than a misleading
/// runtime error. Never downgrades `SandboxMode::Strict` to unsandboxed.
pub fn evaluate_policy(
    sandbox: SandboxMode,
    require_sandbox: bool,
    runtime: &SandboxRuntime,
) -> SandboxDecision {
    match sandbox {
        SandboxMode::None => {
            if require_sandbox {
                SandboxDecision::Refused(
                    "requires sandbox = \"strict\" (plugins.require_sandbox = true)".into(),
                )
            } else {
                SandboxDecision::Unsandboxed
            }
        }
        SandboxMode::Strict => match runtime {
            SandboxRuntime::Available {
                bwrap,
                disable_userns,
            } => SandboxDecision::Sandboxed {
                bwrap: bwrap.clone(),
                disable_userns: *disable_userns,
            },
            SandboxRuntime::Unavailable { reason } => SandboxDecision::Refused(reason.clone()),
        },
    }
}

fn safe_owner_and_mode(meta: &std::fs::Metadata) -> bool {
    let uid = meta.uid();
    (uid == 0 || uid == crate::util::current_uid()) && (meta.mode() & 0o022 == 0)
}

fn check_trusted_dir(dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        let Ok(canon) = dir.canonicalize() else {
            return false;
        };
        let Ok(canon_meta) = std::fs::symlink_metadata(&canon) else {
            return false;
        };
        return canon_meta.is_dir()
            && !canon_meta.file_type().is_symlink()
            && safe_owner_and_mode(&canon_meta);
    }
    meta.is_dir() && safe_owner_and_mode(&meta)
}

/// Validate a candidate `bwrap` binary and its parent directories.
/// Returns the canonical binary path if regular, executable, owned by `root` or the
/// current user, and not group/world-writable (nor inside a group/world-writable dir).
pub(crate) fn validate_bwrap_binary(candidate: &Path) -> Result<PathBuf, String> {
    if !candidate.is_absolute() {
        return Err("bubblewrap (bwrap) path must be absolute".into());
    }
    if let Some(parent) = candidate.parent() {
        if !check_trusted_dir(parent) {
            return Err(
                "bubblewrap (bwrap) parent directory has unsafe ownership or permissions".into(),
            );
        }
    }
    let canonical = candidate
        .canonicalize()
        .map_err(|_| "bubblewrap (bwrap) not found".to_string())?;
    if let Some(canon_parent) = canonical.parent() {
        if !check_trusted_dir(canon_parent) {
            return Err("bubblewrap (bwrap) directory has unsafe ownership or permissions".into());
        }
    }
    // Check intermediate directories from canonical parent up to root? At least verify
    // the immediate directory containing the canonical binary is not group/world-writable.
    let meta = std::fs::symlink_metadata(&canonical)
        .map_err(|_| "bubblewrap (bwrap) cannot be inspected".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.mode() & 0o111 == 0 {
        return Err("bubblewrap (bwrap) is not an executable file".into());
    }
    if !safe_owner_and_mode(&meta) {
        return Err("bubblewrap (bwrap) has unsafe ownership or permissions".into());
    }
    Ok(canonical)
}

/// Locate a trusted `bwrap` binary, checking `system_paths` first (blocking user PATH
/// shadowing of `/usr/bin/bwrap`), then falling back to absolute `PATH` segments only.
pub(crate) fn find_bwrap_in(
    system_paths: &[&Path],
    path_env: Option<&OsStr>,
) -> Result<PathBuf, String> {
    let mut unsafe_err: Option<String> = None;

    for &sys in system_paths {
        if sys.exists() || std::fs::symlink_metadata(sys).is_ok() {
            match validate_bwrap_binary(sys) {
                Ok(valid) => return Ok(valid),
                Err(err) => {
                    unsafe_err.get_or_insert(err);
                }
            }
        }
    }

    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if dir.as_os_str().is_empty() || !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join("bwrap");
            if candidate.exists() || std::fs::symlink_metadata(&candidate).is_ok() {
                match validate_bwrap_binary(&candidate) {
                    Ok(valid) => return Ok(valid),
                    Err(err) => {
                        unsafe_err.get_or_insert(err);
                    }
                }
            }
        }
    }

    Err(unsafe_err.unwrap_or_else(|| "bubblewrap (bwrap) not found".into()))
}

fn find_system_bwrap() -> Result<PathBuf, String> {
    let sys: Vec<&Path> = SYSTEM_BWRAP_PATHS.iter().map(Path::new).collect();
    find_bwrap_in(&sys, std::env::var_os("PATH").as_deref())
}

fn resolve_probe_true() -> Option<&'static str> {
    if Path::new("/usr/bin/true").is_file() {
        Some("/usr/bin/true")
    } else if Path::new("/bin/true").is_file() {
        Some("/bin/true")
    } else {
        None
    }
}

/// Async-signal-safe FD hygiene executed in `CommandExt::pre_exec` right before `execve`.
/// Marks all inherited FDs `>= 3` with `FD_CLOEXEC` while preserving Rust stdlib's
/// internal CLOEXEC exec-error pipe until `execve`.
pub(crate) unsafe fn cloexec_inherited_fds() -> std::io::Result<()> {
    extern "C" {
        fn close_range(first: u32, last: u32, flags: u32) -> i32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }

    let rc = close_range(3, u32::MAX, CLOSE_RANGE_CLOEXEC);
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    let raw = err.raw_os_error().unwrap_or(0);
    if raw == ENOSYS || raw == EINVAL || raw == EPERM {
        // Fallback for kernels < 5.11 or seccomp policies blocking close_range:
        // mark every open FD in [3, FALLBACK_MAX_FD_SCAN) with FD_CLOEXEC.
        for fd in 3..FALLBACK_MAX_FD_SCAN {
            let flags = fcntl(fd, F_GETFD);
            if flags >= 0 && (flags & FD_CLOEXEC) == 0 {
                let _ = fcntl(fd, F_SETFD, flags | FD_CLOEXEC);
            }
        }
        return Ok(());
    }
    Err(err)
}

fn push_system_mounts(args: &mut Vec<OsString>, allow_network: bool) -> Result<(), String> {
    let usr = Path::new("/usr");
    match std::fs::symlink_metadata(usr) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            args.push("--ro-bind".into());
            args.push("/usr".into());
            args.push("/usr".into());
        }
        _ => return Err("host /usr runtime tree is missing or not a directory".into()),
    }

    for path_str in ["/bin", "/sbin", "/lib", "/lib64"] {
        let p = Path::new(path_str);
        match std::fs::symlink_metadata(p) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(canon) = p.canonicalize() {
                    if canon.starts_with("/usr") && canon.is_dir() {
                        args.push("--symlink".into());
                        args.push(canon.into_os_string());
                        args.push(path_str.into());
                    }
                }
            }
            Ok(meta) if meta.is_dir() => {
                args.push("--ro-bind".into());
                args.push(path_str.into());
                args.push(path_str.into());
            }
            _ => {}
        }
    }

    // Preserve local timezone cleanly without exposing arbitrary /etc files.
    let localtime = Path::new("/etc/localtime");
    if let Ok(canon) = localtime.canonicalize() {
        if canon.starts_with("/usr/share/zoneinfo") && canon.is_file() {
            args.push("--symlink".into());
            args.push(canon.into_os_string());
            args.push("/etc/localtime".into());
        }
    }

    if allow_network {
        // Canonicalize DNS/resolver regular files (Arch /etc/resolv.conf -> ../run/systemd/resolve/stub-resolv.conf)
        // and bind read-only without ever mounting /run or /etc/ssl/private.
        bind_ro_regular_if_under(
            args,
            Path::new("/etc/resolv.conf"),
            "/etc/resolv.conf",
            &[Path::new("/etc"), Path::new("/run")],
        );
        bind_ro_regular_if_under(
            args,
            Path::new("/etc/hosts"),
            "/etc/hosts",
            &[Path::new("/etc"), Path::new("/usr")],
        );
        bind_ro_regular_if_under(
            args,
            Path::new("/etc/nsswitch.conf"),
            "/etc/nsswitch.conf",
            &[Path::new("/etc"), Path::new("/usr")],
        );
        // TLS trust roots only — explicitly never mount /etc/ssl/private.
        bind_ro_dir_if_exists(args, Path::new("/etc/ssl/certs"), "/etc/ssl/certs");
        bind_ro_regular_if_under(
            args,
            Path::new("/etc/ssl/cert.pem"),
            "/etc/ssl/cert.pem",
            &[Path::new("/etc"), Path::new("/usr")],
        );
        bind_ro_regular_if_under(
            args,
            Path::new("/etc/ssl/openssl.cnf"),
            "/etc/ssl/openssl.cnf",
            &[Path::new("/etc"), Path::new("/usr")],
        );
        bind_ro_dir_if_exists(
            args,
            Path::new("/etc/ca-certificates"),
            "/etc/ca-certificates",
        );
    }

    Ok(())
}

fn bind_ro_regular_if_under(
    args: &mut Vec<OsString>,
    host_path: &Path,
    dest: &str,
    allowed_roots: &[&Path],
) {
    let Ok(canon) = host_path.canonicalize() else {
        return;
    };
    if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
        return;
    }
    let Ok(meta) = std::fs::symlink_metadata(&canon) else {
        return;
    };
    if !meta.file_type().is_symlink() && meta.is_file() {
        args.push("--ro-bind".into());
        args.push(canon.into_os_string());
        args.push(dest.into());
    }
}

fn bind_ro_dir_if_exists(args: &mut Vec<OsString>, host_path: &Path, dest: &str) {
    let Ok(meta) = std::fs::symlink_metadata(host_path) else {
        return;
    };
    if meta.is_dir() && !meta.file_type().is_symlink() {
        args.push("--ro-bind".into());
        args.push(host_path.as_os_str().to_os_string());
        args.push(dest.into());
    }
}

enum ProbeAttempt {
    Ok,
    FailedExit,
    TimedOut,
    SpawnFailed,
}

fn run_bwrap_probe(bwrap: &Path, true_bin: &str, disable_userns: bool) -> ProbeAttempt {
    let mut args: Vec<OsString> = Vec::with_capacity(36);
    args.push("--unshare-all".into());
    if disable_userns {
        args.push("--unshare-user".into());
        args.push("--disable-userns".into());
    }
    args.push("--die-with-parent".into());
    args.push("--new-session".into());
    args.push("--cap-drop".into());
    args.push("ALL".into());
    args.push("--hostname".into());
    args.push(SANDBOX_HOSTNAME.into());
    if push_system_mounts(&mut args, false).is_err() {
        return ProbeAttempt::SpawnFailed;
    }
    args.push("--dev".into());
    args.push("/dev".into());
    args.push("--proc".into());
    args.push("/proc".into());
    args.push("--size".into());
    args.push(SANDBOX_TMPFS_BYTES.into());
    args.push("--tmpfs".into());
    args.push("/tmp".into());
    args.push("--remount-ro".into());
    args.push("/".into());
    args.push("--clearenv".into());
    args.push("--setenv".into());
    args.push("PATH".into());
    args.push(SANDBOX_PATH.into());
    args.push("--".into());
    args.push(true_bin.into());

    let mut cmd = Command::new(bwrap);
    cmd.args(&args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // SAFETY: `cloexec_inherited_fds` uses only async-signal-safe syscalls.
    unsafe {
        cmd.pre_exec(|| cloexec_inherited_fds());
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return ProbeAttempt::SpawnFailed,
    };
    let pid = child.id();
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    ProbeAttempt::Ok
                } else {
                    ProbeAttempt::FailedExit
                };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_pgrp(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    return ProbeAttempt::TimedOut;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                kill_pgrp(pid);
                let _ = child.kill();
                let _ = child.wait();
                return ProbeAttempt::SpawnFailed;
            }
        }
    }
}

pub(crate) fn kill_pgrp(pid: u32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if let Ok(pid_i32) = i32::try_from(pid) {
        if pid_i32 > 1 {
            // SAFETY: pid_i32 is an unreaped child spawned with process_group(0).
            unsafe {
                kill(-pid_i32, SIGKILL);
            }
        }
    }
}

/// Probe a specific `bwrap` binary path (or `None` when absent).
pub(crate) fn probe_with_path(bwrap_candidate: Option<&Path>) -> SandboxRuntime {
    let Some(candidate) = bwrap_candidate else {
        return SandboxRuntime::Unavailable {
            reason: "bubblewrap (bwrap) not found".into(),
        };
    };
    let bwrap = match validate_bwrap_binary(candidate) {
        Ok(valid) => valid,
        Err(reason) => return SandboxRuntime::Unavailable { reason },
    };
    let Some(true_bin) = resolve_probe_true() else {
        return SandboxRuntime::Unavailable {
            reason: "host /usr/bin/true runtime binary missing for sandbox probe".into(),
        };
    };

    match run_bwrap_probe(&bwrap, true_bin, true) {
        ProbeAttempt::Ok => SandboxRuntime::Available {
            bwrap,
            disable_userns: true,
        },
        ProbeAttempt::FailedExit => {
            // Only retry without --disable-userns on clean non-zero exit (older bwrap < 0.8
            // or nested container), never on timeout or spawn failure.
            match run_bwrap_probe(&bwrap, true_bin, false) {
                ProbeAttempt::Ok => SandboxRuntime::Available {
                    bwrap,
                    disable_userns: false,
                },
                ProbeAttempt::TimedOut => SandboxRuntime::Unavailable {
                    reason: "bubblewrap sandbox probe timed out".into(),
                },
                ProbeAttempt::FailedExit | ProbeAttempt::SpawnFailed => {
                    SandboxRuntime::Unavailable {
                        reason: "bubblewrap sandbox probe failed (unprivileged user namespaces may be disabled)".into(),
                    }
                }
            }
        }
        ProbeAttempt::TimedOut => SandboxRuntime::Unavailable {
            reason: "bubblewrap sandbox probe timed out".into(),
        },
        ProbeAttempt::SpawnFailed => SandboxRuntime::Unavailable {
            reason: "failed to execute bubblewrap (bwrap)".into(),
        },
    }
}

/// Probe host `bubblewrap` availability and unprivileged user-namespace capability.
pub fn probe_system() -> SandboxRuntime {
    match find_system_bwrap() {
        Ok(bwrap) => probe_with_path(Some(&bwrap)),
        Err(reason) => SandboxRuntime::Unavailable { reason },
    }
}

pub(crate) fn sanitize_lang_env(raw: Option<&OsStr>) -> Option<String> {
    let s = raw?.to_str()?;
    if s.is_empty() || s.len() > MAX_ENV_PASSTHROUGH_BYTES {
        return None;
    }
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
    {
        Some(s.to_string())
    } else {
        None
    }
}

pub(crate) fn sanitize_tz_env(raw: Option<&OsStr>) -> Option<String> {
    let s = raw?.to_str()?;
    if s.is_empty()
        || s.len() > MAX_ENV_PASSTHROUGH_BYTES
        || s.starts_with(':')
        || s.starts_with('/')
        || s.contains("..")
    {
        return None;
    }
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'/' | b'+' | b'-' | b'.' | b':'))
    {
        Some(s.to_string())
    } else {
        None
    }
}

fn overlaps_system_mount_root(path: &Path) -> bool {
    SYSTEM_MOUNT_ROOTS.iter().any(|root| {
        let root_path = Path::new(root);
        path == root_path || path.starts_with(root_path) || root_path.starts_with(path)
    })
}

fn validate_private_host_dir(path: &Path, label: &str) -> Result<PathBuf, String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|_| format!("{label} cannot be inspected"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{label} must be a real directory"));
    }
    if !manifest::private_enough(&meta) {
        return Err(format!("{label} has unsafe ownership or permissions"));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| format!("{label} cannot be resolved"))?;
    let canon_meta = std::fs::symlink_metadata(&canonical)
        .map_err(|_| format!("{label} cannot be inspected"))?;
    if canon_meta.file_type().is_symlink() || !canon_meta.is_dir() {
        return Err(format!("{label} must be a real directory"));
    }
    if !manifest::private_enough(&canon_meta) {
        return Err(format!("{label} has unsafe ownership or permissions"));
    }
    if overlaps_system_mount_root(&canonical) {
        return Err(format!("{label} overlaps a protected system path"));
    }
    Ok(canonical)
}

/// Build the argv vector for launching `package` inside `bubblewrap`.
/// Separated from `Command` construction so unit tests can directly inspect every flag
/// and mount argument without spawning.
pub(crate) fn build_bwrap_args(
    package: &Package,
    data_dir: &Path,
    disable_userns: bool,
    lang: Option<&OsStr>,
    tz: Option<&OsStr>,
) -> Result<Vec<OsString>, String> {
    if !manifest::valid_name(&package.manifest.name) {
        return Err("invalid plugin name".into());
    }

    let canonical_pkg_dir = validate_private_host_dir(&package.dir, "plugin directory")?;
    let canonical_data_dir = validate_private_host_dir(data_dir, "plugin data directory")?;

    // Two-way disjointness prevents writable /data from overlapping read-only /plugin
    // (which would allow a sandboxed plugin to edit its own plugin.toml or binary).
    if canonical_pkg_dir == canonical_data_dir
        || canonical_pkg_dir.starts_with(&canonical_data_dir)
        || canonical_data_dir.starts_with(&canonical_pkg_dir)
    {
        return Err("plugin directory and plugin data directory must be disjoint".into());
    }

    let canonical_program = package
        .program
        .canonicalize()
        .map_err(|_| "plugin executable does not exist".to_string())?;
    let rel_program = canonical_program
        .strip_prefix(&canonical_pkg_dir)
        .map_err(|_| "plugin executable resolves outside plugin directory".to_string())?;
    if rel_program.as_os_str().is_empty()
        || !rel_program
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("plugin executable path is invalid inside sandbox".into());
    }

    // Re-validate every intermediate directory between package root and program.
    let mut ancestor = canonical_program.parent();
    while let Some(step) = ancestor {
        if step == canonical_pkg_dir {
            break;
        }
        let step_meta = std::fs::symlink_metadata(step)
            .map_err(|_| "plugin subdirectory cannot be inspected".to_string())?;
        if step_meta.file_type().is_symlink()
            || !step_meta.is_dir()
            || !manifest::private_enough(&step_meta)
        {
            return Err("plugin subdirectory has unsafe ownership or permissions".into());
        }
        ancestor = step.parent();
    }

    let prog_meta = std::fs::symlink_metadata(&canonical_program)
        .map_err(|_| "plugin executable cannot be inspected".to_string())?;
    if prog_meta.file_type().is_symlink()
        || !prog_meta.is_file()
        || prog_meta.mode() & 0o111 == 0
        || !manifest::private_enough(&prog_meta)
    {
        return Err("plugin executable has unsafe permissions".into());
    }

    let allow_network = package.manifest.has_permission(Permission::Network);
    let mut args: Vec<OsString> = Vec::with_capacity(64);
    args.push("--unshare-all".into());
    if disable_userns {
        args.push("--unshare-user".into());
        args.push("--disable-userns".into());
    }
    if allow_network {
        args.push("--share-net".into());
    }
    args.push("--die-with-parent".into());
    args.push("--new-session".into());
    args.push("--cap-drop".into());
    args.push("ALL".into());
    args.push("--hostname".into());
    args.push(SANDBOX_HOSTNAME.into());

    push_system_mounts(&mut args, allow_network)?;

    args.push("--dev".into());
    args.push("/dev".into());
    args.push("--proc".into());
    args.push("/proc".into());
    args.push("--size".into());
    args.push(SANDBOX_TMPFS_BYTES.into());
    args.push("--tmpfs".into());
    args.push("/tmp".into());

    args.push("--ro-bind".into());
    args.push(canonical_pkg_dir.into_os_string());
    args.push(SANDBOX_PLUGIN_DIR.into());

    args.push("--bind".into());
    args.push(canonical_data_dir.into_os_string());
    args.push(SANDBOX_DATA_DIR.into());

    // Lock sandbox root `/` read-only so only `/data` and 64 MiB `/tmp` are writable.
    args.push("--remount-ro".into());
    args.push("/".into());

    args.push("--chdir".into());
    args.push(SANDBOX_PLUGIN_DIR.into());

    args.push("--clearenv".into());
    for (k, v) in [
        ("PATH", SANDBOX_PATH),
        ("HOME", SANDBOX_DATA_DIR),
        ("TMPDIR", "/tmp"),
        ("NAARCHY_PLUGIN_DIR", SANDBOX_PLUGIN_DIR),
        ("NAARCHY_PLUGIN_DATA", SANDBOX_DATA_DIR),
    ] {
        args.push("--setenv".into());
        args.push(k.into());
        args.push(v.into());
    }
    if let Some(clean_lang) = sanitize_lang_env(lang) {
        args.push("--setenv".into());
        args.push("LANG".into());
        args.push(clean_lang.into());
    }
    if let Some(clean_tz) = sanitize_tz_env(tz) {
        args.push("--setenv".into());
        args.push("TZ".into());
        args.push(clean_tz.into());
    }
    args.push("--setenv".into());
    args.push("NAARCHY_API".into());
    args.push(package.manifest.api.to_string().into());
    args.push("--setenv".into());
    args.push("NAARCHY_PLUGIN".into());
    args.push(package.manifest.name.clone().into());

    args.push("--".into());
    let sandbox_program = Path::new(SANDBOX_PLUGIN_DIR).join(rel_program);
    args.push(sandbox_program.into_os_string());
    for arg in &package.manifest.args {
        args.push(arg.into());
    }
    Ok(args)
}

/// Build a hardened `bubblewrap` `Command` for `package`, re-validating the `bwrap`
/// binary, plugin paths, disjointness, environment allowlist, and `pre_exec` FD cleanup.
pub(crate) fn build_bwrap_command(
    bwrap_path: &Path,
    disable_userns: bool,
    package: &Package,
    data_dir: &Path,
) -> Result<Command, String> {
    let valid_bwrap = validate_bwrap_binary(bwrap_path)?;
    let args = build_bwrap_args(
        package,
        data_dir,
        disable_userns,
        std::env::var_os("LANG").as_deref(),
        std::env::var_os("TZ").as_deref(),
    )?;

    let mut cmd = Command::new(valid_bwrap);
    cmd.args(&args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: `cloexec_inherited_fds` uses only async-signal-safe syscalls.
    unsafe {
        cmd.pre_exec(|| cloexec_inherited_fds());
    }
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fn restore_perms(p: &Path) {
                if let Ok(meta) = std::fs::symlink_metadata(p) {
                    if meta.is_dir() && !meta.file_type().is_symlink() {
                        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
                        if let Ok(entries) = std::fs::read_dir(p) {
                            for e in entries.flatten() {
                                restore_perms(&e.path());
                            }
                        }
                    }
                }
            }
            restore_perms(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_pkg(base: &Path, name: &str, sandbox: &str, permissions: &[&str]) -> Package {
        let dir = base.join("plugins").join(name);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        for p in [base, &base.join("plugins"), &dir, &dir.join("bin")] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let perms = permissions
            .iter()
            .map(|p| format!("\"{p}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let manifest_path = dir.join("plugin.toml");
        std::fs::write(
            &manifest_path,
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\napi = 2\nexec = \"bin/run\"\nsandbox = \"{sandbox}\"\npermissions = [{perms}]\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let prog = dir.join("bin/run");
        std::fs::write(&prog, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o700)).unwrap();
        manifest::load(&dir).unwrap()
    }

    #[test]
    fn evaluate_policy_matrix_is_strictly_fail_closed() {
        let avail = SandboxRuntime::Available {
            bwrap: PathBuf::from("/usr/bin/bwrap"),
            disable_userns: true,
        };
        let unavail = SandboxRuntime::Unavailable {
            reason: "bubblewrap (bwrap) not found".into(),
        };

        assert_eq!(
            evaluate_policy(SandboxMode::None, false, &avail),
            SandboxDecision::Unsandboxed
        );
        assert_eq!(
            evaluate_policy(SandboxMode::None, false, &unavail),
            SandboxDecision::Unsandboxed
        );
        // require_sandbox = true refuses SandboxMode::None with policy error even when bwrap is absent.
        match evaluate_policy(SandboxMode::None, true, &unavail) {
            SandboxDecision::Refused(msg) => assert!(msg.contains("require_sandbox"), "{msg}"),
            other => panic!("expected policy refusal, got {other:?}"),
        }
        match evaluate_policy(SandboxMode::None, true, &avail) {
            SandboxDecision::Refused(msg) => assert!(msg.contains("require_sandbox"), "{msg}"),
            other => panic!("expected policy refusal, got {other:?}"),
        }
        // Strict + Available -> Sandboxed; Strict + Unavailable -> Refused (never Unsandboxed).
        assert_eq!(
            evaluate_policy(SandboxMode::Strict, false, &avail),
            SandboxDecision::Sandboxed {
                bwrap: PathBuf::from("/usr/bin/bwrap"),
                disable_userns: true,
            }
        );
        assert_eq!(
            evaluate_policy(SandboxMode::Strict, true, &avail),
            SandboxDecision::Sandboxed {
                bwrap: PathBuf::from("/usr/bin/bwrap"),
                disable_userns: true,
            }
        );
        match evaluate_policy(SandboxMode::Strict, false, &unavail) {
            SandboxDecision::Refused(msg) => assert!(msg.contains("bwrap"), "{msg}"),
            other => panic!("expected unavailable refusal, got {other:?}"),
        }
    }

    #[test]
    fn bwrap_lookup_and_probe_reject_missing_broken_and_group_writable_binaries() {
        let base =
            std::env::temp_dir().join(format!("naarchy-sbx-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let bin_dir = base.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Missing bwrap -> Unavailable
        assert!(!probe_with_path(None).is_available());
        assert!(find_bwrap_in(&[], Some(bin_dir.as_os_str())).is_err());

        // Broken bwrap exiting 1 -> Unavailable (and never leaks stderr)
        let broken = bin_dir.join("bwrap");
        std::fs::write(&broken, "#!/bin/sh\necho secret-bwrap-stderr >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o700)).unwrap();
        let res = probe_with_path(Some(&broken));
        assert!(!res.is_available());
        let reason = res.unavailable_reason().unwrap();
        assert!(!reason.contains("secret-bwrap-stderr"), "{reason}");

        // Group-writable bwrap -> rejected before execution
        std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o775)).unwrap();
        let res_perm = probe_with_path(Some(&broken));
        assert!(!res_perm.is_available());
        assert!(res_perm
            .unavailable_reason()
            .unwrap()
            .contains("unsafe ownership or permissions"));
        std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Group-writable parent dir -> rejected
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(validate_bwrap_binary(&broken).is_err());
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Relative PATH segment is ignored; system_paths takes priority over PATH.
        let sys_dir = base.join("sys");
        std::fs::create_dir_all(&sys_dir).unwrap();
        std::fs::set_permissions(&sys_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sys_bwrap = sys_dir.join("bwrap");
        std::fs::write(&sys_bwrap, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&sys_bwrap, std::fs::Permissions::from_mode(0o700)).unwrap();
        let found = find_bwrap_in(&[sys_bwrap.as_path()], Some(bin_dir.as_os_str())).unwrap();
        assert_eq!(found, sys_bwrap.canonicalize().unwrap());
        assert!(find_bwrap_in(&[], Some(OsStr::new("relative/dir"))).is_err());
    }

    #[test]
    fn build_bwrap_args_isolates_network_env_and_validates_disjoint_paths() {
        let base =
            std::env::temp_dir().join(format!("naarchy-sbx-arg-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let data = base.join("data").join("demo");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::set_permissions(base.join("data"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();

        // 1) Strict plugin WITHOUT network
        let pkg = make_pkg(&base, "demo", "strict", &[]);
        let args = build_bwrap_args(
            &pkg,
            &data,
            true,
            Some(OsStr::new("en_US.UTF-8")),
            Some(OsStr::new("America/New_York")),
        )
        .unwrap();
        let strs: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(strs.contains(&"--unshare-all".into()));
        assert!(strs.contains(&"--unshare-user".into()));
        assert!(strs.contains(&"--disable-userns".into()));
        assert!(strs.contains(&"--die-with-parent".into()));
        assert!(strs.contains(&"--new-session".into()));
        assert!(strs.contains(&"--cap-drop".into()));
        assert!(strs.contains(&"ALL".into()));
        assert!(strs.contains(&"--clearenv".into()));
        assert!(strs.contains(&SANDBOX_TMPFS_BYTES.into()));
        assert!(strs.contains(&"--tmpfs".into()));
        assert!(strs.windows(2).any(|w| w == ["--remount-ro", "/"]));
        assert!(strs.contains(&SANDBOX_HOSTNAME.into()));
        assert!(!strs.contains(&"--share-net".into()));
        assert!(!strs.contains(&"/etc/resolv.conf".into()));
        assert!(!strs.contains(&"/etc/ssl/private".into()));
        assert!(!strs.contains(&"/etc/ssl/certs".into()));
        assert!(!strs.contains(&"XDG_RUNTIME_DIR".into()));
        assert!(strs.windows(3).any(|w| w == ["--setenv", "HOME", "/data"]));
        assert!(strs.windows(3).any(|w| w == ["--setenv", "TMPDIR", "/tmp"]));
        assert!(strs
            .windows(3)
            .any(|w| w == ["--setenv", "NAARCHY_PLUGIN_DIR", "/plugin"]));
        assert!(strs
            .windows(3)
            .any(|w| w == ["--setenv", "NAARCHY_PLUGIN_DATA", "/data"]));
        assert!(strs
            .windows(3)
            .any(|w| w == ["--setenv", "LANG", "en_US.UTF-8"]));
        assert!(strs
            .windows(3)
            .any(|w| w == ["--setenv", "TZ", "America/New_York"]));
        assert!(strs.windows(2).any(|w| w == ["--", "/plugin/bin/run"]));

        // 2) Strict plugin WITH network includes --share-net and never /etc/ssl/private
        let pkg_net = make_pkg(&base, "netdemo", "strict", &["network"]);
        let net_args = build_bwrap_args(
            &pkg_net,
            &data,
            true,
            Some(OsStr::new("bad;lang")),
            Some(OsStr::new(":/etc/passwd")),
        )
        .unwrap();
        let net_strs: Vec<String> = net_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(net_strs.contains(&"--share-net".into()));
        assert!(!net_strs.contains(&"/etc/ssl/private".into()));
        assert!(
            !net_strs.contains(&"LANG".into()),
            "unsafe LANG must be dropped"
        );
        assert!(
            !net_strs.contains(&"TZ".into()),
            "leading-colon TZ must be dropped"
        );

        // 3) Overlapping / identical pkg_dir and data_dir are refused fail-closed.
        assert!(build_bwrap_args(&pkg, &pkg.dir, true, None, None).is_err());
        let nested_in_pkg = pkg.dir.join("bin");
        assert!(build_bwrap_args(&pkg, &nested_in_pkg, true, None, None).is_err());
        let parent_of_pkg = base.join("plugins");
        assert!(build_bwrap_args(&pkg, &parent_of_pkg, true, None, None).is_err());

        // 4) Path under /tmp or ~/.cache works cleanly (smoke.sh & ci-local.sh compatibility),
        //    while system root /usr is rejected.
        assert!(build_bwrap_args(&pkg, Path::new("/usr"), true, None, None).is_err());
    }

    #[test]
    fn env_sanitizers_enforce_strict_allowlists() {
        assert_eq!(
            sanitize_lang_env(Some(OsStr::new("C.UTF-8"))).as_deref(),
            Some("C.UTF-8")
        );
        assert_eq!(sanitize_lang_env(Some(OsStr::new("en_US.UTF-8;id"))), None);
        assert_eq!(sanitize_lang_env(Some(OsStr::new(""))), None);
        assert_eq!(
            sanitize_tz_env(Some(OsStr::new("UTC"))).as_deref(),
            Some("UTC")
        );
        assert_eq!(
            sanitize_tz_env(Some(OsStr::new("America/New_York"))).as_deref(),
            Some("America/New_York")
        );
        assert_eq!(sanitize_tz_env(Some(OsStr::new(":/etc/shadow"))), None);
        assert_eq!(sanitize_tz_env(Some(OsStr::new("../etc/passwd"))), None);
        assert_eq!(sanitize_tz_env(Some(OsStr::new("/etc/localtime"))), None);
    }

    #[test]
    fn real_system_bwrap_probe_succeeds_on_host() {
        let rt = probe_system();
        assert!(
            rt.is_available(),
            "expected working bubblewrap on host, got: {rt:?}"
        );
    }
}
