//! Read-only installation diagnostics. Never creates files and never prints
//! feed URLs, clipboard data, or plugin secrets.

use crate::plugins::manifest::SandboxMode;
use crate::plugins::sandbox::{self, SandboxDecision, SandboxRuntime};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Ok,
    Warn,
    Fail,
    Info,
}

impl Status {
    fn tag(self) -> &'static str {
        match self {
            Status::Ok => "OK  ",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
            Status::Info => "INFO",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckLine {
    pub status: Status,
    pub label: String,
    pub detail: Option<String>,
}

impl CheckLine {
    fn ok(label: impl Into<String>) -> Self {
        Self {
            status: Status::Ok,
            label: label.into(),
            detail: None,
        }
    }

    fn with_detail(status: Status, label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            label: label.into(),
            detail: Some(detail.into()),
        }
    }

    fn format(&self) -> String {
        match &self.detail {
            Some(detail) if !detail.is_empty() => {
                format!("{}  {} - {}", self.status.tag(), self.label, detail)
            }
            _ => format!("{}  {}", self.status.tag(), self.label),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ConfigState {
    Missing,
    Valid {
        plugins_enabled: bool,
        require_sandbox: bool,
        notifications_enabled: bool,
    },
    InvalidToml,
    Unreadable(String),
}

#[derive(Debug, Clone)]
pub(crate) struct PluginCheck {
    pub dir_name: String,
    pub enabled: bool,
    pub sandbox: Option<SandboxMode>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    pub wayland_display: bool,
    pub hyprland_sig: bool,
    pub hyprland_ipc_ok: bool,
    pub hyprland_desktop: bool,
    pub hyprland_lua: bool,
    pub dbus_session: bool,
    pub cli_on_path: bool,
    pub daemon_running: bool,
    pub config_state: ConfigState,
    pub plugins_error: Option<String>,
    pub plugins: Vec<PluginCheck>,
    pub sandbox_runtime: SandboxRuntime,
    pub file_opening: bool,
    pub timer_sound: bool,
    pub volume_hud: bool,
    pub brightness_hud: bool,
}

fn sanitize_text(input: &str) -> String {
    crate::plugins::protocol::sanitize_status_line(input, 512)
}

fn path_has(dirs: &[PathBuf], program: &str) -> bool {
    dirs.iter()
        .any(|dir| crate::util::is_executable_file(&dir.join(program)))
}

fn inspect_config(path: &Path) -> ConfigState {
    match std::fs::read_to_string(path) {
        Ok(text) => match crate::config::Config::from_toml(&text) {
            Some(cfg) => ConfigState::Valid {
                plugins_enabled: cfg.features.plugins,
                require_sandbox: cfg.plugins.require_sandbox,
                notifications_enabled: cfg.features.notifications,
            },
            None => ConfigState::InvalidToml,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => ConfigState::Missing,
        Err(error) => ConfigState::Unreadable(error.kind().to_string()),
    }
}

fn inspect_plugins(root: &Path) -> Result<Vec<PluginCheck>, String> {
    Ok(crate::plugins::discover_checked(root)?
        .into_iter()
        .map(|found| match found.package {
            Ok(pkg) => PluginCheck {
                dir_name: found.dir_name,
                enabled: found.enabled,
                sandbox: Some(pkg.manifest.sandbox),
                error: None,
            },
            Err(err) => PluginCheck {
                dir_name: found.dir_name,
                enabled: found.enabled,
                sandbox: None,
                error: Some(err),
            },
        })
        .collect())
}

fn gather_snapshot(config_path: &Path, plugins_root: &Path) -> Snapshot {
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .filter(|dir| !dir.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default();
    let wayland_display = crate::util::non_empty_env("WAYLAND_DISPLAY").is_some();
    let hyprland_sig = crate::util::non_empty_env("HYPRLAND_INSTANCE_SIGNATURE").is_some();
    let hyprland_version = if hyprland_sig {
        crate::services::hyprland::request("version")
    } else {
        None
    };
    let hyprland_ipc_ok = hyprland_version.is_some();
    let hyprland_desktop =
        desktop_mentions_hyprland(std::env::var_os("XDG_CURRENT_DESKTOP").as_deref());
    let hyprland_lua_file =
        crate::util::config_home().is_some_and(|cfg| cfg.join("hypr/hyprland.lua").exists());
    let hyprland_lua = hyprland_uses_lua(hyprland_version.as_deref(), hyprland_lua_file);
    let dbus_session = crate::util::non_empty_env("DBUS_SESSION_BUS_ADDRESS").is_some();
    let cli_on_path = path_has(&path_dirs, "naarchy");
    let daemon_running = std::os::unix::net::UnixStream::connect(crate::ipc::socket_path()).is_ok();
    let config_state = inspect_config(config_path);
    let plugins_enabled = match &config_state {
        ConfigState::Valid {
            plugins_enabled, ..
        } => *plugins_enabled,
        _ => true,
    };
    let (plugins, plugins_error) = match inspect_plugins(plugins_root) {
        Ok(plugins) => (plugins, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let sandbox_runtime = if plugins_enabled {
        sandbox::probe_system()
    } else {
        SandboxRuntime::Unavailable {
            reason: String::new(),
        }
    };
    let file_opening = path_has(&path_dirs, "xdg-open");
    let timer_sound = crate::chime::PLAYERS
        .iter()
        .any(|player| path_has(&path_dirs, player));
    let volume_hud = path_has(&path_dirs, "pamixer") || path_has(&path_dirs, "wpctl");
    let brightness_hud = path_has(&path_dirs, "brightnessctl")
        || Path::new("/sys/class/backlight")
            .read_dir()
            .is_ok_and(|mut entries| entries.next().is_some());

    Snapshot {
        wayland_display,
        hyprland_sig,
        hyprland_ipc_ok,
        hyprland_desktop,
        hyprland_lua,
        dbus_session,
        cli_on_path,
        daemon_running,
        config_state,
        plugins_error,
        plugins,
        sandbox_runtime,
        file_opening,
        timer_sound,
        volume_hud,
        brightness_hud,
    }
}

fn desktop_mentions_hyprland(value: Option<&OsStr>) -> bool {
    value
        .and_then(OsStr::to_str)
        .is_some_and(|s| s.to_ascii_lowercase().contains("hyprland"))
}

fn parse_major_minor(token: &str) -> Option<(u32, u32)> {
    let trimmed = token.trim().trim_start_matches(['v', 'V']);
    let ver: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let mut parts = ver.split('.');
    let maj = parts.next()?.parse::<u32>().ok()?;
    let min = parts.next()?.parse::<u32>().ok()?;
    Some((maj, min))
}

pub(crate) fn hyprland_uses_lua(version_output: Option<&str>, hyprland_lua_file: bool) -> bool {
    if hyprland_lua_file {
        return true;
    }
    let Some(text) = version_output else {
        return false;
    };
    for line in text.lines() {
        let trimmed = line.trim_start();
        let candidate = if let Some(rest) = trimmed.strip_prefix("Hyprland ") {
            rest.split_whitespace().next()
        } else if let Some(rest) = trimmed.strip_prefix("Tag:") {
            rest.split_whitespace().next()
        } else {
            None
        };
        if let Some((maj, min)) = candidate.and_then(parse_major_minor) {
            return (maj, min) >= (0, 57);
        }
    }
    false
}

pub(crate) fn summary_line(checks: &[CheckLine]) -> String {
    let failed = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warnings = checks.iter().filter(|c| c.status == Status::Warn).count();
    format!("Summary: {failed} failed, {warnings} warnings")
}

pub(crate) fn evaluate(s: &Snapshot) -> Vec<CheckLine> {
    let mut lines = Vec::new();
    lines.push(if s.wayland_display {
        CheckLine::ok("Wayland session")
    } else {
        CheckLine::with_detail(
            Status::Fail,
            "Wayland session",
            "WAYLAND_DISPLAY is not set; run inside a Wayland session or import it into systemd",
        )
    });

    lines.push(if s.hyprland_sig && s.hyprland_ipc_ok {
        CheckLine::ok("Hyprland integration")
    } else if s.hyprland_sig {
        CheckLine::with_detail(
            Status::Warn,
            "Hyprland integration",
            "HYPRLAND_INSTANCE_SIGNATURE is set, but Hyprland IPC did not respond",
        )
    } else if s.hyprland_desktop {
        CheckLine::with_detail(
            Status::Warn,
            "Hyprland integration",
            "HYPRLAND_INSTANCE_SIGNATURE is not set; import it into systemd with dbus-update-activation-environment",
        )
    } else {
        CheckLine::with_detail(
            Status::Info,
            "Hyprland integration",
            "hover and fullscreen hiding require Hyprland; click and CLI work on layer-shell Wayland desktops",
        )
    });

    lines.push(if s.dbus_session {
        CheckLine::ok("Session bus")
    } else {
        CheckLine::with_detail(
            Status::Warn,
            "Session bus",
            "DBUS_SESSION_BUS_ADDRESS is not set; media controls and notifications need the session D-Bus",
        )
    });

    lines.push(if s.cli_on_path {
        CheckLine::ok("CLI on PATH")
    } else {
        CheckLine::with_detail(
            Status::Warn,
            "CLI on PATH",
            "naarchy not found on PATH; add ~/.local/bin or ~/.cargo/bin to PATH so desktop bindings work",
        )
    });

    lines.push(if s.daemon_running {
        CheckLine::ok("Daemon")
    } else {
        CheckLine::with_detail(
            Status::Info,
            "Daemon",
            "not running; start with systemctl --user start naarchy.service or naarchy run",
        )
    });

    let (plugins_enabled, require_sandbox, notifications_enabled) = match &s.config_state {
        ConfigState::Valid {
            plugins_enabled,
            require_sandbox,
            notifications_enabled,
        } => {
            lines.push(CheckLine::ok("Configuration"));
            (*plugins_enabled, *require_sandbox, *notifications_enabled)
        }
        ConfigState::Missing => {
            lines.push(CheckLine::with_detail(
                Status::Info,
                "Configuration",
                "defaults will be created on first launch",
            ));
            (true, false, false)
        }
        ConfigState::InvalidToml => {
            lines.push(CheckLine::with_detail(
                Status::Fail,
                "Configuration",
                "invalid TOML; fix config.toml before starting Naarchy (running daemon keeps last valid settings)",
            ));
            (true, false, false)
        }
        ConfigState::Unreadable(reason) => {
            lines.push(CheckLine::with_detail(
                Status::Fail,
                "Configuration",
                format!("cannot read config.toml ({})", sanitize_text(reason)),
            ));
            (true, false, false)
        }
    };

    if !plugins_enabled {
        lines.push(CheckLine::with_detail(
            Status::Info,
            "Plugins",
            "disabled by features.plugins = false",
        ));
    } else if let Some(error) = &s.plugins_error {
        lines.push(CheckLine::with_detail(
            Status::Warn,
            "Plugins",
            sanitize_text(error),
        ));
    } else if s.plugins.is_empty() {
        lines.push(CheckLine::with_detail(
            Status::Info,
            "Plugins",
            "none installed (optional; see docs/PLUGINS.md)",
        ));
    } else {
        // Mutually exclusive partition: disabled plugins never warn or count as sandbox-blocked.
        let mut enabled = 0usize;
        let mut disabled = 0usize;
        let mut sandbox_blocked: Vec<(&PluginCheck, String)> = Vec::new();
        let mut invalid: Vec<&PluginCheck> = Vec::new();
        for p in &s.plugins {
            if p.error.is_some() {
                invalid.push(p);
            } else if !p.enabled {
                disabled += 1;
            } else {
                let mode = p.sandbox.unwrap_or_default();
                match sandbox::evaluate_policy(mode, require_sandbox, &s.sandbox_runtime) {
                    SandboxDecision::Refused(reason) => sandbox_blocked.push((p, reason)),
                    SandboxDecision::Unsandboxed | SandboxDecision::Sandboxed { .. } => {
                        enabled += 1;
                    }
                }
            }
        }
        if invalid.is_empty() && sandbox_blocked.is_empty() {
            let summary = if disabled > 0 {
                format!("{enabled} enabled, {disabled} disabled")
            } else {
                format!("{enabled} enabled")
            };
            lines.push(CheckLine::with_detail(Status::Ok, "Plugins", summary));
        } else {
            let mut summary = format!("{enabled} enabled, {disabled} disabled");
            if !sandbox_blocked.is_empty() {
                summary.push_str(&format!(", {} sandbox-blocked", sandbox_blocked.len()));
            }
            if !invalid.is_empty() {
                summary.push_str(&format!(", {} invalid", invalid.len()));
            }
            lines.push(CheckLine::with_detail(Status::Warn, "Plugins", summary));
            for (plugin, reason) in sandbox_blocked {
                let name = sanitize_text(&plugin.dir_name);
                lines.push(CheckLine::with_detail(
                    Status::Warn,
                    format!("Plugin {name}"),
                    sanitize_text(&reason),
                ));
            }
            for plugin in invalid {
                let name = sanitize_text(&plugin.dir_name);
                let error = sanitize_text(plugin.error.as_deref().unwrap_or("invalid package"));
                lines.push(CheckLine::with_detail(
                    Status::Warn,
                    format!("Plugin {name}"),
                    error,
                ));
            }
        }
    }

    if plugins_enabled {
        let enabled_strict = s
            .plugins
            .iter()
            .filter(|p| p.error.is_none() && p.enabled && p.sandbox == Some(SandboxMode::Strict))
            .count();
        match &s.sandbox_runtime {
            SandboxRuntime::Available { .. } => {
                let detail = if require_sandbox {
                    "bubblewrap ready (plugins.require_sandbox = true)".to_string()
                } else if enabled_strict > 0 {
                    format!("bubblewrap ready ({enabled_strict} strict)")
                } else {
                    "bubblewrap available for sandbox = \"strict\" plugins".to_string()
                };
                lines.push(CheckLine::with_detail(Status::Ok, "Plugin sandbox", detail));
            }
            SandboxRuntime::Unavailable { reason } => {
                let clean = sanitize_text(reason);
                let reason_text = if clean.is_empty() {
                    "bubblewrap (bwrap) unavailable".to_string()
                } else {
                    clean
                };
                if require_sandbox || enabled_strict > 0 {
                    lines.push(CheckLine::with_detail(
                        Status::Warn,
                        "Plugin sandbox",
                        format!(
                            "{reason_text}; strict plugins will not start (install bubblewrap)"
                        ),
                    ));
                } else {
                    lines.push(CheckLine::with_detail(
                        Status::Info,
                        "Plugin sandbox",
                        format!(
                            "optional: {reason_text} (install bubblewrap for sandbox = \"strict\" plugins)"
                        ),
                    ));
                }
            }
        }
    }

    if notifications_enabled {
        lines.push(CheckLine::with_detail(
            Status::Info,
            "Notifications",
            "enabled; Naarchy queues for org.freedesktop.Notifications (on Omarchy, disable omarchy.notifications in shell.json)",
        ));
    }

    lines.push(if s.file_opening {
        CheckLine::ok("File opening")
    } else {
        CheckLine::with_detail(Status::Info, "File opening", "optional: install xdg-utils")
    });
    lines.push(if s.timer_sound {
        CheckLine::ok("Timer sound")
    } else {
        CheckLine::with_detail(
            Status::Info,
            "Timer sound",
            "optional: install pipewire-audio or another supported audio player",
        )
    });
    lines.push(if s.volume_hud {
        CheckLine::ok("Volume HUD detection")
    } else {
        CheckLine::with_detail(
            Status::Info,
            "Volume HUD detection",
            "optional: install pamixer or wireplumber",
        )
    });
    lines.push(if s.brightness_hud {
        CheckLine::ok("Brightness HUD detection")
    } else {
        CheckLine::with_detail(
            Status::Info,
            "Brightness HUD detection",
            "optional: install brightnessctl",
        )
    });

    lines
}

pub fn run() {
    let config_path = crate::util::config_file();
    let plugins_dir = crate::plugins::plugins_dir();
    let snapshot = gather_snapshot(&config_path, &plugins_dir);
    let checks = evaluate(&snapshot);
    println!("Naarchy {} - desktop check\n", env!("CARGO_PKG_VERSION"));
    for check in &checks {
        println!("{}", check.format());
    }
    let binds_hint = if snapshot.hyprland_lua {
        "naarchy install-binds --lua (or --conf for Hyprland < 0.57)"
    } else {
        "naarchy install-binds (or --lua for Hyprland 0.57+)"
    };
    println!(
        "\n{}\nConfig: {}\nPlugins: {}\nBindings: {}",
        summary_line(&checks),
        config_path.display(),
        plugins_dir.display(),
        binds_hint,
    );
    if snapshot.hyprland_sig || snapshot.hyprland_desktop {
        println!(
            "Systemd env: dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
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
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .unwrap();
            Self(dir)
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn base_snapshot() -> Snapshot {
        Snapshot {
            wayland_display: true,
            hyprland_sig: true,
            hyprland_ipc_ok: true,
            hyprland_desktop: true,
            hyprland_lua: false,
            dbus_session: true,
            cli_on_path: true,
            daemon_running: true,
            config_state: ConfigState::Valid {
                plugins_enabled: true,
                require_sandbox: false,
                notifications_enabled: false,
            },
            plugins_error: None,
            plugins: Vec::new(),
            sandbox_runtime: SandboxRuntime::Available {
                bwrap: PathBuf::from("/usr/bin/bwrap"),
                disable_userns: true,
            },
            file_opening: true,
            timer_sound: true,
            volume_hud: true,
            brightness_hud: true,
        }
    }

    #[test]
    fn distinguishes_blockers_warnings_and_optional_info() {
        let mut s = base_snapshot();
        s.wayland_display = false;
        s.hyprland_sig = false;
        s.hyprland_ipc_ok = false;
        s.hyprland_desktop = true;
        s.cli_on_path = false;
        s.config_state = ConfigState::InvalidToml;
        s.timer_sound = false;
        let checks = evaluate(&s);
        let find = |name: &str| checks.iter().find(|c| c.label == name).unwrap();
        assert_eq!(find("Wayland session").status, Status::Fail);
        assert_eq!(find("Configuration").status, Status::Fail);
        assert_eq!(find("Hyprland integration").status, Status::Warn);
        assert_eq!(find("CLI on PATH").status, Status::Warn);
        assert_eq!(find("Timer sound").status, Status::Info);
    }

    #[test]
    fn reports_valid_and_invalid_plugins_and_sanitizes_control_chars() {
        let mut s = base_snapshot();
        s.plugins = vec![
            PluginCheck {
                dir_name: "good".into(),
                enabled: true,
                sandbox: Some(SandboxMode::None),
                error: None,
            },
            PluginCheck {
                dir_name: "bad\x1b[31m\u{202E}".into(),
                enabled: true,
                sandbox: None,
                error: Some("bad\nline\x07\x1b[31merror\x1b[0m".into()),
            },
        ];
        let checks = evaluate(&s);
        let summary = checks.iter().find(|c| c.label == "Plugins").unwrap();
        assert_eq!(summary.status, Status::Warn);
        assert!(summary.detail.as_deref().unwrap().contains("1 invalid"));
        assert!(!summary
            .detail
            .as_deref()
            .unwrap()
            .contains("sandbox-blocked"));
        let detail = checks
            .iter()
            .find(|c| c.label.starts_with("Plugin ") && c.label != "Plugin sandbox")
            .unwrap();
        assert_eq!(detail.status, Status::Warn);
        assert!(!detail.label.contains('\x1b') && !detail.label.contains('\u{202E}'));
        let msg = detail.detail.as_deref().unwrap();
        assert!(!msg.contains('\n') && !msg.contains('\x07') && !msg.contains('\x1b'));
    }

    #[test]
    fn reports_plugin_sandbox_status_and_blocks_without_warning_on_disabled_packages() {
        // 1) Unavailable bwrap with default config & no strict plugins -> INFO (no WARN).
        let mut s_info = base_snapshot();
        s_info.sandbox_runtime = SandboxRuntime::Unavailable {
            reason: "bubblewrap (bwrap) not found".into(),
        };
        s_info.plugins = vec![PluginCheck {
            dir_name: "plain".into(),
            enabled: true,
            sandbox: Some(SandboxMode::None),
            error: None,
        }];
        let c_info = evaluate(&s_info);
        let sb_info = c_info.iter().find(|c| c.label == "Plugin sandbox").unwrap();
        assert_eq!(sb_info.status, Status::Info);
        assert_eq!(
            c_info.iter().find(|c| c.label == "Plugins").unwrap().status,
            Status::Ok
        );

        // 2) Unavailable bwrap with enabled strict plugin -> WARN on both Plugins & Plugin sandbox.
        let mut s_strict = s_info.clone();
        s_strict.plugins.push(PluginCheck {
            dir_name: "locked".into(),
            enabled: true,
            sandbox: Some(SandboxMode::Strict),
            error: None,
        });
        let c_strict = evaluate(&s_strict);
        assert_eq!(
            c_strict
                .iter()
                .find(|c| c.label == "Plugin sandbox")
                .unwrap()
                .status,
            Status::Warn
        );
        let p_strict = c_strict.iter().find(|c| c.label == "Plugins").unwrap();
        assert_eq!(p_strict.status, Status::Warn);
        assert_eq!(
            p_strict.detail.as_deref(),
            Some("1 enabled, 0 disabled, 1 sandbox-blocked")
        );
        assert!(c_strict
            .iter()
            .any(|c| c.label == "Plugin locked" && c.status == Status::Warn));

        // 3) require_sandbox = true with disabled unsandboxed plugin -> disabled does NOT warn!
        let mut s_req = base_snapshot();
        s_req.config_state = ConfigState::Valid {
            plugins_enabled: true,
            require_sandbox: true,
            notifications_enabled: false,
        };
        s_req.plugins = vec![
            PluginCheck {
                dir_name: "disabled-plain".into(),
                enabled: false,
                sandbox: Some(SandboxMode::None),
                error: None,
            },
            PluginCheck {
                dir_name: "strict-ok".into(),
                enabled: true,
                sandbox: Some(SandboxMode::Strict),
                error: None,
            },
        ];
        let c_req = evaluate(&s_req);
        let p_req = c_req.iter().find(|c| c.label == "Plugins").unwrap();
        assert_eq!(p_req.status, Status::Ok);
        assert_eq!(p_req.detail.as_deref(), Some("1 enabled, 1 disabled"));
        let sb_req = c_req.iter().find(|c| c.label == "Plugin sandbox").unwrap();
        assert_eq!(sb_req.status, Status::Ok);
        assert!(sb_req
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("require_sandbox = true")));
    }

    #[test]
    fn notifications_hint_only_appears_when_enabled() {
        let s = base_snapshot();
        assert!(!evaluate(&s).iter().any(|c| c.label == "Notifications"));
        let mut s2 = base_snapshot();
        s2.config_state = ConfigState::Valid {
            plugins_enabled: false,
            require_sandbox: false,
            notifications_enabled: true,
        };
        let checks = evaluate(&s2);
        assert!(checks
            .iter()
            .any(|c| c.label == "Notifications" && c.status == Status::Info));
        assert!(checks.iter().any(|c| {
            c.label == "Plugins"
                && c.detail
                    .as_deref()
                    .is_some_and(|d| d.contains("features.plugins = false"))
        }));
    }

    #[test]
    fn invalid_config_never_leaks_secret_urls_and_inspection_is_read_only() {
        let sandbox = Sandbox::new("naarchy-doctor-ro");
        let missing_cfg = sandbox.0.join("missing/config.toml");
        let missing_plugins = sandbox.0.join("missing/plugins");
        assert!(matches!(inspect_config(&missing_cfg), ConfigState::Missing));
        assert!(inspect_plugins(&missing_plugins).unwrap().is_empty());
        assert!(!sandbox.0.join("missing").exists());

        let secret_cfg = sandbox.0.join("secret.toml");
        std::fs::write(
            &secret_cfg,
            "[calendar]\nfeeds = [\"https://secret.example/private-token-999\"]\n[broken",
        )
        .unwrap();
        let state = inspect_config(&secret_cfg);
        assert!(matches!(state, ConfigState::InvalidToml));
        let mut s = base_snapshot();
        s.config_state = state;
        let rendered: String = evaluate(&s)
            .into_iter()
            .map(|c| c.format())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered.contains("private-token-999"));

        // Unreadable directory at config path reports Unreadable, not Missing.
        let dir_cfg = sandbox.0.join("cfg-dir");
        std::fs::create_dir(&dir_cfg).unwrap();
        assert!(matches!(
            inspect_config(&dir_cfg),
            ConfigState::Unreadable(_)
        ));

        // Plugin inspection surfaces chmod go-w error on group-writable plugin.toml.
        let plug_root = sandbox.0.join("plugins");
        let bad_plug = plug_root.join("loose");
        std::fs::create_dir_all(&bad_plug).unwrap();
        std::fs::set_permissions(&plug_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&bad_plug, std::fs::Permissions::from_mode(0o700)).unwrap();
        let manifest = bad_plug.join("plugin.toml");
        std::fs::write(
            &manifest,
            "name = \"loose\"\nversion = \"1\"\napi = 1\nexec = \"run\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o664)).unwrap();
        let found = inspect_plugins(&plug_root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("chmod go-w")));

        // Malformed plugin.toml never leaks secret values into doctor output.
        for (idx, body) in [
            "name = \"s1\"\nversion = \"1\"\napi = \"secret-api-token-111\"\nexec = \"run\"\n",
            "name = \"s2\"\nversion = \"1\"\napi = 1\nexec = \"run\"\nslot = \"secret-slot-222\"\n",
            "name = \"s3\"\nversion = \"1\"\napi = 1\nexec = \"run\"\ntoken = \"https://secret.example/key-333\"\n",
        ]
        .into_iter()
        .enumerate()
        {
            let dir = plug_root.join(format!("secret-{idx}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let p = dir.join("plugin.toml");
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut s_plug = base_snapshot();
        s_plug.plugins = inspect_plugins(&plug_root).unwrap();
        let rendered_plug: String = evaluate(&s_plug)
            .into_iter()
            .map(|c| c.format())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered_plug.contains("secret-api-token-111"));
        assert!(!rendered_plug.contains("secret-slot-222"));
        assert!(!rendered_plug.contains("key-333"));

        // Unsafe plugins/ root surfaces a WARN check instead of silently showing empty.
        std::fs::set_permissions(&plug_root, std::fs::Permissions::from_mode(0o770)).unwrap();
        let root_err = inspect_plugins(&plug_root).unwrap_err();
        assert!(root_err.contains("chmod go-w"));
        let mut s_root = base_snapshot();
        s_root.plugins_error = Some(root_err);
        let root_checks = evaluate(&s_root);
        let plug_line = root_checks.iter().find(|c| c.label == "Plugins").unwrap();
        assert_eq!(plug_line.status, Status::Warn);
        assert!(plug_line
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("chmod go-w")));
    }

    #[test]
    fn detects_hyprland_lua_and_formats_summary() {
        assert!(hyprland_uses_lua(
            Some("Hyprland 0.57.2 built from branch main"),
            false
        ));
        assert!(hyprland_uses_lua(Some("Hyprland 1.0.0"), false));
        assert!(!hyprland_uses_lua(Some("Hyprland 0.56.1"), false));
        assert!(!hyprland_uses_lua(
            Some("Hyprland 0.56.1\nLibraries:\nAquamarine: 1.0.0"),
            false
        ));
        assert!(!hyprland_uses_lua(
            Some("Hyprland, built from branch main at commit abc (fix 1.5x scale)\nTag: v0.44.1"),
            false
        ));
        assert!(hyprland_uses_lua(
            Some("Hyprland, built from branch main\nTag: v0.57.0"),
            false
        ));
        assert!(hyprland_uses_lua(Some("Hyprland 0.54.0"), true));
        assert!(hyprland_uses_lua(None, true));
        assert!(!hyprland_uses_lua(None, false));

        let mut s = base_snapshot();
        s.wayland_display = false;
        s.cli_on_path = false;
        assert_eq!(summary_line(&evaluate(&s)), "Summary: 1 failed, 1 warnings");
    }

    #[test]
    fn doctor_reports_home_widget_enabled_sandbox_blocked_and_api1_invalid() {
        let sandbox = Sandbox::new("naarchy-doctor-hw");
        let plug_root = sandbox.0.join("plugins");
        std::fs::create_dir_all(&plug_root).unwrap();
        std::fs::set_permissions(&plug_root, std::fs::Permissions::from_mode(0o700)).unwrap();

        // 1) Valid api=2 home-widget plugin
        let ok_dir = plug_root.join("ok-hw");
        std::fs::create_dir_all(ok_dir.join("bin")).unwrap();
        std::fs::set_permissions(&ok_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(ok_dir.join("bin"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::write(
            ok_dir.join("plugin.toml"),
            "name = \"ok-hw\"\nversion = \"0.1.0\"\napi = 2\nslot = \"home-widget\"\nexec = \"bin/run\"\n",
        )
        .unwrap();
        std::fs::set_permissions(
            ok_dir.join("plugin.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::write(ok_dir.join("bin/run"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(
            ok_dir.join("bin/run"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();

        // 2) Invalid api=1 home-widget plugin
        let bad_dir = plug_root.join("bad-hw");
        std::fs::create_dir_all(bad_dir.join("bin")).unwrap();
        std::fs::set_permissions(&bad_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(bad_dir.join("bin"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::write(
            bad_dir.join("plugin.toml"),
            "name = \"bad-hw\"\nversion = \"0.1.0\"\napi = 1\nslot = \"home-widget\"\nexec = \"bin/run\"\n",
        )
        .unwrap();
        std::fs::set_permissions(
            bad_dir.join("plugin.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::write(bad_dir.join("bin/run"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(
            bad_dir.join("bin/run"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();

        let inspected = inspect_plugins(&plug_root).unwrap();
        let mut snap = base_snapshot();
        snap.plugins = inspected;
        let checks = evaluate(&snap);
        let summary = checks.iter().find(|c| c.label == "Plugins").unwrap();
        assert_eq!(summary.status, Status::Warn);
        assert_eq!(
            summary.detail.as_deref(),
            Some("1 enabled, 0 disabled, 1 invalid")
        );
        assert!(checks.iter().any(|c| c.label == "Plugin bad-hw"
            && c.detail.as_deref().is_some_and(|d| d.contains("api = 2"))));

        // Under require_sandbox = true, ok-hw (sandbox = none) is sandbox-blocked.
        snap.config_state = ConfigState::Valid {
            plugins_enabled: true,
            require_sandbox: true,
            notifications_enabled: false,
        };
        let req_checks = evaluate(&snap);
        let req_summary = req_checks.iter().find(|c| c.label == "Plugins").unwrap();
        assert_eq!(
            req_summary.detail.as_deref(),
            Some("0 enabled, 0 disabled, 1 sandbox-blocked, 1 invalid")
        );
    }
}
