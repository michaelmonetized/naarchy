use crate::config::Config;

/// Everything visual derived (once) from config + the active omarchy theme.
/// Cached values feed both the CSS and the cairo-drawn layers (pill capsule,
/// shelf gradient) so colors and font live in one place.
#[derive(Clone, Debug)]
pub struct Palette {
    pub dark: bool,
    // hex strings, e.g. "#89b4fa"
    pub accent: String,
    pub bg: String,
    pub bg2: String,
    pub fg: String,
    pub icon_font: String,
    // rgb components of accent for glow math
    pub accent_rgb: (u8, u8, u8),
}

const DEFAULT_ACCENT: &str = "#7aa2f7";
const DEFAULT_ICON_FONT: &str = "JetBrainsMono Nerd Font";

fn sanitize_font_family(font: &str) -> Option<String> {
    let f = font.trim();
    if f.is_empty()
        || f.len() > 128
        || f.chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\\' | ';' | '{' | '}'))
    {
        return None;
    }
    Some(f.to_string())
}

fn hex_or_base(
    cfg_opt: &Option<String>,
    omarchy: Option<String>,
    base_dark: &str,
    base_light: &str,
    dark: bool,
) -> String {
    if let Some(v) = cfg_opt {
        let v = v.trim();
        if crate::util::is_strict_hex_rgb(v) {
            return v.to_string();
        }
    }
    if let Some(v) = omarchy {
        if crate::util::is_strict_hex_rgb(&v) {
            return v;
        }
    }
    if dark {
        base_dark.to_string()
    } else {
        base_light.to_string()
    }
}

/// Pure palette resolver using an already-loaded optional Omarchy palette and
/// optional icon font (avoids disk/env I/O in tests and deduplicated restyles).
pub(crate) fn resolve_with(
    cfg: &Config,
    dark: bool,
    om: Option<&crate::omarchy::OmarchyPalette>,
    omarchy_font: Option<String>,
) -> Palette {
    let a = &cfg.appearance;
    let theme_dark = match a.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => om.map(|p| p.mode != "light").unwrap_or(dark),
    };
    // An explicit light/dark choice must work even when the desktop currently
    // uses the opposite mode. Keep its accent, but use matching surface colors.
    let surface_palette = om.filter(|p| (p.mode != "light") == theme_dark);

    let accent = a
        .accent
        .as_deref()
        .map(str::trim)
        .filter(|s| crate::util::is_strict_hex_rgb(s))
        .map(str::to_string)
        .or_else(|| {
            om.map(|p| p.accent.as_str())
                .filter(|s| crate::util::is_strict_hex_rgb(s))
                .map(str::to_string)
        })
        .unwrap_or_else(|| DEFAULT_ACCENT.into());
    let bg = hex_or_base(
        &a.bg,
        surface_palette.map(|p| p.background.clone()),
        "#0a0a0f",
        "#f4f4f8",
        theme_dark,
    );
    let bg2 = surface_palette
        .map(|p| p.dark_background.as_str())
        .filter(|s| crate::util::is_strict_hex_rgb(s))
        .map(str::to_string)
        .unwrap_or_else(|| if theme_dark { "#131318" } else { "#ffffff" }.into());
    let fg = hex_or_base(
        &a.fg,
        surface_palette.map(|p| p.foreground.clone()),
        "#eef0f6",
        "#17171c",
        theme_dark,
    );
    let icon_font = a
        .icon_font
        .as_deref()
        .and_then(sanitize_font_family)
        .or_else(|| omarchy_font.as_deref().and_then(sanitize_font_family))
        .unwrap_or_else(|| DEFAULT_ICON_FONT.into());

    let accent_rgb = hex_triple(&accent).unwrap_or((0x7a, 0xa2, 0xf7));

    Palette {
        dark: theme_dark,
        accent,
        bg,
        bg2,
        fg,
        icon_font,
        accent_rgb,
    }
}

/// Resolve colors for the current config. `dark` respected, but the omarchy
/// theme's own `mode` wins when the config theme is "auto".
pub fn resolve(cfg: &Config, dark: bool) -> Palette {
    let om = if cfg.appearance.omarchy {
        crate::omarchy::palette()
    } else {
        None
    };
    let font = if cfg.appearance.icon_font.is_none() {
        crate::omarchy::icon_font()
    } else {
        None
    };
    resolve_with(cfg, dark, om.as_ref(), font)
}

/// Convenience for cairo callers that only need the accent.
#[allow(dead_code)]
pub fn accent_hex(cfg: &Config) -> String {
    let a = &cfg.appearance;
    if let Some(v) = a
        .accent
        .as_deref()
        .map(str::trim)
        .filter(|s| crate::util::is_strict_hex_rgb(s))
    {
        return v.to_string();
    }
    if a.omarchy {
        if let Some(p) = crate::omarchy::palette() {
            return p.accent;
        }
    }
    DEFAULT_ACCENT.into()
}

pub use crate::util::hex_triple;

pub(crate) fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let la = crate::util::relative_luminance(a);
    let lb = crate::util::relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn blend_rgb(fg: (u8, u8, u8), bg: (u8, u8, u8), alpha: f64) -> (u8, u8, u8) {
    let mix = |f: u8, b: u8| -> u8 {
        ((f as f64) * alpha + (b as f64) * (1.0 - alpha))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (mix(fg.0, bg.0), mix(fg.1, bg.1), mix(fg.2, bg.2))
}

/// Minimum alpha in `[floor, 1.0]` so `rgba(fg, alpha)` meets `target` contrast
/// against every surface in `surfaces`.
fn alpha_for_contrast(fg: (u8, u8, u8), surfaces: &[(u8, u8, u8)], floor: f64, target: f64) -> f64 {
    let mut step = (floor * 100.0).ceil() as u32;
    while step < 100 {
        let a = (step as f64) / 100.0;
        if surfaces
            .iter()
            .all(|&s| contrast_ratio(blend_rgb(fg, s, a), s) >= target)
        {
            return a;
        }
        step += 2;
    }
    1.0
}

pub(crate) fn on_accent_hex(accent: (u8, u8, u8)) -> &'static str {
    let white = contrast_ratio((0xff, 0xff, 0xff), accent);
    let dark = contrast_ratio((0x0d, 0x0e, 0x12), accent);
    if white >= dark {
        "#ffffff"
    } else {
        "#0d0e12"
    }
}

fn hex_rgb(s: &str) -> String {
    let (r, g, b) = hex_triple(s).unwrap_or((0x7a, 0xa2, 0xf7));
    format!("{r}, {g}, {b}")
}

/// Build the full application CSS from an already-resolved [`Palette`].
pub fn build_css_for(cfg: &Config, pal: &Palette) -> String {
    let a = &cfg.appearance;

    let alpha = a.opacity.clamp(0.3, 1.0);
    let bg_triple = hex_triple(&pal.bg).unwrap_or((0x0a, 0x0a, 0x0f));
    let bg2_triple = hex_triple(&pal.bg2).unwrap_or(bg_triple);
    let fg_triple = hex_triple(&pal.fg).unwrap_or((0xee, 0xf0, 0xf6));

    let bg_rgb = hex_rgb(&pal.bg);
    let bg = format!("rgba({bg_rgb}, {alpha})");
    let bg_solid = pal.bg.as_str();
    let bg2 = &pal.bg2;
    let fg = &pal.fg;
    let fg_rgb = hex_rgb(&pal.fg);
    let glass_triple = blend_rgb(fg_triple, bg_triple, 0.06);
    let card_hover_bg = blend_rgb(fg_triple, glass_triple, 0.09);
    let row_bg = blend_rgb(fg_triple, bg2_triple, 0.06);
    let badge_dis_bg = blend_rgb(fg_triple, row_bg, 0.09);
    let surfaces = [
        bg_triple,
        bg2_triple,
        glass_triple,
        card_hover_bg,
        row_bg,
        badge_dis_bg,
    ];
    let dim_alpha = alpha_for_contrast(fg_triple, &surfaces, 0.72, 4.5);
    let mute_alpha = alpha_for_contrast(fg_triple, &surfaces, 0.56, 4.5);
    let scroll_alpha = alpha_for_contrast(fg_triple, &surfaces, 0.36, 3.0);
    let fg_dim = format!("rgba({fg_rgb}, {dim_alpha:.2})");
    let fg_mute = format!("rgba({fg_rgb}, {mute_alpha:.2})");
    let glass = format!("rgba({fg_rgb}, 0.06)");
    let glass_2 = format!("rgba({fg_rgb}, 0.09)");
    let glass_3 = format!("rgba({fg_rgb}, 0.14)");
    let border = format!("rgba({fg_rgb}, 0.14)");
    let hover = format!("rgba({fg_rgb}, 0.08)");
    let shadow = "0 12px 40px rgba(0,0,0,0.45), 0 2px 8px rgba(0,0,0,0.25)".to_string();
    let accent = &pal.accent;
    let accent_rgb = hex_rgb(&pal.accent);
    let on_accent = on_accent_hex(pal.accent_rgb);
    let focus_color = if surfaces
        .iter()
        .all(|&s| contrast_ratio(pal.accent_rgb, s) >= 3.0)
    {
        pal.accent.as_str()
    } else {
        pal.fg.as_str()
    };
    // The collapsed pill capsule is always solid black (#000000); compute a
    // dedicated focus color that guarantees >= 3:1 contrast on black in light themes too.
    let pill_focus_color = if contrast_ratio(pal.accent_rgb, (0, 0, 0)) >= 3.0 {
        pal.accent.as_str()
    } else {
        "#ffffff"
    };
    let accent_text = if contrast_ratio(pal.accent_rgb, bg_triple) >= 4.5
        && contrast_ratio(pal.accent_rgb, bg2_triple) >= 4.5
    {
        pal.accent.as_str()
    } else {
        pal.fg.as_str()
    };
    let accent_tint_bg = blend_rgb(pal.accent_rgb, bg_triple, 0.16);
    let accent_tint_bg2 = blend_rgb(pal.accent_rgb, bg2_triple, 0.16);
    let accent_tint_glass = blend_rgb(pal.accent_rgb, glass_triple, 0.16);
    let accent_tint_row = blend_rgb(pal.accent_rgb, blend_rgb(fg_triple, bg2_triple, 0.06), 0.16);
    let accent_tint_text = if [
        accent_tint_bg,
        accent_tint_bg2,
        accent_tint_glass,
        accent_tint_row,
    ]
    .iter()
    .all(|&s| contrast_ratio(pal.accent_rgb, s) >= 4.5)
    {
        pal.accent.as_str()
    } else {
        pal.fg.as_str()
    };
    let tabbar_bg = if pal.dark {
        "rgba(0,0,0,0.5)".to_string()
    } else {
        format!("rgba({fg_rgb}, 0.08)")
    };
    let play_bg = if pal.dark {
        "rgba(255,255,255,0.92)"
    } else {
        pal.fg.as_str()
    };
    let play_fg = if pal.dark { "#111118" } else { pal.bg.as_str() };
    let icon_font = &pal.icon_font;
    let ease = "cubic-bezier(0.22, 1, 0.36, 1)";

    format!(
        r#"
/* This provider belongs to this process. Keep the reset less specific than
 * component classes so surfaces and focus indicators survive the reset. */
window.naarchy {{
  background-color: transparent;
  background-image: none;
  color: {fg};
  font-family: "Inter", "Adwaita Sans", sans-serif;
  font-size: 13px;
}}
box,
label,
button,
entry,
scrollbar,
revealer,
stack,
scrolledwindow,
viewport,
flowbox,
flowboxchild,
listbox,
listboxrow,
scale,
image,
picture {{
  background-color: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
}}

.na-pill {{
  background-color: transparent;
  color: #ffffff;
  padding: 0 10px;
}}
.na-bubble {{
  background-color: transparent;
  color: #ffffff;
  padding: 0 12px;
}}
.na-bubble-text {{
  color: #ffffff;
  font-size: 13px;
  font-weight: 700;
  letter-spacing: 0.15px;
  font-feature-settings: "tnum";
}}
.na-pill-count {{
  font-size: 13px;
  font-weight: 700;
  font-feature-settings: "tnum";
}}
.na-pill-live .na-bubble-text,
.na-pill-live .na-pill-count {{
  font-size: 20px;
}}
.na-pill-live .na-glyph {{
  font-size: 20px;
}}
.na-plugin-action {{
  padding: 0 6px;
  min-width: 0;
  min-height: 0;
  border-radius: 8px;
  transition: background-color 140ms {ease};
}}
.na-plugin-action:hover {{
  background-color: rgba(255,255,255,0.14);
}}
button.na-plugin-action:focus-visible {{
  outline: 2px solid {pill_focus_color};
  outline-offset: 2px;
  border-radius: 8px;
}}
.na-plugin-more {{
  padding: 2px 8px;
  min-width: 0;
  min-height: 28px;
  border-radius: 999px;
  background-color: rgba(255,255,255,0.14);
  color: #ffffff;
  transition: background-color 140ms {ease};
}}
.na-plugin-more:hover {{
  background-color: rgba(255,255,255,0.22);
}}
.na-plugin-more-text,
.na-pill-live .na-plugin-more-text {{
  color: #ffffff;
  font-size: 13px;
  font-weight: 700;
  font-feature-settings: "tnum";
}}
button.na-plugin-more:focus-visible {{
  outline: 2px solid {pill_focus_color};
  outline-offset: 2px;
  border-radius: 999px;
}}

.na-chip {{
  border-radius: 999px;
  padding: 4px 11px;
  background-color: rgba(255,255,255,0.10);
  color: #ffffff;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.3px;
}}
.na-chip.accent {{ background-color: {accent}; color: {on_accent}; font-weight: 700; }}

.na-dock {{
  padding: 6px 8px;
  border-radius: 999px;
  background-color: {bg2};
  border: 1px solid {border};
  box-shadow: 0 10px 28px rgba(0,0,0,0.38), inset 0 1px 0 rgba(255,255,255,0.08);
}}
.na-dock-btn {{
  min-width: 32px;
  min-height: 32px;
  padding: 0;
  border-radius: 999px;
  color: {fg};
  transition: background-color 160ms {ease};
}}
.na-dock-btn:hover {{
  background-color: {glass_2};
}}
.na-dock-btn:checked {{
  background-color: rgba({accent_rgb},0.20);
}}
.na-dock-btn:checked .na-dock-glyph {{ color: {focus_color}; }}
.na-dock-btn:checked .na-dock-label {{ color: {fg}; }}
.na-dock-glyph {{
  font-family: "{icon_font}";
  font-size: 16px;
  color: {fg_dim};
  transition: color 180ms {ease};
}}

.na-shelf-drop {{
  border: 1.5px dashed {accent};
  border-radius: 28px;
  background-color: rgba({accent_rgb},0.07);
}}
window.naarchy box.na-drop-veil {{
  background-color: rgba({accent_rgb}, 0.16);
  border: 2px dashed {accent};
  border-radius: 28px;
  box-shadow: none;
}}
.na-drop-veil-label {{
  font-size: 15px;
  font-weight: 700;
  letter-spacing: 0.4px;
  color: {accent_tint_text};
}}
.na-pile-shot {{
  border-radius: 8px;
  background-color: rgba(255,255,255,0.10);
  border: 1px solid rgba(255,255,255,0.22);
  box-shadow: 0 4px 10px rgba(0,0,0,0.45);
}}

.na-widget {{
  border-radius: 22px;
  padding: 18px;
  background-color: {glass};
  border: 1px solid {border};
  box-shadow: inset 0 1px 0 rgba(255,255,255,0.05);
}}
.na-widget-item {{
  border-radius: 18px;
  padding: 16px 10px 12px 10px;
  background-color: {glass};
  border: 1px solid {border};
  transition: background-color 160ms {ease}, border-color 160ms {ease}, transform 160ms {ease};
}}
.na-widget-item:hover {{
  background-color: {glass_2};
}}
.na-widget-item.na-on {{
  background-color: rgba({accent_rgb},0.16);
  border-color: rgba({accent_rgb},0.45);
}}
.na-widget-item.na-on .na-dim {{ color: {fg}; }}
.na-widget-glyph {{
  font-family: "{icon_font}";
  font-size: 26px;
  color: {fg};
}}
.na-clock-big {{
  font-size: 36px;
  font-weight: 700;
  letter-spacing: -1.6px;
  font-feature-settings: "tnum";
}}

.na-tabbar {{
  padding: 4px;
  border-radius: 999px;
  background-color: {tabbar_bg};
}}
.na-tab {{
  padding: 5px 14px;
  border-radius: 999px;
  font-weight: 600;
  font-size: 12px;
  color: {fg_dim};
  transition: background-color 160ms {ease}, color 160ms {ease};
}}
.na-tab:hover {{ background-color: {hover}; color: {fg}; }}
.na-tab.active {{ background-color: {accent}; color: {on_accent}; }}

.na-panel-pad {{ padding: 8px 6px 4px 6px; }}
.na-page-head {{ margin-bottom: 8px; }}
window.naarchy.na-preferences {{ background-color: {bg2}; }}
.na-preference-title {{ color: {fg}; font-size: 13px; font-weight: 600; }}
.na-preferences switch {{ background-color: {glass_3}; border-radius: 999px; }}
.na-preferences switch:checked {{ background-color: {accent}; }}
.na-preferences switch:disabled {{ opacity: 0.42; }}
.na-preferences switch slider {{ background-color: {fg}; border-radius: 999px; }}
.na-preferences switch:checked slider {{ background-color: {on_accent}; }}
.na-preferences dropdown button, .na-preferences spinbutton {{ background-color: {glass}; color: {fg}; border-radius: 10px; border: 1px solid {border}; padding: 4px 8px; }}
.na-plugin-row {{
  border-radius: 12px;
  padding: 10px 12px;
  background-color: {glass};
  border: 1px solid {border};
}}
.na-plugin-status {{
  border-radius: 999px;
  padding: 2px 8px;
  font-size: 11px;
  font-weight: 700;
  background-color: {glass_2};
  color: {fg};
}}
.na-plugin-status.na-plugin-running {{
  background-color: rgba({accent_rgb},0.16);
  color: {accent_tint_text};
}}
.na-plugin-status.na-plugin-invalid,
.na-plugin-status.na-plugin-blocked {{
  background-color: {glass_3};
  color: {fg};
  border: 1px solid {focus_color};
}}
.na-plugin-status.na-plugin-disabled,
.na-plugin-status.na-plugin-stopped {{
  background-color: {glass_2};
  color: {fg_dim};
}}
.na-plugin-sandbox {{
  border-radius: 999px;
  padding: 1px 8px;
  font-size: 11px;
  font-weight: 600;
  background-color: {glass_2};
  color: {fg_dim};
}}
.na-plugin-log {{
  font-size: 11px;
  color: {fg_dim};
}}
.na-widget.na-plugin-widget-card {{
  padding: 14px;
}}
.na-plugin-source {{
  font-size: 11px;
  font-weight: 600;
  color: {fg_dim};
}}
.na-plugin-kv-row {{
  border-radius: 10px;
  padding: 6px 8px;
}}
.na-plugin-kv-action {{
  min-width: 0;
  min-height: 28px;
  transition: background-color 140ms {ease};
}}
.na-plugin-kv-action:hover {{
  background-color: {glass_2};
}}
button.na-plugin-kv-action:focus-visible {{
  outline: 2px solid {focus_color};
  outline-offset: 2px;
}}
.na-plugin-kv-key {{
  font-size: 12px;
  font-weight: 600;
  color: {fg_dim};
}}
.na-plugin-kv-val {{
  font-size: 12px;
  font-weight: 700;
  color: {fg};
  font-feature-settings: "tnum";
}}
.na-plugin-kv-cue {{
  font-family: "{icon_font}";
  font-size: 12px;
  color: {fg_dim};
}}
.na-activity-row {{
  border-radius: 14px;
  padding: 10px 12px;
  background-color: {glass};
  border: 1px solid {border};
  transition: background-color 140ms {ease}, border-color 140ms {ease};
}}
.na-activity-row.na-activity-actionable:hover {{
  background-color: {glass_2};
  border-color: rgba({accent_rgb}, 0.35);
}}
button.na-activity-actionable:focus-visible {{
  outline: 2px solid {focus_color};
  outline-offset: 2px;
}}
.na-activity-title {{
  font-size: 13px;
  font-weight: 700;
  color: {fg};
}}
.na-activity-detail {{
  font-size: 12px;
  color: {fg_dim};
}}
.na-activity-elapsed {{
  font-size: 11px;
  font-weight: 600;
  color: {fg_dim};
  font-feature-settings: "tnum";
}}
.na-activity-urgent {{
  border-radius: 999px;
  padding: 1px 8px;
  font-size: 11px;
  font-weight: 700;
  background-color: rgba({accent_rgb},0.16);
  color: {accent_tint_text};
}}
.na-activity-action-cue {{
  border-radius: 999px;
  padding: 1px 8px;
  font-size: 11px;
  font-weight: 600;
  background-color: {glass_2};
  color: {fg};
}}
.na-activity-row.na-activity-actionable:hover .na-plugin-sandbox,
.na-activity-row.na-activity-actionable:hover .na-activity-urgent {{
  color: {fg};
}}
textview.na-entry text {{ color: {fg}; background-color: transparent; }}
.na-page-title {{ font-size: 22px; font-weight: 800; letter-spacing: -0.6px; color: {fg}; }}
.na-page-subtitle {{ font-size: 12px; color: {fg_dim}; }}
.na-widget-heading {{ font-size: 11px; font-weight: 700; letter-spacing: 0.5px; color: {fg_dim}; }}
.na-empty-state {{ padding: 24px 16px; border-radius: 22px; background-color: {glass}; border: 1px dashed {border}; }}
.na-empty-icon {{ font-family: "{icon_font}"; font-size: 30px; color: {focus_color}; margin-bottom: 6px; }}
.na-empty-title {{ font-size: 17px; font-weight: 700; color: {fg}; }}
.na-empty-detail {{ font-size: 12px; color: {fg_dim}; }}
.na-feedback {{ font-size: 11px; color: {accent_text}; }}
.na-dock-label {{ font-size: 11px; font-weight: 600; color: {fg_dim}; }}
.na-widget-description {{ font-size: 11px; color: {fg_dim}; }}
button:disabled {{ opacity: 0.42; }}
button:focus-visible, entry:focus-within, switch:focus-visible, spinbutton:focus-within, textview:focus-visible, row:focus-visible, flowboxchild:focus-visible, drawingarea:focus-visible, .na-notice:focus-visible {{
  outline: 2px solid {focus_color};
  outline-offset: 3px;
}}
.na-clip-row:focus-visible {{ background-color: {glass_2}; }}

.na-title {{
  font-size: 13px;
  font-weight: 600;
  letter-spacing: 0.4px;
  color: {fg_dim};
}}
.na-dim {{ color: {fg_dim}; font-size: 12px; }}
.na-mute {{ color: {fg_mute}; font-size: 11px; }}

.na-media-art {{
  border-radius: 16px;
  background-color: {glass_2};
  box-shadow: 0 8px 24px rgba(0,0,0,0.35);
}}
.na-media-art--small {{
  border-radius: 8px;
  background-color: {glass_2};
  box-shadow: none;
}}
.na-media-art--chip {{
  border-radius: 8px;
  background-color: {glass_2};
  box-shadow: none;
  min-width: 32px;
  min-height: 32px;
}}
.na-media-card {{
  border-radius: 12px;
  padding: 4px 0;
  background-color: transparent;
  border: none;
  box-shadow: none;
}}
.na-media-title {{
  font-size: 18px;
  font-weight: 700;
  letter-spacing: -0.4px;
}}
.na-media-title--compact {{
  font-size: 13px;
  font-weight: 700;
  letter-spacing: -0.2px;
  color: {fg};
}}
.na-media-artist {{ font-size: 13px; color: {fg_dim}; }}
.na-media-player {{
  font-size: 10px;
  font-weight: 600;
  letter-spacing: 0.5px;
  color: {fg_mute};
}}
.na-media-btn {{
  min-width: 32px;
  min-height: 32px;
  padding: 0;
  border-radius: 999px;
  background-color: {glass_2};
  color: {fg};
}}
.na-media-btn:hover {{ background-color: {glass_3}; }}
.na-media-play {{
  background-color: {play_bg};
  color: {play_fg};
}}
.na-btn {{
  color: {fg};
  border-radius: 999px;
  min-width: 36px;
  min-height: 36px;
  padding: 0 12px;
  font-size: 14px;
  transition: background-color 160ms {ease}, color 160ms {ease};
}}
.na-btn:hover {{ background-color: {glass_2}; }}
.na-media-launchers {{
  min-height: 56px;
}}
.na-btn.na-media-launch {{
  min-width: 56px;
  min-height: 56px;
  padding: 0;
  border-radius: 14px;
  background-color: transparent;
}}
.na-btn.na-media-launch:hover {{
  background-color: {glass_2};
}}
.na-btn.play {{
  background-color: {play_bg};
  color: {play_fg};
  min-width: 44px;
  min-height: 44px;
  font-weight: 700;
}}
.na-btn.play:hover {{ background-color: {accent}; color: {on_accent}; }}
.na-btn.ghost {{
  background-color: {glass};
  color: {fg};
}}
.na-btn.active, .na-btn.rep-track, .na-btn.rep-all {{
  color: {accent_tint_text};
  background-color: rgba({accent_rgb},0.16);
}}
.na-shelf-tile {{
  border-radius: 18px;
  padding: 10px 8px 8px 8px;
  background-color: {glass};
  border: 1px solid {border};
  transition: background-color 160ms {ease}, border-color 160ms {ease}, transform 160ms {ease};
}}
.na-shelf-tile:hover {{
  background-color: {glass_2};
  border-color: rgba({accent_rgb},0.45);
}}
.na-shelf-thumb {{
  border-radius: 12px;
  background-color: {glass_2};
}}
.na-shelf-name {{ font-size: 11px; font-weight: 600; }}
.na-drop-hint {{
  border-radius: 28px;
  border: 1.5px dashed {border};
  padding: 36px 20px;
}}

.na-clip-row {{
  border-radius: 14px;
  padding: 10px 12px;
  margin: 2px 0;
  background-color: {glass};
  border: 1px solid {border};
  transition: background-color 140ms {ease}, border-color 140ms {ease}, transform 140ms {ease};
}}
.na-clip-row:hover {{ background-color: {glass_2}; border-color: rgba({accent_rgb}, 0.22); }}
.na-clip-preview {{
  font-size: 13px;
  font-weight: 500;
  color: {fg};
}}
.na-pin {{ color: {focus_color}; font-weight: 800; }}
.na-kind {{
  font-family: "{icon_font}";
  font-size: 14px;
  color: {fg_dim};
  min-width: 18px;
}}
.na-clip-time {{
  font-size: 11px;
  font-weight: 600;
  color: {fg_dim};
  font-feature-settings: "tnum";
}}
.na-clip-list {{
  background-color: transparent;
}}

.na-cal-day {{
  min-width: 34px;
  min-height: 34px;
  border-radius: 50%;
  font-size: 12px;
  font-weight: 600;
  color: {fg};
  transition: background-color 140ms {ease}, color 140ms {ease};
}}
.na-cal-day:hover {{ background-color: {glass_2}; }}
.na-cal-day.other {{ color: {fg_mute}; }}
.na-cal-day.today {{
  background-color: {accent};
  color: {on_accent};
  font-weight: 800;
}}
.na-cal-wd {{
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.6px;
  color: {fg_mute};
}}
.na-cal-head {{
  font-weight: 800;
  font-size: 18px;
  letter-spacing: 1.4px;
  color: {accent_text};
}}
.na-cal-row {{
  border-radius: 12px;
  padding: 8px 10px;
  background-color: {glass};
  border-left: 3px solid {accent};
}}
.na-cal-time {{
  font-feature-settings: "tnum";
  font-weight: 700;
  font-size: 12px;
}}
.na-cal-next {{
  font-weight: 700;
  font-size: 15px;
}}
.na-tier1 {{ color: {accent_text}; }}

.na-entry {{
  border-radius: 12px;
  padding: 8px 12px;
  background-color: {glass};
  color: {fg};
  font-size: 13px;
  caret-color: {accent};
  transition: border-color 160ms {ease}, background-color 160ms {ease};
  border: 1px solid {border};
}}
.na-entry:focus {{
  border-color: rgba({accent_rgb},0.7);
  background-color: {glass_2};
}}

.na-preset {{
  border-radius: 999px;
  min-width: 0;
  min-height: 28px;
  padding: 0 8px;
  font-size: 12px;
  font-weight: 600;
  background-color: {glass};
  color: {fg};
  border: 1px solid transparent;
  transition: background-color 160ms {ease}, transform 160ms {ease}, border-color 160ms {ease};
}}
.na-preset:hover {{ background-color: {glass_3}; border-color: rgba({accent_rgb},0.35); }}

.na-timer-start {{
  border-radius: 999px;
  min-height: 32px;
  padding: 6px 14px;
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.2px;
  background-color: {accent};
  color: {on_accent};
}}
.na-timer-start:hover {{
  background-color: {fg};
  color: {bg_solid};
}}
.na-timer-hms {{
  font-size: 26px;
  font-weight: 700;
  letter-spacing: -1.2px;
  font-feature-settings: "tnum";
  color: {focus_color};
}}
.na-timer-hms.na-timer-done {{
  animation: na-bell-pulse 900ms {ease} infinite alternate;
}}
@keyframes na-bell-pulse {{
  0% {{ opacity: 0.92; }}
  100% {{ opacity: 1.0; }}
}}

.na-settings-btn {{
  opacity: 0.88;
}}
.na-settings-btn:hover {{
  opacity: 1.0;
  background-color: {glass_2};
}}

.na-hud {{
  background-color: rgba(8,8,12,0.82);
  border-radius: 999px;
  color: #ffffff;
  border: 1px solid rgba(255,255,255,0.10);
  box-shadow: 0 12px 36px rgba(0,0,0,0.45), inset 0 1px 0 rgba(255,255,255,0.08);
}}

.na-banner {{
  background-color: {bg};
  color: {fg};
  border-radius: 18px;
  padding: 12px 16px;
  border: 1px solid {border};
  box-shadow: {shadow};
}}
.na-banner.critical {{ border-color: #ff5566; }}
.na-banner-action {{
  border-radius: 999px;
  padding: 4px 12px;
  background-color: {glass_2};
  font-size: 11px;
  font-weight: 700;
  color: {fg};
  transition: background-color 140ms {ease};
}}
.na-banner-action:hover {{ background-color: {accent}; color: {on_accent}; }}

.na-notice {{
  background-color: rgba(8,8,12,0.88);
  color: #ffffff;
  border-radius: 16px;
  padding: 10px 14px;
  border: 1px solid rgba(255,255,255,0.08);
  transition: background-color 140ms {ease}, border-color 140ms {ease};
}}
.na-notice:hover {{
  background-color: rgba(28,28,36,0.94);
  border-color: {accent};
}}
.na-notice.critical {{ border-color: #ff5566; }}
.na-notice.peek {{ box-shadow: 0 12px 36px rgba(0,0,0,0.45); }}
.na-notice .na-title {{ color: #ffffff; }}
.na-notice .na-dim {{ color: rgba(255,255,255,0.66); }}
.na-notice-badge {{
  color: #ffffff;
  margin-left: 10px;
  opacity: 0.85;
}}

.na-scroll > scrollbar {{
  opacity: 0;
  transition: opacity 180ms {ease};
}}
.na-scroll:hover > scrollbar,
.na-scroll:focus-within > scrollbar {{ opacity: 1; }}
.na-scroll > scrollbar > range > trough {{
  background-color: transparent;
  min-width: 5px;
}}
.na-scroll > scrollbar > range > trough > slider {{
  border-radius: 4px;
  background-color: rgba({fg_rgb}, {scroll_alpha:.2});
  min-width: 5px;
  min-height: 24px;
}}

.na-glyph {{
  font-family: "{icon_font}";
  font-size: 16px;
}}
.na-glyph.lg {{ font-size: 22px; }}

.na-empty {{
  color: {fg_dim};
  font-size: 13px;
  font-weight: 500;
}}

popover.na-pop,
popover.na-pop > contents {{
  background-color: {bg2};
  color: {fg};
  border-radius: 14px;
  border: 1px solid {border};
  padding: 6px;
  box-shadow: {shadow};
}}
popover.na-pop button {{
  border-radius: 8px;
  padding: 6px 10px;
  color: {fg};
}}
popover.na-pop button:hover {{ background-color: {hover}; }}
"#,
        fg = fg,
        fg_dim = fg_dim,
        fg_mute = fg_mute,
        fg_rgb = fg_rgb,
        scroll_alpha = scroll_alpha,
        accent = accent,
        accent_rgb = accent_rgb,
        on_accent = on_accent,
        focus_color = focus_color,
        pill_focus_color = pill_focus_color,
        accent_text = accent_text,
        accent_tint_text = accent_tint_text,
        tabbar_bg = tabbar_bg,
        play_bg = play_bg,
        play_fg = play_fg,
        bg = bg,
        bg_solid = bg_solid,
        bg2 = bg2,
        border = border,
        hover = hover,
        glass = glass,
        glass_2 = glass_2,
        glass_3 = glass_3,
        shadow = shadow,
        icon_font = icon_font,
        ease = ease,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omarchy::OmarchyPalette;

    fn stock_light_palettes() -> Vec<(&'static str, OmarchyPalette)> {
        vec![
            (
                "catppuccin-latte",
                OmarchyPalette {
                    mode: "light".into(),
                    accent: "#1e66f5".into(),
                    background: "#eff1f5".into(),
                    dark_background: "#e3e4e8".into(),
                    foreground: "#4c4f69".into(),
                },
            ),
            (
                "flexoki-light",
                OmarchyPalette {
                    mode: "light".into(),
                    accent: "#205EA6".into(),
                    background: "#FFFCF0".into(),
                    dark_background: "#f2efe4".into(),
                    foreground: "#100F0F".into(),
                },
            ),
            (
                "lupine",
                OmarchyPalette {
                    mode: "light".into(),
                    accent: "#3264eb".into(),
                    background: "#fafafa".into(),
                    dark_background: "#ececec".into(),
                    foreground: "#212121".into(),
                },
            ),
            (
                "rose-pine",
                OmarchyPalette {
                    mode: "light".into(),
                    accent: "#56949f".into(),
                    background: "#faf4ed".into(),
                    dark_background: "#ede7e1".into(),
                    foreground: "#575279".into(),
                },
            ),
            (
                "white",
                OmarchyPalette {
                    mode: "light".into(),
                    accent: "#6e6e6e".into(),
                    background: "#ffffff".into(),
                    dark_background: "#f2f2f2".into(),
                    foreground: "#171717".into(),
                },
            ),
        ]
    }

    fn stock_dark_palettes() -> Vec<(&'static str, OmarchyPalette)> {
        vec![
            (
                "catppuccin",
                OmarchyPalette {
                    mode: "dark".into(),
                    accent: "#89b4fa".into(),
                    background: "#1e1e2e".into(),
                    dark_background: "#181825".into(),
                    foreground: "#cdd6f4".into(),
                },
            ),
            (
                "everforest",
                OmarchyPalette {
                    mode: "dark".into(),
                    accent: "#a7c080".into(),
                    background: "#2d353b".into(),
                    dark_background: "#232a2e".into(),
                    foreground: "#d3c6aa".into(),
                },
            ),
            (
                "miasma",
                OmarchyPalette {
                    mode: "dark".into(),
                    accent: "#78824b".into(),
                    background: "#222222".into(),
                    dark_background: "#1c1c1c".into(),
                    foreground: "#c2c2b0".into(),
                },
            ),
            (
                "tokyo-night",
                OmarchyPalette {
                    mode: "dark".into(),
                    accent: "#7aa2f7".into(),
                    background: "#1a1b26".into(),
                    dark_background: "#16161e".into(),
                    foreground: "#a9b1d6".into(),
                },
            ),
        ]
    }

    #[test]
    fn hex_triple_rejects_non_strict_strings() {
        assert_eq!(hex_triple("#89b4fa"), Some((0x89, 0xb4, 0xfa)));
        assert_eq!(hex_triple("#205EA6"), Some((0x20, 0x5e, 0xa6)));
        assert_eq!(hex_triple("##89b4fa"), None);
        assert_eq!(hex_triple("#+1+2+3"), None);
        assert_eq!(hex_triple("89b4fa"), None);
        assert_eq!(hex_triple("#89b4fa "), None);
    }

    #[test]
    fn stock_light_and_dark_themes_meet_wcag_aa_contrast_and_sanitize_css_inputs() {
        let mut cfg = Config::default();
        cfg.appearance.omarchy = true;
        cfg.appearance.theme = "auto".into();
        cfg.appearance.opacity = 0.5;

        for opacity in [0.5, 1.0] {
            cfg.appearance.opacity = opacity;
            for (expect_dark, palettes) in [
                (false, stock_light_palettes()),
                (true, stock_dark_palettes()),
            ] {
                for (name, om) in palettes {
                    let pal = resolve_with(&cfg, true, Some(&om), None);
                    assert_eq!(pal.dark, expect_dark, "{name}");
                    let on = hex_triple(on_accent_hex(pal.accent_rgb)).unwrap();
                    let ratio = contrast_ratio(on, pal.accent_rgb);
                    assert!(ratio >= 4.5, "{name}: on_accent contrast {ratio:.2} < 4.5");

                    let fg = hex_triple(&pal.fg).unwrap();
                    let bg = hex_triple(&pal.bg).unwrap();
                    let bg2 = hex_triple(&pal.bg2).unwrap();
                    let glass = blend_rgb(fg, bg, 0.06);
                    let card_hover_bg = blend_rgb(fg, glass, 0.09);
                    let row_bg = blend_rgb(fg, bg2, 0.06);
                    let badge_dis_bg = blend_rgb(fg, row_bg, 0.09);
                    let badge_inv_bg = blend_rgb(fg, row_bg, 0.14);
                    let surfaces = [bg, bg2, glass, card_hover_bg, row_bg, badge_dis_bg];
                    let dim_a = alpha_for_contrast(fg, &surfaces, 0.72, 4.5);
                    let mute_a = alpha_for_contrast(fg, &surfaces, 0.56, 4.5);
                    let scroll_a = alpha_for_contrast(fg, &surfaces, 0.36, 3.0);
                    let focus_rgb = if surfaces
                        .iter()
                        .all(|&s| contrast_ratio(pal.accent_rgb, s) >= 3.0)
                    {
                        pal.accent_rgb
                    } else {
                        fg
                    };
                    for surf in surfaces {
                        assert!(
                            contrast_ratio(blend_rgb(fg, surf, dim_a), surf) >= 4.5,
                            "{name}: fg_dim contrast < 4.5"
                        );
                        assert!(
                            contrast_ratio(blend_rgb(fg, surf, mute_a), surf) >= 4.5,
                            "{name}: fg_mute contrast < 4.5"
                        );
                        assert!(
                            contrast_ratio(blend_rgb(fg, surf, scroll_a), surf) >= 3.0,
                            "{name}: scrollbar slider contrast < 3.0"
                        );
                        assert!(
                            contrast_ratio(focus_rgb, surf) >= 3.0,
                            "{name}: focus ring contrast < 3.0 on stacked surface"
                        );
                    }

                    // Pill +N chip text (>= 4.5:1) & focus ring (>= 3.0:1) on solid black capsule.
                    let pill_more_bg = blend_rgb((0xff, 0xff, 0xff), (0, 0, 0), 0.14);
                    let pill_more_hover = blend_rgb((0xff, 0xff, 0xff), (0, 0, 0), 0.22);
                    assert!(
                        contrast_ratio((0xff, 0xff, 0xff), pill_more_bg) >= 4.5,
                        "{name}: pill +N chip contrast < 4.5"
                    );
                    assert!(
                        contrast_ratio((0xff, 0xff, 0xff), pill_more_hover) >= 4.5,
                        "{name}: pill +N hover contrast < 4.5"
                    );
                    let pill_focus = if contrast_ratio(pal.accent_rgb, (0, 0, 0)) >= 3.0 {
                        pal.accent_rgb
                    } else {
                        (0xff, 0xff, 0xff)
                    };
                    assert!(
                        contrast_ratio(pill_focus, (0, 0, 0)) >= 3.0,
                        "{name}: pill focus ring contrast < 3.0 on black"
                    );

                    // Checked dock button label uses full `fg` over rgba(accent, 0.20) on bg2 (>= 4.5:1, incl. catppuccin-latte).
                    let checked_dock_bg = blend_rgb(pal.accent_rgb, bg2, 0.20);
                    assert!(
                        contrast_ratio(fg, checked_dock_bg) >= 4.5,
                        "{name}: checked dock label contrast < 4.5"
                    );

                    // Plugin status badges, Home widget KV rows, and Activity drawer urgent/action cues all meet >= 4.5:1 WCAG AA.
                    let running_bg = blend_rgb(pal.accent_rgb, row_bg, 0.16);
                    let urgent_bg = blend_rgb(pal.accent_rgb, glass, 0.16);
                    let running_fg = if [
                        blend_rgb(pal.accent_rgb, bg, 0.16),
                        blend_rgb(pal.accent_rgb, bg2, 0.16),
                        urgent_bg,
                        running_bg,
                    ]
                    .iter()
                    .all(|&s| contrast_ratio(pal.accent_rgb, s) >= 4.5)
                    {
                        pal.accent_rgb
                    } else {
                        fg
                    };
                    assert!(
                        contrast_ratio(running_fg, running_bg) >= 4.5,
                        "{name}: running badge contrast < 4.5"
                    );
                    assert!(
                        contrast_ratio(running_fg, urgent_bg) >= 4.5,
                        "{name}: activity urgent badge contrast < 4.5"
                    );
                    assert!(
                        contrast_ratio(fg, card_hover_bg) >= 4.5,
                        "{name}: Home widget / activity action cue text contrast < 4.5"
                    );
                    // Hovered actionable activity rows brighten to glass_2; nested badges switch to `fg`.
                    let hovered_row_bg = blend_rgb(fg, bg, 0.09);
                    let hovered_sandbox_bg = blend_rgb(fg, hovered_row_bg, 0.09);
                    let hovered_urgent_bg = blend_rgb(pal.accent_rgb, hovered_row_bg, 0.16);
                    assert!(
                        contrast_ratio(fg, hovered_sandbox_bg) >= 4.5,
                        "{name}: hovered activity sandbox badge contrast < 4.5"
                    );
                    assert!(
                        contrast_ratio(fg, hovered_urgent_bg) >= 4.5,
                        "{name}: hovered activity urgent badge contrast < 4.5"
                    );
                    assert!(
                        contrast_ratio(blend_rgb(fg, badge_dis_bg, dim_a), badge_dis_bg) >= 4.5,
                        "{name}: disabled/stopped/sandbox badge contrast < 4.5"
                    );
                    assert!(
                        contrast_ratio(fg, badge_inv_bg) >= 4.5,
                        "{name}: invalid/blocked badge text contrast < 4.5"
                    );

                    let css = build_css_for(&cfg, &pal);
                    assert!(css.contains(".na-preferences switch:checked slider"));
                    assert!(css.contains(".na-preferences switch:disabled { opacity: 0.42; }"));
                    assert!(css.contains(".na-plugin-action"));
                    assert!(css.contains("button.na-plugin-action:focus-visible"));
                    assert!(css.contains(".na-plugin-more"));
                    assert!(css.contains("button.na-plugin-more:focus-visible"));
                    assert!(css.contains(".na-dock-btn:checked .na-dock-label"));
                    assert!(css.contains(".na-plugin-widget-card"));
                    assert!(css.contains(".na-plugin-kv-key"));
                    assert!(css.contains(".na-plugin-kv-val"));
                    assert!(css.contains("button.na-plugin-kv-action:focus-visible"));
                    assert!(css.contains(".na-activity-row"));
                    assert!(css.contains(".na-activity-urgent"));
                    assert!(css.contains(".na-activity-action-cue"));
                    assert!(css.contains(
                        ".na-activity-row.na-activity-actionable:hover .na-plugin-sandbox,\n.na-activity-row.na-activity-actionable:hover .na-activity-urgent"
                    ));
                    assert!(css.contains("button.na-activity-actionable:focus-visible"));
                    assert!(css.contains(".na-plugin-row"));
                    assert!(css.contains(".na-plugin-status.na-plugin-running"));
                    assert!(css.contains(".na-plugin-status.na-plugin-blocked"));
                    assert!(css.contains(".na-plugin-sandbox"));
                    assert!(css.contains(".na-scroll:focus-within > scrollbar"));
                    assert!(!css.contains("background-color: #ffffff;\n}"));
                    // Hover on timer-start uses opaque pal.bg even at 50% opacity.
                    assert!(
                        css.contains(&format!(
                            ".na-timer-start:hover {{\n  background-color: {};\n  color: {};\n}}",
                            pal.fg, pal.bg
                        )),
                        "{name}: timer-start hover must use opaque bg"
                    );
                    if name == "rose-pine" {
                        assert!(css.contains(&format!(
                            ".na-feedback {{ font-size: 11px; color: {}; }}",
                            pal.fg
                        )));
                        assert!(css.contains(&format!(".na-tier1 {{ color: {}; }}", pal.fg)));
                        assert!(css.contains(&format!(
                            ".na-btn.active, .na-btn.rep-track, .na-btn.rep-all {{\n  color: {};",
                            pal.fg
                        )));
                        assert!(css.contains(&format!(
                            ".na-pin {{ color: {}; font-weight: 800; }}",
                            pal.fg
                        )));
                        assert!(css.contains(&format!(
                            ".na-activity-urgent {{\n  border-radius: 999px;\n  padding: 1px 8px;\n  font-size: 11px;\n  font-weight: 700;\n  background-color: rgba({},0.16);\n  color: {};",
                            hex_rgb(&pal.accent),
                            pal.fg
                        )));
                    }
                    if name == "miasma" {
                        // miasma accent drops below 3.0 on card_hover_bg so focus_color falls back to pal.fg.
                        assert!(css.contains(&format!(
                            "button.na-plugin-kv-action:focus-visible {{\n  outline: 2px solid {};",
                            pal.fg
                        )));
                    }
                }
            }
        }

        // CSS injection in config or malformed OmarchyPalette hex is rejected cleanly.
        let mut bad_cfg = Config::default();
        bad_cfg.appearance.omarchy = false;
        bad_cfg.appearance.accent = Some("#112233; } @import url(x);".into());
        bad_cfg.appearance.icon_font = Some("Bad\"; } body { color: red".into());
        let pal = resolve_with(&bad_cfg, true, None, Some("Also;Bad".into()));
        assert_eq!(pal.accent, DEFAULT_ACCENT);
        assert_eq!(pal.icon_font, DEFAULT_ICON_FONT);

        let bad_om = OmarchyPalette {
            mode: "dark".into(),
            accent: "not-hex".into(),
            background: "##000000".into(),
            dark_background: "bad".into(),
            foreground: "red".into(),
        };
        let mut om_cfg = Config::default();
        om_cfg.appearance.omarchy = true;
        let fallback_pal = resolve_with(&om_cfg, true, Some(&bad_om), None);
        assert_eq!(fallback_pal.accent, DEFAULT_ACCENT);
        assert_eq!(fallback_pal.bg, "#0a0a0f");
        assert_eq!(fallback_pal.fg, "#eef0f6");

        // Dark accent with explicit light override falls back to fg for focus ring >= 3:1.
        let dark_om = OmarchyPalette {
            mode: "dark".into(),
            accent: "#82FB9C".into(),
            background: "#0B0C16".into(),
            dark_background: "#080910".into(),
            foreground: "#ddf7ff".into(),
        };
        let mut light_override = Config::default();
        light_override.appearance.theme = "light".into();
        let pal = resolve_with(&light_override, true, Some(&dark_om), None);
        assert!(!pal.dark);
        let css = build_css_for(&light_override, &pal);
        assert!(css.contains(&format!("outline: 2px solid {};", pal.fg)));
    }
}
