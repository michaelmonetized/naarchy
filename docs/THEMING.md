# Theming

Naarchy follows the desktop. Use native Preferences for the color scheme,
opacity, and reduced motion, or edit the appearance section for finer control.

## Omarchy 3.x follow (default)

`appearance.omarchy = true` resolves `colors.toml` (`accent`, `background`,
`dark_background`, `foreground`, `mode`) in this order:

1. Materialized active theme (Omarchy 3.x):
   `$XDG_STATE_HOME/omarchy/current/theme/colors.toml` (defaults to
   `~/.local/state/omarchy/current/theme/colors.toml`) — works out of the box
   for stock, custom, and overlaid Omarchy 3.x themes even when
   `~/.config/omarchy/themes/` is empty.
2. Fallback by slug from `$XDG_STATE_HOME/omarchy/current/theme.name` (when the
   materialized file is absent or unreadable):
   - `$XDG_CONFIG_HOME/omarchy/themes/<slug>/colors.toml` (defaults to
     `~/.config/omarchy/themes/<slug>/colors.toml`, user themes and overlays)
   - `$OMARCHY_PATH/themes/<slug>/colors.toml` (when `OMARCHY_PATH` is set)
   - `$XDG_DATA_HOME/omarchy/themes/<slug>/colors.toml` (defaults to
     `~/.local/share/omarchy/themes/<slug>/colors.toml`)
   - `/usr/share/omarchy/themes/<slug>/colors.toml` (stock Omarchy 3.x themes)

Icon font: `appearance.icon_font`, else terminal config under `$XDG_CONFIG_HOME`
(`foot` / `ghostty` / `kitty` / `alacritty`), else `JetBrainsMono Nerd Font`.

`theme = "auto"` uses the Omarchy `mode` when a palette is found (falling back
to sibling `light.mode` or background luminance if omitted). Accent button text,
checked switches, focus outlines, scrollbars, and muted labels automatically
adjust for WCAG 2.1 AA contrast across both dark and light Omarchy themes. The
xdg-desktop-portal `color-scheme` flag is the **fallback** when Omarchy colors
cannot be read or `omarchy = false`.

Omarchy colors apply on startup, configuration reload, and dark/light portal
scheme switches (switching between two dark Omarchy themes applies on next
config reload or restart).

Portal map: 1 = prefer dark, 2 = prefer light, 0 = no preference → dark.

## Overrides

```toml
[appearance]
omarchy = false
theme = "dark"
accent = "#89b4fa"
bg = "#1e1e20"
fg = "#cdd6f4"
icon_font = "JetBrainsMono Nerd Font"
opacity = 0.98
reduce_motion = false
```

Colors must use `#RRGGBB` notation. `rgba()` values are not supported.
Legacy `pill_bg` and `radius` settings are accepted in old configuration files,
but the capsule renderer uses its theme palette and built-in shape instead.

A leftover `accent = "#7aa2f7"` with `omarchy = true` is treated as unset so
the theme accent wins.

There is no user CSS file. CSS is generated into a `CssProvider` scoped to
`window.naarchy`.

## Glass

Hyprland does the blur. Naarchy paints a translucent capsule with a hairline
and a bottom fade. Run `naarchy install-binds --lua` (Hyprland 0.57+ / Omarchy 3.x)
or `naarchy install-binds --conf` (Hyprland `< 0.57`) to print the full template.

Hyprland 0.57+ (Lua config / Omarchy 3.x):

```lua
hl.layer_rule({
    name = "naarchy-blur",
    match = { namespace = "^naarchy$" },
    blur = true,
    ignore_alpha = 0.2,
})
```

Hyprland 0.53–0.56 (`.conf`):

```ini
layerrule = blur on, ignore_alpha 0.2, match:namespace naarchy
```

Hyprland `< 0.53` (`.conf`):

```ini
layerrule = blur, naarchy
layerrule = ignorealpha 0.2, naarchy
```

The layer namespace is `naarchy`. That string is the layer rule target.

## Notch vs island

Island is the default. Physical notch:

```toml
[appearance]
notch_mode = true
pill_width_notch = 190
margin_top = 0
```
