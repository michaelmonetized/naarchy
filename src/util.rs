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
    let mut tmp_name = name.to_os_string();
    tmp_name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = parent.join(tmp_name);
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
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

pub(crate) fn abs_env_path(name: &str) -> Option<PathBuf> {
    abs_path_from(std::env::var_os(name).as_deref())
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
}
