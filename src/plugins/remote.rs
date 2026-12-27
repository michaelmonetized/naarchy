//! Pinned Git-URL plugin installation with pre-checksum RCE hardening (Section 4.4).
//!
//! Security invariants:
//! - Production builds accept strictly `https://` Git repository URLs with no
//!   embedded credentials, no query/fragment, no leading `-`, no control/bidi
//!   characters, and a valid IPv4, bracketed IPv6, or non-numeric-TLD hostname.
//! - Requires an immutable 40-character hexadecimal Git commit SHA (`--rev`).
//! - Never executes a working-tree checkout, smudge filter, hook, or submodule:
//!   runs `git init --bare --template= --object-format=sha1` inside a CSPRNG-named
//!   private `0o700` temporary workspace outside `plugins/`, fetches shallowly
//!   with `--depth 1 --no-tags --no-recurse-submodules -- <url> <rev>`, verifies
//!   exact single-line `FETCH_HEAD` + `FETCH_HEAD^{commit} == <rev>`, and streams
//!   deterministic `git archive --format=tar <rev>` directly into SHA-256 and a
//!   private `0o600` file (`O_CREAT | O_EXCL | O_NOFOLLOW`).
//! - Every `git` process runs with `env_clear()`, explicit Section 4.4 `GIT_*`
//!   and `-c` allowlists, isolated empty `HOME`/`XDG_CONFIG_HOME`/`TMPDIR`/`CWD`,
//!   `cloexec_inherited_fds()`, `process_group(0)`, bounded pipe drainers, a
//!   whole-workspace 128 MiB fetch disk-bomb cap, and wall-clock `SIGKILL`
//!   watchdogs that signal `-pgid` only while unreaped.
//! - Verifies `--sha256` (constant-time) BEFORE unpacking a single byte, then
//!   extracts via [`super::archive::unpack_tar_safe`], validates via
//!   [`super::manifest::load`], and delegates atomic swap + `.disabled`
//!   preservation to [`super::cli::install`].

use super::archive::{self, ExtractLimits};
use super::cli::{self, resolve_path};
use super::{check_root, manifest, protocol, sandbox};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_REMOTE_URL_BYTES: usize = 2_048;
const MAX_FETCH_HEAD_BYTES: usize = 16 * 1024;
const MAX_CAPTURE_BYTES: usize = 8 * 1024;
/// Hard ceiling on total bytes written anywhere inside the temp workspace during `git fetch`.
const MAX_FETCH_WORKSPACE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_WORKSPACE_WALK_ENTRIES: usize = 32_768;
const MAX_WORKSPACE_WALK_DEPTH: usize = 24;
const SYSTEM_GIT_PATHS: &[&str] = &["/usr/bin/git", "/bin/git"];

/// Outcome returned by a successful pinned Git-URL plugin installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInstallOutcome {
    pub name: String,
    pub preserved_disabled: bool,
    pub rev: String,
    pub sha256: String,
    pub sha256_verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FetchPolicy {
    HttpsOnly,
    #[cfg(test)]
    LocalFileForTest,
}

#[derive(Debug, Clone, Copy)]
struct GitTimeouts {
    init: Duration,
    fetch: Duration,
    rev_parse: Duration,
    archive: Duration,
}

impl GitTimeouts {
    const DEFAULT: Self = Self {
        init: Duration::from_secs(15),
        fetch: Duration::from_secs(60),
        rev_parse: Duration::from_secs(15),
        archive: Duration::from_secs(30),
    };
}

// ---------------------------------------------------------------------------
// URL, Revision & Digest Validation
// ---------------------------------------------------------------------------

fn has_rfc3986_scheme(raw: &str) -> bool {
    let Some(pos) = raw.find("://") else {
        return false;
    };
    let scheme = &raw[..pos];
    let bytes = scheme.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_git_scp_shorthand(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("git@") else {
        return false;
    };
    match rest.find(':') {
        Some(colon) if colon > 0 => !rest[..colon].contains('/'),
        _ => false,
    }
}

/// Detect whether a target argument without `--rev`/`--sha256` looks like a remote
/// Git URL or transport specifier, while preserving valid POSIX local paths such as
/// `./@scope/pkg`, `2026:10/plug`, or `/path/with:colon`.
pub(crate) fn looks_like_remote_without_flags(raw: &str) -> bool {
    if raw.starts_with('/') || raw.starts_with("./") || raw.starts_with("../") {
        return false;
    }
    if has_rfc3986_scheme(raw) {
        return true;
    }
    if raw.as_bytes().get(..5).is_some_and(|prefix| {
        prefix.eq_ignore_ascii_case(b"ext::") || prefix.eq_ignore_ascii_case(b"file:")
    }) {
        return true;
    }
    is_git_scp_shorthand(raw)
}

fn validate_port(port: &str) -> Result<u16, &'static str> {
    if !(1..=5).contains(&port.len())
        || port.starts_with('0')
        || !port.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("invalid port in remote plugin URL");
    }
    port.parse::<u16>()
        .ok()
        .filter(|&p| p >= 1)
        .ok_or("port out of range in remote plugin URL")
}

fn is_valid_remote_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    let mut last_label: &[u8] = &[];
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return false;
        }
        last_label = bytes;
    }
    // Reject ambiguous legacy inet_aton forms (`2130706433`, `0177.0.0.1`, `127.1`, `0x7f000001`):
    // no valid DNS TLD (or `localhost`) begins with an ASCII digit.
    !last_label.is_empty() && !last_label[0].is_ascii_digit()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn validate_url_path(path: &str) -> Result<(), &'static str> {
    if !path.starts_with('/') || path.len() <= 1 {
        return Err("remote plugin URL must include a repository path");
    }
    if path.bytes().any(|b| matches!(b, b'[' | b']')) {
        return Err("remote plugin URL path contains disallowed brackets");
    }
    for seg in path[1..].split('/') {
        if seg.is_empty() {
            return Err("remote plugin URL path must not contain empty segments");
        }
        if seg == "." || seg == ".." {
            return Err("remote plugin URL path must not contain '.' or '..' segments");
        }
    }
    let bytes = path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("remote plugin URL contains malformed percent-encoding");
            }
            let hi = hex_nibble(bytes[i + 1])
                .ok_or("remote plugin URL contains malformed percent-encoding")?;
            let lo = hex_nibble(bytes[i + 2])
                .ok_or("remote plugin URL contains malformed percent-encoding")?;
            let decoded = (hi << 4) | lo;
            if decoded <= 0x1F || decoded == 0x7F {
                return Err("remote plugin URL contains percent-encoded control character");
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// Strictly validate a remote Git repository URL.
///
/// Always returns static `&'static str` errors so embedded credentials or query
/// strings in malformed input are never echoed to stderr or logs.
pub(crate) fn validate_remote_url(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("remote plugin URL must not be empty");
    }
    if raw.len() > MAX_REMOTE_URL_BYTES {
        return Err("remote plugin URL exceeds 2048 bytes");
    }
    if raw.starts_with('-') {
        return Err("remote plugin URL must not start with '-'");
    }
    if !raw.bytes().all(|b| {
        b.is_ascii_graphic()
            && !matches!(
                b,
                b'\\' | b'<' | b'>' | b'"' | b'`' | b'^' | b'{' | b'|' | b'}'
            )
    }) {
        return Err("remote plugin URL contains disallowed characters");
    }
    let rest = raw
        .strip_prefix("https://")
        .ok_or("remote plugin URL must use https://")?;
    if rest.bytes().any(|b| matches!(b, b'?' | b'#')) {
        return Err("remote plugin URL must not include query strings or fragments");
    }
    let Some(slash) = rest.find('/') else {
        return Err("remote plugin URL must include a repository path");
    };
    let (authority, path) = rest.split_at(slash);
    if authority.is_empty() {
        return Err("remote plugin URL is missing a host");
    }
    if authority.contains('@') {
        return Err("remote plugin URL must not include embedded credentials");
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6_str, after_close)) = after_open.split_once(']') else {
            return Err("unclosed IPv6 literal in remote plugin URL");
        };
        if ipv6_str.is_empty() || ipv6_str.contains('%') || ipv6_str.parse::<Ipv6Addr>().is_err() {
            return Err("invalid IPv6 host in remote plugin URL");
        }
        if !after_close.is_empty() {
            let Some(port) = after_close.strip_prefix(':') else {
                return Err("unexpected characters after IPv6 host in remote plugin URL");
            };
            validate_port(port)?;
        }
    } else {
        if authority.bytes().any(|b| matches!(b, b'[' | b']')) {
            return Err("unexpected bracket in remote plugin URL host");
        }
        let host = match authority.split_once(':') {
            Some((h, port)) => {
                validate_port(port)?;
                h
            }
            None => authority,
        };
        if host.parse::<Ipv4Addr>().is_err() && !is_valid_remote_hostname(host) {
            return Err("invalid host in remote plugin URL");
        }
    }
    validate_url_path(path)?;
    Ok(raw.to_string())
}

/// Validate a pinned 40-character hexadecimal Git commit SHA, normalized to lowercase.
pub(crate) fn validate_commit_sha(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    if bytes.len() != 40 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err("--rev must be a 40-character hexadecimal Git commit SHA");
    }
    Ok(raw.to_ascii_lowercase())
}

/// Validate a 64-character hexadecimal SHA-256 archive digest, normalized to lowercase.
pub(crate) fn validate_sha256(raw: &str) -> Result<([u8; 32], String), &'static str> {
    archive::parse_sha256_hex(raw)
}

// ---------------------------------------------------------------------------
// Trusted `git` Binary Lookup
// ---------------------------------------------------------------------------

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

pub(crate) fn validate_git_binary(candidate: &Path) -> Result<PathBuf, String> {
    if !candidate.is_absolute() {
        return Err("git binary path must be absolute".into());
    }
    if let Some(parent) = candidate.parent() {
        if !check_trusted_dir(parent) {
            return Err("git parent directory has unsafe ownership or permissions".into());
        }
    }
    let canonical = candidate
        .canonicalize()
        .map_err(|_| "git is required for remote plugin installs".to_string())?;
    if let Some(canon_parent) = canonical.parent() {
        if !check_trusted_dir(canon_parent) {
            return Err("git directory has unsafe ownership or permissions".into());
        }
    }
    let meta = std::fs::symlink_metadata(&canonical)
        .map_err(|_| "git binary cannot be inspected".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.mode() & 0o111 == 0 {
        return Err("git path is not an executable regular file".into());
    }
    if !safe_owner_and_mode(&meta) {
        return Err("git binary has unsafe ownership or permissions".into());
    }
    Ok(canonical)
}

pub(crate) fn find_git_in(
    system_paths: &[&Path],
    path_env: Option<&OsStr>,
) -> Result<PathBuf, String> {
    let mut unsafe_err: Option<String> = None;

    for &sys in system_paths {
        if sys.exists() || std::fs::symlink_metadata(sys).is_ok() {
            match validate_git_binary(sys) {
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
            let candidate = dir.join("git");
            if candidate.exists() || std::fs::symlink_metadata(&candidate).is_ok() {
                match validate_git_binary(&candidate) {
                    Ok(valid) => return Ok(valid),
                    Err(err) => {
                        unsafe_err.get_or_insert(err);
                    }
                }
            }
        }
    }

    Err(unsafe_err.unwrap_or_else(|| "git is required for remote plugin installs".into()))
}

fn find_system_git() -> Result<PathBuf, String> {
    let sys: Vec<&Path> = SYSTEM_GIT_PATHS.iter().map(Path::new).collect();
    find_git_in(&sys, std::env::var_os("PATH").as_deref())
}

// ---------------------------------------------------------------------------
// Private `0o700` Temporary Workspace Outside `plugins/` (RAII Cleanup)
// ---------------------------------------------------------------------------

fn fill_csprng_bytes(out: &mut [u8; 16]) -> Result<(), String> {
    if let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(crate::util::O_NOFOLLOW | crate::util::O_NONBLOCK)
        .open("/dev/urandom")
    {
        if file.read_exact(out).is_ok() {
            return Ok(());
        }
    }

    extern "C" {
        fn getrandom(buf: *mut u8, buflen: usize, flags: u32) -> isize;
    }
    let mut filled = 0usize;
    while filled < out.len() {
        // SAFETY: `out[filled..]` is a valid writable buffer of `out.len() - filled` bytes.
        let rc = unsafe { getrandom(out.as_mut_ptr().add(filled), out.len() - filled, 0) };
        if rc > 0 {
            filled += rc as usize;
            continue;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err("failed to obtain random bytes for temporary staging directory".into());
    }
    Ok(())
}

fn hex_encode_16(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

fn validate_temp_base_dir(raw_base: &Path, plugins_root: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(raw_base)
        .map_err(|_| "temporary directory is unavailable".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("temporary directory must be a real directory".into());
    }
    let canon = raw_base
        .canonicalize()
        .map_err(|_| "temporary directory cannot be resolved".to_string())?;
    if !canon.is_absolute() {
        return Err("temporary directory must be an absolute path".into());
    }
    let canon_meta = std::fs::symlink_metadata(&canon)
        .map_err(|_| "temporary directory cannot be inspected".to_string())?;
    if canon_meta.file_type().is_symlink() || !canon_meta.is_dir() {
        return Err("temporary directory must be a real directory".into());
    }
    let uid = canon_meta.uid();
    let mode = canon_meta.mode();
    let my_uid = crate::util::current_uid();
    let is_private_owned = uid == my_uid && (mode & 0o022 == 0);
    let is_safe_sticky = (uid == 0 || uid == my_uid) && (mode & 0o1000 != 0);
    if !is_private_owned && !is_safe_sticky {
        return Err(
            "temporary directory must be private (no group/world write) or sticky (e.g. /tmp)"
                .into(),
        );
    }
    if let Some(resolved_root) = resolve_path(plugins_root) {
        if canon == resolved_root || canon.starts_with(&resolved_root) {
            return Err(
                "temporary directory must not be inside the plugins directory (check TMPDIR)"
                    .into(),
            );
        }
    }
    Ok(canon)
}

fn create_private_subdir(path: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .map_err(|_| "failed to create private staging subdirectory".to_string())?;
    let dir_fd = OpenOptions::new()
        .read(true)
        .custom_flags(crate::util::O_NOFOLLOW | crate::util::O_NONBLOCK)
        .open(path)
        .map_err(|_| "failed to verify private staging subdirectory".to_string())?;
    let meta = dir_fd
        .metadata()
        .map_err(|_| "failed to inspect private staging subdirectory".to_string())?;
    if !meta.is_dir() || meta.uid() != crate::util::current_uid() {
        return Err("staging subdirectory failed ownership verification".into());
    }
    dir_fd
        .set_permissions(std::fs::Permissions::from_mode(0o700))
        .map_err(|_| "failed to tighten staging subdirectory permissions".to_string())?;
    Ok(())
}

fn make_owned_dirs_removable(dir: &Path, depth: usize, visited: &mut usize) {
    if depth > MAX_WORKSPACE_WALK_DEPTH || *visited >= MAX_WORKSPACE_WALK_ENTRIES {
        return;
    }
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != crate::util::current_uid() {
        return;
    }
    *visited += 1;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *visited >= MAX_WORKSPACE_WALK_ENTRIES {
            break;
        }
        let path = entry.path();
        if let Ok(m) = std::fs::symlink_metadata(&path) {
            if !m.file_type().is_symlink() && m.is_dir() {
                make_owned_dirs_removable(&path, depth + 1, visited);
            }
        }
    }
}

pub(crate) struct TempWorkspace {
    pub(crate) root: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) tmp: PathBuf,
    pub(crate) repo: PathBuf,
    pub(crate) unpacked: PathBuf,
}

impl TempWorkspace {
    pub(crate) fn create_outside(plugins_root: &Path) -> Result<Self, String> {
        Self::create_in(&std::env::temp_dir(), plugins_root)
    }

    pub(crate) fn create_in(base_tmp: &Path, plugins_root: &Path) -> Result<Self, String> {
        let base = validate_temp_base_dir(base_tmp, plugins_root)?;
        let my_uid = crate::util::current_uid();

        let resolved_plugins = resolve_path(plugins_root);
        let mut root = None;
        for _ in 0..32 {
            let mut rnd = [0u8; 16];
            fill_csprng_bytes(&mut rnd)?;
            let candidate = base.join(format!("naarchy-remote-{}", hex_encode_16(&rnd)));
            if let Some(rp) = &resolved_plugins {
                if paths_overlap(&candidate, rp) {
                    return Err("temporary staging directory overlaps plugins directory".into());
                }
            }
            match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => {
                    root = Some(candidate);
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => {
                    return Err("failed to create private temporary staging directory".into());
                }
            }
        }
        let root = root
            .ok_or_else(|| "failed to allocate unique temporary staging directory".to_string())?;

        let verify_result = (|| -> Result<Self, String> {
            let dir_fd = OpenOptions::new()
                .read(true)
                .custom_flags(crate::util::O_NOFOLLOW | crate::util::O_NONBLOCK)
                .open(&root)
                .map_err(|_| "failed to open temporary staging directory safely".to_string())?;
            let meta = dir_fd
                .metadata()
                .map_err(|_| "failed to inspect temporary staging directory".to_string())?;
            if !meta.is_dir() || meta.uid() != my_uid {
                return Err("temporary staging directory failed ownership verification".into());
            }
            dir_fd
                .set_permissions(std::fs::Permissions::from_mode(0o700))
                .map_err(|_| "failed to set 0700 permissions on staging directory".to_string())?;
            let refreshed = dir_fd
                .metadata()
                .map_err(|_| "failed to verify staging directory permissions".to_string())?;
            if refreshed.mode() & 0o077 != 0 {
                return Err("temporary staging directory is not private (0700)".into());
            }

            let canon_root = root
                .canonicalize()
                .map_err(|_| "failed to resolve temporary staging directory".to_string())?;
            if let Some(resolved_plugins) = resolve_path(plugins_root) {
                if paths_overlap(&canon_root, &resolved_plugins) {
                    return Err("temporary staging directory overlaps plugins directory".into());
                }
            }

            let home = canon_root.join("home");
            let tmp = canon_root.join("tmp");
            let repo = canon_root.join("repo.git");
            let unpacked = canon_root.join("unpacked");
            for sub in [&home, &tmp, &repo, &unpacked] {
                create_private_subdir(sub)?;
            }

            Ok(Self {
                root: canon_root,
                home,
                tmp,
                repo,
                unpacked,
            })
        })();

        if verify_result.is_err() {
            let mut visited = 0usize;
            make_owned_dirs_removable(&root, 0, &mut visited);
            let _ = std::fs::remove_dir_all(&root);
        }
        verify_result
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let mut visited = 0usize;
        make_owned_dirs_removable(&self.root, 0, &mut visited);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------
// Locked-Down `git` Environment & Command Builders
// ---------------------------------------------------------------------------

pub(crate) fn build_git_env(
    ws: &TempWorkspace,
    policy: FetchPolicy,
) -> Vec<(&'static str, OsString)> {
    let allow_protocol = match policy {
        FetchPolicy::HttpsOnly => "https",
        #[cfg(test)]
        FetchPolicy::LocalFileForTest => "file",
    };
    vec![
        ("PATH", OsString::from("/usr/bin:/bin")),
        ("HOME", ws.home.as_os_str().to_os_string()),
        ("XDG_CONFIG_HOME", ws.home.as_os_str().to_os_string()),
        ("TMPDIR", ws.tmp.as_os_str().to_os_string()),
        ("LC_ALL", OsString::from("C")),
        ("TZ", OsString::from("UTC")),
        (
            "GIT_CEILING_DIRECTORIES",
            ws.root.as_os_str().to_os_string(),
        ),
        ("GIT_CONFIG_GLOBAL", OsString::from("/dev/null")),
        ("GIT_CONFIG_SYSTEM", OsString::from("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", OsString::from("1")),
        ("GIT_TERMINAL_PROMPT", OsString::from("0")),
        ("GIT_ALLOW_PROTOCOL", OsString::from(allow_protocol)),
        ("GIT_SSH", OsString::from("/bin/false")),
        ("GIT_SSH_COMMAND", OsString::from("/bin/false")),
        ("GIT_ASKPASS", OsString::from("/bin/false")),
        ("GIT_ATTR_NOSYSTEM", OsString::from("1")),
        ("GIT_NO_REPLACE_OBJECTS", OsString::from("1")),
    ]
}

fn push_locked_git_prefix(args: &mut Vec<OsString>, policy: FetchPolicy) {
    args.push("--no-pager".into());
    let protocol_allow_pair = match policy {
        FetchPolicy::HttpsOnly => "protocol.https.allow=always",
        #[cfg(test)]
        FetchPolicy::LocalFileForTest => "protocol.file.allow=always",
    };
    let config_entries = [
        "protocol.allow=never",
        protocol_allow_pair,
        "http.followRedirects=initial",
        "http.sslVerify=true",
        "http.emptyAuth=false",
        "http.cookieFile=",
        "core.hooksPath=/dev/null",
        "core.symlinks=false",
        "core.fsmonitor=false",
        "core.askPass=/bin/false",
        "core.sshCommand=/bin/false",
        "core.pager=",
        "core.autocrlf=false",
        "core.attributesFile=/dev/null",
        "filter.lfs.smudge=",
        "filter.lfs.process=",
        "submodule.recurse=false",
        "transfer.fsckObjects=true",
        "fetch.fsckObjects=true",
        "credential.helper=",
        "gc.auto=0",
        "maintenance.auto=false",
        "maintenance.autoDetach=false",
        "fetch.writeCommitGraph=false",
        "tar.umask=0002",
        "init.defaultBranch=main",
    ];
    for entry in config_entries {
        args.push("-c".into());
        args.push(entry.into());
    }
}

fn git_dir_arg(repo_dir: &Path) -> OsString {
    let mut arg = OsString::from("--git-dir=");
    arg.push(repo_dir.as_os_str());
    arg
}

pub(crate) fn build_git_init_args(repo_dir: &Path, policy: FetchPolicy) -> Vec<OsString> {
    let mut args = Vec::with_capacity(64);
    push_locked_git_prefix(&mut args, policy);
    args.push("init".into());
    args.push("--bare".into());
    args.push("--quiet".into());
    args.push("--template=".into());
    args.push("--object-format=sha1".into());
    args.push("--".into());
    args.push(repo_dir.as_os_str().to_os_string());
    args
}

pub(crate) fn build_git_fetch_args(
    repo_dir: &Path,
    url: &str,
    rev: &str,
    policy: FetchPolicy,
) -> Vec<OsString> {
    let mut args = Vec::with_capacity(68);
    push_locked_git_prefix(&mut args, policy);
    args.push(git_dir_arg(repo_dir));
    args.push("fetch".into());
    args.push("--depth".into());
    args.push("1".into());
    args.push("--no-tags".into());
    args.push("--no-recurse-submodules".into());
    args.push("--".into());
    args.push(url.into());
    args.push(rev.into());
    args
}

pub(crate) fn build_git_rev_parse_args(repo_dir: &Path, policy: FetchPolicy) -> Vec<OsString> {
    let mut args = Vec::with_capacity(64);
    push_locked_git_prefix(&mut args, policy);
    args.push(git_dir_arg(repo_dir));
    args.push("rev-parse".into());
    args.push("--verify".into());
    args.push("--quiet".into());
    args.push("FETCH_HEAD^{commit}".into());
    args
}

pub(crate) fn build_git_archive_args(
    repo_dir: &Path,
    rev: &str,
    policy: FetchPolicy,
) -> Vec<OsString> {
    let mut args = Vec::with_capacity(64);
    push_locked_git_prefix(&mut args, policy);
    args.push(git_dir_arg(repo_dir));
    args.push("archive".into());
    args.push("--format=tar".into());
    args.push(rev.into());
    args
}

pub(crate) fn build_git_command(
    git_bin: &Path,
    ws: &TempWorkspace,
    args: &[OsString],
    policy: FetchPolicy,
) -> Command {
    let mut cmd = Command::new(git_bin);
    cmd.args(args)
        .env_clear()
        .envs(build_git_env(ws, policy))
        .current_dir(&ws.home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: `cloexec_inherited_fds` calls only async-signal-safe syscalls.
    unsafe {
        cmd.pre_exec(|| sandbox::cloexec_inherited_fds());
    }
    cmd
}

// ---------------------------------------------------------------------------
// Bounded Subprocess Execution, Workspace Disk Cap & Archive Streaming
// ---------------------------------------------------------------------------

fn drain_bounded(mut reader: impl Read, limit: usize) -> Vec<u8> {
    let mut captured = Vec::with_capacity(limit.min(1024));
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if captured.len() < limit {
                    let take = (limit - captured.len()).min(n);
                    captured.extend_from_slice(&buf[..take]);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    captured
}

fn measure_dir_bytes(
    dir: &Path,
    depth: usize,
    entries: &mut usize,
    total: &mut u64,
    cap: u64,
) -> bool {
    if depth > MAX_WORKSPACE_WALK_DEPTH || *entries >= MAX_WORKSPACE_WALK_ENTRIES {
        return false;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return true;
    };
    for item in read_dir.flatten() {
        *entries += 1;
        if *entries > MAX_WORKSPACE_WALK_ENTRIES {
            return false;
        }
        let path = item.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            // Packfile renames (`tmp_pack_*`) can vanish mid-scan; ignore transient NotFound.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !measure_dir_bytes(&path, depth + 1, entries, total, cap) {
                return false;
            }
        } else if meta.is_file() {
            *total = total.saturating_add(meta.len());
            if *total > cap {
                return false;
            }
        }
    }
    true
}

fn workspace_within_cap(root: &Path, cap: u64) -> bool {
    let mut entries = 0usize;
    let mut total = 0u64;
    measure_dir_bytes(root, 0, &mut entries, &mut total, cap)
}

#[derive(Debug)]
struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_git_bounded(
    mut cmd: Command,
    timeout: Duration,
    workspace_cap: Option<(&Path, u64)>,
    label: &'static str,
) -> Result<GitOutput, String> {
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            "git is required for remote plugin installs".to_string()
        } else {
            format!("failed to spawn {label}")
        }
    })?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("missing stdout pipe for {label}"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("missing stderr pipe for {label}"))?;

    let out_thread = std::thread::spawn(move || drain_bounded(stdout, MAX_CAPTURE_BYTES));
    let err_thread = std::thread::spawn(move || drain_bounded(stderr, MAX_CAPTURE_BYTES));

    let deadline = Instant::now() + timeout;
    let mut last_disk_check = Instant::now();
    let status = loop {
        if let Some((ws_root, cap)) = workspace_cap {
            if last_disk_check.elapsed() >= Duration::from_millis(200) {
                last_disk_check = Instant::now();
                if !workspace_within_cap(ws_root, cap) {
                    sandbox::kill_pgrp(pid);
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(format!("{label} exceeded workspace disk limit (128 MiB)"));
                }
            }
        }
        if Instant::now() >= deadline {
            sandbox::kill_pgrp(pid);
            let _ = child.wait();
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err(format!("{label} timed out"));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                sandbox::kill_pgrp(pid);
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(format!("failed while waiting for {label}"));
            }
        }
    };

    let stdout_bytes = out_thread.join().unwrap_or_default();
    let stderr_bytes = err_thread.join().unwrap_or_default();

    if let Some((ws_root, cap)) = workspace_cap {
        if !workspace_within_cap(ws_root, cap) {
            return Err(format!("{label} exceeded workspace disk limit (128 MiB)"));
        }
    }

    Ok(GitOutput {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

fn log_sanitized_git_stderr(label: &str, stderr: &[u8]) {
    if stderr.is_empty() {
        return;
    }
    let lossy = String::from_utf8_lossy(stderr);
    let clean = protocol::sanitize_status_line(&lossy, 240);
    if !clean.is_empty() {
        log::debug!("{label} stderr: {clean}");
    }
}

fn verify_fetch_head(
    git_bin: &Path,
    ws: &TempWorkspace,
    expected_rev: &str,
    policy: FetchPolicy,
    timeout: Duration,
) -> Result<(), String> {
    let fetch_head_path = ws.repo.join("FETCH_HEAD");
    let raw = crate::util::read_file_limited(&fetch_head_path, MAX_FETCH_HEAD_BYTES, false)
        .map_err(|_| "git fetch did not produce a valid FETCH_HEAD".to_string())?;
    let text =
        String::from_utf8(raw).map_err(|_| "git FETCH_HEAD is not valid UTF-8".to_string())?;
    let non_empty: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let expected_prefix = format!("{expected_rev}\t");
    if non_empty.len() != 1 || !non_empty[0].starts_with(&expected_prefix) {
        return Err("fetched revision did not match pinned --rev".into());
    }

    let rev_parse_args = build_git_rev_parse_args(&ws.repo, policy);
    let cmd = build_git_command(git_bin, ws, &rev_parse_args, policy);
    let out = run_git_bounded(cmd, timeout, None, "git rev-parse")?;
    if !out.status.success() {
        log_sanitized_git_stderr("git rev-parse", &out.stderr);
        return Err("pinned --rev is not a valid Git commit object".into());
    }
    let resolved = String::from_utf8(out.stdout)
        .map_err(|_| "git rev-parse returned non-UTF-8 output".to_string())?;
    if resolved.trim() != expected_rev {
        return Err("fetched commit did not match pinned --rev".into());
    }
    Ok(())
}

enum ArchiveStreamError {
    TooLarge,
    Io(&'static str),
}

fn stream_git_archive(
    git_bin: &Path,
    ws: &TempWorkspace,
    rev: &str,
    policy: FetchPolicy,
    timeout: Duration,
    max_stream_bytes: u64,
) -> Result<(File, PathBuf, [u8; 32], u64), String> {
    let archive_path = ws.root.join("archive.tar");
    let archive_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(crate::util::O_NOFOLLOW)
        .open(&archive_path)
        .map_err(|_| "failed to create private staging archive file".to_string())?;
    let meta = archive_file
        .metadata()
        .map_err(|_| "failed to inspect staging archive file".to_string())?;
    if !meta.is_file() || meta.uid() != crate::util::current_uid() {
        return Err("staging archive file failed ownership verification".into());
    }
    archive_file
        .set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|_| "failed to set 0600 permissions on staging archive file".to_string())?;

    let archive_args = build_git_archive_args(&ws.repo, rev, policy);
    let mut cmd = build_git_command(git_bin, ws, &archive_args, policy);
    let mut child = cmd
        .spawn()
        .map_err(|_| "failed to spawn git archive".to_string())?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing stdout pipe for git archive".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "missing stderr pipe for git archive".to_string())?;

    let abort = Arc::new(AtomicBool::new(false));
    let abort_reader = Arc::clone(&abort);
    let err_thread = std::thread::spawn(move || drain_bounded(stderr, MAX_CAPTURE_BYTES));
    let out_thread = std::thread::spawn(
        move || -> Result<(File, [u8; 32], u64), ArchiveStreamError> {
            let mut reader = stdout;
            let mut file = archive_file;
            let mut hasher = archive::Sha256::new();
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let next = match total.checked_add(n as u64) {
                            Some(v) if v <= max_stream_bytes => v,
                            _ => {
                                abort_reader.store(true, Ordering::Release);
                                drop(reader);
                                return Err(ArchiveStreamError::TooLarge);
                            }
                        };
                        hasher.update(&buf[..n]);
                        if file.write_all(&buf[..n]).is_err() {
                            abort_reader.store(true, Ordering::Release);
                            drop(reader);
                            return Err(ArchiveStreamError::Io("failed to write staging archive"));
                        }
                        total = next;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        abort_reader.store(true, Ordering::Release);
                        drop(reader);
                        return Err(ArchiveStreamError::Io("failed to read git archive stream"));
                    }
                }
            }
            if file.flush().is_err() {
                return Err(ArchiveStreamError::Io("failed to flush staging archive"));
            }
            Ok((file, hasher.finalize(), total))
        },
    );

    let deadline = Instant::now() + timeout;
    let status = loop {
        // Check stream-cap / I/O abort flag BEFORE `try_wait()` so hitting the limit
        // immediately terminates `-pgid` without waiting out the timeout.
        if abort.load(Ordering::Acquire) {
            sandbox::kill_pgrp(pid);
            let _ = child.wait();
            let stream_res = out_thread.join();
            let _ = err_thread.join();
            return match stream_res {
                Ok(Err(ArchiveStreamError::TooLarge)) => {
                    Err("remote archive exceeds maximum allowed stream size (80 MiB)".into())
                }
                Ok(Err(ArchiveStreamError::Io(msg))) => Err(msg.into()),
                _ => Err("git archive aborted unexpectedly".into()),
            };
        }
        if Instant::now() >= deadline {
            sandbox::kill_pgrp(pid);
            let _ = child.wait();
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err("git archive timed out".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                sandbox::kill_pgrp(pid);
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err("failed while waiting for git archive".into());
            }
        }
    };

    let stream_res = out_thread
        .join()
        .map_err(|_| "git archive reader failed unexpectedly".to_string())?;
    let stderr_bytes = err_thread.join().unwrap_or_default();

    // Inspect stream result BEFORE exit status so an exact-boundary limit hit never slips past.
    let (file, digest, total_bytes) = match stream_res {
        Ok(ok) => ok,
        Err(ArchiveStreamError::TooLarge) => {
            return Err("remote archive exceeds maximum allowed stream size (80 MiB)".into());
        }
        Err(ArchiveStreamError::Io(msg)) => return Err(msg.into()),
    };
    if !status.success() {
        log_sanitized_git_stderr("git archive", &stderr_bytes);
        return Err("git archive failed".into());
    }
    Ok((file, archive_path, digest, total_bytes))
}

// ---------------------------------------------------------------------------
// End-to-End Remote Package Installer
// ---------------------------------------------------------------------------

/// Install a plugin package from a commit-pinned `https://` Git repository URL.
pub fn install_remote(
    url: &str,
    rev: &str,
    expected_sha256: Option<&str>,
    root: &Path,
    force: bool,
) -> Result<RemoteInstallOutcome, String> {
    let valid_url = validate_remote_url(url).map_err(str::to_string)?;
    let valid_rev = validate_commit_sha(rev).map_err(str::to_string)?;
    let expected = match expected_sha256 {
        Some(hex) => Some(validate_sha256(hex).map_err(str::to_string)?),
        None => None,
    };
    check_root(root)?;
    let git_bin = find_system_git()?;

    install_remote_pipeline(
        &valid_url,
        &valid_rev,
        expected,
        root,
        force,
        &git_bin,
        FetchPolicy::HttpsOnly,
        GitTimeouts::DEFAULT,
        ExtractLimits::DEFAULT,
        MAX_FETCH_WORKSPACE_BYTES,
    )
}

#[allow(clippy::too_many_arguments)]
fn install_remote_pipeline(
    url: &str,
    rev: &str,
    expected_sha256: Option<([u8; 32], String)>,
    root: &Path,
    force: bool,
    git_bin: &Path,
    policy: FetchPolicy,
    timeouts: GitTimeouts,
    extract_limits: ExtractLimits,
    fetch_workspace_cap: u64,
) -> Result<RemoteInstallOutcome, String> {
    check_root(root)?;
    let ws = TempWorkspace::create_outside(root)?;

    // 1. Initialize empty bare repository with no template hooks and SHA-1 object format.
    let init_args = build_git_init_args(&ws.repo, policy);
    let init_out = run_git_bounded(
        build_git_command(git_bin, &ws, &init_args, policy),
        timeouts.init,
        None,
        "git init",
    )?;
    if !init_out.status.success() {
        log_sanitized_git_stderr("git init", &init_out.stderr);
        return Err("git init failed".into());
    }

    // 2. Shallow pinned fetch into the bare repo (zero checkout, zero tags, zero submodules).
    let fetch_args = build_git_fetch_args(&ws.repo, url, rev, policy);
    let fetch_out = run_git_bounded(
        build_git_command(git_bin, &ws, &fetch_args, policy),
        timeouts.fetch,
        Some((&ws.root, fetch_workspace_cap)),
        "git fetch",
    )?;
    if !fetch_out.status.success() {
        log_sanitized_git_stderr("git fetch", &fetch_out.stderr);
        return Err("git fetch failed for pinned repository and revision".into());
    }

    // 3. Verify FETCH_HEAD is a single line matching `<rev>\t` AND resolves to a commit object.
    verify_fetch_head(git_bin, &ws, rev, policy, timeouts.rev_parse)?;

    // 4. Stream deterministic `git archive --format=tar <rev>` into SHA-256 + private archive.tar.
    let (mut archive_file, archive_path, digest, stream_bytes) = stream_git_archive(
        git_bin,
        &ws,
        rev,
        policy,
        timeouts.archive,
        extract_limits.max_archive_stream_bytes,
    )?;
    let computed_hex = archive::hex_encode_32(&digest);

    // 5. Verify --sha256 in constant time BEFORE extracting a single byte.
    let sha256_verified = if let Some((expected_bytes, expected_hex)) = expected_sha256 {
        if !archive::ct_eq_32(&digest, &expected_bytes) {
            return Err(format!(
                "SHA-256 mismatch for pinned archive (expected {expected_hex}, got {computed_hex})"
            ));
        }
        true
    } else {
        false
    };

    // 6. Rewind the exact same open archive fd and safely stream-unpack into `ws.unpacked`.
    archive_file
        .seek(SeekFrom::Start(0))
        .map_err(|_| "failed to rewind staging archive".to_string())?;
    let stats = archive::unpack_tar_with_limits(&mut archive_file, &ws.unpacked, extract_limits)?;
    if stats.stream_bytes != stream_bytes {
        return Err("archive extraction byte count did not match verified stream".into());
    }

    // 7. Reclaim bare repo + archive.tar immediately to reduce peak disk usage before swap.
    drop(archive_file);
    let _ = std::fs::remove_file(&archive_path);
    let mut visited = 0usize;
    make_owned_dirs_removable(&ws.repo, 0, &mut visited);
    let _ = std::fs::remove_dir_all(&ws.repo);

    // 8. Validate extracted manifest & executable inside the private temp workspace FIRST.
    manifest::load(&ws.unpacked)?;

    // 9. Stage on the same filesystem as `root`, preserve `.disabled`, and atomically swap.
    let local_out = cli::install(&ws.unpacked, root, force)?;

    Ok(RemoteInstallOutcome {
        name: local_out.name,
        preserved_disabled: local_out.preserved_disabled,
        rev: rev.to_string(),
        sha256: computed_hex,
        sha256_verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CleanupDir(PathBuf);
    impl CleanupDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "naarchy-remtest-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }
    }
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let mut visited = 0usize;
            make_owned_dirs_removable(&self.0, 0, &mut visited);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Run hermetic `git` to build offline fixture repositories without reading host config
    /// or triggering host GPG commit signing.
    fn run_fixture_git(cwd: &Path, args: &[&str]) -> String {
        let git = find_system_git().expect("git must be installed for tests");
        let out = Command::new(git)
            .args([
                "-c",
                "user.name=Test Author",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", cwd)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .output()
            .expect("spawn fixture git");
        assert!(
            out.status.success(),
            "fixture git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    struct FixtureRepo {
        bare_dir: PathBuf,
        bare_url: String,
        commit_v1: String,
        commit_v2: String,
        commit_with_symlink: String,
        tree_oid: String,
        blob_oid: String,
        tag_oid: String,
    }

    fn create_fixture_bare_repo(base: &Path) -> FixtureRepo {
        let work = base.join("work");
        let bare = base.join("origin.git");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        run_fixture_git(&bare, &["init", "--bare", "--object-format=sha1", "."]);
        run_fixture_git(
            &bare,
            &["config", "uploadpack.allowReachableSHA1InWant", "true"],
        );

        run_fixture_git(&work, &["init", "--object-format=sha1", "."]);
        std::fs::create_dir_all(work.join("bin")).unwrap();
        std::fs::write(
            work.join("plugin.toml"),
            "name = \"remote-demo\"\nversion = \"0.1.0\"\ndescription = \"Pinned demo\"\napi = 2\nexec = \"bin/run\"\nrestart = \"never\"\n",
        )
        .unwrap();
        std::fs::write(work.join("bin/run"), "#!/bin/sh\necho v1\n").unwrap();
        std::fs::set_permissions(work.join("bin/run"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        // Include hostile .gitattributes (filter=evil) and .gitmodules to verify zero execution.
        std::fs::write(work.join(".gitattributes"), "* filter=evil\n").unwrap();
        std::fs::write(
            work.join(".gitmodules"),
            "[submodule \"x\"]\n\tpath = sub\n\turl = file:///nonexistent\n",
        )
        .unwrap();
        // Include a long nested path (>100 bytes) to trigger git archive PAX `x` header.
        let long_dir = work.join("a".repeat(55)).join("b".repeat(55));
        std::fs::create_dir_all(&long_dir).unwrap();
        std::fs::write(long_dir.join("note.txt"), "long-path-ok\n").unwrap();
        // Include top-level .disabled file inside repo to verify fresh install stays enabled.
        std::fs::write(work.join(".disabled"), "ignore-me\n").unwrap();

        run_fixture_git(&work, &["add", "."]);
        run_fixture_git(&work, &["commit", "-m", "v1"]);
        let commit_v1 = run_fixture_git(&work, &["rev-parse", "HEAD"]);
        let tree_oid = run_fixture_git(&work, &["rev-parse", "HEAD^{tree}"]);
        let blob_oid = run_fixture_git(&work, &["rev-parse", "HEAD:plugin.toml"]);
        run_fixture_git(
            &work,
            &["tag", "-a", "v1-tag", "-m", "annotated", &commit_v1],
        );
        let tag_oid = run_fixture_git(&work, &["rev-parse", "refs/tags/v1-tag"]);

        // Commit v2 (tip commit, making commit_v1 a non-tip historical commit).
        std::fs::write(
            work.join("plugin.toml"),
            "name = \"remote-demo\"\nversion = \"0.2.0\"\ndescription = \"Pinned demo v2\"\napi = 2\nexec = \"bin/run\"\nrestart = \"never\"\n",
        )
        .unwrap();
        std::fs::write(work.join("bin/run"), "#!/bin/sh\necho v2\n").unwrap();
        std::fs::set_permissions(work.join("bin/run"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        run_fixture_git(&work, &["add", "plugin.toml", "bin/run"]);
        run_fixture_git(&work, &["commit", "-m", "v2"]);
        let commit_v2 = run_fixture_git(&work, &["rev-parse", "HEAD"]);

        run_fixture_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_fixture_git(
            &work,
            &["push", "origin", "HEAD:refs/heads/main", "refs/tags/v1-tag"],
        );

        // Separate branch with a symlink commit to prove tar extractor fails closed.
        run_fixture_git(&work, &["checkout", "-b", "symlink-branch", &commit_v1]);
        std::os::unix::fs::symlink("/etc/passwd", work.join("leak")).unwrap();
        run_fixture_git(&work, &["add", "leak"]);
        run_fixture_git(&work, &["commit", "-m", "add symlink"]);
        let commit_with_symlink = run_fixture_git(&work, &["rev-parse", "HEAD"]);
        run_fixture_git(&work, &["push", "origin", "HEAD:refs/heads/symlink-branch"]);

        let bare_url = format!("file://{}", bare.display());
        FixtureRepo {
            bare_dir: bare,
            bare_url,
            commit_v1,
            commit_v2,
            commit_with_symlink,
            tree_oid,
            blob_oid,
            tag_oid,
        }
    }

    #[test]
    fn url_rev_and_sha256_validation_rejects_schemes_injection_and_never_leaks_creds() {
        for ok in [
            "https://github.com/michaelmonetized/naarchy.git",
            "https://codeberg.org/owner/plugin",
            "https://git.example.com:8443/team/my-plugin.git",
            "https://127.0.0.1:8443/owner/repo.git",
            "https://[::1]:8443/owner/repo.git",
            "https://example.com/owner/repo%20name.git",
        ] {
            assert_eq!(validate_remote_url(ok).unwrap(), ok, "{ok}");
        }

        let cred_https = concat!("https://alice:", "redacted-val-42", "@github.com/a/b.git");
        let cred_http = concat!("http://alice:", "redacted-val-42", "@github.com/a/b.git");
        let query_url = concat!("https://github.com/a/b.git?k=", "redacted-val-42");

        for bad in [
            "",
            "-https://github.com/a/b.git",
            "--upload-pack=sh",
            "http://github.com/a/b.git",
            "file:///tmp/repo",
            "file:/tmp/repo",
            "ext::sh -c id",
            "EXT::sh -c id",
            "ssh://git@github.com/a/b.git",
            "git://github.com/a/b.git",
            "ftp://example.com/a/b.git",
            "HTTPS://github.com/a/b.git",
            "git@github.com:a/b.git",
            cred_https,
            cred_http,
            query_url,
            "https://github.com/a/b.git#frag",
            "https://github.com",
            "https://github.com/",
            "https://github.com/a//b",
            "https://github.com/a/../b",
            "https://github.com/a/./b",
            "https://github.com/a/b/",
            "https://github.com/a/b%00c",
            "https://github.com/a/b%0ac",
            "https://github.com/a/b%2",
            "https://github.com/a\\b",
            "https://github.com/a b",
            "https://github.com/a\nb",
            "https://2130706433/a/b",
            "https://0177.0.0.1/a/b",
            "https://127.1/a/b",
            "https://0x7f000001/a/b",
            "https://[::1%lo]/a/b",
            "https://github.com:0/a/b",
            "https://github.com:99999/a/b",
            &format!("https://example.com/{}", "a".repeat(2050)),
        ] {
            let err = validate_remote_url(bad).unwrap_err();
            assert!(
                !err.contains("redacted-val-42"),
                "leaked credential in error for {bad:?}: {err}"
            );
        }

        // looks_like_remote_without_flags preserves local paths containing `:`, `@`, or multi-byte UTF-8.
        assert!(!looks_like_remote_without_flags("./@scope/pkg"));
        assert!(!looks_like_remote_without_flags("2026:10/plug"));
        assert!(!looks_like_remote_without_flags("/abs/foo:bar"));
        assert!(!looks_like_remote_without_flags("../rel/pkg"));
        assert!(!looks_like_remote_without_flags("日本語/plug"));
        assert!(!looks_like_remote_without_flags("ééé"));
        assert!(!looks_like_remote_without_flags("plugé"));
        assert!(!looks_like_remote_without_flags("aaaa🦀"));
        assert!(looks_like_remote_without_flags("https://github.com/a/b"));
        assert!(looks_like_remote_without_flags("http://github.com/a/b"));
        assert!(looks_like_remote_without_flags("file:///tmp/repo"));
        assert!(looks_like_remote_without_flags("file:/tmp/repo"));
        assert!(looks_like_remote_without_flags("ext::sh -c id"));
        assert!(looks_like_remote_without_flags("EXT::sh -c id"));
        assert!(looks_like_remote_without_flags("ssh://host/repo"));
        assert!(looks_like_remote_without_flags("git://host/repo"));
        assert!(looks_like_remote_without_flags("git@github.com:a/b.git"));

        // Commit SHA validation & lowercase normalization.
        assert_eq!(
            validate_commit_sha("0123456789ABCDEF0123456789abcdef01234567").unwrap(),
            "0123456789abcdef0123456789abcdef01234567"
        );
        for bad_rev in [
            "",
            "HEAD",
            "main",
            "v1.0.0",
            "0123456",
            "0123456789abcdef0123456789abcdef0123456",
            "0123456789abcdef0123456789abcdef012345678",
            "0123456789abcdef0123456789abcdef0123456g",
            "-0123456789abcdef0123456789abcdef0123456",
        ] {
            assert!(validate_commit_sha(bad_rev).is_err(), "{bad_rev:?}");
        }
    }

    #[test]
    fn locked_git_command_enforces_exact_env_allowlist_config_flags_and_separator() {
        let base = CleanupDir::new("cmd-spec");
        let plugins = base.0.join("plugins");
        let ws = TempWorkspace::create_in(&base.0, &plugins).unwrap();
        let url = "https://github.com/michaelmonetized/demo-plugin.git";
        let rev = "0123456789abcdef0123456789abcdef01234567";

        let init_args = build_git_init_args(&ws.repo, FetchPolicy::HttpsOnly);
        let fetch_args = build_git_fetch_args(&ws.repo, url, rev, FetchPolicy::HttpsOnly);
        let rev_args = build_git_rev_parse_args(&ws.repo, FetchPolicy::HttpsOnly);
        let arch_args = build_git_archive_args(&ws.repo, rev, FetchPolicy::HttpsOnly);

        let required_c_flags = [
            "protocol.allow=never",
            "protocol.https.allow=always",
            "http.followRedirects=initial",
            "http.sslVerify=true",
            "http.emptyAuth=false",
            "http.cookieFile=",
            "core.hooksPath=/dev/null",
            "core.symlinks=false",
            "core.fsmonitor=false",
            "core.askPass=/bin/false",
            "core.sshCommand=/bin/false",
            "core.pager=",
            "core.autocrlf=false",
            "core.attributesFile=/dev/null",
            "filter.lfs.smudge=",
            "filter.lfs.process=",
            "submodule.recurse=false",
            "transfer.fsckObjects=true",
            "fetch.fsckObjects=true",
            "credential.helper=",
            "gc.auto=0",
            "maintenance.auto=false",
            "maintenance.autoDetach=false",
            "fetch.writeCommitGraph=false",
            "tar.umask=0002",
        ];

        for (label, argv) in [
            ("init", &init_args),
            ("fetch", &fetch_args),
            ("rev-parse", &rev_args),
            ("archive", &arch_args),
        ] {
            let strs: Vec<String> = argv
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(strs[0], "--no-pager", "{label}");
            for flag in required_c_flags {
                let found = strs.windows(2).any(|w| w[0] == "-c" && w[1] == flag);
                assert!(found, "{label} missing -c {flag}");
            }
            for forbidden in ["checkout", "clone", "worktree", "submodule"] {
                assert!(
                    !strs.iter().any(|a| a == forbidden),
                    "{label} must never invoke {forbidden}"
                );
            }
        }

        // Verify exact `git fetch` shape including `--` immediately before `<url>`.
        let fetch_strs: Vec<String> = fetch_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let tail = &fetch_strs[fetch_strs.len() - 8..];
        assert_eq!(
            tail,
            &[
                "fetch",
                "--depth",
                "1",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
                url,
                rev,
            ]
        );

        // Verify `Command::get_envs()` matches the exact scrubbed allowlist.
        let cmd = build_git_command(
            Path::new("/usr/bin/git"),
            &ws,
            &fetch_args,
            FetchPolicy::HttpsOnly,
        );
        let env_map: HashMap<String, String> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.expect("env value").to_string_lossy().into_owned(),
                )
            })
            .collect();
        for (k, v) in [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_ALLOW_PROTOCOL", "https"),
            ("GIT_SSH", "/bin/false"),
            ("GIT_SSH_COMMAND", "/bin/false"),
            ("GIT_ASKPASS", "/bin/false"),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("LC_ALL", "C"),
            ("TZ", "UTC"),
            ("PATH", "/usr/bin:/bin"),
        ] {
            assert_eq!(env_map.get(k).map(String::as_str), Some(v), "env {k}");
        }
        assert_eq!(env_map.len(), 17);
        assert_eq!(
            env_map.get("HOME").map(String::as_str),
            Some(ws.home.to_str().unwrap())
        );
        assert_eq!(
            env_map.get("XDG_CONFIG_HOME").map(String::as_str),
            Some(ws.home.to_str().unwrap())
        );
        assert_eq!(
            env_map.get("TMPDIR").map(String::as_str),
            Some(ws.tmp.to_str().unwrap())
        );
        assert_eq!(
            env_map.get("GIT_CEILING_DIRECTORIES").map(String::as_str),
            Some(ws.root.to_str().unwrap())
        );

        // Execute a fake `git` stub through `build_git_command` to prove `env_clear()` drops
        // real ambient host/cargo env variables (non-vacuously verifying `CARGO_MANIFEST_DIR`
        // is present in our process yet absent in the child, and every child key is allowlisted).
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let stub = base.0.join("env-dump-git");
        std::fs::write(&stub, "#!/bin/sh\nenv\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
        let out = run_git_bounded(
            build_git_command(&stub, &ws, &[], FetchPolicy::HttpsOnly),
            Duration::from_secs(5),
            None,
            "env-dump",
        )
        .unwrap();
        assert!(out.status.success());
        let dumped = String::from_utf8(out.stdout).unwrap();
        assert!(dumped.contains("GIT_ALLOW_PROTOCOL=https\n"));
        assert!(dumped.contains("GIT_CONFIG_GLOBAL=/dev/null\n"));
        assert!(
            !dumped.contains("CARGO_MANIFEST_DIR="),
            "env_clear failed to strip CARGO_MANIFEST_DIR"
        );
        for line in dumped.lines().filter(|l| !l.is_empty()) {
            let key = line.split('=').next().unwrap_or("");
            assert!(
                env_map.contains_key(key) || matches!(key, "PWD" | "SHLVL" | "_"),
                "unexpected ambient env key leaked to git child: {key}"
            );
        }
    }

    #[test]
    fn find_git_and_temp_workspace_enforce_permissions_and_disjointness() {
        let base = CleanupDir::new("git-ws");
        let bin_dir = base.0.join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fake_git = bin_dir.join("git");
        std::fs::write(&fake_git, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert_eq!(
            find_git_in(&[], Some(bin_dir.as_os_str())).unwrap(),
            fake_git.canonicalize().unwrap()
        );
        // Group-writable binary is refused.
        std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(find_git_in(&[], Some(bin_dir.as_os_str())).is_err());
        std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Group-writable parent directory is refused.
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(find_git_in(&[], Some(bin_dir.as_os_str())).is_err());
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Missing git returns clear error.
        assert!(find_git_in(&[], Some(OsStr::new("")))
            .unwrap_err()
            .contains("git is required"));

        // TempWorkspace refuses TMPDIR inside or equal to plugins_root.
        let plugins = base.0.join("plugins");
        std::fs::create_dir(&plugins).unwrap();
        std::fs::set_permissions(&plugins, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(TempWorkspace::create_in(&plugins, &plugins).is_err());
        // TempWorkspace refuses non-sticky group-writable base_tmp.
        let bad_tmp = base.0.join("bad-tmp");
        std::fs::create_dir(&bad_tmp).unwrap();
        std::fs::set_permissions(&bad_tmp, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(TempWorkspace::create_in(&bad_tmp, &plugins).is_err());
        std::fs::set_permissions(&bad_tmp, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Valid creation yields 0700 workspace outside plugins/, cleaned up on Drop even if read-only.
        let ws_path = {
            let ws = TempWorkspace::create_in(&bad_tmp, &plugins).unwrap();
            assert_eq!(
                std::fs::symlink_metadata(&ws.root).unwrap().mode() & 0o777,
                0o700
            );
            assert!(!paths_overlap(&ws.root, &plugins));
            let ro = ws.repo.join("objects");
            std::fs::create_dir(&ro).unwrap();
            let pack = ro.join("pack-1.pack");
            std::fs::write(&pack, b"packdata").unwrap();
            std::fs::set_permissions(&pack, std::fs::Permissions::from_mode(0o444)).unwrap();
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
            ws.root.clone()
        };
        assert!(!ws_path.exists(), "RAII drop must remove temp workspace");
    }

    #[test]
    fn offline_e2e_bare_fetch_sha256_unpack_atomic_swap_and_failure_modes() {
        let base = CleanupDir::new("e2e");
        let fixture = create_fixture_bare_repo(&base.0);
        let plugins = base.0.join("plugins");
        let git_bin = find_system_git().unwrap();

        // Production `install_remote` ALWAYS rejects `file://` even on our valid bare repo!
        assert!(
            install_remote(&fixture.bare_url, &fixture.commit_v1, None, &plugins, false)
                .unwrap_err()
                .contains("https://")
        );

        // 1. Fresh install pinned to historical non-tip commit_v1 (without --sha256).
        let out1 = install_remote_pipeline(
            &fixture.bare_url,
            &fixture.commit_v1,
            None,
            &plugins,
            false,
            &git_bin,
            FetchPolicy::LocalFileForTest,
            GitTimeouts::DEFAULT,
            ExtractLimits::DEFAULT,
            MAX_FETCH_WORKSPACE_BYTES,
        )
        .unwrap();
        assert_eq!(out1.name, "remote-demo");
        assert!(!out1.preserved_disabled);
        assert_eq!(out1.rev, fixture.commit_v1);
        assert_eq!(out1.sha256.len(), 64);
        assert!(!out1.sha256_verified);
        assert!(!plugins.join("remote-demo/.disabled").exists());
        assert_eq!(
            std::fs::symlink_metadata(plugins.join("remote-demo/bin/run"))
                .unwrap()
                .mode()
                & 0o777,
            0o700
        );
        // Verify PAX long-path file extracted cleanly.
        assert!(plugins
            .join("remote-demo")
            .join("a".repeat(55))
            .join("b".repeat(55))
            .join("note.txt")
            .is_file());
        assert!(manifest::load(&plugins.join("remote-demo")).is_ok());

        // 2. Reinstall without --force fails cleanly.
        assert!(install_remote_pipeline(
            &fixture.bare_url,
            &fixture.commit_v1,
            None,
            &plugins,
            false,
            &git_bin,
            FetchPolicy::LocalFileForTest,
            GitTimeouts::DEFAULT,
            ExtractLimits::DEFAULT,
            MAX_FETCH_WORKSPACE_BYTES,
        )
        .unwrap_err()
        .contains("--force"));

        // 3. Round-trip SHA-256 determinism: --force with uppercase computed --sha256 succeeds
        //    and preserves `.disabled` (`0600`) across upgrade!
        cli::set_enabled("remote-demo", &plugins, false).unwrap();
        let upper_sha = out1.sha256.to_ascii_uppercase();
        let expected_v1 = validate_sha256(&upper_sha).unwrap();
        let out_verified = install_remote_pipeline(
            &fixture.bare_url,
            &fixture.commit_v1,
            Some(expected_v1),
            &plugins,
            true,
            &git_bin,
            FetchPolicy::LocalFileForTest,
            GitTimeouts::DEFAULT,
            ExtractLimits::DEFAULT,
            MAX_FETCH_WORKSPACE_BYTES,
        )
        .unwrap();
        assert!(out_verified.sha256_verified);
        assert!(out_verified.preserved_disabled);
        assert_eq!(out_verified.sha256, out1.sha256);
        assert!(plugins.join("remote-demo/.disabled").is_file());

        // 4. --force upgrade to commit_v2 updates version to 0.2.0 while preserving `.disabled`.
        let out_v2 = install_remote_pipeline(
            &fixture.bare_url,
            &fixture.commit_v2,
            None,
            &plugins,
            true,
            &git_bin,
            FetchPolicy::LocalFileForTest,
            GitTimeouts::DEFAULT,
            ExtractLimits::DEFAULT,
            MAX_FETCH_WORKSPACE_BYTES,
        )
        .unwrap();
        assert!(out_v2.preserved_disabled);
        assert_ne!(out_v2.sha256, out1.sha256);
        assert_eq!(
            manifest::load(&plugins.join("remote-demo"))
                .unwrap()
                .manifest
                .version,
            "0.2.0"
        );

        // 5. Pre-unpack SHA-256 ordering proof: symlink commit + wrong --sha256 MUST fail
        //    specifically with SHA-256 mismatch (NOT symlink error) and leave v2 + .disabled intact!
        let wrong_sha = validate_sha256(&"0".repeat(64)).unwrap();
        let err_mismatch = install_remote_pipeline(
            &fixture.bare_url,
            &fixture.commit_with_symlink,
            Some(wrong_sha),
            &plugins,
            true,
            &git_bin,
            FetchPolicy::LocalFileForTest,
            GitTimeouts::DEFAULT,
            ExtractLimits::DEFAULT,
            MAX_FETCH_WORKSPACE_BYTES,
        )
        .unwrap_err();
        assert!(err_mismatch.contains("SHA-256 mismatch"), "{err_mismatch}");
        assert_eq!(
            manifest::load(&plugins.join("remote-demo"))
                .unwrap()
                .manifest
                .version,
            "0.2.0"
        );
        assert!(plugins.join("remote-demo/.disabled").is_file());

        // 6. Symlink commit without --sha256 fails closed during safe tar extraction, leaving v2 intact.
        let err_sym = install_remote_pipeline(
            &fixture.bare_url,
            &fixture.commit_with_symlink,
            None,
            &plugins,
            true,
            &git_bin,
            FetchPolicy::LocalFileForTest,
            GitTimeouts::DEFAULT,
            ExtractLimits::DEFAULT,
            MAX_FETCH_WORKSPACE_BYTES,
        )
        .unwrap_err();
        assert!(err_sym.contains("symlink"), "{err_sym}");
        assert_eq!(
            manifest::load(&plugins.join("remote-demo"))
                .unwrap()
                .manifest
                .version,
            "0.2.0"
        );

        // 7. Non-commit OIDs (blob, tree, AND annotated tag) MUST be rejected!
        for (kind, oid) in [
            ("blob", &fixture.blob_oid),
            ("tree", &fixture.tree_oid),
            ("annotated-tag", &fixture.tag_oid),
        ] {
            let err = install_remote_pipeline(
                &fixture.bare_url,
                oid,
                None,
                &plugins,
                true,
                &git_bin,
                FetchPolicy::LocalFileForTest,
                GitTimeouts::DEFAULT,
                ExtractLimits::DEFAULT,
                MAX_FETCH_WORKSPACE_BYTES,
            )
            .unwrap_err();
            if kind == "annotated-tag" {
                assert!(
                    err.contains("did not match"),
                    "annotated tag should fail verify_fetch_head, got: {err}"
                );
            } else {
                assert!(!err.is_empty(), "{kind} must fail");
            }
        }

        // 8. Empty bare repository fails cleanly.
        let empty_bare = base.0.join("empty.git");
        std::fs::create_dir(&empty_bare).unwrap();
        run_fixture_git(
            &empty_bare,
            &["init", "--bare", "--object-format=sha1", "."],
        );
        assert!(install_remote_pipeline(
            &format!("file://{}", empty_bare.display()),
            &fixture.commit_v1,
            None,
            &plugins,
            true,
            &git_bin,
            FetchPolicy::LocalFileForTest,
            GitTimeouts::DEFAULT,
            ExtractLimits::DEFAULT,
            MAX_FETCH_WORKSPACE_BYTES,
        )
        .is_err());

        // Verify bare fixture dir untouched by our tests (sanity check).
        assert!(fixture.bare_dir.is_dir());
    }

    #[test]
    fn timeout_stream_cap_and_mismatched_fetch_head_fail_closed_and_cleanup() {
        let base = CleanupDir::new("faults");
        let plugins = base.0.join("plugins");
        let ws = TempWorkspace::create_in(&base.0, &plugins).unwrap();
        let rev = "0123456789abcdef0123456789abcdef01234567";

        // 1. Hanging fake git stub with a background grandchild hits 150 ms timeout and
        //    is SIGKILLed across `-pgid` and reaped cleanly.
        let hang_git = base.0.join("hang-git");
        std::fs::write(&hang_git, "#!/bin/sh\nsleep 30 &\nwait\n").unwrap();
        std::fs::set_permissions(&hang_git, std::fs::Permissions::from_mode(0o700)).unwrap();
        let start = Instant::now();
        let err = run_git_bounded(
            build_git_command(&hang_git, &ws, &[], FetchPolicy::HttpsOnly),
            Duration::from_millis(150),
            None,
            "git fetch",
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5));

        // 2. Fetch workspace disk-bomb cap rejects a fake git writing past cap (using small cap).
        let disk_git = base.0.join("disk-git");
        let bomb_path = ws.repo.join("tmp_pack_bomb");
        std::fs::write(
            &disk_git,
            format!(
                "#!/bin/sh\ndd if=/dev/zero of='{}' bs=1024 count=8 2>/dev/null\n",
                bomb_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&disk_git, std::fs::Permissions::from_mode(0o700)).unwrap();
        let disk_err = run_git_bounded(
            build_git_command(&disk_git, &ws, &[], FetchPolicy::HttpsOnly),
            Duration::from_secs(5),
            Some((&ws.root, 4096)),
            "git fetch",
        )
        .unwrap_err();
        assert!(disk_err.contains("workspace disk limit"), "{disk_err}");
        let _ = std::fs::remove_file(&bomb_path);

        // 2. Oversized `git archive` stdout stream aborts immediately at stream cap and kills child.
        let flood_git = base.0.join("flood-git");
        std::fs::write(
            &flood_git,
            "#!/bin/sh\nexec dd if=/dev/zero bs=4096 count=100 2>/dev/null\n",
        )
        .unwrap();
        std::fs::set_permissions(&flood_git, std::fs::Permissions::from_mode(0o700)).unwrap();
        let err = stream_git_archive(
            &flood_git,
            &ws,
            rev,
            FetchPolicy::HttpsOnly,
            Duration::from_secs(5),
            4096,
        )
        .unwrap_err();
        assert!(err.contains("stream size"), "{err}");

        // 3. Mismatched or multi-line FETCH_HEAD fails closed before archive.
        let fake_rev_parse = base.0.join("fake-rp");
        std::fs::write(&fake_rev_parse, format!("#!/bin/sh\necho {rev}\n")).unwrap();
        std::fs::set_permissions(&fake_rev_parse, std::fs::Permissions::from_mode(0o700)).unwrap();

        let other_rev = "ffffffffffffffffffffffffffffffffffffffff";
        std::fs::write(
            ws.repo.join("FETCH_HEAD"),
            format!("{other_rev}\t\tbranch\n"),
        )
        .unwrap();
        assert!(verify_fetch_head(
            &fake_rev_parse,
            &ws,
            rev,
            FetchPolicy::HttpsOnly,
            Duration::from_secs(5)
        )
        .is_err());

        std::fs::write(
            ws.repo.join("FETCH_HEAD"),
            format!("{rev}\t\tbranch\n{other_rev}\t\tother\n"),
        )
        .unwrap();
        assert!(verify_fetch_head(
            &fake_rev_parse,
            &ws,
            rev,
            FetchPolicy::HttpsOnly,
            Duration::from_secs(5)
        )
        .is_err());
    }
}
