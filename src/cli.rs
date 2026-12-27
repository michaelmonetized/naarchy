use crate::services::Verb;
use gtk4::prelude::FileExt;

pub fn print_help() {
    println!(
        "naarchy {} - dynamic island / notch for Hyprland, Omarchy, and Wayland

USAGE:
  naarchy --version               print version
  naarchy doctor                  check desktop, config, plugins, and optional tools
  naarchy run                     launch (foreground)
  naarchy toggle                  expand/collapse
  naarchy expand | collapse
  naarchy tab <home|inbox|clipboard|widgets|calendar|plugins>
                                  aliases: start=home, shelf|files|drops=inbox,
                                  clip=clipboard, drawer|grid=widgets, cal=calendar,
                                  plugin|activities|activity=plugins
  naarchy hud <volume|brightness|mic|battery|caps|custom> [value|+N|-N]
                                  [--icon GLYPH] [--label TEXT]
  naarchy notify SUMMARY [BODY]   banner (does not need notifd)
  naarchy notifications dismiss | clear | invoke
                                  dismiss the newest, dismiss all, or open the newest
  naarchy notifications dnd [toggle|on|off]
                                  do-not-disturb (shared with Omarchy's state file)
  naarchy shelf add PATH…
  naarchy shelf list              print shelf.json as a JSON array (no daemon)
  naarchy shelf clear | remove ID
  naarchy clipboard paste-last    aliases: clip, copy-last
  naarchy timer <30s|25m|1h> | stop
  naarchy quit
  naarchy install-binds [--conf|--lua]
                                  print recommended Hyprland binds (.conf or 0.57+ Lua)
  naarchy plugin list | path      installed plugin packages (no daemon)
  naarchy plugin install DIR [--force] | URL --rev SHA [--sha256 HEX] [--force]
  naarchy plugin remove NAME
  naarchy plugin enable NAME | disable NAME | reload | run NAME",
        env!("CARGO_PKG_VERSION")
    );
}

/// Parse a timer duration token.
///
/// Accepts `30s` / `25m` / `1h` (and aliases `sec`, `min`, `hr`, …). A bare
/// number is seconds.
///
/// Arguments:
/// - `s`: duration token from the CLI
///
/// Returns: seconds, or `None` if the token is not a duration.
fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n: u64 = s[..split].parse().ok()?;
    let multiplier = match &s[split..] {
        "" | "s" | "sec" | "secs" => 1,
        "m" | "min" | "mins" => 60,
        "h" | "hr" | "hour" | "hours" => 3600,
        _ => return None,
    };
    n.checked_mul(multiplier)
        .filter(|n| (1..=crate::ui::timer::MAX_SECS).contains(n))
}

const NOTICES_USAGE: &str =
    "usage: naarchy notifications dismiss | clear | invoke | dnd [toggle|on|off]";

/// Parse `naarchy notifications …`.
fn notice_cmd(rest: &[String]) -> Result<crate::services::NoticeCmd, String> {
    use crate::services::NoticeCmd;
    let sub = rest.first().map(|s| s.as_str());
    let arg = rest.get(1).map(|s| s.as_str());
    match (sub, arg) {
        (Some("dismiss") | Some("dismiss-one") | Some("close"), None) => Ok(NoticeCmd::Dismiss),
        (Some("clear") | Some("dismiss-all"), None) => Ok(NoticeCmd::Clear),
        (Some("invoke") | Some("invoke-last") | Some("open"), None) => Ok(NoticeCmd::Invoke),
        (Some("dnd") | Some("silence"), None | Some("toggle")) => Ok(NoticeCmd::Dnd(None)),
        (Some("dnd") | Some("silence"), Some("on")) => Ok(NoticeCmd::Dnd(Some(true))),
        (Some("dnd") | Some("silence"), Some("off")) => Ok(NoticeCmd::Dnd(Some(false))),
        _ => Err(NOTICES_USAGE.into()),
    }
}

/// Build a Verb from raw CLI tokens.
///
/// Resolves HUD auto-detect when no value/step is given. Unknown tab names
/// fail here (exit 2) so the daemon is not required to reject them.
///
/// Arguments:
/// - `verb`: first argv token after `naarchy`
/// - `rest`: remaining argv tokens
///
/// Returns: a `Verb` to forward, or an error string for stderr.
fn verb_from_args(verb: &str, rest: &[String]) -> Result<Verb, String> {
    match verb {
        "toggle" => Ok(Verb::Toggle),
        "expand" => Ok(Verb::Expand),
        "collapse" => Ok(Verb::Collapse),
        "tab" => {
            let name = rest.first().ok_or_else(|| {
                "tab requires a name: home, inbox, clipboard, widgets, calendar, or plugins"
                    .to_string()
            })?;
            if crate::ui::Tab::from_cli(name).is_none() {
                return Err(format!(
                    "unknown tab '{name}'; expected one of: home, inbox, clipboard, widgets, calendar, plugins"
                ));
            }
            Ok(Verb::Tab(name.clone()))
        }
        "quit" => Ok(Verb::Quit),
        "notifications" | "notices" | "notification" => notice_cmd(rest).map(Verb::Notices),
        "timer" => match rest.first().map(|s| s.as_str()) {
            Some("stop") | Some("reset") => Ok(Verb::TimerStop),
            Some(d) => parse_duration(d)
                .map(Verb::Timer)
                .ok_or_else(|| "invalid timer duration; use e.g. 30s, 25m, 1h, or stop".into()),
            None => Err("timer requires a duration (e.g. 30s, 25m, 1h) or 'stop'".into()),
        },
        "notify" => {
            let summary = rest.first().cloned().unwrap_or_else(|| "naarchy".into());
            let body = rest.get(1).cloned().unwrap_or_default();
            Ok(Verb::Notify { summary, body })
        }
        "shelf" => match rest.first().map(|s| s.as_str()) {
            Some("add") if rest.len() > 1 => {
                let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
                let mut paths = Vec::new();
                for value in &rest[1..] {
                    if value.starts_with("https://") || value.starts_with("http://") {
                        paths.push(value.clone());
                    } else {
                        let path = if value.starts_with("file://") {
                            gtk4::gio::File::for_uri(value)
                                .path()
                                .ok_or("invalid file URI")?
                        } else {
                            cwd.join(value)
                        };
                        let path = path.canonicalize().map_err(|e| format!("{value}: {e}"))?;
                        paths.push(path.to_string_lossy().into_owned());
                    }
                }
                Ok(Verb::ShelfAdd(paths))
            }
            Some("add") => Err("usage: naarchy shelf add PATH…".into()),
            Some("clear") => Ok(Verb::ShelfClear),
            Some("remove") => rest
                .get(1)
                .cloned()
                .map(Verb::ShelfRemove)
                .ok_or_else(|| "usage: naarchy shelf remove ID".into()),
            Some("list") => Err("shelf list is handled client-side".into()),
            _ => Err("usage: naarchy shelf add PATH… | list | clear | remove ID".into()),
        },
        "clipboard" | "clip" => match rest.first().map(|s| s.as_str()) {
            Some("paste-last") | Some("copy-last") => Ok(Verb::ClipboardPasteLast),
            _ => Err("usage: naarchy clipboard paste-last".into()),
        },
        "hud" => {
            let has_kind = rest
                .first()
                .is_some_and(|k| !k.starts_with('-') && !k.starts_with('+'));
            let kind = if has_kind {
                rest[0].clone()
            } else {
                "volume".into()
            };
            let start = usize::from(has_kind);
            let mut value: Option<f64> = None;
            let mut step: Option<f64> = None;
            let mut icon = None;
            let mut label = None;
            let mut skip_next = false;
            for (idx, a) in rest.iter().enumerate().skip(start) {
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if a == "--icon" {
                    icon = Some(rest.get(idx + 1).ok_or("--icon requires a glyph")?.clone());
                    skip_next = true;
                } else if a == "--label" {
                    label = Some(rest.get(idx + 1).ok_or("--label requires text")?.clone());
                    skip_next = true;
                } else if a.starts_with("--") {
                    return Err(format!(
                        "unknown HUD option '{a}'; run 'naarchy --help' for usage"
                    ));
                } else if let Some(stripped) = a.strip_prefix('+') {
                    step = Some(parse_unsigned_step(stripped)?);
                } else if let Some(stripped) = a.strip_prefix('-') {
                    step = Some(-parse_unsigned_step(stripped)?);
                } else if let Ok(v) = a.parse::<f64>() {
                    value = Some(v);
                } else if a != "auto" {
                    return Err(format!(
                        "unknown HUD argument '{a}'; run 'naarchy --help' for usage"
                    ));
                }
            }
            if value.iter().chain(step.iter()).any(|v| !v.is_finite()) {
                return Err("HUD values must be finite numbers".into());
            }
            if value.is_some() && step.is_some() {
                return Err("use a HUD value or a step, not both".into());
            }
            if value.is_none() && step.is_none() {
                value = detect_value(&kind);
            }
            Ok(Verb::Hud {
                kind,
                value,
                step,
                icon,
                label,
            })
        }
        other => Err(format!(
            "unknown command '{other}'; run 'naarchy --help' for usage"
        )),
    }
}

fn parse_unsigned_step(stripped: &str) -> Result<f64, String> {
    if stripped.is_empty() || stripped.starts_with('+') || stripped.starts_with('-') {
        return Err("invalid HUD step".into());
    }
    stripped
        .parse::<f64>()
        .map_err(|_| "invalid HUD step".into())
}

/// Best-effort current value detection for HUD auto mode.
/// Checks `PATH` first so missing optional tools never pay a fork+exec.
fn command_value(program: &str, args: &[&str]) -> Option<String> {
    let resolved = crate::util::find_in_path(program)?;
    let output = if crate::util::find_in_path("timeout").is_some() {
        std::process::Command::new("timeout")
            .arg("1s")
            .arg(&resolved)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?
    } else {
        std::process::Command::new(&resolved)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?
    };
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn wpctl_percent(text: &str) -> Option<f64> {
    let value = text
        .strip_prefix("Volume:")?
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()?;
    value.is_finite().then(|| (value * 100.0).clamp(0.0, 100.0))
}

fn detect_audio_level(
    pamixer_args: &[&str],
    wpctl_target: &str,
    mut run: impl FnMut(&str, &[&str]) -> Option<String>,
) -> Option<f64> {
    run("pamixer", pamixer_args)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .or_else(|| run("wpctl", &["get-volume", wpctl_target]).and_then(|v| wpctl_percent(&v)))
}

fn sysfs_backlight_percent() -> Option<f64> {
    std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let path = entry.path();
            let current = std::fs::read_to_string(path.join("brightness"))
                .ok()?
                .trim()
                .parse::<f64>()
                .ok()?;
            let maximum = std::fs::read_to_string(path.join("max_brightness"))
                .ok()?
                .trim()
                .parse::<f64>()
                .ok()?;
            (maximum > 0.0).then(|| (current * 100.0 / maximum).clamp(0.0, 100.0))
        })
}

fn detect_value(kind: &str) -> Option<f64> {
    match kind {
        "volume" | "vol" => {
            detect_audio_level(&["--get-volume"], "@DEFAULT_AUDIO_SINK@", command_value)
        }
        "mic" => detect_audio_level(
            &["--default-source", "--get-volume"],
            "@DEFAULT_AUDIO_SOURCE@",
            command_value,
        ),
        "brightness" | "bright" => {
            if let Some(pct) = sysfs_backlight_percent() {
                return Some(pct);
            }
            let current =
                command_value("brightnessctl", &["get"]).and_then(|s| s.parse::<f64>().ok())?;
            let maximum =
                command_value("brightnessctl", &["max"]).and_then(|s| s.parse::<f64>().ok())?;
            (maximum > 0.0).then(|| (current * 100.0 / maximum).clamp(0.0, 100.0))
        }
        "battery" => std::fs::read_dir("/sys/class/power_supply")
            .ok()?
            .flatten()
            .find_map(|entry| {
                let path = entry.path();
                if std::fs::read_to_string(path.join("type")).ok()?.trim() != "Battery" {
                    return None;
                }
                std::fs::read_to_string(path.join("capacity"))
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            }),
        _ => None,
    }
}

pub fn forward_verb(verb: &str, rest: &[String]) {
    match verb_from_args(verb, rest) {
        Ok(v) => send_to_daemon(&v),
        Err(e) => {
            eprintln!("naarchy: {e}");
            std::process::exit(2);
        }
    }
}

fn send_to_daemon(v: &Verb) {
    if let Err(error) = crate::ipc::send(v) {
        eprintln!("naarchy: {error}");
        std::process::exit(1);
    }
}

const HYPRLAND_BINDS: &str = include_str!("../contrib/hyprland.conf");
const HYPRLAND_BINDS_LUA: &str = include_str!("../contrib/hyprland.lua");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindsOutput {
    Conf,
    Lua,
    Help,
}

pub(crate) fn binds_action(args: &[String]) -> Result<BindsOutput, String> {
    let slices: Vec<&str> = args.iter().map(String::as_str).collect();
    match slices.as_slice() {
        [] | ["--conf"] => Ok(BindsOutput::Conf),
        ["--lua"] => Ok(BindsOutput::Lua),
        ["-h"] | ["--help"] => Ok(BindsOutput::Help),
        _ => Err("usage: naarchy install-binds [--conf|--lua|--help]".into()),
    }
}

pub fn install_binds(args: &[String]) {
    match binds_action(args) {
        Ok(BindsOutput::Conf) => print!("{HYPRLAND_BINDS}"),
        Ok(BindsOutput::Lua) => print!("{HYPRLAND_BINDS_LUA}"),
        Ok(BindsOutput::Help) => println!(
            "usage: naarchy install-binds [--conf|--lua|--help]\n\n  --conf  Hyprland < 0.57 (.conf / hyprlang, default)\n  --lua   Hyprland 0.57+ / Omarchy 3.x (Lua config)"
        ),
        Err(error) => {
            eprintln!("naarchy: {error}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_subcommands() {
        use crate::services::NoticeCmd;
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(notice_cmd(&args(&["dismiss"])), Ok(NoticeCmd::Dismiss));
        assert_eq!(notice_cmd(&args(&["dismiss-all"])), Ok(NoticeCmd::Clear));
        assert_eq!(notice_cmd(&args(&["invoke"])), Ok(NoticeCmd::Invoke));
        assert_eq!(notice_cmd(&args(&["dnd"])), Ok(NoticeCmd::Dnd(None)));
        assert_eq!(
            notice_cmd(&args(&["dnd", "on"])),
            Ok(NoticeCmd::Dnd(Some(true)))
        );
        assert_eq!(
            notice_cmd(&args(&["dnd", "off"])),
            Ok(NoticeCmd::Dnd(Some(false)))
        );
        assert!(notice_cmd(&args(&["dnd", "maybe"])).is_err());
        assert!(notice_cmd(&args(&[])).is_err());
    }

    #[test]
    fn wpctl_parser_handles_mute_and_low_volume() {
        assert_eq!(wpctl_percent("Volume: 0.01"), Some(1.0));
        assert_eq!(wpctl_percent("Volume: 0.42 [MUTED]"), Some(42.0));
        assert_eq!(wpctl_percent("Volume: nan"), None);
    }

    #[test]
    fn parse_duration_units() {
        assert_eq!(parse_duration("25m"), Some(1500));
        assert_eq!(parse_duration("30s"), Some(30));
        assert_eq!(parse_duration("1h"), Some(3600));
        assert_eq!(parse_duration("90"), Some(90));
        assert_eq!(parse_duration("foo"), None);
        assert_eq!(parse_duration("min"), None);
    }

    #[test]
    fn duration_rejects_overflow_and_malformed_units() {
        for value in [
            "0",
            "1m2",
            "m25",
            "18446744073709551615h",
            "1.5h",
            "999999999s",
        ] {
            assert_eq!(parse_duration(value), None, "{value}");
        }
    }

    #[test]
    fn hud_rejects_invalid_values() {
        for value in ["NaN", "inf", "+nope", "--unknown", "--5", "+-5", "-+5"] {
            assert!(
                verb_from_args("hud", &["volume".into(), value.into()]).is_err(),
                "{value}"
            );
        }
        assert!(verb_from_args("hud", &["--help".into()]).is_err());
        assert!(verb_from_args("hud", &["--5".into()]).is_err());
    }

    #[test]
    fn hud_handles_default_kind_with_leading_step_or_flags() {
        let v = verb_from_args("hud", &["-5".into()]).unwrap();
        match v {
            Verb::Hud { kind, step, .. } => {
                assert_eq!(kind, "volume");
                assert_eq!(step, Some(-5.0));
            }
            other => panic!("unexpected {other:?}"),
        }
        let v = verb_from_args("hud", &["+5".into()]).unwrap();
        match v {
            Verb::Hud { kind, step, .. } => {
                assert_eq!(kind, "volume");
                assert_eq!(step, Some(5.0));
            }
            other => panic!("unexpected {other:?}"),
        }
        let v = verb_from_args("hud", &["--icon".into(), "*".into(), "40".into()]).unwrap();
        match v {
            Verb::Hud {
                kind, value, icon, ..
            } => {
                assert_eq!(kind, "volume");
                assert_eq!(value, Some(40.0));
                assert_eq!(icon.as_deref(), Some("*"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn mic_audio_detection_falls_back_to_wpctl() {
        let level = detect_audio_level(
            &["--default-source", "--get-volume"],
            "@DEFAULT_AUDIO_SOURCE@",
            |prog, args| match prog {
                "pamixer" => None,
                "wpctl" => {
                    assert_eq!(args, &["get-volume", "@DEFAULT_AUDIO_SOURCE@"]);
                    Some("Volume: 0.65".into())
                }
                _ => None,
            },
        );
        assert_eq!(level, Some(65.0));
    }

    #[test]
    fn hyprland_binds_include_env_import_and_modern_layerrule() {
        assert!(HYPRLAND_BINDS.contains("HYPRLAND_INSTANCE_SIGNATURE"));
        assert!(HYPRLAND_BINDS.contains("match:namespace naarchy"));
        assert!(HYPRLAND_BINDS.contains("naarchy tab inbox"));
        assert!(HYPRLAND_BINDS.contains("naarchy install-binds --lua"));
        assert!(!HYPRLAND_BINDS.contains("$(pamixer --get-volume)"));
    }

    #[test]
    fn install_binds_arg_parsing_and_conf_lua_parity() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(binds_action(&args(&[])), Ok(BindsOutput::Conf));
        assert_eq!(binds_action(&args(&["--conf"])), Ok(BindsOutput::Conf));
        assert_eq!(binds_action(&args(&["--lua"])), Ok(BindsOutput::Lua));
        assert_eq!(binds_action(&args(&["--help"])), Ok(BindsOutput::Help));
        assert_eq!(binds_action(&args(&["-h"])), Ok(BindsOutput::Help));
        for bad in [
            &["--bogus"][..],
            &["lua"],
            &["--lua", "--conf"],
            &["--conf", "--lua"],
            &["--lua", "--lua"],
            &["--lua", "extra"],
            &["--help", "--lua"],
            &["--help", "extra"],
        ] {
            assert!(binds_action(&args(bad)).is_err(), "{bad:?}");
        }

        // Lua template has Hyprland 0.57+ layer_rule and matches every naarchy command in .conf.
        assert!(HYPRLAND_BINDS_LUA.contains("hl.layer_rule"));
        assert!(HYPRLAND_BINDS_LUA.contains("namespace = \"^naarchy$\""));
        assert!(!HYPRLAND_BINDS_LUA.contains("tab shelf"));
        assert!(!HYPRLAND_BINDS_LUA.contains("$(pamixer --get-volume)"));
        for required in [
            "WAYLAND_DISPLAY",
            "HYPRLAND_INSTANCE_SIGNATURE",
            "dbus-update-activation-environment",
            "naarchy toggle",
            "naarchy tab inbox",
            "naarchy tab clipboard",
            "naarchy timer 25m",
            "naarchy notifications dismiss",
            "naarchy notifications clear",
            "naarchy notifications dnd toggle",
            "naarchy notifications invoke",
            "naarchy hud volume auto",
            "naarchy hud brightness auto",
        ] {
            assert!(
                HYPRLAND_BINDS.contains(required),
                "hyprland.conf missing {required}"
            );
            assert!(
                HYPRLAND_BINDS_LUA.contains(required),
                "hyprland.lua missing {required}"
            );
        }
    }

    #[test]
    fn verb_hud_step() {
        let v = verb_from_args("hud", &["volume".into(), "+5".into()]).unwrap();
        match v {
            Verb::Hud { kind, step, .. } => {
                assert_eq!(kind, "volume");
                assert_eq!(step, Some(5.0));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn verb_shelf_add_needs_path() {
        assert!(verb_from_args("shelf", &["add".into()]).is_err());
        assert!(verb_from_args("shelf", &["add".into(), "/tmp".into()]).is_ok());
    }

    #[test]
    fn verb_unknown_tab() {
        assert!(verb_from_args("tab", &["media".into()]).is_err());
        assert!(verb_from_args("tab", &["nosuch".into()]).is_err());
        assert!(verb_from_args("tab", &["inbox".into()]).is_ok());
        assert!(verb_from_args("tab", &["plugins".into()]).is_ok());
        assert!(verb_from_args("tab", &["activities".into()]).is_ok());
    }

    #[test]
    fn verb_timer_stop() {
        match verb_from_args("timer", &["stop".into()]).unwrap() {
            Verb::TimerStop => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}
