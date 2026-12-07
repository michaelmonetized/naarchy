-- Naarchy - Hyprland 0.57+ Lua bindings & blur rule
-- Copy the lines you want into ~/.config/hypr/hyprland.lua
-- (or ~/.config/hypr/bindings.lua and looknfeel.lua on Omarchy 3.x).
-- For Hyprland < 0.57 (.conf / hyprlang), use contrib/hyprland.conf or `naarchy install-binds`.

-- Import the compositor environment so the systemd user manager sees
-- Wayland and Hyprland IPC (hover-to-open and fullscreen hiding).
-- Omarchy 3.x autostart.lua already runs dbus-update-activation-environment --systemd --all.
hl.on("hyprland.start", function()
    hl.exec_cmd("dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE")
end)

-- Note for Omarchy 3.x users: SUPER + SHIFT + N, SUPER + V, SUPER + comma
-- variants, and media keys have built-in Omarchy defaults; pick free keys or
-- override them with o.rebind(...) in ~/.config/hypr/bindings.lua.

-- Toggle the notch panel
hl.bind("SUPER + N", hl.dsp.exec_cmd("naarchy toggle"))

-- Inbox-focused open
hl.bind("SUPER + SHIFT + N", hl.dsp.exec_cmd("naarchy tab inbox"))

-- Clipboard history
hl.bind("SUPER + V", hl.dsp.exec_cmd("naarchy tab clipboard"))

-- Timer presets
hl.bind("SUPER + ALT + T", hl.dsp.exec_cmd("naarchy timer 25m"))

-- Notifications (when features.notifications = true)
hl.bind("SUPER + comma", hl.dsp.exec_cmd("naarchy notifications dismiss"))
hl.bind("SUPER + SHIFT + comma", hl.dsp.exec_cmd("naarchy notifications clear"))
hl.bind("SUPER + CTRL + comma", hl.dsp.exec_cmd("naarchy notifications dnd toggle"))
hl.bind("SUPER + ALT + comma", hl.dsp.exec_cmd("naarchy notifications invoke"))

-- HUDs that replace system overlays (chain your real volume/brightness tools).
-- `auto` detects the current value via pamixer, wpctl, or brightnessctl/sysfs.
hl.bind("XF86AudioRaiseVolume", hl.dsp.exec_cmd("pamixer -ui 5 && naarchy hud volume auto"), { repeating = true })
hl.bind("XF86AudioLowerVolume", hl.dsp.exec_cmd("pamixer -ud 5 && naarchy hud volume auto"), { repeating = true })
hl.bind("XF86AudioMute", hl.dsp.exec_cmd("pamixer -t && naarchy hud volume auto"))
hl.bind("XF86MonBrightnessUp", hl.dsp.exec_cmd("brightnessctl set +5% && naarchy hud brightness auto"), { repeating = true })
hl.bind("XF86MonBrightnessDown", hl.dsp.exec_cmd("brightnessctl set 5%- && naarchy hud brightness auto"), { repeating = true })

-- Liquid glass - blur the shelf so the capsule reads as glass.
hl.layer_rule({
    name = "naarchy-blur",
    match = { namespace = "^naarchy$" },
    blur = true,
    ignore_alpha = 0.2,
})

-- Autostart: pick either systemd or the desktop file. Do not also launch naarchy in hyprland.start.
-- Prebuilt / install.sh: systemctl --user enable --now naarchy.service
-- cargo install: copy contrib/naarchy.service to ~/.config/systemd/user/
--                and set ExecStart=%h/.cargo/bin/naarchy run
