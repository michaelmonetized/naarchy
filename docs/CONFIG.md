# Config

Path: `$XDG_CONFIG_HOME/naarchy/config.toml` (normally `~/.config/naarchy/config.toml`).
The settings button opens native Preferences. Its advanced configuration action
opens this file in your desktop editor. Preferences updates only the settings you
changed, preserving other settings. Saving through Preferences removes TOML
comments; use the editor when you want to preserve comments.

Naarchy writes defaults on first run. Valid appearance changes, `features.shelf`,
`features.timer`, `features.plugins`, and `plugins.require_sandbox` apply while
it is running, including resizing the surfaces and starting, stopping, or
enforcing sandboxing on plugin packages. Invalid edits
leave the last working configuration active. Restart after changing service
feature flags (`media`, `clipboard`, `calendar`, `notifications`) or calendar
feeds: `systemctl --user restart naarchy.service`.

Existing configuration files are never rewritten during startup. Add a calendar
section manually or use Preferences to connect a feed.

## Schema (defaults)

```toml
[appearance]
theme = "auto"            # auto | dark | light
omarchy = true            # follow the active omarchy colors.toml
# accent = "#89b4fa"      # override
# bg = "#1e1e20"
# fg = "#cdd6f4"
# icon_font = "JetBrainsMono Nerd Font"
notch_mode = false
# pill_width_notch = 190
# pill_width_island = 370
# margin_top = 0
panel_width = 680
panel_height = 460
opacity = 0.98
reduce_motion = false    # skip spring animations
halloween = true        # occasional island costumes on local October 31

[behavior]
hover_open = true
hover_ms = 180
hover_band_px = 8
collapse_on_leave_ms = 180
hide_fullscreen = true
monitors = "all"          # "all" | "primary" | ["DP-1", "HDMI-A-1"]
                          # primary = GDK monitor index 0

[features]
media = true              # media discovery, controls, and live activity
shelf = true              # Inbox page and file drops
clipboard = true          # clipboard capture and history page
calendar = true           # Calendar page and feed refresh
timer = true              # timer controls and live activity
notifications = false     # own org.freedesktop.Notifications (leave false for mako)
plugins = true            # start installed plugin packages (docs/PLUGINS.md)

[plugins]
require_sandbox = false   # true: refuse plugins without sandbox = "strict" (requires bubblewrap)

[clipboard]
max_entries = 80
max_image_bytes = 8388608

[hud]
timeout_ms = 1400

[notifications]
peek = true               # one brief card per new notification; false = bell + count only

[clock]
format = "%H:%M"
show_in_pill = false      # the bar already has a clock

[calendar]
feeds = []                # public iCloud / Google ICS feed URLs (one per line)
# feeds = ["https://calendar.google.com/calendar/ical/xxxxxxxx%40gmail.com/public/basic.ics"]
# feeds = ["webcal://p123-caldav.icloud.com/published/2/xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx.ics"]
#   Google: Calendar → Settings → Integrate calendar → Public URL / Secret address in iCal format
#   iCloud: Calendar → Share Calendar → Public Calendar → Copy Link (webcal:// → https://)
#   After editing feeds: systemctl --user restart naarchy
refresh_min = 5           # minutes between fetches
travel_times = false      # opt in to IP location, address geocoding, and route services
```

Colors use six-digit hexadecimal values such as `#89b4fa`; `rgba()` values are
not supported. The legacy `appearance.pill_bg` and `appearance.radius` keys are
still accepted for compatibility, but the current capsule renderer does not use
them. Its shape follows the island geometry and active theme.

## Features and Home widgets

The feature flags control the relevant service or page. `features.shelf`,
`features.timer`, `features.plugins`, and `plugins.require_sandbox` apply
immediately after saving; restart
after changing `media`, `clipboard`, `calendar`, or `notifications`. Disabling
Clipboard also stops capture; hiding its page is not a substitute for clearing
history already stored on disk.

Use Widgets to add or remove Timer, Media, and Clock from Home. A deliberately
empty Home stays empty after a restart. These layout choices live in
`widgets.json`; the feature flags remain in `config.toml`. Installed `api = 2`
`slot = "home-widget"` plugins render native key/value cards on Home while
`features.plugins = true` and omit the section cleanly when none are active.

## Clipboard retention

`max_entries` caps unpinned entries, and at most 24 unpinned images are kept.
Pinned items remain until you remove or unpin them. `max_entries = 0` stops new
history entries. `max_image_bytes` rejects images larger than its limit.
Clipboard reads are capped at 8 MiB; this setting can impose a smaller image
limit but cannot increase the read cap.
Removing history deletes owned image data after the updated index is saved;
shared references are retained until the final item is removed.

History and images are local, owner-readable files, not encrypted storage.
Clearing unpinned history preserves your pins. To remove all history, unpin those
items and clear again, or remove each pinned entry.

## Calendar privacy

Feed URLs may contain private access tokens. Keep this file private and avoid
including the URLs in logs or screenshots. (`naarchy doctor` checks config syntax
without printing file contents or feed URLs.) With `travel_times = false`, Naarchy
does not request automatic geolocation or send calendar addresses to routing
services. Enabling it uses IPinfo (or ipapi.co) for an approximate starting location, Nominatim
for event addresses, and OSRM for estimated driving time. Estimates are approximate.

## Notifications

With `features.notifications = true`, Naarchy owns `org.freedesktop.Notifications`
and notifications live on the island instead of piling up as cards:

- The island shows a bell and the number of waiting notifications. Expanding the
  island (click it) shows the list at the top of Home, newest first.
- Each new notification gets one brief peek card under the notch (a newer one
  replaces it; there is never a stack). It collapses into the bell after the
  sender's timeout (clamped to 1.5–30 s; 6 s by default). Critical notifications
  without a timeout stay until you act. `[notifications] peek = false` turns peek
  cards off: bell and count only.
- **Left click** anywhere on a notification runs its default action (the
  freedesktop `default` action, else its first action; or when Omarchy's
  `omarchy-exec` hint is present, runs that hint's command via `sh -c`, matching
  Omarchy's own notification behavior), focuses the sending app's window (Omarchy's
  `omarchy-hyprland-focus-app` when installed, else Hyprland IPC by window class
  from the `desktop-entry` hint or app name), and dismisses it. When there is no
  action and no window, the app's desktop entry is launched with `gtk-launch`.
- **Right click** (or middle click) dismisses. Escape dismisses the peek card.
  There is no close button; "Clear all" on the list dismisses everything.
- **Do not disturb**: while Omarchy 3.x's shell DND is on
  (`$XDG_STATE_HOME/omarchy/notifications/quiet.json`, defaulting to
  `~/.local/state/omarchy/notifications/quiet.json`, `"dnd": true`, with
  automatic fallback to legacy `$XDG_STATE_HOME/omarchy/notifications.json` when
  the `notifications/` directory is absent; toggled by
  `omarchy-toggle-notification-silencing`) or any client holds a freedesktop
  notification inhibition (`Inhibit`/`UnInhibit`, `Inhibited` property; released
  automatically when the holder leaves the bus), nothing pops: notifications are
  only counted and the bell shows as muted. Like Omarchy, `omarchy-action`
  notifications and critical `notify-send` ones still pop.
- A notification stays in the list until you act on it, dismiss it, or the sender
  closes it; the list keeps the newest 50 (older ones close as expired).
  `transient` notifications and Naarchy's own banners only peek.

```toml
[notifications]
peek = true   # false: bell + count only, no peek card
```

Keyboard: `naarchy notifications dismiss` (the peeking card, else the newest),
`clear` (all), `invoke` (left-click the newest), and `dnd [toggle|on|off]`.
`dnd` writes `$XDG_STATE_HOME/omarchy/notifications/quiet.json` (preserving
sibling Omarchy 3.x fields such as `snoozes`, `silencedSince`, and
`codesBypassQuiet`), or legacy `notifications.json` when `notifications/` does
not exist and `notifications.json` is already present, so the setting is shared
and survives restarts. `naarchy install-binds` (or `--lua` on Hyprland 0.57+)
prints Omarchy's comma bindings for them.

Only one program can own `org.freedesktop.Notifications`. If another daemon
holds it when Naarchy starts, Naarchy waits in the bus queue and takes over
when that daemon exits. On Omarchy, turn the shell's notification service off
so it never claims the name: add `"disabledPlugins": ["omarchy.notifications"]`
to `~/.config/omarchy/shell.json`, restart the shell (`omarchy-restart-shell`),
and point the comma bindings at the commands above (the shell's DND indicator
and `omarchy-shell notifications …` go away with its service).

Leave `features.notifications = false` to keep your existing desktop notification
service (mako, dunst, Omarchy's shell). `naarchy notify` can still show a local
peek with that setting off.

## Files naarchy owns

```
~/.config/naarchy/config.toml
~/.config/naarchy/widgets.json          # Home widget set
~/.config/naarchy/plugins/<name>/       # installed plugin packages
~/.local/share/naarchy/shelf.json
~/.local/share/naarchy/clipboard.json
~/.local/share/naarchy/first-run.json   # once-only local-calendar welcome decision
~/.local/share/naarchy/blobs/
~/.local/share/naarchy/plugins/<name>/  # each plugin's private data
~/.cache/naarchy/art/
~/.cache/naarchy/calendar/
~/.cache/naarchy/alarm-v2.wav
~/.cache/naarchy/geocode.json
~/.cache/naarchy/route.json
$XDG_RUNTIME_DIR/naarchy.sock
```

`widgets.json` stores layout preferences, while shelf and clipboard files store
content. The XDG config, data, and cache environment variables override these
locations. Malformed state files are backed up beside the original as
`*.json.recovery-*` before starting an empty store; keep those backups if you
need to recover content.

The image cache uses `blobs/`; shelf entries referencing your original files do
not own those files. Removing a shelf entry never removes the original.

A legacy `accent = "#7aa2f7"` with `omarchy = true` is treated as unset so the
current Omarchy accent can take effect.

## Seasonal details

On a fresh daemon's first start on **local October 10**, binary confetti spreads
across the selected displays, settles into lowercase terminal lettering reading
`thanks for installing naarchy happy 10/10`, then fades. It lasts about six
seconds. Dismiss ends it immediately. It accepts no keyboard focus and the
drawing is click-through; only Dismiss accepts pointer input. Reduce motion
(or disabling GTK animations) shows a static message for four seconds.

The first-start decision is saved before showing the welcome, including starts
on other dates. Relaunch, dismissal, and an interrupted animation do not replay
it, even on a later October 10. Older installations with existing Naarchy
configuration (including saved `widgets.json`) or data are treated as already
run. CLI queries do not count.
If this private marker cannot be saved, Naarchy skips the welcome. Removing
only the marker does not reset an existing installation.

On **local October 31**, Halloween costumes occasionally add small fangs,
cartoon drips, or an upside-down bat gripping the island with its feet. All
three are solid black silhouettes. Each visit lasts 20–35
seconds, followed by a random 2–4 minute quiet stretch. Consecutive visits use
different motifs. A short entrance settles to static artwork; reduced motion
shows the artwork immediately. The decoration has no keyboard or pointer input,
disappears while its island is hidden, and stops on date change or shutdown.
Disable **Halloween costumes** in Preferences or set `appearance.halloween =
false`; this takes effect without restarting. These costumes are independent
of the first-run welcome and never show a full-screen celebration.
