//! `naarchy plugin …`: manage packages locally and signal live daemon reload.

use super::{
    archive, check_parent_dir, check_root, discover_checked, host, manifest, plugins_dir_checked,
    remote, sandbox, DISABLED_MARKER,
};
use manifest::{Permission, SandboxMode};
use sandbox::{SandboxDecision, SandboxProbe, SandboxRuntime};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const USAGE: &str =
    "usage: naarchy plugin <list|install DIR [--force]|install URL --rev SHA [--sha256 HEX] [--force]|remove NAME|enable NAME|disable NAME|reload|run NAME|path>";
const INSTALL_USAGE: &str =
    "usage: naarchy plugin install DIR [--force] | naarchy plugin install https://... --rev <40-hex-sha> [--sha256 <64-hex>] [--force]";
/// Packages are small scripts or binaries plus assets, not datasets.
const MAX_PACKAGE_BYTES: u64 = archive::MAX_PACKAGE_BYTES;
const MAX_TREE_DEPTH: usize = archive::MAX_TREE_DEPTH;
const MAX_PACKAGE_FILES: usize = archive::MAX_PACKAGE_FILES;
const MAX_CONFIG_READ_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub name: String,
    pub preserved_disabled: bool,
}

enum ReloadFeedback {
    Applied,
    Offline,
    DaemonTooOld,
    Other(String),
}

fn next_temp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn sanitize_cli_text(input: &str) -> String {
    super::protocol::sanitize_status_line(input, 512)
}

fn read_config_fail_closed_at(path: &Path) -> Result<Option<crate::config::Config>, String> {
    match crate::util::read_file_limited(path, MAX_CONFIG_READ_BYTES, true) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|_| "config.toml must be valid UTF-8".to_string())?;
            let cfg = crate::config::Config::from_toml(&text)
                .ok_or_else(|| "invalid config.toml; fix it before running plugins".to_string())?;
            Ok(Some(cfg))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            Err("config.toml must be a regular file under 64 KiB".into())
        }
        Err(error) => Err(format!("cannot read config.toml ({})", error.kind())),
    }
}

fn read_require_sandbox_fail_closed() -> Result<bool, String> {
    let cfg_home = crate::util::config_home().ok_or_else(|| {
        "cannot determine configuration directory (set XDG_CONFIG_HOME or HOME)".to_string()
    })?;
    let path = cfg_home.join("naarchy/config.toml");
    Ok(read_config_fail_closed_at(&path)?.is_some_and(|cfg| cfg.plugins.require_sandbox))
}

struct PluginsCliConfig {
    plugins_enabled: bool,
    require_sandbox: bool,
    config_warning: Option<String>,
}

fn read_plugins_cli_config() -> PluginsCliConfig {
    let Some(path) = crate::util::config_home().map(|d| d.join("naarchy/config.toml")) else {
        return PluginsCliConfig {
            plugins_enabled: true,
            require_sandbox: false,
            config_warning: None,
        };
    };
    match read_config_fail_closed_at(&path) {
        Ok(Some(cfg)) => PluginsCliConfig {
            plugins_enabled: cfg.features.plugins,
            require_sandbox: cfg.plugins.require_sandbox,
            config_warning: None,
        },
        Ok(None) => PluginsCliConfig {
            plugins_enabled: true,
            require_sandbox: false,
            config_warning: None,
        },
        Err(reason) => PluginsCliConfig {
            plugins_enabled: true,
            require_sandbox: false,
            config_warning: Some(reason),
        },
    }
}

fn plugins_feature_disabled() -> bool {
    !read_plugins_cli_config().plugins_enabled
}

fn print_plugin_help() {
    println!(
        "{USAGE}

COMMANDS:
  list                      list installed plugin packages (no daemon)
  path                      print the plugin package directory (no daemon)
  install DIR [--force]     copy a local package into the plugins directory
  install URL --rev SHA [--sha256 HEX] [--force]
                            install a commit-pinned https:// Git plugin package
  remove NAME               stop, uninstall, and remove a package's private data
  enable NAME               remove .disabled and notify a running daemon
  disable NAME              mark a package .disabled and notify a running daemon
  reload                    reconcile installed packages in the running daemon
  run NAME                  run one package in the foreground (Ctrl-C to stop)"
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InstallRequest {
    Local {
        dir: PathBuf,
        force: bool,
    },
    Remote {
        url: String,
        rev: String,
        sha256: Option<String>,
        force: bool,
    },
}

fn parse_install_args(args: &[String]) -> Result<InstallRequest, String> {
    let mut source: Option<&str> = None;
    let mut force = false;
    let mut rev: Option<&str> = None;
    let mut sha256: Option<&str> = None;

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--force" {
            if force {
                return Err(INSTALL_USAGE.into());
            }
            force = true;
        } else if arg == "--rev" {
            if rev.is_some() {
                return Err("duplicate --rev option".into());
            }
            let val = args.get(i + 1).map(String::as_str).ok_or_else(|| {
                "--rev requires a 40-character hexadecimal Git commit SHA".to_string()
            })?;
            if val.starts_with('-') {
                return Err("--rev must be a 40-character hexadecimal Git commit SHA".into());
            }
            rev = Some(val);
            i += 1;
        } else if let Some(val) = arg.strip_prefix("--rev=") {
            if rev.is_some() {
                return Err("duplicate --rev option".into());
            }
            if val.is_empty() || val.starts_with('-') {
                return Err("--rev must be a 40-character hexadecimal Git commit SHA".into());
            }
            rev = Some(val);
        } else if arg == "--sha256" {
            if sha256.is_some() {
                return Err("duplicate --sha256 option".into());
            }
            let val = args.get(i + 1).map(String::as_str).ok_or_else(|| {
                "--sha256 requires a 64-character hexadecimal SHA-256 digest".to_string()
            })?;
            if val.starts_with('-') {
                return Err("--sha256 must be a 64-character hexadecimal SHA-256 digest".into());
            }
            sha256 = Some(val);
            i += 1;
        } else if let Some(val) = arg.strip_prefix("--sha256=") {
            if sha256.is_some() {
                return Err("duplicate --sha256 option".into());
            }
            if val.is_empty() || val.starts_with('-') {
                return Err("--sha256 must be a 64-character hexadecimal SHA-256 digest".into());
            }
            sha256 = Some(val);
        } else if arg.starts_with('-') {
            return Err(format!(
                "unknown install option '{}'; {INSTALL_USAGE}",
                sanitize_cli_text(arg)
            ));
        } else if source.is_none() {
            source = Some(arg);
        } else {
            return Err(INSTALL_USAGE.into());
        }
        i += 1;
    }

    let target = source.ok_or_else(|| INSTALL_USAGE.to_string())?;
    let has_remote_flags = rev.is_some() || sha256.is_some();
    let looks_remote = remote::looks_like_remote_without_flags(target);

    if has_remote_flags || looks_remote {
        if has_remote_flags && !looks_remote {
            return Err(
                "--rev and --sha256 are only valid with an https:// Git repository URL, not a local directory path"
                    .into(),
            );
        }
        let url = remote::validate_remote_url(target).map_err(str::to_string)?;
        let raw_rev = rev.ok_or_else(|| {
            "remote plugin install requires --rev <40-character-commit-sha>".to_string()
        })?;
        let valid_rev = remote::validate_commit_sha(raw_rev).map_err(str::to_string)?;
        let valid_sha256 = match sha256 {
            Some(raw_sha) => Some(remote::validate_sha256(raw_sha).map_err(str::to_string)?.1),
            None => None,
        };
        Ok(InstallRequest::Remote {
            url,
            rev: valid_rev,
            sha256: valid_sha256,
            force,
        })
    } else {
        if target.is_empty() {
            return Err(INSTALL_USAGE.into());
        }
        Ok(InstallRequest::Local {
            dir: PathBuf::from(target),
            force,
        })
    }
}

fn finish_install_cli_output(name: &str, root: &Path, preserved_disabled: bool) {
    if preserved_disabled {
        println!("Kept {name} disabled (re-enable with: naarchy plugin enable {name})");
        if let ReloadFeedback::Other(err) = notify_daemon_reload() {
            println!(
                "Could not notify running Naarchy ({}); wait for the 2s rescan or restart Naarchy.",
                sanitize_cli_text(&err)
            );
        }
    } else {
        print_start_intent_note(name, notify_daemon_reload());
    }
    let _ = root;
    println!("Test output: naarchy plugin run {name}");
}

fn notify_daemon_reload() -> ReloadFeedback {
    match crate::ipc::send(&crate::services::Verb::PluginReload) {
        Ok(()) => ReloadFeedback::Applied,
        Err(err) if err.starts_with("daemon not running") => ReloadFeedback::Offline,
        Err(err) if err == "error: invalid command" => ReloadFeedback::DaemonTooOld,
        Err(err) => ReloadFeedback::Other(err),
    }
}

fn print_reload_note(feedback: ReloadFeedback, offline_msg: &str, upgrade_msg: &str) {
    match feedback {
        ReloadFeedback::Applied => println!("Reloaded running Naarchy."),
        ReloadFeedback::Offline => println!("{offline_msg}"),
        ReloadFeedback::DaemonTooOld => println!("{upgrade_msg}"),
        ReloadFeedback::Other(err) => println!(
            "Could not notify running Naarchy ({}); wait for the 2s rescan or restart Naarchy.",
            sanitize_cli_text(&err)
        ),
    }
}

fn print_start_intent_note(name: &str, feedback: ReloadFeedback) {
    if plugins_feature_disabled() {
        if matches!(feedback, ReloadFeedback::Applied) {
            println!("Reloaded running Naarchy.");
        }
        println!(
            "Note: plugins are disabled in config.toml (features.plugins = false). Enable features.plugins in Preferences or config.toml to run {name}."
        );
        return;
    }
    print_reload_note(
        feedback,
        &format!(
            "Naarchy is not running; {name} will start automatically the next time Naarchy runs."
        ),
        &format!(
            "Running Naarchy is an older version without live reload; restart it to start {name}: systemctl --user restart naarchy"
        ),
    );
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("--help" | "-h" | "help") if args.len() == 1 => {
            print_plugin_help();
            return;
        }
        Some("--help" | "-h" | "help") => {
            eprintln!("naarchy: {USAGE}");
            std::process::exit(2);
        }
        Some("path") => {
            if args.len() != 1 {
                eprintln!("naarchy: usage: naarchy plugin path");
                std::process::exit(2);
            }
            match plugins_dir_checked() {
                Some(dir) => println!("{}", dir.display()),
                None => {
                    eprintln!(
                        "naarchy: cannot determine plugins directory (set XDG_CONFIG_HOME or HOME)"
                    );
                    std::process::exit(2);
                }
            }
            return;
        }
        Some("reload") => {
            if args.len() != 1 {
                eprintln!("naarchy: usage: naarchy plugin reload");
                std::process::exit(2);
            }
            match crate::ipc::send(&crate::services::Verb::PluginReload) {
                Ok(()) => {
                    if plugins_feature_disabled() {
                        println!(
                            "Plugins are disabled in config.toml (features.plugins = false). Enable features.plugins in Preferences or config.toml to run plugins."
                        );
                    } else {
                        println!("Reloaded plugins.");
                    }
                    return;
                }
                Err(err) if err == "error: invalid command" => {
                    eprintln!(
                        "naarchy: running daemon is an older version without live plugin reload; restart Naarchy to apply changes (systemctl --user restart naarchy)"
                    );
                    std::process::exit(1);
                }
                Err(err) => {
                    eprintln!("naarchy: {}", sanitize_cli_text(&err));
                    std::process::exit(1);
                }
            }
        }
        _ => {}
    }

    let root = match plugins_dir_checked() {
        Some(dir) => dir,
        None => {
            eprintln!("naarchy: cannot determine plugins directory (set XDG_CONFIG_HOME or HOME)");
            std::process::exit(2);
        }
    };

    let result = dispatch_with_root(args, &root);

    if let Err(error) = result {
        eprintln!("naarchy: {}", sanitize_cli_text(&error));
        std::process::exit(2);
    }
}

fn dispatch_with_root(args: &[String], root: &Path) -> Result<(), String> {
    match args.first().map(String::as_str) {
        None => list(root),
        Some("list") => {
            if args.len() != 1 {
                Err("usage: naarchy plugin list".into())
            } else {
                list(root)
            }
        }
        Some("install") => match parse_install_args(&args[1..])? {
            InstallRequest::Local { dir, force } => {
                let outcome = install(&dir, root, force)?;
                println!(
                    "Installed {} in {}",
                    outcome.name,
                    root.join(&outcome.name).display()
                );
                finish_install_cli_output(&outcome.name, root, outcome.preserved_disabled);
                Ok(())
            }
            InstallRequest::Remote {
                url,
                rev,
                sha256,
                force,
            } => {
                let outcome = remote::install_remote(&url, &rev, sha256.as_deref(), root, force)?;
                println!(
                    "Installed {} in {}",
                    outcome.name,
                    root.join(&outcome.name).display()
                );
                println!("Revision: {}", outcome.rev);
                if outcome.sha256_verified {
                    println!("Archive SHA-256: {} (verified)", outcome.sha256);
                } else {
                    println!("Archive SHA-256: {}", outcome.sha256);
                }
                finish_install_cli_output(&outcome.name, root, outcome.preserved_disabled);
                Ok(())
            }
        },
        Some("remove" | "uninstall") => match args.get(1) {
            Some(name) if args.len() == 2 => {
                let data_root = host::data_root_checked().ok_or_else(|| {
                    "cannot determine data directory (set XDG_DATA_HOME or HOME)".to_string()
                })?;
                let mut feedback = None;
                remove_in(name, root, Some(data_root.as_path()), || {
                    feedback = Some(notify_daemon_reload());
                })?;
                println!("Removed {name}.");
                if let Some(fb) = feedback {
                    print_reload_note(
                        fb,
                        "Naarchy is not running.",
                        &format!(
                            "Running Naarchy is an older version without live reload; restart it to stop {name}: systemctl --user restart naarchy"
                        ),
                    );
                }
                Ok(())
            }
            _ => Err("usage: naarchy plugin remove NAME".into()),
        },
        Some("enable") => match args.get(1) {
            Some(name) if args.len() == 2 => {
                set_enabled(name, root, true)?;
                println!("Enabled {name}.");
                print_start_intent_note(name, notify_daemon_reload());
                Ok(())
            }
            _ => Err("usage: naarchy plugin enable NAME".into()),
        },
        Some("disable") => match args.get(1) {
            Some(name) if args.len() == 2 => {
                set_enabled(name, root, false)?;
                println!("Disabled {name}.");
                print_reload_note(
                    notify_daemon_reload(),
                    "Naarchy is not running.",
                    &format!(
                        "Running Naarchy is an older version without live reload; restart it to stop {name}: systemctl --user restart naarchy"
                    ),
                );
                Ok(())
            }
            _ => Err("usage: naarchy plugin disable NAME".into()),
        },
        Some("run") => match args.get(1) {
            Some(name) if args.len() == 2 => run_foreground(name, root),
            _ => Err("usage: naarchy plugin run NAME".into()),
        },
        _ => Err(USAGE.to_string()),
    }
}

fn sandbox_column_label(manifest: &manifest::Manifest, blocked: bool) -> &'static str {
    match manifest.sandbox {
        SandboxMode::Strict if blocked => "strict(blocked)",
        SandboxMode::Strict if manifest.has_permission(Permission::Network) => "strict(network)",
        SandboxMode::Strict => "strict",
        SandboxMode::None if blocked => "none(blocked)",
        SandboxMode::None => "none",
    }
}

fn format_list(
    root: &Path,
    cfg: &PluginsCliConfig,
    probe: &SandboxProbe,
) -> Result<Vec<String>, String> {
    let found = discover_checked(root)?;
    let mut lines = Vec::new();
    let has_enabled_strict = found.iter().any(|f| {
        f.enabled
            && f.package
                .as_ref()
                .is_ok_and(|p| p.manifest.sandbox == SandboxMode::Strict)
    });
    let probed_runtime = if cfg.plugins_enabled && (cfg.require_sandbox || has_enabled_strict) {
        Some(probe.probe())
    } else {
        None
    };

    if found.is_empty() {
        lines.push(format!("No plugins in {}", root.display()));
    } else {
        for f in found {
            match f.package {
                Ok(p) => {
                    let blocked_reason = if f.enabled && cfg.plugins_enabled {
                        let fallback = SandboxRuntime::Unavailable {
                            reason: String::new(),
                        };
                        let rt = probed_runtime.as_ref().unwrap_or(&fallback);
                        match sandbox::evaluate_policy(p.manifest.sandbox, cfg.require_sandbox, rt)
                        {
                            SandboxDecision::Refused(reason) => Some(sanitize_cli_text(&reason)),
                            SandboxDecision::Unsandboxed | SandboxDecision::Sandboxed { .. } => {
                                None
                            }
                        }
                    } else {
                        None
                    };
                    let sandbox_col = sandbox_column_label(&p.manifest, blocked_reason.is_some());
                    let desc = sanitize_cli_text(&p.manifest.description);
                    let detail = match blocked_reason {
                        Some(reason) if desc.is_empty() => format!("blocked: {reason}"),
                        Some(reason) => format!("blocked: {reason} ({desc})"),
                        None => desc,
                    };
                    lines.push(format!(
                        "{:<20} {:<10} {:<9} {:<14} {:<15} {}",
                        sanitize_cli_text(&p.manifest.name),
                        sanitize_cli_text(&p.manifest.version),
                        if f.enabled { "enabled" } else { "disabled" },
                        p.manifest.slot.as_str(),
                        sandbox_col,
                        detail
                    ));
                }
                Err(error) => lines.push(format!(
                    "{:<20} {:<10} {:<9} {:<14} {:<15} {}",
                    sanitize_cli_text(&f.dir_name),
                    "?",
                    "invalid",
                    "-",
                    "-",
                    sanitize_cli_text(&error)
                )),
            }
        }
    }
    if let Some(warn) = &cfg.config_warning {
        lines.push(format!("Warning: {}.", sanitize_cli_text(warn)));
    }
    if !cfg.plugins_enabled {
        lines.push("Note: plugins are disabled in config.toml (features.plugins = false).".into());
    }
    if cfg.require_sandbox {
        lines.push(
            "Note: plugins.require_sandbox = true (only sandbox = \"strict\" plugins will run)."
                .into(),
        );
    }
    if let Some(SandboxRuntime::Unavailable { reason }) = &probed_runtime {
        lines.push(format!(
            "Note: bubblewrap sandbox unavailable ({}).",
            sanitize_cli_text(reason)
        ));
    }
    Ok(lines)
}

fn list(root: &Path) -> Result<(), String> {
    let cfg = read_plugins_cli_config();
    for line in format_list(root, &cfg, &SandboxProbe::system())? {
        println!("{line}");
    }
    Ok(())
}

fn installed_dir(name: &str, root: &Path) -> Result<PathBuf, String> {
    if !manifest::valid_name(name) {
        return Err(format!("{name:?} is not a plugin name"));
    }
    if !check_root(root)? {
        return Err(format!("{name} is not installed"));
    }
    let dir = root.join(name);
    let meta = std::fs::symlink_metadata(&dir).map_err(|_| format!("{name} is not installed"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is not a plugin package", dir.display()));
    }
    if !manifest::private_enough(&meta) {
        return Err(manifest::permission_error("plugin directory", &dir));
    }
    let manifest_meta = std::fs::symlink_metadata(dir.join(manifest::MANIFEST_FILE))
        .map_err(|_| format!("{} is not a plugin package", dir.display()))?;
    if manifest_meta.file_type().is_symlink() || !manifest_meta.is_file() {
        return Err(format!("{} is not a plugin package", dir.display()));
    }
    Ok(dir)
}

pub(crate) fn resolve_path(path: &Path) -> Option<PathBuf> {
    let mut cur = path.to_path_buf();
    let mut tail = Vec::new();
    while !cur.exists() {
        tail.push(cur.file_name()?.to_os_string());
        cur = cur.parent()?.to_path_buf();
    }
    let mut base = cur.canonicalize().ok()?;
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Some(base)
}

fn write_disabled_marker(marker: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(crate::util::O_NOFOLLOW | crate::util::O_NONBLOCK)
        .open(marker)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", marker.display()));
    }
    if meta.uid() != crate::util::current_uid() {
        return Err(format!("{} must be owned by you", marker.display()));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Copy a local package directory into the plugins directory. Symlinks and
/// special files are refused, so nothing outside the package comes along.
pub fn install(source: &Path, root: &Path, force: bool) -> Result<InstallOutcome, String> {
    let src_meta = std::fs::metadata(source).map_err(|e| format!("{}: {e}", source.display()))?;
    if !src_meta.is_dir() {
        return Err(format!("{} is not a directory", source.display()));
    }
    check_root(root)?;

    let canonical_source = source
        .canonicalize()
        .map_err(|e| format!("{}: {e}", source.display()))?;
    let manifest_path = canonical_source.join(manifest::MANIFEST_FILE);
    let (bytes, _) = crate::util::read_file_limited_with_meta(
        &manifest_path,
        manifest::MAX_MANIFEST_BYTES,
        false,
    )
    .map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidData => {
            format!(
                "{}: must be a regular file under 16 KiB",
                manifest_path.display()
            )
        }
        _ => format!("{}: {e}", manifest_path.display()),
    })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("{} must be valid UTF-8", manifest_path.display()))?;
    let name = manifest::parse(&text)?.name;

    if let Some(resolved_root) = resolve_path(root) {
        if resolved_root == canonical_source || resolved_root.starts_with(&canonical_source) {
            return Err("cannot install a directory that contains the plugins directory".into());
        }
    }

    let dest = root.join(&name);
    let dest_exists = match std::fs::symlink_metadata(&dest) {
        Ok(dest_meta) => {
            if !force {
                return Err(format!(
                    "{name} is already installed; pass --force to replace it"
                ));
            }
            if dest_meta.file_type().is_symlink() || !dest_meta.is_dir() {
                return Err(format!("{} is not a plugin directory", dest.display()));
            }
            if !manifest::private_enough(&dest_meta) {
                return Err(manifest::permission_error("plugin directory", &dest));
            }
            if let Ok(canonical_dest) = dest.canonicalize() {
                if canonical_source == canonical_dest
                    || canonical_source.starts_with(&canonical_dest)
                {
                    return Err(
                        "source directory is already inside the destination plugin directory"
                            .into(),
                    );
                }
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("cannot inspect {}: {error}", dest.display())),
    };

    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    check_tree(&canonical_source, 0, &mut total_bytes, &mut total_files)?;

    if !check_parent_dir(root)? {
        if let Some(parent) = root.parent() {
            host::ensure_private_dir(parent, 0o700).map_err(|e| e.to_string())?;
        }
    }
    host::ensure_private_dir(root, 0o700).map_err(|e| e.to_string())?;
    let seq = next_temp_seq();
    let staging = root.join(format!(".{name}.installing.{}.{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);

    let mut copied_bytes = 0u64;
    let mut copied_files = 0usize;
    let mut copy_buf = vec![0u8; 64 * 1024];
    let swapped = copy_tree(
        &canonical_source,
        &staging,
        0,
        &mut copied_bytes,
        &mut copied_files,
        &mut copy_buf,
    )
    .and_then(|()| {
        manifest::load(&staging)?;
        let had_disabled = if dest_exists {
            match std::fs::symlink_metadata(dest.join(DISABLED_MARKER)) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => {
                    return Err(format!(
                        "cannot inspect {}: {error}",
                        dest.join(DISABLED_MARKER).display()
                    ))
                }
            }
        } else {
            false
        };
        if had_disabled {
            write_disabled_marker(&staging.join(DISABLED_MARKER))?;
        }
        if dest_exists {
            let backup = root.join(format!(".{name}.old.{}.{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&backup);
            std::fs::rename(&dest, &backup).map_err(|e| e.to_string())?;
            match std::fs::rename(&staging, &dest) {
                Ok(()) => {
                    let _ = std::fs::remove_dir_all(&backup);
                    Ok(had_disabled)
                }
                Err(err) => {
                    let _ = std::fs::rename(&backup, &dest);
                    Err(err.to_string())
                }
            }
        } else {
            std::fs::rename(&staging, &dest).map_err(|e| e.to_string())?;
            Ok(false)
        }
    });
    if swapped.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    swapped.map(|preserved_disabled| InstallOutcome {
        name,
        preserved_disabled,
    })
}

fn check_tree(
    dir: &Path,
    depth: usize,
    total_bytes: &mut u64,
    total_files: &mut usize,
) -> Result<(), String> {
    if depth > MAX_TREE_DEPTH {
        return Err(format!(
            "package directory nesting exceeds {MAX_TREE_DEPTH} levels"
        ));
    }
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{} is a symlink; packages must not contain links",
                path.display()
            ));
        }
        if depth == 0 && entry.file_name() == DISABLED_MARKER {
            continue;
        }
        if meta.is_dir() {
            if entry.file_name() == ".git" {
                continue;
            }
            check_tree(&path, depth + 1, total_bytes, total_files)?;
        } else if meta.is_file() {
            *total_files += 1;
            if *total_files > MAX_PACKAGE_FILES {
                return Err(format!("package exceeds {MAX_PACKAGE_FILES} files"));
            }
            *total_bytes = total_bytes.saturating_add(meta.len());
            if *total_bytes > MAX_PACKAGE_BYTES {
                return Err("package is larger than 64 MiB".into());
            }
        } else {
            return Err(format!("{} is not a regular file", path.display()));
        }
    }
    Ok(())
}

fn copy_tree(
    source: &Path,
    dest: &Path,
    depth: usize,
    copied_bytes: &mut u64,
    copied_files: &mut usize,
    buf: &mut [u8],
) -> Result<(), String> {
    if depth > MAX_TREE_DEPTH {
        return Err(format!(
            "package directory nesting exceeds {MAX_TREE_DEPTH} levels"
        ));
    }
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(dest)
        .map_err(|e| e.to_string())?;
    std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;

    for entry in std::fs::read_dir(source).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let src_path = entry.path();
        let meta = std::fs::symlink_metadata(&src_path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{} is a symlink; packages must not contain links",
                src_path.display()
            ));
        }
        if depth == 0 && entry.file_name() == DISABLED_MARKER {
            continue;
        }
        let target = dest.join(entry.file_name());
        if meta.is_dir() {
            if entry.file_name() == ".git" {
                continue;
            }
            copy_tree(
                &src_path,
                &target,
                depth + 1,
                copied_bytes,
                copied_files,
                buf,
            )?;
        } else if meta.is_file() {
            *copied_files += 1;
            if *copied_files > MAX_PACKAGE_FILES {
                return Err(format!("package exceeds {MAX_PACKAGE_FILES} files"));
            }
            let mut src_file = OpenOptions::new()
                .read(true)
                .custom_flags(crate::util::O_NOFOLLOW | crate::util::O_NONBLOCK)
                .open(&src_path)
                .map_err(|e| e.to_string())?;
            let fd_meta = src_file.metadata().map_err(|e| e.to_string())?;
            if !fd_meta.is_file() {
                return Err(format!("{} is not a regular file", src_path.display()));
            }
            let mode = if fd_meta.permissions().mode() & 0o111 != 0 {
                0o700
            } else {
                0o600
            };
            let mut dst_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&target)
                .map_err(|e| e.to_string())?;
            loop {
                let n = src_file.read(buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                *copied_bytes = copied_bytes.saturating_add(n as u64);
                if *copied_bytes > MAX_PACKAGE_BYTES {
                    return Err("package is larger than 64 MiB".into());
                }
                dst_file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
            dst_file
                .set_permissions(std::fs::Permissions::from_mode(mode))
                .map_err(|e| e.to_string())?;
        } else {
            return Err(format!("{} is not a regular file", src_path.display()));
        }
    }
    Ok(())
}

fn remove_private_plugin_data(data_root: &Path, name: &str) -> Result<(), String> {
    if !check_parent_dir(data_root)? {
        return Ok(());
    }
    match std::fs::symlink_metadata(data_root) {
        Ok(root_meta) => {
            if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
                return Err(format!(
                    "plugin data root {} is not a real directory; remove {} manually if needed",
                    data_root.display(),
                    data_root.join(name).display()
                ));
            }
            if !manifest::private_enough(&root_meta) {
                return Err(format!(
                    "plugin data root {} has unsafe permissions (run: chmod go-w {})",
                    data_root.display(),
                    data_root.display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot inspect {}: {error}", data_root.display())),
    }
    let target = data_root.join(name);
    match std::fs::symlink_metadata(&target) {
        Ok(target_meta) => {
            if target_meta.file_type().is_symlink() || !target_meta.is_dir() {
                return Err(format!(
                    "plugin data path {} is not a real directory; inspect and remove manually",
                    target.display()
                ));
            }
            if !manifest::private_enough(&target_meta) {
                return Err(format!(
                    "plugin data directory {} has unsafe permissions (run: chmod go-w {})",
                    target.display(),
                    target.display()
                ));
            }
            std::fs::remove_dir_all(&target)
                .map_err(|e| format!("cannot remove plugin data {}: {e}", target.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot inspect {}: {error}", target.display())),
    }
}

pub(crate) fn remove_in(
    name: &str,
    root: &Path,
    data_root: Option<&Path>,
    on_hidden: impl FnOnce(),
) -> Result<(), String> {
    let dir = installed_dir(name, root)?;
    let seq = next_temp_seq();
    let hidden = root.join(format!(".{name}.removing.{}.{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&hidden);
    std::fs::rename(&dir, &hidden).map_err(|e| e.to_string())?;
    // Notify the running daemon while the directory is hidden so the plugin
    // exits BEFORE its private data directory is deleted.
    on_hidden();
    std::fs::remove_dir_all(&hidden).map_err(|e| e.to_string())?;
    if let Some(data_root) = data_root {
        remove_private_plugin_data(data_root, name)?;
    }
    Ok(())
}

pub(crate) fn set_enabled(name: &str, root: &Path, enabled: bool) -> Result<(), String> {
    let marker = installed_dir(name, root)?.join(DISABLED_MARKER);
    if enabled {
        match std::fs::symlink_metadata(&marker) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => Err(format!(
                "{} is not a regular file; inspect and remove manually",
                marker.display()
            )),
            Ok(_) => match std::fs::remove_file(&marker) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            },
        }
    } else {
        write_disabled_marker(&marker)
    }
}

/// Run one plugin in the foreground and print what the island would show.
/// For plugin authors; Ctrl-C to stop. Enforces `plugins.require_sandbox`
/// and `sandbox = "strict"` fail-closed before spawning.
fn run_foreground(name: &str, root: &Path) -> Result<(), String> {
    let require_sandbox = read_require_sandbox_fail_closed()?;
    let data_root = host::data_root_checked()
        .ok_or_else(|| "cannot determine data directory (set XDG_DATA_HOME or HOME)".to_string())?;
    run_foreground_with(
        name,
        root,
        data_root,
        require_sandbox,
        SandboxProbe::system(),
    )
}

enum ForegroundEvent {
    Update(host::Update),
    Exited,
}

fn format_action_note(action: Option<&super::protocol::Action>) -> String {
    match action {
        Some(super::protocol::Action::Url(url)) => format!(", action url={url}"),
        Some(super::protocol::Action::Invoke { token }) => format!(", action invoke={token}"),
        None => String::new(),
    }
}

fn format_foreground_summary(board: &super::Board, slot: manifest::Slot, now: u64) -> Vec<String> {
    match slot {
        manifest::Slot::LiveActivity => match board.headline(now) {
            Some(h) => vec![format!(
                "  island: {} {} (+{} more, priority {}{})",
                h.icon,
                h.text,
                h.more,
                h.priority,
                format_action_note(h.action.as_ref())
            )],
            None => vec!["  island: (nothing from plugins)".into()],
        },
        manifest::Slot::HomeWidget => {
            let widgets = board.sorted_widgets();
            if widgets.is_empty() {
                return vec!["  home-widget: (nothing from plugins)".into()];
            }
            let mut lines = Vec::new();
            for entry in widgets {
                let w = &entry.widget;
                lines.push(format!(
                    "  home-widget: {} [{}] (id {}, priority {}, {} row(s))",
                    w.title,
                    entry.plugin,
                    w.id,
                    w.priority,
                    w.rows.len()
                ));
                for row in &w.rows {
                    lines.push(format!(
                        "    - {}: {}{}",
                        row.key,
                        row.value,
                        format_action_note(row.action.as_ref())
                    ));
                }
            }
            lines
        }
    }
}

fn run_foreground_with(
    name: &str,
    root: &Path,
    data_root: PathBuf,
    require_sandbox: bool,
    sandbox_probe: SandboxProbe,
) -> Result<(), String> {
    run_foreground_stream(
        name,
        root,
        data_root,
        require_sandbox,
        sandbox_probe,
        |line| println!("{line}"),
    )
}

fn run_foreground_stream(
    name: &str,
    root: &Path,
    data_root: PathBuf,
    require_sandbox: bool,
    sandbox_probe: SandboxProbe,
    mut emit: impl FnMut(String),
) -> Result<(), String> {
    let mut package = manifest::load(&installed_dir(name, root)?)?;
    package.manifest.restart = manifest::Restart::Never;
    let slot = package.manifest.slot;
    let (tx, rx) = std::sync::mpsc::channel();
    let tx_update = std::sync::Mutex::new(tx.clone());
    let sink: host::Sink = std::sync::Arc::new(move |u| {
        if let Ok(tx) = tx_update.lock() {
            let _ = tx.send(ForegroundEvent::Update(u));
        }
    });
    let tx_exit = std::sync::Mutex::new(tx);
    let on_exit: host::ExitNotify = std::sync::Arc::new(move || {
        if let Ok(tx) = tx_exit.lock() {
            let _ = tx.send(ForegroundEvent::Exited);
        }
    });
    let _host = host::Host::start_foreground_with_exit(
        package,
        data_root,
        require_sandbox,
        sandbox_probe,
        sink,
        Some(on_exit),
    )?;
    let mut board = super::Board::default();
    while let Ok(event) = rx.recv() {
        match event {
            ForegroundEvent::Update(update) => {
                emit(format!("{update:?}"));
                board.apply(update);
                for line in format_foreground_summary(&board, slot, crate::util::now_unix()) {
                    emit(line);
                }
            }
            ForegroundEvent::Exited => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(
                self.0.join("data"),
                std::fs::Permissions::from_mode(0o700),
            );
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_install_args_accepts_local_and_remote_and_rejects_bad_flags() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let rev = "0123456789abcdef0123456789abcdef01234567";
        let rev_up = "0123456789ABCDEF0123456789ABCDEF01234567";
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sha_up = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        let url = "https://github.com/michaelmonetized/demo.git";

        // Local directory installs remain 100% backward compatible (including `:` / `@` paths).
        assert_eq!(
            parse_install_args(&args(&["./pkg"])),
            Ok(InstallRequest::Local {
                dir: PathBuf::from("./pkg"),
                force: false
            })
        );
        assert_eq!(
            parse_install_args(&args(&["./pkg", "--force"])),
            Ok(InstallRequest::Local {
                dir: PathBuf::from("./pkg"),
                force: true
            })
        );
        assert_eq!(
            parse_install_args(&args(&["--force", "./@scope/pkg"])),
            Ok(InstallRequest::Local {
                dir: PathBuf::from("./@scope/pkg"),
                force: true
            })
        );
        assert_eq!(
            parse_install_args(&args(&["2026:10/plug"])),
            Ok(InstallRequest::Local {
                dir: PathBuf::from("2026:10/plug"),
                force: false
            })
        );
        for utf8_dir in ["日本語/plug", "ééé", "plugé"] {
            assert_eq!(
                parse_install_args(&args(&[utf8_dir])),
                Ok(InstallRequest::Local {
                    dir: PathBuf::from(utf8_dir),
                    force: false
                })
            );
        }

        // Remote pinned Git-URL installs with flags in any order and `=` syntax.
        assert_eq!(
            parse_install_args(&args(&[url, "--rev", rev_up])),
            Ok(InstallRequest::Remote {
                url: url.into(),
                rev: rev.into(),
                sha256: None,
                force: false
            })
        );
        assert_eq!(
            parse_install_args(&args(&[
                "--force",
                &format!("--sha256={sha_up}"),
                &format!("--rev={rev}"),
                url
            ])),
            Ok(InstallRequest::Remote {
                url: url.into(),
                rev: rev.into(),
                sha256: Some(sha.into()),
                force: true
            })
        );

        // Fail closed on missing/bad options, non-https schemes, missing/bad rev, or remote flags on local path.
        for bad in [
            &[][..],
            &["--force"],
            &["--bogus", "./pkg"],
            &["./pkg", "--bogus"],
            &["./a", "./b"],
            &["--force", "./pkg", "--force"],
            &["./pkg", "--rev", rev],
            &["./pkg", "--sha256", sha],
            &["./pkg", "--rev", rev, "--sha256", sha],
            &[url],
            &[url, "--sha256", sha],
            &[url, "--rev"],
            &[url, "--rev="],
            &[url, "--rev", "--force"],
            &[url, "--rev", "main"],
            &[url, "--rev", "HEAD"],
            &[url, "--rev", "0123456"],
            &[url, "--rev", rev, "--rev", rev],
            &[url, "--rev", rev, &format!("--rev={rev}")],
            &[url, "--rev", rev, "--sha256"],
            &[url, "--rev", rev, "--sha256="],
            &[url, "--rev", rev, "--sha256", "deadbeef"],
            &[
                url,
                "--rev",
                rev,
                "--sha256",
                sha,
                &format!("--sha256={sha}"),
            ],
            &["http://github.com/a/b.git", "--rev", rev],
            &["file:///tmp/repo", "--rev", rev],
            &["ext::sh -c id", "--rev", rev],
            &["ssh://git@github.com/a/b.git", "--rev", rev],
            &["git://github.com/a/b.git", "--rev", rev],
            &["ftp://example.com/a/b.git", "--rev", rev],
            &["git@github.com:a/b.git", "--rev", rev],
            &["file:///tmp/repo"],
            &["ext::sh -c id"],
            &["http://github.com/a/b.git"],
        ] {
            assert!(parse_install_args(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn install_copies_privately_preserves_disabled_and_refuses_links_or_self_install() {
        let base =
            std::env::temp_dir().join(format!("naarchy-inst-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let src = base.join("src");
        let root = base.join("plugins");
        let data = base.join("data");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(
            src.join("plugin.toml"),
            "name = \"demo\"\nversion = \"1\"\napi = 1\nexec = \"bin/run\"\n",
        )
        .unwrap();
        std::fs::write(src.join("bin/run"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(src.join("bin/run"), std::fs::Permissions::from_mode(0o775))
            .unwrap();
        // Top-level .disabled inside source must be ignored (never silently disables fresh install).
        std::fs::create_dir(src.join(DISABLED_MARKER)).unwrap();

        let out = install(&src, &root, false).unwrap();
        assert_eq!(out.name, "demo");
        assert!(!out.preserved_disabled);
        assert!(!root.join("demo").join(DISABLED_MARKER).exists());
        let mode = std::fs::metadata(root.join("demo/bin/run"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(manifest::load(&root.join("demo")).is_ok());
        assert!(install(&src, &root, false).unwrap_err().contains("--force"));

        // Disable then force-reinstall (even with source/.disabled/ dir present):
        // installed .disabled must survive with mode 0600!
        set_enabled("demo", &root, false).unwrap();
        assert!(root.join("demo").join(DISABLED_MARKER).exists());
        assert_eq!(
            std::fs::symlink_metadata(root.join("demo").join(DISABLED_MARKER))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let out2 = install(&src, &root, true).unwrap();
        assert!(out2.preserved_disabled);
        assert!(root.join("demo").join(DISABLED_MARKER).is_file());
        std::fs::remove_dir(src.join(DISABLED_MARKER)).unwrap();

        // Self-install from destination into itself is rejected.
        assert!(install(&root.join("demo"), &root, true).is_err());

        // Symlinks inside source are refused and leave previous install intact.
        std::os::unix::fs::symlink("/etc/passwd", src.join("leak")).unwrap();
        assert!(install(&src, &root, true).unwrap_err().contains("symlink"));
        assert!(
            root.join("demo/plugin.toml").exists(),
            "failed reinstall keeps the old copy"
        );
        std::fs::remove_file(src.join("leak")).unwrap();

        // Re-enable removes .disabled cleanly.
        set_enabled("demo", &root, true).unwrap();
        assert!(!root.join("demo").join(DISABLED_MARKER).exists());

        // Remove works even when data parent has umask 0002 mode 0o775, hides dir
        // before on_hidden callback, and cleans private plugin data.
        std::fs::create_dir_all(data.join("demo")).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o775)).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(data.join("demo"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::write(data.join("demo/state"), "x").unwrap();

        let mut hidden_before_callback = false;
        let mut data_alive_during_callback = false;
        remove_in("demo", &root, Some(&data), || {
            hidden_before_callback = !root.join("demo").exists();
            data_alive_during_callback = data.join("demo/state").exists();
        })
        .unwrap();
        assert!(hidden_before_callback);
        assert!(data_alive_during_callback);
        assert!(!data.join("demo").exists());

        // Unsafe group-writable data_root reports an error instead of silently orphaning credentials.
        install(&src, &root, false).unwrap();
        std::fs::create_dir_all(data.join("demo")).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o770)).unwrap();
        let data_err = remove_in("demo", &root, Some(&data), || {}).unwrap_err();
        assert!(data_err.contains("chmod go-w"));
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(remove_in("../etc", &root, Some(&data), || {}).is_err());
        assert!(remove_in("demo", &root, Some(&data), || {}).is_err());
    }

    #[test]
    fn set_enabled_enforces_ownership_permissions_and_symlink_safety() {
        let base =
            std::env::temp_dir().join(format!("naarchy-en-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let src = base.join("src");
        let root = base.join("plugins");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(
            src.join("plugin.toml"),
            "name = \"safe\"\nversion = \"1\"\napi = 2\nexec = \"bin/run\"\n",
        )
        .unwrap();
        std::fs::write(src.join("bin/run"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(src.join("bin/run"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        install(&src, &root, false).unwrap();

        // Invalid names rejected cleanly.
        assert!(set_enabled("../etc", &root, false).is_err());
        assert!(set_enabled(".hidden", &root, true).is_err());

        // Idempotent enable/disable on regular package.
        set_enabled("safe", &root, true).unwrap();
        set_enabled("safe", &root, false).unwrap();
        set_enabled("safe", &root, false).unwrap();
        assert!(root.join("safe/.disabled").is_file());
        set_enabled("safe", &root, true).unwrap();
        assert!(!root.join("safe/.disabled").exists());

        // Group-writable root (0o770) or package dir (0o775) fails closed.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(set_enabled("safe", &root, false)
            .unwrap_err()
            .contains("chmod go-w"));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();

        let pkg_dir = root.join("safe");
        std::fs::set_permissions(&pkg_dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(set_enabled("safe", &root, false)
            .unwrap_err()
            .contains("chmod go-w"));
        std::fs::set_permissions(&pkg_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Symlinked .disabled fails closed on BOTH disable (decoy never truncated) and enable.
        let decoy = base.join("decoy");
        std::fs::write(&decoy, "preserve-me").unwrap();
        let marker = pkg_dir.join(DISABLED_MARKER);
        std::os::unix::fs::symlink(&decoy, &marker).unwrap();
        assert!(set_enabled("safe", &root, false).is_err());
        assert_eq!(std::fs::read_to_string(&decoy).unwrap(), "preserve-me");
        assert!(set_enabled("safe", &root, true)
            .unwrap_err()
            .contains("not a regular file"));
        assert!(std::fs::symlink_metadata(&marker).is_ok());
        std::fs::remove_file(&marker).unwrap();

        // Directory or FIFO at .disabled fails closed on both disable and enable.
        std::fs::create_dir(&marker).unwrap();
        assert!(set_enabled("safe", &root, false).is_err());
        assert!(set_enabled("safe", &root, true).is_err());
        std::fs::remove_dir(&marker).unwrap();

        extern "C" {
            fn mkfifo(pathname: *const std::ffi::c_char, mode: u32) -> i32;
        }
        let c_fifo = std::ffi::CString::new(marker.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(set_enabled("safe", &root, false).is_err());
        assert!(set_enabled("safe", &root, true).is_err());
        std::fs::remove_file(&marker).unwrap();

        // Symlinked plugin.toml is rejected by installed_dir.
        let real_manifest = base.join("real.toml");
        std::fs::copy(pkg_dir.join("plugin.toml"), &real_manifest).unwrap();
        std::fs::remove_file(pkg_dir.join("plugin.toml")).unwrap();
        std::os::unix::fs::symlink(&real_manifest, pkg_dir.join("plugin.toml")).unwrap();
        assert!(set_enabled("safe", &root, false).is_err());
    }

    #[test]
    fn cli_list_and_foreground_enforce_sandbox_fail_closed_and_redact_config_errors() {
        let base =
            std::env::temp_dir().join(format!("naarchy-cli-sbx-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let root = base.join("plugins");
        let data = base.join("data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Fail-closed config reader: missing = Ok(None), invalid TOML = redacted Err (zero secret leak).
        let cfg_path = base.join("config.toml");
        assert!(read_config_fail_closed_at(&cfg_path).unwrap().is_none());
        std::fs::write(
            &cfg_path,
            "[calendar]\nfeeds = [\"https://secret.example/tok-777\"]\n[broken",
        )
        .unwrap();
        let cfg_err = read_config_fail_closed_at(&cfg_path).unwrap_err();
        assert!(cfg_err.contains("invalid config.toml"), "{cfg_err}");
        assert!(!cfg_err.contains("tok-777"), "leaked secret: {cfg_err}");

        // Install one unsandboxed and one strict-with-network plugin.
        for (name, extra) in [
            ("plain", "sandbox = \"none\"\n"),
            (
                "strictnet",
                "sandbox = \"strict\"\npermissions = [\"network\"]\n",
            ),
        ] {
            let src = base.join(format!("src-{name}"));
            std::fs::create_dir_all(src.join("bin")).unwrap();
            std::fs::write(
                src.join("plugin.toml"),
                format!(
                    "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"Desc {name}\"\napi = 2\nexec = \"bin/run\"\n{extra}"
                ),
            )
            .unwrap();
            std::fs::write(src.join("bin/run"), "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(src.join("bin/run"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            install(&src, &root, false).unwrap();
        }

        // With bwrap unavailable + require_sandbox = true: both enabled plugins show blocked.
        let cfg_req = PluginsCliConfig {
            plugins_enabled: true,
            require_sandbox: true,
            config_warning: None,
        };
        let unavail = SandboxProbe::unavailable("bubblewrap (bwrap) not found");
        let lines = format_list(&root, &cfg_req, &unavail).unwrap();
        assert!(lines
            .iter()
            .any(|l| l.starts_with("plain") && l.contains("none(blocked)")));
        assert!(lines
            .iter()
            .any(|l| l.starts_with("strictnet") && l.contains("strict(blocked)")));
        assert!(lines
            .iter()
            .any(|l| l.contains("plugins.require_sandbox = true")));
        assert!(lines
            .iter()
            .any(|l| l.contains("bubblewrap sandbox unavailable")));

        // Disabling strictnet removes "(blocked)" from its row (disabled packages never warn/block).
        set_enabled("strictnet", &root, false).unwrap();
        let lines_dis = format_list(&root, &cfg_req, &unavail).unwrap();
        assert!(lines_dis.iter().any(|l| l.starts_with("strictnet")
            && l.contains("disabled")
            && l.contains("strict(network)")));
        assert!(!lines_dis
            .iter()
            .any(|l| l.starts_with("strictnet") && l.contains("blocked")));
        set_enabled("strictnet", &root, true).unwrap();

        // run_foreground_with refuses fail-closed without deadlocking.
        let err_none =
            run_foreground_with("plain", &root, data.clone(), true, unavail.clone()).unwrap_err();
        assert!(err_none.contains("require_sandbox"), "{err_none}");
        let err_strict = run_foreground_with("strictnet", &root, data, false, unavail).unwrap_err();
        assert!(err_strict.contains("bwrap"), "{err_strict}");
    }

    #[test]
    fn home_widget_cli_list_and_foreground_survives_mid_run_clear_until_exit() {
        let base =
            std::env::temp_dir().join(format!("naarchy-cli-hw-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let src = base.join("src");
        let root = base.join("plugins");
        let data = base.join("data");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(
            src.join("plugin.toml"),
            "name = \"sys-card\"\nversion = \"0.2.0\"\ndescription = \"Compact stats\"\napi = 2\nslot = \"home-widget\"\nexec = \"bin/run\"\nrestart = \"never\"\n",
        )
        .unwrap();
        std::fs::write(
            src.join("bin/run"),
            "#!/bin/sh\nread hello\nprintf '{\"type\":\"widget\",\"title\":\"Sys\",\"rows\":[{\"key\":\"CPU\",\"value\":\"10%%\"}]}\\n'\nprintf '{\"type\":\"clear\"}\\n'\nprintf '{\"type\":\"widget\",\"title\":\"Sys\",\"rows\":[{\"key\":\"CPU\",\"value\":\"22%%\",\"action\":{\"kind\":\"url\",\"url\":\"https://example.com\"}}]}\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(src.join("bin/run"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        install(&src, &root, false).unwrap();

        let cfg = PluginsCliConfig {
            plugins_enabled: true,
            require_sandbox: false,
            config_warning: None,
        };
        let lines = format_list(&root, &cfg, &SandboxProbe::unavailable("none")).unwrap();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("sys-card") && l.contains("home-widget")),
            "expected home-widget slot column: {lines:?}"
        );

        // Mid-run `{"type":"clear"}` must NOT abort foreground run prematurely; second widget prints too.
        let mut out = Vec::new();
        run_foreground_stream(
            "sys-card",
            &root,
            data,
            false,
            SandboxProbe::unavailable("none"),
            |line| out.push(line),
        )
        .unwrap();
        let joined = out.join("\n");
        assert!(joined.contains("CPU: 10%"), "{joined}");
        assert!(
            joined.contains("home-widget: (nothing from plugins)"),
            "{joined}"
        );
        assert!(
            joined.contains("CPU: 22%, action url=https://example.com"),
            "must continue after mid-run clear: {joined}"
        );
    }
}
