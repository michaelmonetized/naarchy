# Plugins

Plugins put live activities on the island: the ears around the notch where a
running timer or the current track already shows. A plugin is a small program
in any language. Naarchy starts it, it prints JSON lines, the island shows the
most important one.

> Status: **API 1 & API 2 click actions + opt-in `bubblewrap` sandboxing + dynamic hot reload + Preferences status UI**.
> One slot, `live-activity`. The `api` field in `plugin.toml` (`1` or `2`) lets
> Naarchy negotiate capabilities cleanly and refuse plugins written for an
> incompatible protocol revision. For architecture, sandbox invariants, and
> the remaining Home-widget/Landlock roadmap, see
> [Plugin system design](PLUGIN-SYSTEM-DESIGN.md).

## Package layout

```
~/.config/naarchy/plugins/<name>/
├── plugin.toml        # manifest
└── bin/<program>      # anything executable: script, binary
```

```toml
name = "t3-live"                 # a-z 0-9 - _, max 64, must match the directory
version = "0.2.0"
description = "Active T3 Code agent runs as island live activities"
api = 2                          # protocol revision: 1 (read-only) or 2 (click actions)
exec = "bin/t3-live"             # relative to the package; no shell, no ..
args = []                        # optional, max 16
slot = "live-activity"           # currently supported display slot
restart = "on-failure"           # never | on-failure | always
sandbox = "none"                 # optional: "none" (default) | "strict" (bubblewrap)
permissions = []                 # optional (requires sandbox = "strict"): ["network"]
```

Unknown manifest keys are errors, so a typo never silently changes behavior.

## Commands

```
naarchy plugin list                  installed packages, version, state, problems
naarchy plugin install DIR [--force] copy a local package directory
naarchy plugin remove NAME           stop, delete the package and its private data
naarchy plugin disable NAME          keep it installed, stop it and do not start it
naarchy plugin enable NAME           remove .disabled and start it live
naarchy plugin reload                reconcile installed packages in the running daemon
naarchy plugin run NAME              run in the foreground and print island output
naarchy plugin path                  print the plugins directory
```

Install, remove, enable, and disable take effect live on a running Naarchy
daemon (and trigger a best-effort `reload` automatically; manual filesystem
changes in `~/.config/naarchy/plugins/` are also picked up within 2 seconds).
*(If you are still running an older `v0.5.3` daemon binary, restart it with
`systemctl --user restart naarchy`.)* `install` copies only regular files and
directories, refuses symlinks and anything over 64 MiB (or > 4,096 files / depth
> 16), gives the copy owner-only permissions, and preserves `.disabled` on
`--force` upgrades. Nothing is downloaded.

Set `features.plugins = false` in [config.toml](CONFIG.md) (or toggle **Plugins**
in Preferences) to stop all running plugins immediately and pause watching (0 idle
wakeups). Run `naarchy doctor` for a quick summary of enabled, disabled, and
invalid packages (including root directory permission checks); see
[CLI reference](CLI.md) for all subcommands.

## Protocol (api 1 and api 2)

Newline-delimited JSON. Lines over 16 KiB, unknown types, and malformed JSON
are ignored.

**Naarchy → plugin (stdin).** Starts with one `hello` line carrying the
plugin's declared `api` (`1` or `2`):

```json
{"type":"hello","api":2,"naarchy":"0.5.3","plugin":"t3-live"}
```

For `api = 1`, nothing else is sent. For `api = 2`, clicking an activity that
declared `"action":{"kind":"invoke","token":"..."}` delivers one non-blocking
JSON line (rate-limited per plugin, monotonic `seq`):

```json
{"type":"invoke","id":"t3-9","token":"focus-9","seq":17}
```

When stdin reaches end of file, Naarchy has gone away: **exit**. Naarchy also
sends `SIGTERM` to the plugin's process group (and escalates to `SIGKILL` after
about 1 second if it does not exit) on reload, disable, removal, or shutdown.

**Plugin → Naarchy (stdout).**

```json
{"type":"activity","id":"run-42","icon":"","title":"naarchy","detail":"running · fix pill width","started_at":1791636747,"priority":40}
{"type":"activity","id":"pr-12","title":"CI failed","detail":"naarchy #12","action":{"kind":"url","url":"https://github.com/michaelmonetized/naarchy"}}
{"type":"activity","id":"t3-9","title":"t3-live","detail":"needs approval","action":{"kind":"invoke","token":"focus-9"}}
{"type":"clear","id":"run-42"}
{"type":"clear"}
{"type":"log","level":"warn","message":"server unavailable"}
```

| Field | Meaning |
|---|---|
| `id` | Your key for this activity (1–128 bytes, no control chars). Sending the same `id` replaces it. |
| `title` | Required. Shown first; trimmed to 48 characters. |
| `detail` | Optional; trimmed to 96 characters. ANSI escapes and control characters are sanitized. |
| `icon` | Optional Nerd Font glyph (up to 4 characters). |
| `started_at` | Optional Unix seconds. Naarchy renders the elapsed time (`42s`, `12m`, `1h04m`) itself, so only write when something changes. |
| `priority` | 0–100, default 40. **50 or more** outranks parked files and music. |
| `action` | Optional (`api = 2` only; ignored under `api = 1`). Either `{"kind":"url","url":"https://..."}` (strictly `http://` or `https://`, <= 2,048 bytes, opened via direct `xdg-open` argv, never a shell) or `{"kind":"invoke","token":"..."}` (1–128 bytes, no control chars; sends an `invoke` line to stdin on click). |

Each plugin can show at most 8 activities; extras are ignored. When a plugin
exits, everything it showed is cleared. Non-debug `log` lines also populate the
last sanitized log line in Preferences → **Plugins** (stderr stays debug-log only).

### What the island shows

One activity at a time, by priority: finished timer > running timer > plugin
activity with priority 50+ > files in Inbox > playing music > other plugin
activity. Among plugin activities the highest `priority` wins, then the
longest-running one. `+N` means N more are waiting.

### Environment

| Variable | Unsandboxed (`sandbox = "none"`) | Sandboxed (`sandbox = "strict"`) |
|---|---|---|
| `NAARCHY_API` | `1` or `2` (matching `api` in `plugin.toml`) | `1` or `2` |
| `NAARCHY_PLUGIN` | the plugin name | the plugin name |
| `NAARCHY_PLUGIN_DIR` | package directory (also `cwd`) | `/plugin` (read-only mount, also `cwd`) |
| `NAARCHY_PLUGIN_DATA` | `~/.local/share/naarchy/plugins/<name>/` (`0700`) | `/data` (writable mount; also `HOME`) |
| Other env vars | session environment inherited | cleared (`--clearenv`), allowlist only: `PATH=/usr/bin:/bin`, `HOME=/data`, `TMPDIR=/tmp`, sanitized `LANG`/`TZ` |

## Trust and safety

Installing a plugin is a real trust decision. Naarchy supports both honest
unsandboxed packages (`sandbox = "none"`, the default) and fail-closed
`bubblewrap` (`bwrap`) sandboxing (`sandbox = "strict"`):

- The `plugins/` root directory, package directory, intermediate directories,
  manifest, and executable must all be owned by you and not group- or
  world-writable, and `exec` must resolve to a regular executable file inside
  the package. On distributions with `umask 0002`, tighten permissions with
  `chmod go-w` if `naarchy doctor` or `naarchy plugin list` reports a
  group-writable file or directory (fixing permissions recovers automatically on
  the next rescan).
- Every plugin is executed directly, never through a shell, with a bounded
  argument list.
- Through the plugin protocol itself, a plugin can only publish bounded plain
  text to one display slot (plus allowlisted `http://`/`https://` URL or
  `invoke` click actions under `api = 2`) — Naarchy never exposes GTK/internal
  APIs or raw CSS.
- **Opt-in `bubblewrap` sandbox (`sandbox = "strict"`):** runs inside an
  isolated mount/PID/IPC/UTS/cgroup/network namespace (`--unshare-all`,
  `--unshare-user --disable-userns` when supported, `--cap-drop ALL`,
  `--die-with-parent`, `--new-session`, `--clearenv`, FD hygiene via
  `close_range`), seeing only system runtime libraries, read-only `/plugin`,
  writable `/data`, and a 64 MiB private `/tmp`. Host `~/.ssh`, `~/.gnupg`,
  `~/.config/naarchy/`, `clipboard.json`, `shelf.json`, and
  `$XDG_RUNTIME_DIR/naarchy.sock` are never mounted. Add
  `permissions = ["network"]` to opt into `--share-net` plus read-only DNS/TLS
  roots (never `/etc/ssl/private`).
- **Fail closed, never silently downgrade:** if `bwrap` is absent or user
  namespaces are disabled, Naarchy refuses to start `sandbox = "strict"`
  packages and surfaces the failure in `naarchy doctor`, `naarchy plugin list`,
  and Preferences → **Plugins**. Set `[plugins] require_sandbox = true` in
  [config.toml](CONFIG.md) (or enable **Require plugin sandbox** in Preferences)
  to refuse all `sandbox = "none"` packages fail-closed. See
  [Plugin system design](PLUGIN-SYSTEM-DESIGN.md#3-security-model--opt-in-sandbox)
  for full details and the planned Landlock tier.
- Crashes restart with backoff (2 s doubling to 5 minutes; a run longer than a
  minute resets it). `restart = "never"` turns that off.

## Writing a plugin

A complete plugin in shell:

```sh
#!/bin/sh
read hello                                   # {"type":"hello",...}
while :; do
  n=$(pgrep -c cargo)
  if [ "$n" -gt 0 ]; then
    printf '{"type":"activity","id":"cargo","icon":"","title":"cargo","detail":"%s builds"}\n' "$n"
  else
    printf '{"type":"clear","id":"cargo"}\n'
  fi
  sleep 5
done
```

Test it without the daemon: `naarchy plugin install ./my-plugin && naarchy plugin run my-plugin`.

## Bundled example: T3 Code live activities

[`contrib/plugins/t3-live`](https://github.com/michaelmonetized/naarchy/blob/main/contrib/plugins/t3-live/README.md) ships in the git repository and release source archive (`naarchy-*-src.tar.gz`, not inside the binary tarballs). It speaks Plugin API 2 (`api = 2`, `sandbox = "none"`) and shows active T3 Code agent threads (project, status, elapsed) from T3 Code's MCP server with read-only click actions (`cycle` across active threads or `refresh` on click).

From a git checkout or unpacked source archive:

```bash
naarchy plugin install contrib/plugins/t3-live
```

If Naarchy is running, it reloads and starts `t3-live` automatically (otherwise
it starts the next time Naarchy launches; on older `v0.5.3` daemons, run
`systemctl --user restart naarchy`).
