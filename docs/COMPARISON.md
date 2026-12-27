# Product scope

Naarchy is a Linux companion for Omarchy and Hyprland. Its focus is quick access
to the files, copied content, media, timers, and calendar events in your day.
macOS applications such as Droppy are useful design references; this document
describes Naarchy's implemented behavior without claiming feature parity or
maintaining an unverifiable competitor pricing matrix.

| Area | Available | Boundaries |
|---|---|---|
| Island | Click or hover to open; notch and island sizing; monitor selection and hotplug | Hover and fullscreen detection depend on Hyprland; other desktops need layer-shell support |
| Inbox | Persistent file, text, and image shelf; pin, open, reveal, copy paths, remove and clear; file drag out | No watched folders, batch conversion, OCR, or floating drag basket |
| Clipboard | Local text/image history; search, pin, recopy, and clear; bounded unpinned history | No encrypted vault, device sync, or guaranteed detection of sensitive clipboard content |
| Media | MPRIS player discovery, artwork, and transport; launchers when idle | No lyrics, media queue editor, or audio visualizer |
| Timer | Countdown, pause/resume, live activity, visual bell, sound | No scheduled reminders, persistent countdown after process exit, or automatic Pomodoro cycles |
| Calendar | Month and ICS agenda; meeting links; directions; optional travel estimates | Read-only feed integration; no event editing or account OAuth; bounded recurring-event expansion; complex provider-specific exceptions may need verification |
| Notifications | Optional `org.freedesktop.Notifications` daemon with island bell counter, single peek card, click-to-focus, and Omarchy DND sync | Off by default (`features.notifications = false`) to coexist with mako/dunst/Omarchy shell; no grouped history archive beyond 50 active notices |
| Plugins | Any-language stdio plugin packages (`api = 1` & `api = 2`) for the island `live-activity` slot, `+N` multi-activity drawer view (`Plugins` tab), and native GTK4 `slot = "home-widget"` Home cards, with click actions (`url` & `invoke`), opt-in fail-closed `bubblewrap` sandboxing (`sandbox = "strict"`, `permissions = ["network"]`, `plugins.require_sandbox`), commit-pinned `https://` Git-URL installs (`--rev` + optional `--sha256` with pre-checksum RCE hardening), native per-plugin Preferences status/toggle/reload UI, dynamic hot reload (`naarchy plugin`), live `features.plugins` toggle, and bundled `t3-live` (`api = 2`) example | No Landlock tier, D-Bus transport, or hosted marketplace yet (see [Plugin system design](PLUGIN-SYSTEM-DESIGN.md)) |
| Desktop | CLI HUDs, keyboard bindings, Omarchy theme follow, native Preferences, `naarchy doctor` diagnostics | No macOS build, AirDrop, camera mirror, or embedded terminal |

Release builds, tests, and packaging run locally (see [Local desktop releases](RELEASE.md) and [Validation](VALIDATION.md)). Verify the binaries and checksums on the desktop, compositor version, and display scale you intend to use; screenshots and a source build alone do not establish parity with another product.
