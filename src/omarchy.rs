//! Consume the active omarchy theme so naarchy follows the desktop look:
//! accent / background / foreground colors plus the icon font family.
//!
//! On Omarchy 3.x, the active theme is materialized into
//! `$XDG_STATE_HOME/omarchy/current/theme/colors.toml` (falling back to
//! `~/.local/state/omarchy/current/theme/colors.toml`). When that file is
//! absent or unreadable, naarchy reads `$XDG_STATE_HOME/omarchy/current/theme.name`
//! and searches user themes (`$XDG_CONFIG_HOME/omarchy/themes/<slug>/`),
//! `$OMARCHY_PATH/themes/<slug>/`, `$XDG_DATA_HOME/omarchy/themes/<slug>/`,
//! and stock system themes (`/usr/share/omarchy/themes/<slug>/`). If anything
//! is missing we fall back to naarchy's own appearance settings; no errors
//! bubble up.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

const MAX_COLORS_BYTES: usize = 64 * 1024;
const MAX_THEME_NAME_BYTES: usize = 4 * 1024;
const MAX_TERM_CFG_BYTES: usize = 64 * 1024;
const MAX_SLUG_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmarchyPalette {
    pub mode: String,
    pub accent: String,
    pub background: String,
    pub dark_background: String,
    pub foreground: String,
}

pub(crate) fn state_root_from(
    xdg_state_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = crate::util::abs_path_from(xdg_state_home) {
        return Some(dir.join("omarchy"));
    }
    crate::util::abs_path_from(home).map(|h| h.join(".local/state/omarchy"))
}

pub fn state_root() -> Option<PathBuf> {
    state_root_from(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

pub(crate) fn find_bin_in(
    name: &str,
    omarchy_path: Option<&OsStr>,
    home: Option<&OsStr>,
    system_bin: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(base) = crate::util::abs_path_from(omarchy_path) {
        dirs.push(base.join("bin"));
    }
    if let Some(h) = crate::util::abs_path_from(home) {
        dirs.push(h.join(".local/share/omarchy/bin"));
    }
    if let Some(sys_dir) = system_bin {
        dirs.push(sys_dir.to_path_buf());
    }
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|p| crate::util::is_executable_file(p))
        .or_else(|| crate::util::find_in_path_in(name, path_env))
}

pub(crate) fn find_bin(name: &str) -> Option<PathBuf> {
    find_bin_in(
        name,
        std::env::var_os("OMARCHY_PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
        Some(Path::new("/usr/share/omarchy/bin")),
        std::env::var_os("PATH").as_deref(),
    )
}

pub(crate) fn valid_theme_slug(slug: &str) -> bool {
    if slug.is_empty()
        || slug.len() > MAX_SLUG_BYTES
        || slug.trim() != slug
        || slug.eq_ignore_ascii_case("unknown")
        || slug.starts_with('.')
        || slug.contains('/')
        || slug.contains('\\')
        || slug.chars().any(char::is_control)
    {
        return false;
    }
    let mut parts = Path::new(slug).components();
    matches!(parts.next(), Some(Component::Normal(p)) if p == OsStr::new(slug))
        && parts.next().is_none()
}

pub(crate) fn current_theme_slug_in(state_root: &Path) -> Option<String> {
    let path = state_root.join("current").join("theme.name");
    let bytes = crate::util::read_file_limited(&path, MAX_THEME_NAME_BYTES, true).ok()?;
    let raw = String::from_utf8(bytes).ok()?;
    let slug = raw.trim();
    valid_theme_slug(slug).then(|| slug.to_string())
}

pub(crate) fn theme_dirs_in(
    slug: &str,
    xdg_config_home: Option<&OsStr>,
    omarchy_path: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
    system_themes: Option<&Path>,
) -> Vec<PathBuf> {
    if !valid_theme_slug(slug) {
        return Vec::new();
    }
    let lower = slug.to_ascii_lowercase();
    let mut roots = Vec::new();
    if let Some(cfg) = crate::util::config_home_from(xdg_config_home, home) {
        roots.push(cfg.join("omarchy/themes"));
    }
    if let Some(base) = crate::util::abs_path_from(omarchy_path) {
        roots.push(base.join("themes"));
    }
    if let Some(data) = crate::util::data_home_from(xdg_data_home, home) {
        roots.push(data.join("omarchy/themes"));
    }
    if let Some(sys) = system_themes {
        roots.push(sys.to_path_buf());
    }
    let mut dirs = Vec::with_capacity(roots.len() * 2);
    for root in roots {
        dirs.push(root.join(slug));
        if lower != slug {
            dirs.push(root.join(&lower));
        }
    }
    dirs
}

pub(crate) fn palette_from(
    state_root: &Path,
    resolve_dirs: impl FnOnce(&str) -> Vec<PathBuf>,
) -> Option<OmarchyPalette> {
    if let Some(pal) = parse_colors_file(&state_root.join("current/theme/colors.toml")) {
        return Some(pal);
    }
    let slug = current_theme_slug_in(state_root)?;
    resolve_dirs(&slug)
        .iter()
        .find_map(|dir| parse_colors_file(&dir.join("colors.toml")))
}

/// Resolve the palette for the active theme. Returns None when omarchy can't
/// be reached so callers fall back to their own appearance settings.
pub fn palette() -> Option<OmarchyPalette> {
    let state_root = state_root()?;
    palette_from(&state_root, |slug| {
        theme_dirs_in(
            slug,
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            std::env::var_os("OMARCHY_PATH").as_deref(),
            std::env::var_os("XDG_DATA_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
            Some(Path::new("/usr/share/omarchy/themes")),
        )
    })
}

/// Best-effort icon font family: the desktop font, discovered from the
/// terminal configs omarchy owns (foot/ghostty/kitty/alacritty). Returns None
/// when nothing can be read so the caller keeps its own default.
pub fn icon_font() -> Option<String> {
    let cfg_home = crate::util::config_home()?;
    icon_font_in(&cfg_home)
}

pub(crate) fn icon_font_in(config_home: &Path) -> Option<String> {
    for (rel, pattern) in [
        ("foot/foot.ini", "font="),
        ("ghostty/config", "font-family"),
        ("kitty/kitty.conf", "font_family"),
        ("alacritty/alacritty.toml", "font"),
    ] {
        if let Some(f) = grep_first(&config_home.join(rel), pattern)
            .map(|v| v.trim().to_string())
            .map(|v| v.split(':').next().unwrap_or(&v).to_string())
            .map(|v| trim_quotes(&v))
            .filter(|f| !f.is_empty())
        {
            return Some(f);
        }
    }
    None
}

fn bg_is_light(hex: &str) -> bool {
    let Some((r, g, b)) = crate::util::hex_triple(hex) else {
        return false;
    };
    crate::util::relative_luminance((r, g, b)) > 0.45
}

pub(crate) fn parse_colors_file(path: &Path) -> Option<OmarchyPalette> {
    let bytes = crate::util::read_file_limited(path, MAX_COLORS_BYTES, true).ok()?;
    let body = String::from_utf8(bytes).ok()?;
    let val: toml::Value = toml::from_str(&body).ok()?;
    let get_str = |k: &str| val.get(k).and_then(toml::Value::as_str).map(trim_quotes);
    let get_hex = |k: &str| get_str(k).filter(|s| crate::util::is_strict_hex_rgb(s));
    let accent = get_hex("accent").or_else(|| get_hex("blue"))?;
    let background = get_hex("background").or_else(|| get_hex("bg"))?;
    let foreground = get_hex("foreground").or_else(|| get_hex("fg"))?;
    let dark_background = get_hex("dark_background").unwrap_or_else(|| background.clone());
    let mode = match get_str("mode") {
        Some(m) if m.eq_ignore_ascii_case("light") => "light".into(),
        Some(m) if m.eq_ignore_ascii_case("dark") => "dark".into(),
        _ if path
            .parent()
            .is_some_and(|dir| dir.join("light.mode").exists()) =>
        {
            "light".into()
        }
        _ if bg_is_light(&background) => "light".into(),
        _ => "dark".into(),
    };
    Some(OmarchyPalette {
        mode,
        accent,
        background,
        dark_background,
        foreground,
    })
}

fn grep_first(path: &Path, key: &str) -> Option<String> {
    let bytes = crate::util::read_file_limited(path, MAX_TERM_CFG_BYTES, true).ok()?;
    let body = String::from_utf8(bytes).ok()?;
    let line = body.lines().find(|l| l.trim_start().starts_with(key))?;
    let (_, v) = line.split_once('=')?;
    Some(v.trim().to_string())
}

fn trim_quotes(s: &str) -> String {
    s.trim().trim_matches('"').trim_matches('\'').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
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
        fn write(&self, rel: &str, contents: &str) -> PathBuf {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, contents).unwrap();
            path
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SAMPLE_DARK: &str = "\
mode = \"dark\"
accent = \"#89b4fa\"
background = \"#1e1e2e\"
dark_background = \"#161622\"
foreground = \"#cdd6f4\"
";

    const SAMPLE_LIGHT: &str = "\
mode = \"  Light \"
accent = \"#205EA6\"
background = \"#FFFCF0\"
dark_background = \"#f2efe4\"
foreground = \"#100F0F\"
";

    #[test]
    fn state_root_rejects_empty_and_relative_env_paths() {
        assert_eq!(
            state_root_from(Some(OsStr::new("/tmp/state")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/tmp/state/omarchy"))
        );
        assert_eq!(
            state_root_from(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.local/state/omarchy"))
        );
        assert_eq!(
            state_root_from(Some(OsStr::new("")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.local/state/omarchy"))
        );
        assert_eq!(state_root_from(None, Some(OsStr::new(""))), None);
        assert_eq!(state_root_from(None, Some(OsStr::new("relhome"))), None);
    }

    #[test]
    fn slug_validation_rejects_traversal_unknown_and_trailing_slashes() {
        assert!(valid_theme_slug("catppuccin-latte"));
        assert!(valid_theme_slug("Gruvbox"));
        assert!(valid_theme_slug("Walk Handmade Theme"));
        for bad in [
            "",
            "unknown",
            "UNKNOWN",
            ".",
            "..",
            ".hidden",
            "../etc",
            "a/b",
            "a\\b",
            "foo/",
            "foo/.",
            " leading",
            "trailing ",
            "bad\nname",
            &"x".repeat(MAX_SLUG_BYTES + 1),
        ] {
            assert!(!valid_theme_slug(bad), "{bad:?}");
        }
    }

    #[test]
    fn materialized_theme_wins_even_without_theme_name_and_falls_back_through_all_tiers() {
        let s = Sandbox::new("naarchy-omarchy-tiers");
        let state = s.0.join("state/omarchy");
        let cfg = s.0.join("cfg");
        let om_path = s.0.join("ompath");
        let data = s.0.join("data");
        let sys = s.0.join("sys/themes");

        // Tier 1: materialized current/theme/colors.toml works even with missing/invalid theme.name.
        s.write("state/omarchy/current/theme.name", "../escape\n");
        assert_eq!(current_theme_slug_in(&state), None);
        s.write(
            "state/omarchy/current/theme/colors.toml",
            &SAMPLE_DARK.replace("#89b4fa", "#111111"),
        );
        let pal = palette_from(&state, |_| {
            panic!("Tier 1 must not resolve theme dirs");
        })
        .unwrap();
        assert_eq!(pal.accent, "#111111");

        // Corrupt materialized file falls back to theme.name + candidate dirs.
        s.write(
            "state/omarchy/current/theme/colors.toml",
            "not valid toml [",
        );
        s.write("state/omarchy/current/theme.name", "Catppuccin\n");
        let slug = current_theme_slug_in(&state).unwrap();
        assert_eq!(slug, "Catppuccin");

        let resolve = |slug: &str| {
            theme_dirs_in(
                slug,
                Some(cfg.as_os_str()),
                Some(om_path.as_os_str()),
                Some(data.as_os_str()),
                Some(s.0.as_os_str()),
                Some(&sys),
            )
        };

        // Tier 5: system /usr/share/omarchy/themes/<slug> (lowercase fallback + wallpapers-only user dir fallthrough).
        std::fs::create_dir_all(cfg.join("omarchy/themes/catppuccin/backgrounds")).unwrap();
        s.write(
            "sys/themes/catppuccin/colors.toml",
            &SAMPLE_DARK.replace("#89b4fa", "#555555"),
        );
        assert_eq!(palette_from(&state, resolve).unwrap().accent, "#555555");

        // Tier 4: $XDG_DATA_HOME/omarchy/themes/<slug> beats system.
        s.write(
            "data/omarchy/themes/catppuccin/colors.toml",
            &SAMPLE_DARK.replace("#89b4fa", "#444444"),
        );
        assert_eq!(palette_from(&state, resolve).unwrap().accent, "#444444");

        // Tier 3: $OMARCHY_PATH/themes/<slug> beats data.
        s.write(
            "ompath/themes/catppuccin/colors.toml",
            &SAMPLE_DARK.replace("#89b4fa", "#333333"),
        );
        assert_eq!(palette_from(&state, resolve).unwrap().accent, "#333333");

        // Tier 2: user config overlay beats $OMARCHY_PATH (raw case beats lowercase).
        s.write(
            "cfg/omarchy/themes/catppuccin/colors.toml",
            &SAMPLE_DARK.replace("#89b4fa", "#222222"),
        );
        assert_eq!(palette_from(&state, resolve).unwrap().accent, "#222222");
        s.write(
            "cfg/omarchy/themes/Catppuccin/colors.toml",
            &SAMPLE_DARK.replace("#89b4fa", "#2a2a2a"),
        );
        assert_eq!(palette_from(&state, resolve).unwrap().accent, "#2a2a2a");

        // Invalid slug never yields candidate directories.
        assert!(theme_dirs_in(
            "../etc",
            Some(cfg.as_os_str()),
            Some(om_path.as_os_str()),
            Some(data.as_os_str()),
            Some(s.0.as_os_str()),
            Some(&sys),
        )
        .is_empty());

        // Relative XDG_CONFIG_HOME and OMARCHY_PATH are ignored.
        let rel_dirs = theme_dirs_in(
            "catppuccin",
            Some(OsStr::new("relative/cfg")),
            Some(OsStr::new("relative/om")),
            Some(OsStr::new("")),
            Some(s.0.as_os_str()),
            Some(&sys),
        );
        assert!(!rel_dirs.iter().any(|p| p.starts_with("relative")));
        assert!(rel_dirs.contains(&s.0.join(".config/omarchy/themes/catppuccin")));
        assert!(rel_dirs.contains(&sys.join("catppuccin")));
    }

    #[test]
    fn parse_colors_validates_hex_size_cap_and_mode_inference() {
        let s = Sandbox::new("naarchy-omarchy-parse");

        // Uppercase hex & padded Light mode normalization.
        let light = s.write("light/colors.toml", SAMPLE_LIGHT);
        let pal = parse_colors_file(&light).unwrap();
        assert_eq!(pal.mode, "light");
        assert_eq!(pal.accent, "#205EA6");
        assert_eq!(pal.background, "#FFFCF0");

        // Invalid accent falls back to valid blue; invalid dark_background falls back to background.
        let fallback = s.write(
            "fb/colors.toml",
            "accent = \"#112233; color: red\"\nblue = \"#89b4fa\"\nbackground = \"#1e1e2e\"\ndark_background = \"##000000\"\nforeground = \"#cdd6f4\"\n",
        );
        let pal = parse_colors_file(&fallback).unwrap();
        assert_eq!(pal.accent, "#89b4fa");
        assert_eq!(pal.dark_background, "#1e1e2e");
        assert_eq!(pal.mode, "dark");

        // Sibling light.mode and luminance inference when mode omitted or unknown.
        let lum = s.write(
            "lum/colors.toml",
            "mode = \"sepia\"\naccent = \"#205EA6\"\nbg = \"#fafafa\"\nfg = \"#212121\"\n",
        );
        assert_eq!(parse_colors_file(&lum).unwrap().mode, "light");
        let lm = s.write(
            "lm/colors.toml",
            "accent = \"#205EA6\"\nbackground = \"#202020\"\nforeground = \"#eeeeee\"\n",
        );
        s.write("lm/light.mode", "");
        assert_eq!(parse_colors_file(&lm).unwrap().mode, "light");

        // Explicit mode = "dark" wins over sibling light.mode.
        let explicit_dark = s.write(
            "explicit-dark/colors.toml",
            "mode = \"dark\"\naccent = \"#205EA6\"\nbackground = \"#fafafa\"\nforeground = \"#212121\"\n",
        );
        s.write("explicit-dark/light.mode", "");
        assert_eq!(parse_colors_file(&explicit_dark).unwrap().mode, "dark");

        // Reject malformed hex values.
        for bad in ["#fff", "##112233", "#+1+2+3", "#11223344", "rgba(0,0,0,1)"] {
            let p = s.write(
                "bad/colors.toml",
                &format!(
                    "accent = \"{bad}\"\nbackground = \"#1e1e2e\"\nforeground = \"#cdd6f4\"\n"
                ),
            );
            assert!(parse_colors_file(&p).is_none(), "{bad}");
        }

        // Exact 64 KiB boundary succeeds; 64 KiB + 1 is rejected.
        let pad_exact = MAX_COLORS_BYTES - SAMPLE_DARK.len() - 2;
        let exact = s.write(
            "exact/colors.toml",
            &format!("{SAMPLE_DARK}#{}\n", "a".repeat(pad_exact)),
        );
        assert_eq!(
            std::fs::metadata(&exact).unwrap().len() as usize,
            MAX_COLORS_BYTES
        );
        assert!(parse_colors_file(&exact).is_some());

        let over = s.write(
            "over/colors.toml",
            &format!("{SAMPLE_DARK}#{}\n", "a".repeat(pad_exact + 1)),
        );
        assert_eq!(
            std::fs::metadata(&over).unwrap().len() as usize,
            MAX_COLORS_BYTES + 1
        );
        assert!(parse_colors_file(&over).is_none());

        // Directory at colors.toml fails cleanly.
        let dir = s.0.join("as-dir");
        std::fs::create_dir(&dir).unwrap();
        assert!(parse_colors_file(&dir).is_none());
    }

    #[test]
    fn icon_font_in_precedence_sanitization_and_size_cap() {
        let s = Sandbox::new("naarchy-omarchy-font");
        assert_eq!(icon_font_in(&s.0), None);

        s.write("alacritty/alacritty.toml", "font = \"Alacritty Nerd\"\n");
        assert_eq!(icon_font_in(&s.0).as_deref(), Some("Alacritty Nerd"));

        s.write("kitty/kitty.conf", "font_family = 'Kitty Mono'\n");
        assert_eq!(icon_font_in(&s.0).as_deref(), Some("Kitty Mono"));

        s.write("ghostty/config", "font-family = \"Ghostty Mono\"\n");
        assert_eq!(icon_font_in(&s.0).as_deref(), Some("Ghostty Mono"));

        s.write("foot/foot.ini", "font=JetBrainsMono Nerd Font:size=11\n");
        assert_eq!(
            icon_font_in(&s.0).as_deref(),
            Some("JetBrainsMono Nerd Font")
        );

        // Oversized (>64 KiB) foot.ini is skipped and falls through to ghostty.
        let huge = format!("font=HugeFont\n# {}\n", "x".repeat(MAX_TERM_CFG_BYTES));
        s.write("foot/foot.ini", &huge);
        assert_eq!(icon_font_in(&s.0).as_deref(), Some("Ghostty Mono"));
    }
}
