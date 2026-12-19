use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Linux `O_NOFOLLOW` open flag (architecture-dependent on Linux).
#[cfg(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "m68k"
))]
pub(crate) const O_NOFOLLOW: i32 = 0x8000;

#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "m68k"
)))]
pub(crate) const O_NOFOLLOW: i32 = 0x20000;

/// Linux `O_NONBLOCK` open flag (`0o4000` on x86_64, aarch64, and asm-generic Linux targets).
pub(crate) const O_NONBLOCK: i32 = 0o4000;

/// Strict six-digit `#RRGGBB` color check (exact 7 ASCII bytes, no whitespace or signs).
pub(crate) fn is_strict_hex_rgb(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
}

pub fn hex_triple(s: &str) -> Option<(u8, u8, u8)> {
    if !is_strict_hex_rgb(s) {
        return None;
    }
    let h = &s[1..];
    Some((
        u8::from_str_radix(&h[0..2], 16).ok()?,
        u8::from_str_radix(&h[2..4], 16).ok()?,
        u8::from_str_radix(&h[4..6], 16).ok()?,
    ))
}

fn srgb_linear(c: u8) -> f64 {
    let v = (c as f64) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    0.2126 * srgb_linear(r) + 0.7152 * srgb_linear(g) + 0.0722 * srgb_linear(b)
}

/// Limit untrusted reads without ever returning truncated content.
pub(crate) fn read_limited(reader: impl std::io::Read, limit: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "content exceeds size limit",
        ));
    }
    Ok(bytes)
}

/// Open a regular file non-blockingly and read up to `limit` bytes, returning
/// both the bytes and the opened file descriptor's `fstat` metadata.
pub(crate) fn read_file_limited_with_meta(
    path: &Path,
    limit: usize,
    follow_symlinks: bool,
) -> std::io::Result<(Vec<u8>, std::fs::Metadata)> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let mut flags = O_NONBLOCK;
    if !follow_symlinks {
        flags |= O_NOFOLLOW;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    if meta.len() > limit as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "content exceeds size limit",
        ));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(limit).saturating_add(1));
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "content exceeds size limit",
        ));
    }
    Ok((bytes, meta))
}

/// Open a regular file non-blockingly and read up to `limit` bytes.
pub(crate) fn read_file_limited(
    path: &Path,
    limit: usize,
    follow_symlinks: bool,
) -> std::io::Result<Vec<u8>> {
    read_file_limited_with_meta(path, limit, follow_symlinks).map(|(bytes, _)| bytes)
}

pub(crate) fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Replace a private state file without exposing partial contents to readers.
pub fn atomic_write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "state path has no filename",
        )
    })?;
    let (tmp, mut file) = {
        let mut created = None;
        for _ in 0..32 {
            let mut tmp_name = name.to_os_string();
            tmp_name.push(format!(
                ".{}.{}.{}.tmp",
                now_nanos(),
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let candidate = parent.join(tmp_name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(O_NOFOLLOW)
                .open(&candidate)
            {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        created.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate temporary state file",
            )
        })?
    };
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        // The rename has committed. A directory-sync failure must not make callers
        // roll back memory to a state that no longer matches the file on disk.
        if let Err(err) = std::fs::File::open(parent).and_then(|dir| dir.sync_all()) {
            log::warn!("could not sync state directory {}: {err}", parent.display());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Blob references are filenames, never paths outside the store.
pub fn valid_blob_ref(value: &str) -> bool {
    let mut parts = std::path::Path::new(value).components();
    matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none()
}

pub(crate) fn config_home_from(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = abs_path_from(xdg_config_home) {
        return Some(dir);
    }
    abs_path_from(home).map(|h| h.join(".config"))
}

pub(crate) fn data_home_from(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = abs_path_from(xdg_data_home) {
        return Some(dir);
    }
    abs_path_from(home).map(|h| h.join(".local/share"))
}

pub(crate) fn config_home() -> Option<PathBuf> {
    config_home_from(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

pub(crate) fn data_dir_checked() -> Option<PathBuf> {
    data_home_from(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
    .map(|dir| dir.join("naarchy"))
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("naarchy")
}

pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("naarchy")
}

pub fn config_file() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("naarchy/config.toml")
}

pub(crate) fn non_empty_env(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

pub(crate) fn abs_path_from(value: Option<&OsStr>) -> Option<PathBuf> {
    let value = value.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

pub(crate) fn runtime_dir_from(xdg_runtime_dir: Option<&OsStr>, uid: u32) -> PathBuf {
    abs_path_from(xdg_runtime_dir).unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")))
}

pub fn runtime_dir() -> PathBuf {
    runtime_dir_from(
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        current_uid(),
    )
}

pub(crate) fn current_uid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { getuid() }
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

pub(crate) fn find_in_path_in(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if program.is_empty() || program.contains('/') {
        return None;
    }
    let paths = path_env?;
    std::env::split_paths(paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable_file(candidate))
}

pub(crate) fn find_in_path(program: &str) -> Option<PathBuf> {
    find_in_path_in(program, std::env::var_os("PATH").as_deref())
}

fn spawn_cmd_os(program: impl AsRef<OsStr>, args: &[impl AsRef<OsStr>]) -> bool {
    let program = program.as_ref();
    match std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            // Reap launchers after they exit; dropping Child alone leaks zombies.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(error) => {
            log::debug!("cannot launch {}: {error}", Path::new(program).display());
            false
        }
    }
}

fn spawn_cmd(program: &str, args: &[&str]) -> bool {
    spawn_cmd_os(program, args)
}

/// Open the Spotify web app, or focus it if it is already open.
///
/// Uses Omarchy's focus-or-launch helper so we do not trip
/// `omarchy launch spotify` (that installs the native client when
/// `/usr/bin/spotify` is missing). Falls back to the desktop file.
///
/// Arguments: none.
///
/// Returns: nothing. Fire-and-forget.
pub fn launch_spotify() {
    if spawn_cmd(
        "omarchy-launch-or-focus-webapp",
        &["spotify", "https://open.spotify.com/"],
    ) {
        return;
    }
    let _ = spawn_cmd("gtk-launch", &["Spotify"]);
}

/// Open cliamp in a terminal, or focus an existing cliamp TUI.
///
/// Arguments: none.
///
/// Returns: nothing. Fire-and-forget.
pub fn launch_cliamp() {
    if spawn_cmd("omarchy-launch-or-focus-tui", &["cliamp"]) {
        return;
    }
    let _ = spawn_cmd("gtk-launch", &["cliamp"]);
}

/// Open paths/uris with the system opener without blocking the UI.
pub fn open_paths(paths: &[String]) {
    for path in paths {
        if !spawn_cmd("xdg-open", &[path]) {
            crate::app::notify_ui(
                "Couldn't open this item",
                "Install xdg-utils or choose a default application for this file type.",
            );
        }
    }
}

/// Build direct-argv `xdg-open` arguments for a validated `http://` or `https://` URL.
///
/// Note: `/usr/bin/xdg-open` rejects `--` as an unexpected option (`-*)`), so the
/// validated URL (guaranteed to start with `http://` or `https://`, never `-`) is
/// passed as a single direct argv without `--` and without invoking a shell.
pub(crate) fn build_http_url_opener_args(url: &str) -> Result<Vec<String>, &'static str> {
    let valid = crate::plugins::protocol::validate_action_url(url)?;
    if valid.starts_with('-') {
        return Err("action URL must not start with '-'");
    }
    Ok(vec![valid])
}

/// Open a plugin-supplied `http://` or `https://` URL via direct `xdg-open` argv
/// (never via a shell), re-validating as defense-in-depth and notifying gently on failure.
pub fn open_http_url(url: &str) -> Result<(), &'static str> {
    let args = build_http_url_opener_args(url)?;
    match std::process::Command::new("xdg-open")
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            let started = std::time::Instant::now();
            std::thread::spawn(move || {
                if let Ok(status) = child.wait() {
                    if !status.success() && started.elapsed() < std::time::Duration::from_secs(5) {
                        log::warn!("xdg-open exited with {status} for plugin action URL");
                        gtk4::glib::idle_add_once(|| {
                            crate::app::notify_ui(
                                "Couldn't open link",
                                "Install xdg-utils or configure a default web browser.",
                            );
                        });
                    }
                }
            });
            Ok(())
        }
        Err(error) => {
            log::warn!("cannot launch xdg-open for plugin URL: {error}");
            Err("could not launch xdg-open")
        }
    }
}

pub fn reveal_in_files(paths: &[String]) {
    if let Some(first) = paths.first() {
        let target = std::path::Path::new(first);
        if spawn_cmd("dolphin", &["--select", first]) {
            return;
        }
        let directory = if target.is_dir() {
            target
        } else {
            target.parent().unwrap_or(std::path::Path::new("/"))
        };
        open_paths(&[directory.to_string_lossy().into_owned()]);
    }
}

fn parse_editor_spec(raw: &OsStr, path_env: Option<&OsStr>) -> Option<(PathBuf, Vec<String>)> {
    let text = raw.to_str()?;
    let mut parts = text.split_whitespace();
    let program = parts.next()?;
    if program.is_empty() || program.starts_with('-') || program.chars().any(char::is_control) {
        return None;
    }
    let mut args = Vec::new();
    for arg in parts {
        if arg.chars().any(char::is_control) {
            return None;
        }
        args.push(arg.to_string());
    }
    let resolved = if program.starts_with('/') {
        let path = PathBuf::from(program);
        is_executable_file(&path).then_some(path)?
    } else if program.contains('/') {
        return None;
    } else {
        find_in_path_in(program, path_env)?
    };
    Some((resolved, args))
}

pub(crate) fn resolve_editor_command(
    cfg: &Path,
    omarchy_path: Option<&OsStr>,
    home: Option<&OsStr>,
    system_omarchy_bin: Option<&Path>,
    visual: Option<&OsStr>,
    editor: Option<&OsStr>,
    path_env: Option<&OsStr>,
) -> Option<(PathBuf, Vec<String>)> {
    let cfg_arg = cfg.to_string_lossy().into_owned();

    for helper in ["omarchy-launch-config-editor", "omarchy-launch-editor"] {
        if let Some(program) =
            crate::omarchy::find_bin_in(helper, omarchy_path, home, system_omarchy_bin, path_env)
        {
            return Some((program, vec![cfg_arg]));
        }
    }

    if let Some(terminal) = find_in_path_in("xdg-terminal-exec", path_env) {
        let resolved_editor = visual
            .and_then(|v| parse_editor_spec(v, path_env))
            .or_else(|| editor.and_then(|e| parse_editor_spec(e, path_env)))
            .or_else(|| {
                ["nvim", "nano", "vi"]
                    .into_iter()
                    .find_map(|name| find_in_path_in(name, path_env).map(|p| (p, Vec::new())))
            });
        if let Some((editor_bin, extra_args)) = resolved_editor {
            let mut args = Vec::with_capacity(extra_args.len() + 3);
            args.push("-e".to_string());
            args.push(editor_bin.to_string_lossy().into_owned());
            args.extend(extra_args);
            args.push(cfg_arg);
            return Some((terminal, args));
        }
    }

    if let Some(opener) = find_in_path_in("xdg-open", path_env) {
        return Some((opener, vec![cfg_arg]));
    }
    None
}

/// Open the naarchy config in the user's editor without invoking a shell or
/// blocking the GTK main thread on disk syncs.
pub fn open_config_in_editor() -> Result<(), String> {
    let cfg = config_file();
    let Some((program, args)) = resolve_editor_command(
        &cfg,
        std::env::var_os("OMARCHY_PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
        Some(Path::new("/usr/share/omarchy/bin")),
        std::env::var_os("VISUAL").as_deref(),
        std::env::var_os("EDITOR").as_deref(),
        std::env::var_os("PATH").as_deref(),
    ) else {
        return Err(format!("No editor found. Edit {} directly.", cfg.display()));
    };

    match std::fs::symlink_metadata(&cfg) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::thread::spawn(move || {
                crate::config::Config::save_default_if_missing(&cfg);
                if !spawn_cmd_os(&program, &args) {
                    let msg = format!("Edit {} directly.", cfg.display());
                    log::warn!("could not launch editor for {}", cfg.display());
                    gtk4::glib::idle_add_once(move || {
                        crate::app::notify_ui("Could not open configuration", &msg);
                    });
                }
            });
            Ok(())
        }
        _ => {
            if spawn_cmd_os(&program, &args) {
                Ok(())
            } else {
                Err(format!(
                    "Could not launch editor. Edit {} directly.",
                    cfg.display()
                ))
            }
        }
    }
}

pub fn human_size(bytes: usize) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

pub fn cache_key(data: &[u8]) -> String {
    // Stable FNV-1a 64 keeps cache names deterministic across Rust releases.
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut h = FNV_OFFSET;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    // mix length to avoid prefix collisions
    h ^= data.len() as u64;
    h = h.wrapping_mul(FNV_PRIME);
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn make_exec(&self, rel: &str) -> PathBuf {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn runtime_dir_rejects_empty_and_relative_paths() {
        assert_eq!(
            runtime_dir_from(None, 1000),
            PathBuf::from("/run/user/1000")
        );
        assert_eq!(
            runtime_dir_from(Some(OsStr::new("")), 1000),
            PathBuf::from("/run/user/1000")
        );
        assert_eq!(
            runtime_dir_from(Some(OsStr::new("relative/run")), 1000),
            PathBuf::from("/run/user/1000")
        );
        assert_eq!(
            runtime_dir_from(Some(OsStr::new("/tmp/custom-rt")), 1000),
            PathBuf::from("/tmp/custom-rt")
        );
        assert_eq!(
            config_home_from(Some(OsStr::new("rel/cfg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config"))
        );
        assert_eq!(config_home_from(Some(OsStr::new("")), None), None);
        assert_eq!(
            data_home_from(Some(OsStr::new("rel/data")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.local/share"))
        );
        assert_eq!(
            data_home_from(Some(OsStr::new("")), Some(OsStr::new("rel/home"))),
            None
        );
    }

    #[test]
    fn find_in_path_skips_empty_segments_and_non_executables() {
        let s = Sandbox::new("naarchy-path");
        let bin = s.0.join("bin");
        let tool = s.make_exec("bin/tool");
        let data = bin.join("plain");
        std::fs::write(&data, "not exec").unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o600)).unwrap();
        let path_env = OsString::from(format!("::{}::", bin.display()));
        assert_eq!(find_in_path_in("tool", Some(&path_env)), Some(tool));
        assert_eq!(find_in_path_in("plain", Some(&path_env)), None);
        assert_eq!(find_in_path_in("a/b", Some(&path_env)), None);
        assert_eq!(find_in_path_in("", Some(&path_env)), None);
    }

    #[test]
    fn resolve_editor_command_prefers_omarchy_then_verified_editor_then_xdg_open() {
        let s = Sandbox::new("naarchy-editor");
        let cfg = s.0.join("config.toml");
        let om_root = s.0.join("omarchy");
        let om_cfg_ed = s.make_exec("omarchy/bin/omarchy-launch-config-editor");
        let bin = s.0.join("bin");
        let term = s.make_exec("bin/xdg-terminal-exec");
        let custom = s.make_exec("custom/my-editor");
        let nvim = s.make_exec("bin/nvim");
        let path_env = bin.as_os_str();

        // 1. Absolute OMARCHY_PATH wins even when not on PATH (systemd --user).
        let (prog, args) = resolve_editor_command(
            &cfg,
            Some(om_root.as_os_str()),
            None,
            None,
            None,
            None,
            Some(OsStr::new("")),
        )
        .unwrap();
        assert_eq!(prog, om_cfg_ed);
        assert_eq!(args, vec![cfg.to_string_lossy().into_owned()]);

        // Relative OMARCHY_PATH is ignored; falls through to xdg-terminal-exec + VISUAL with flags.
        let visual = OsString::from(format!("{} --wait", custom.display()));
        let (prog, args) = resolve_editor_command(
            &cfg,
            Some(OsStr::new("relative/omarchy")),
            None,
            None,
            Some(&visual),
            None,
            Some(path_env),
        )
        .unwrap();
        assert_eq!(prog, term);
        assert_eq!(
            args,
            vec![
                "-e".to_string(),
                custom.to_string_lossy().into_owned(),
                "--wait".to_string(),
                cfg.to_string_lossy().into_owned()
            ]
        );

        // Leading '-' or control chars in VISUAL/EDITOR are rejected; falls back to nvim on PATH.
        let (prog, args) = resolve_editor_command(
            &cfg,
            None,
            None,
            None,
            Some(OsStr::new("--evil")),
            Some(OsStr::new("bad\neditor")),
            Some(path_env),
        )
        .unwrap();
        assert_eq!(prog, term);
        assert_eq!(args[1], nvim.to_string_lossy());

        // Relative path with '/' is rejected directly and falls back to nvim when terminal is present.
        assert!(parse_editor_spec(OsStr::new("./local/editor"), Some(path_env)).is_none());
        let (prog, args) = resolve_editor_command(
            &cfg,
            None,
            None,
            None,
            Some(OsStr::new("./local/editor")),
            None,
            Some(path_env),
        )
        .unwrap();
        assert_eq!(prog, term);
        assert_eq!(args[1], nvim.to_string_lossy());

        // When xdg-terminal-exec is absent, falls back to xdg-open.
        let only_open = s.0.join("open-only");
        let open_bin = s.make_exec("open-only/xdg-open");
        let (prog, args) = resolve_editor_command(
            &cfg,
            None,
            None,
            None,
            Some(OsStr::new("./local/editor")),
            None,
            Some(only_open.as_os_str()),
        )
        .unwrap();
        assert_eq!(prog, open_bin);
        assert_eq!(args, vec![cfg.to_string_lossy().into_owned()]);

        // Nothing available returns None cleanly.
        assert!(
            resolve_editor_command(&cfg, None, None, None, None, None, Some(OsStr::new("")))
                .is_none()
        );
    }

    #[test]
    fn strict_hex_rgb_rejects_malformed_and_extra_hashes() {
        assert!(is_strict_hex_rgb("#89b4fa"));
        assert!(is_strict_hex_rgb("#205EA6"));
        assert!(is_strict_hex_rgb("#000000"));
        for bad in [
            "",
            "89b4fa",
            "#fff",
            "##89b4fa",
            "#+1+2+3",
            "#89b4fa ",
            " #89b4fa",
            "#89b4faff",
            "#gggggg",
            "#89b4fa; color: red",
        ] {
            assert!(!is_strict_hex_rgb(bad), "{bad:?}");
        }
    }

    #[test]
    fn read_file_limited_enforces_size_cap_and_nofollow() {
        let s = Sandbox::new("naarchy-read-lim");
        let file = s.0.join("data.txt");
        std::fs::write(&file, b"abcd").unwrap();
        assert_eq!(read_file_limited(&file, 4, false).unwrap(), b"abcd");
        assert_eq!(
            read_file_limited(&file, 3, false).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        let link = s.0.join("link.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_file_limited(&link, 16, false).is_err());
        assert_eq!(read_file_limited(&link, 16, true).unwrap(), b"abcd");
        assert_eq!(
            read_file_limited(&s.0, 16, true).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );

        // FIFO fails immediately (O_NONBLOCK + is_file check) without blocking.
        extern "C" {
            fn mkfifo(pathname: *const std::ffi::c_char, mode: u32) -> i32;
        }
        let fifo = s.0.join("pipe.fifo");
        let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read_file_limited(&fifo, 16, false).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn http_url_opener_revalidates_and_never_passes_double_dash_or_non_http_schemes() {
        let args = build_http_url_opener_args("https://github.com/michaelmonetized/naarchy")
            .expect("valid https url");
        assert_eq!(args, vec!["https://github.com/michaelmonetized/naarchy"]);
        assert!(!args.iter().any(|a| a == "--"));

        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "-https://example.com",
            "--help",
            "https://example.com/a\nb",
            "https://user@example.com/",
        ] {
            assert!(build_http_url_opener_args(bad).is_err(), "{bad:?}");
            assert!(open_http_url(bad).is_err(), "{bad:?}");
        }
    }
}
