# CLI

Every feature is a verb. The running daemon owns GTK. A second process
forwards JSON over `$XDG_RUNTIME_DIR/naarchy.sock` and waits for a bounded
acknowledgment that the command was accepted into the queue. This acknowledgment
does not report completion of the requested file or UI operation.

Exit codes: **0** success (including `naarchy run` when a daemon is already
live), **1** daemon missing / bind failure / missing `WAYLAND_DISPLAY`,
**2** usage error (unknown tab, missing args).

## Verbs

```
naarchy --version               print installed version
naarchy doctor                  read-only setup check (session, Hyprland IPC, config, plugins, tools)
naarchy run                     launch (foreground). Requires WAYLAND_DISPLAY.
naarchy toggle                  expand/collapse
naarchy expand | collapse
naarchy tab <name>
naarchy hud <kind> [value|+N|-N] [--icon GLYPH] [--label TEXT]
naarchy notify SUMMARY [BODY]
naarchy notifications dismiss | clear | invoke | dnd [toggle|on|off]
naarchy shelf add PATH…
naarchy shelf list
naarchy shelf clear | remove ID
naarchy clipboard paste-last
naarchy timer <30s|25m|1h> | stop
naarchy quit
naarchy install-binds [--conf|--lua|--help]
naarchy plugin <list|install DIR [--force]|install URL --rev SHA [--sha256 HEX] [--force]|remove NAME|enable NAME|disable NAME|reload|run NAME|path>
```

`plugin list`, `path`, and `run` operate locally without the daemon (`plugin list`
also shows each package's sandbox mode and any policy/runtime blocks; `plugin run`
enforces `sandbox = "strict"` and `plugins.require_sandbox` fail-closed, exiting
**2** if refused). `install` supports both local package directories and
commit-pinned `https://` Git repositories (`--rev <40-hex-sha>`, optional
`--sha256 <64-hex>` pre-unpack digest verification). `install`,
`remove`, `enable`, and `disable` update packages on disk and trigger a
best-effort live reload if Naarchy is running (still succeeding offline).
`naarchy plugin reload` talks to the running daemon over IPC and waits
synchronously (up to 2.5 s server wait / 4 s client timeout) until package
reconciliation finishes, exiting **1** if the daemon is not running. See
[Plugins](PLUGINS.md) and [Plugin system design](PLUGIN-SYSTEM-DESIGN.md). For
notification setup and Omarchy handoff see
[Notifications](CONFIG.md#notifications); for startup or environment issues see
[Troubleshooting](INSTALL.md#troubleshooting).

Aliases: `daemon` = `run`. `clip` = `clipboard`. `copy-last` = `paste-last`.

## Tabs

Canonical: `home` · `inbox` · `clipboard` · `widgets` · `calendar` · `plugins`.

| Token | Tab |
|---|---|
| `home`, `start` | Home |
| `inbox`, `files`, `shelf`, `drops` | Inbox |
| `clipboard`, `clip` | Clipboard |
| `widgets`, `drawer`, `grid` | Widgets |
| `calendar`, `cal` | Calendar |
| `plugins`, `plugin`, `activities`, `activity` | Plugins (Live activities drawer) |

Unknown names (including `media`, `settings`, `timer`) → stderr + **exit 2**.
`naarchy tab` with no name is also exit 2.

Generated binds print **canonical** names (`tab inbox`, not `tab shelf`).

## HUD

Kinds: `volume`, `brightness`, `mic`, `battery`, `caps`, `custom`.

- A number is an absolute value (0–100).
- `+N` / `-N` is a step from the last shown value.
- No value and no step: the CLI detects the current level using `pamixer` / `wpctl`
  (for `volume` and `mic`), `/sys/class/backlight` or `brightnessctl` (for
  `brightness`), or `/sys/class/power_supply` (for `battery`). `auto` explicitly
  requests this detection. Malformed flags or values exit 2.

`--icon` and `--label` apply to `custom` (and override the defaults).

There is no background watcher. Bind your real volume/brightness tools, then
call `naarchy hud`.

## Shelf

`add` / `clear` / `remove` go to the daemon. `add` resolves relative paths from
the calling terminal, validates local paths, and also accepts HTTP(S) links as
text entries. Changes are processed after the command is queued.

`list` does **not**. It reads `$XDG_DATA_HOME/naarchy/shelf.json` in the CLI
process and prints one **pretty JSON array** of shelf items. Missing file → `[]`.
Invalid JSON → exit 1. No daemon required.

## Timer

`25m` → 1500 seconds. Units: `s`/`sec`/`secs`, `m`/`min`/`mins`,
`h`/`hr`/`hour`/`hours`. Bare number = seconds. `stop` (alias `reset`)
clears the running countdown. Durations must be between 1 second and 7 days;
invalid or overflowing values exit 2.

## Notify

Shows a peek card under the notch (not kept in the notification list). Does **not** require `features.notifications`.
Does not talk to mako.

## Single instance

`naarchy run` while the socket is live: prints `naarchy already running`, exit 0.
The process holds an exclusive lifetime lock. Normal shutdown removes the
socket; after an abnormal exit the next launch removes a stale socket. Non-socket
files at the IPC path are never deleted.
