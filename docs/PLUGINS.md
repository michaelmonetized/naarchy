# Plugins

Plugins put live activities on the island: the ears around the notch where a
running timer or the current track already shows. A plugin is a small program
in any language. Naarchy starts it, it prints JSON lines, the island shows the
most important one.

> Status: **API 1 & API 2 click actions + `slot = "home-widget"` + `+N` multi-activity drawer + opt-in `bubblewrap` sandboxing + pinned Git-URL installs + dynamic hot reload + Preferences status UI**.
> Two display slots: `live-activity` (`api = 1` or `2`) and `home-widget` (`api = 2`).
> The `api` field in `plugin.toml` (`1` or `2`) lets Naarchy negotiate capabilities
> cleanly and refuse plugins written for an incompatible protocol revision. For
> architecture, sandbox invariants, pre-checksum Git RCE hardening, and the
> remaining Landlock/D-Bus roadmap, see [Plugin system design](PLUGIN-SYSTEM-DESIGN.md).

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
slot = "live-activity"           # "live-activity" (default) | "home-widget" (requires api = 2)
restart = "on-failure"           # never | on-failure | always
sandbox = "none"                 # optional: "none" (default) | "strict" (bubblewrap)
permissions = []                 # optional (requires sandbox = "strict"): ["network"]
```

Unknown manifest keys are errors, so a typo never silently changes behavior.

## Commands

```
naarchy plugin list                  installed packages, version, state, problems
naarchy plugin install DIR [--force] copy a local package directory
naarchy plugin install URL --rev SHA [--sha256 HEX] [--force]
                                     install a commit-pinned https:// Git plugin package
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
`systemctl --user restart naarchy`.)* Local `install DIR` copies only regular
files and directories without touching the network; remote `install https://... --rev <40-hex-sha> [--sha256 <64-hex>]`
requires an `https://` URL and an immutable 40-character commit SHA, fetches
into a private `0o700` bare repository with hooks/smudge/submodules/non-HTTPS
protocols disabled, streams `git archive --format=tar` through SHA-256
verification before unpacking (printing `Archive SHA-256` so you can pin
`--sha256` on subsequent installs), refuses symlinks, hardlinks, special files,
path traversal, and anything over 64 MiB (or > 4,096 files / > 4,096 dirs /
depth > 16), gives the installed copy owner-only permissions (`0700`/`0600`),
and preserves `.disabled` on `--force` upgrades.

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

### Home widget slot (`slot = "home-widget"`, `api = 2`)

Set `api = 2` and `slot = "home-widget"` in `plugin.toml` to render a compact
native card of key/value rows directly on Naarchy's Home view (never raw Pango
markup, HTML, or CSS). Each plugin owns one card, replaced atomically on every
`widget` line and cleared on `{"type":"clear"}`, plugin exit, disable, crash,
reload, or sandbox refusal:

```json
{"type":"widget","id":"sys","title":"System","priority":40,"rows":[{"key":"CPU","value":"18%"},{"key":"RAM","value":"2.1 / 5.8 GB"},{"key":"Deploy","value":"green","action":{"kind":"url","url":"https://github.com/michaelmonetized/naarchy"}}]}
{"type":"clear"}
```

| Field | Meaning |
|---|---|
| `id` | Optional (`1–128` bytes, no control/bidi chars; defaults to `"widget"`). Explicit invalid `id` fails closed. |
| `title` | Required card heading; trimmed to 48 characters (control chars and HTML/Pango tags stripped). |
| `icon` | Optional Nerd Font glyph (up to 4 characters). |
| `priority` | 0–100, default 40. Cards sort deterministically by highest `priority`, then plugin name. |
| `rows` | Required array of **1 to 8** objects: `{"key": "...", "value": "...", "action": ...}`. `key` trims to 32 chars, `value` trims to 96 chars; empty/markup-only keys or values, > 8 rows, or unknown fields (`css`, `markup`, `html`, `color`) fail closed. |
| `rows[].action` | Optional validated `api = 2` click action (`url` or `invoke`, identical rules to `activity`). Invalid actions degrade to `None`. Under `sandbox = "strict"` without `permissions = ["network"]`, `url` actions degrade to `None` while `invoke` still works. |

Slots are strictly isolated: `home-widget` plugins ignore `activity` lines, and
`live-activity` plugins ignore `widget` lines. When no `home-widget` cards are
active, Home omits the plugin widget section completely.

### What the island shows & multi-activity drawer

One activity at a time on the collapsed island, by priority: finished timer >
running timer > plugin activity with priority 50+ > files in Inbox > playing
music > other plugin activity. Among plugin activities the highest `priority`
wins, then the longest-running one, then plugin name and `id`.

When multiple live activities are running, `+N` appears as a clickable button
beside the headline. Click `+N` (or open the **Plugins** tab / run
`naarchy tab plugins`) to view **all active plugin items across all running
plugins** in the exact same deterministic priority order, complete with plugin
attribution, sandbox badges, live elapsed timers, and `api = 2` click actions.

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
  text to its declared display slot (`live-activity` or `home-widget`), plus
  allowlisted `http://`/`https://` URL or `invoke` click actions under `api = 2`
  (with URL actions automatically stripped on offline `sandbox = "strict"`
  plugins that do not declare `permissions = ["network"]`) — Naarchy never
  exposes GTK/internal APIs, Pango markup, or raw CSS.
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
