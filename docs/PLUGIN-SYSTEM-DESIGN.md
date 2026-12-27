# Naarchy Plugin Package System — Architecture & Design

This document specifies the architecture, security boundaries, lifecycle invariants,
and forward roadmap for Naarchy's plugin package system. For day-to-day plugin usage
and wire examples (`api = 1` and `api = 2`), see [Plugins](PLUGINS.md) and the
[CLI reference](CLI.md).

## Shipped vs Planned Status

| Capability | Status | Details |
|---|---|---|
| Package layout & `plugin.toml` manifest (`api = 1` & `api = 2`) | **Shipped** | `$XDG_CONFIG_HOME/naarchy/plugins/<name>/`, strict `deny_unknown_fields`, bounded 16 KiB `O_NOFOLLOW \| O_NONBLOCK` read, redacted parse errors |
| Process supervisor (`Host`) | **Shipped** | Direct `execve` (no shell), process-group isolation, zero-wakeup Linux `waitid(WNOWAIT)`, parallel `SIGTERM` → `SIGKILL` teardown, backoff, generation-fenced live runtime status |
| Live-activity island slot (`slot = "live-activity"`) | **Shipped** | Up to 8 activities per plugin, priority arbitration, monotonic generation fencing |
| Dynamic hot-reload loader (`PluginLoader`) | **Shipped** | Live `features.plugins` toggle, 2 s non-recursive watcher (0 wakeups when disabled), `naarchy plugin reload` with synchronous IPC ack |
| Click actions (`api = 2`) | **Shipped** | Strict `http://`/`https://` URL allowlist via direct `xdg-open` argv (no shell) or non-blocking rate-limited `O_NONBLOCK` (`<= PIPE_BUF`) `invoke` NDJSON events on stdin; `api = 1` remains strictly read-only |
| Per-plugin Preferences UI | **Shipped** | Native Preferences **Plugins** section with name, version, description, sandbox badge, live `Running`/`Disabled`/`Stopped`/`Sandbox blocked`/`Invalid` status, `Require plugin sandbox` toggle, immediate `.disabled` toggle + live reload, **Reload plugins** button, and last sanitized log/error line |
| CLI & diagnostics (`naarchy plugin`, `naarchy doctor`) | **Shipped** | Staged atomic-swap install/reinstall, `.disabled` preservation, `remove` stop-before-data-delete, control-char/ANSI/bidi sanitization, root permission checks, sandbox runtime & policy diagnostics |
| Opt-in process sandboxing (`bubblewrap`) | **Shipped** | Fail-closed `sandbox = "strict"` + `permissions = ["network"]` + `plugins.require_sandbox`, namespace/mount/FD/env isolation via `bwrap` |
| Bundled `t3-live` example | **Shipped** | Stdlib Python `api = 2` plugin (`sandbox = "none"`) with read-only `cycle`/`refresh`/`dismiss` click actions in the repository / source archive (`contrib/plugins/t3-live`) |
| Home widget slot & full activity list view (`api = 2`) | **Shipped** | `slot = "home-widget"` native GTK4 key/value cards on Home (<= 8 bounded plain-text rows, `use_markup = false`, no plugin CSS, optional API 2 actions) + island `+N` / `Plugins` multi-activity drawer sharing `cmp_activity_priority` |
| Landlock filesystem-only / defense-in-depth tier | **Planned** | Optional kernel Landlock rulesets layered inside `bwrap` or as a separate non-strict filesystem tier |
| Pinned Git-URL installs (`naarchy plugin install <url>`) | **Shipped** | Commit-pinned `https://` bare fetch + `git archive` (zero checkout/hooks/smudge/submodules), constant-time SHA-256 verification before unpack, safe streaming POSIX ustar/PAX tar extractor, `manifest::load`, and atomic swap |
| Optional D-Bus plugin surface | **Planned** | Alternative transport for long-running desktop services |

---

## 1. Design Goals & Non-Goals

### Goals

1. **Language-agnostic out-of-process packages.** Any executable (shell, Python,
   Rust, Go, Zig, compiled binary) can publish island activities using newline-delimited
   JSON over stdin/stdout without linking against GTK4 or Rust ABI internals.
2. **Crash and UI-thread isolation.** A misbehaving or slow plugin can never stall
   or crash Naarchy's GTK4/Wayland main loop.
3. **Zero-restart iteration.** Installing, upgrading (`--force`), enabling, disabling,
   removing, or toggling `features.plugins` applies live without restarting Naarchy.
4. **Idle battery and CPU hygiene.** Idle healthy plugins produce zero supervisor
   polling wakeups; disabling `features.plugins` puts the loader thread to sleep
   indefinitely (0 wakeups/sec).
5. **Conservative, auditable local security.** Never execute through a shell; fail
   closed on symlinks, wrong ownership, group/world-writable paths, missing XDG/HOME
   variables, or oversized files.

### Non-Goals

- **No embedded scripting VM (WASM/Lua/JS) inside the GTK daemon.** Out-of-process
  supervision gives clean fault isolation and lets users write plugins in any language.
- **No arbitrary GTK widget or CSS injection.** Plugins send structured data; Naarchy
  controls all rendering, theming, contrast, and accessibility semantics.
- **No background auto-updater or hosted plugin marketplace.** Every install and
  upgrade is an explicit user action.

---

## 2. Shipped Architecture (`api = 1` / `api = 2` + Hot Reload)

### 2.1 On-Disk Layout & Ownership Invariants

- **Package root:** `$XDG_CONFIG_HOME/naarchy/plugins/` (default
  `~/.config/naarchy/plugins/`). Resolved through a checked XDG/HOME helper that
  fails closed (`None`) instead of falling back to `/tmp`.
- **Private plugin data:** `$XDG_DATA_HOME/naarchy/plugins/<name>/` (default
  `~/.local/share/naarchy/plugins/<name>/`), created `0700`, passed as
  `NAARCHY_PLUGIN_DATA`. Also fails closed without a `/tmp` fallback.
- **Package contents:**
  ```text
  ~/.config/naarchy/plugins/<name>/
  ├── plugin.toml          # required manifest (<= 16 KiB, regular file, 0600)
  ├── .disabled            # optional marker (0600); any entry here disables the package
  └── <relative-exec>      # regular executable inside package dir (0700)
  ```
- **Validation (`src/plugins/manifest.rs` & `src/plugins/mod.rs`):**
  - The `plugins/` root itself (and its immediate parent directory) is validated
    via `symlink_metadata`: the parent must be a real user-owned directory, and
    `plugins/` must be a real directory owned by `getuid()` with no group/world
    write bits (`mode & 0o022 == 0`).
  - Top-level scanning ignores `.`-prefixed entries (staging and hidden backups),
    sorts deterministically, and caps at **`MAX_PLUGIN_ENTRIES = 64`** directories
    and **`MAX_ACTIVE_PLUGINS = 32`** simultaneously supervised plugins.
  - `.disabled` is inspected with `symlink_metadata`: only definitive `NotFound`
    counts as enabled. A dangling symlink or permission error fails closed (disabled).
  - `plugin.toml` is opened with `O_NOFOLLOW | O_NONBLOCK`, `fstat`-verified as a
    regular file, read with a strict 16 KiB ceiling, checked for ownership/mode,
    and parsed with `#[serde(deny_unknown_fields)]`. Parse errors return a static
    redacted message (`"invalid plugin.toml"`) so malformed values or accidental
    tokens never leak into `naarchy doctor`, `naarchy plugin list`, or logs.
  - Every logical intermediate subdirectory along `exec` AND every canonical
    intermediate directory after resolving `exec` must stay inside the package
    directory and satisfy ownership/no-`go-w` checks.

### 2.2 Process Supervision & Lifecycle (`src/plugins/host.rs`)

- **Generation fencing (`FencedSink`):** Each supervised instance receives a
  host-wide monotonic `generation: u64`. A single mutex linearizes checking
  `active_gens[plugin] == Some(gen)` with invoking the UI sink callback. Once a
  plugin is stopped or replaced, retired generations can never emit late `Upsert`
  or `Clear` events.
- **Process groups:**
  - Daemon mode (`Host::new`) spawns each child with `process_group(0)` so signals
    target `-pgid`, reaping helper subprocesses spawned by wrapper scripts.
  - Foreground debug mode (`naarchy plugin run`, via `Host::start_foreground`) keeps
    the caller's process group so terminal `Ctrl-C` stops the plugin cleanly.
- **Zero-wakeup exit detection & PID-reuse safety:**
  - Supervisor threads block in Linux `waitid(P_PID, pid, &siginfo, WEXITED | WNOWAIT)`
    (retrying on `EINTR`), incurring 0 idle wakeups/sec and sub-millisecond exit
    detection (falling back to bounded `try_wait` only if a restricted container
    seccomp filter rejects `waitid`).
  - Because `WNOWAIT` leaves the exited child unreaped until `StopSignal` sweeps
    remaining process-group members and clears `pgid = None` under mutex immediately
    before `child.wait()`, signaling a recycled PID/PGID is structurally impossible.
- **Parallel bounded teardown (`stop_instances`):**
  - Both `Host::reconcile` and `Host::shutdown` share one parallel stop routine:
    1. Close every target child's `stdin` and send `SIGTERM` to `-pgid` (or `pid`).
    2. Wait concurrently up to a shared **1 s** grace deadline on each `StopSignal`
       condvar.
    3. Escalate any stragglers to `SIGKILL` under `StopSignal` lock, then wait up
       to **500 ms** for final cleanup.
- **Reconcile ordering (`Host::reconcile`):**
  - Each runnable package is fingerprinted by `(Manifest, program path, dir inode,
    plugin.toml FileStamp, program FileStamp)` where `FileStamp` includes `dev`,
    `ino`, `size`, `mtime`, `ctime`, `mode`, and `uid`.
  - Unchanged packages stay untouched (including cleanly exited `restart = "never"`
    plugins unless an explicit `reload` passes `restart_exited = true`).
  - Removed packages are fenced, cleared from `Board`, and stopped in parallel.
  - Modified packages are stopped and reaped **before** spawning replacements so
    old and new instances never contend on `$NAARCHY_PLUGIN_DATA`.
- **Stdout & stderr bounds:**
  - Stdout lines are bounded to 16 KiB per line without buffering oversized lines.
  - Stderr is drained on a single reused buffer, control-char sanitized, formatted
    only when `Debug` logging is enabled, and drained into `io::sink()` after
    10,000 lines (avoiding `SIGPIPE`-killing chatty plugins while capping memory
    and log volume).
- **Restart backoff:** Failed exits retry starting at 2 s, doubling up to 300 s;
  runs lasting >= 60 s reset backoff. Before every restart attempt, `manifest::load`
  re-validates on-disk permissions and manifest integrity.
- **Daemon shutdown signals:** `src/main.rs` binds GLib's `g_unix_signal_add_full`
  for `SIGINT` and `SIGTERM` onto the GTK main context. Signal delivery calls
  `gtk_app.quit()`, running `connect_shutdown` → `app::shutdown_plugins()` (which
  takes ownership of `PluginLoader` outside the `APP` `RefCell` borrow and joins
  teardown) followed by `Server::drop` removing `$XDG_RUNTIME_DIR/naarchy.sock`.

### 2.3 Dynamic Hot-Reload Loader (`src/plugins/loader.rs`)

`App` owns a single `PluginLoader` running a lightweight `naarchy-plugin-loader`
thread:

1. **Disabled state (`features.plugins = false`):**
   - Blocks on `rx.recv()` (**0 idle wakeups/sec**).
   - Toggling `features.plugins` from `true` → `false` in `config.toml` or native
     Preferences calls `loader.set_enabled(false)`, clears `shared.plugins` (`Board`),
     refreshes pills immediately, and ignores any late in-flight `Upsert` events on
     the GTK thread.
   - Toggling `false` → `true` wakes the loader thread and immediately reconciles.
2. **Enabled state (`features.plugins = true`):**
   - Polls a strictly **1-level non-recursive** `DirectorySnapshot` every **2 seconds**.
   - **Empty/missing fast path:** when `plugins/` is missing or empty and its root
     metadata is unchanged, each poll performs a single `lstat` syscall.
   - **No spurious runtime reloads & stat-only steady-state polling:** package
     `dir.mtime` and `dir.ctime` are intentionally omitted from `EntrySnapshot`
     (only directory identity `dev`/`ino`/`mode`/`uid`, `.disabled`, `plugin.toml`,
     and `exec` `FileStamp`s + intermediate subdir identities are tracked), so
     runtime writes such as Python `__pycache__` do not restart running plugins.
     The parsed relative `exec` path is cached per `plugin.toml` stamp so
     steady-state 2 s polls perform zero file opens and zero TOML parses.
   - **Recovery after permission fixes:** even when a package previously failed
     `manifest::load`, `peek_exec_rel` still records `FileStamp`s (which include
     `mode` and `ctime`) for `plugin.toml` and `exec`, so running `chmod go-w` or
     `chmod +x` triggers hot recovery on the next poll.
   - **Ordering invariant:** `force_reconcile` captures `DirectorySnapshot` *before*
     scanning `plugins/` so concurrent edits during a scan are never missed on the
     next tick.
3. **Explicit IPC reload (`Verb::PluginReload`):**
   - `naarchy plugin reload` sends `Verb::PluginReload` over `$XDG_RUNTIME_DIR/naarchy.sock`.
   - `src/ipc.rs` attaches a `SyncSender<()>` acknowledgment channel and waits up to
     **2.5 s** (client read timeout **4 s**) before writing `"ok\n"`.
   - Rapid bursts coalesce with a **250 ms trailing-edge cooldown** (`pending_reload`
     + `pending_acks`), acknowledging every queued caller only after the coalesced
     `force_reconcile(true)` finishes.
   - `naarchy plugin install`, `remove`, `enable`, and `disable` perform their local
     filesystem mutation first, then trigger a best-effort `Verb::PluginReload`
     (succeeding cleanly if the daemon is offline or guiding restart if connected to
     a pre-v0.5.4 daemon).
   - `naarchy plugin install --force` preserves an existing `.disabled` marker (`0600`)
     inside the staging directory *before* swapping `dest` → `.old` → `staging` → `dest`
     (with rollback on rename failure), preventing a momentary enabled window.
   - `naarchy plugin remove` renames `<name>` to `.name.removing.<pid>.<seq>`, triggers
     synchronous `Verb::PluginReload` so the running plugin exits first, and only
     then deletes the hidden directory and validates/deletes `$NAARCHY_PLUGIN_DATA`.

---

## 3. Security Model & Opt-In Sandbox

### 3.1 Honest Unsandboxed Trust Boundary (`sandbox = "none"`)

Plugins with `sandbox = "none"` (the backwards-compatible default when omitted)
run as your user account with your inherited desktop session environment.
Installing an unsandboxed plugin is therefore a real trust decision:

- **What Naarchy enforces for all plugins:** no shell invocation, bounded
  manifest/message sizes, strict `http://`/`https://` URL allowlisting and
  bounded non-blocking `invoke` delivery for `api = 2`, symlink/special-file
  refusal during install and load, owner-only permissions (`chmod go-w`),
  process-group cleanup, and no internal Rust/GTK API exposure.
- **What `sandbox = "none"` does NOT isolate:** because unsandboxed plugins run
  as your UID with your session environment, a malicious unsandboxed plugin
  could still read user files or open `$XDG_RUNTIME_DIR/naarchy.sock` directly
  if it chose to. Only install unsandboxed plugins whose code you have inspected
  or trust, or set `plugins.require_sandbox = true` in `config.toml` to refuse
  all unsandboxed packages fail-closed.

### 3.2 Fail-Closed Opt-In Sandbox (`sandbox = "strict"` — **Shipped**; Landlock **Planned**)

To shrink the trust boundary for community plugins, `plugin.toml` supports
explicit opt-in `bubblewrap` (`bwrap`) sandboxing (valid under both `api = 1`
and `api = 2`):

```toml
sandbox = "strict"               # "none" (default) | "strict"
permissions = []                 # optional bounded allowlist: currently ["network"] only
```

Unknown `sandbox` values and unknown permission names are rejected fail-closed at
manifest parse time with the static redacted `"invalid plugin.toml"` error.
Declaring non-empty `permissions` requires `sandbox = "strict"`.

Enforced invariants for `sandbox = "strict"` (**Shipped**):

1. **Fail closed, never silently downgrade.** `sandbox = "strict"` requires a
   verified `bubblewrap` (`bwrap`) binary (resolved system-first from
   `/usr/bin/bwrap` and `/bin/bwrap` before absolute `PATH` segments, checked
   for `root` or user ownership and no `go-w` permissions on both binary and
   parent directories, and re-validated before every spawn) plus a live
   unprivileged user-namespace probe. If `bwrap` is absent, unsafe, or user
   namespaces fail — or if user config sets `plugins.require_sandbox = true` for
   a `sandbox = "none"` plugin — Naarchy **refuses to start the plugin** across
   the daemon loader, supervisor, and foreground `naarchy plugin run`, surfacing
   the redacted failure in `naarchy doctor`, `naarchy plugin list`, and
   Preferences → **Plugins** (`Sandbox blocked`).
2. **Minimal read-only filesystem view (`bwrap`):**
   - Fixed in-sandbox mount points: `--ro-bind` package dir at `/plugin`
     (`--chdir /plugin`, `NAARCHY_PLUGIN_DIR=/plugin`) and `--bind` private
     plugin data dir at `/data` (`NAARCHY_PLUGIN_DATA=/data`, `HOME=/data`),
     enforcing two-way disjointness and non-overlap with system paths.
   - Symlink-safe system runtime trees: `--ro-bind /usr /usr`, merged-usr
     `--symlink` (or `--ro-bind` on non-merged distros) for `/bin`, `/sbin`,
     `/lib`, `/lib64`, optional `/etc/localtime` symlink into
     `/usr/share/zoneinfo/`, `--dev /dev`, `--proc /proc`, and a memory-capped
     64 MiB `--size 67108864 --tmpfs /tmp` (`TMPDIR=/tmp`).
   - Network-only read-only mounts (**only** when `"network"` is declared in
     `permissions`): canonicalized regular files `/etc/resolv.conf`, `/etc/hosts`,
     `/etc/nsswitch.conf`, plus TLS trust roots `/etc/ssl/certs`, `/etc/ssl/cert.pem`,
     `/etc/ssl/openssl.cnf`, and `/etc/ca-certificates` (never `/etc/ssl/private`).
   - Host `$HOME`, `~/.config/naarchy/`, `~/.local/share/naarchy/clipboard.json`,
     `shelf.json`, `$XDG_RUNTIME_DIR/naarchy.sock`, `~/.ssh`, and `~/.gnupg` are
     never mounted and do not exist in the sandbox mount namespace.
3. **Namespace, FD, & environment isolation:**
   - `--unshare-all` (isolating mount, PID, IPC, UTS, cgroup, and network
     namespaces), plus `--unshare-user --disable-userns` when supported by host
     `bwrap` to block nested user-namespace creation, `--die-with-parent`,
     `--new-session`, `--cap-drop ALL`, and `--hostname naarchy-sandbox`.
   - `--share-net` is added **only** when `"network"` is explicitly declared in
     `permissions` (note: `--share-net` shares the host network namespace,
     including loopback `127.0.0.1` and abstract Unix sockets, while filesystem
     `$XDG_RUNTIME_DIR/naarchy.sock` remains unmounted and unreachable).
   - Host `Command::env_clear()` plus `bwrap --clearenv` followed by a strict
     environment allowlist (`PATH=/usr/bin:/bin`, `HOME=/data`, `TMPDIR=/tmp`,
     sanitized `LANG`/`TZ`, and `NAARCHY_*`), dropping session tokens,
     `XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`, and `SSH_AUTH_SOCK`.
   - Async-signal-safe `pre_exec` `close_range(3, u32::MAX, CLOSE_RANGE_CLOEXEC)`
     (with bounded `fcntl(FD_CLOEXEC)` fallback) prevents GTK4/Wayland/D-Bus/IPC
     file descriptors `>= 3` from leaking into `bwrap`.
   - Graceful teardown drops `stdin` first during `stop_grace` so cooperative
     sandboxed plugins observe EOF and flush `/data` before `SIGKILL` tears down
     the PID namespace.
4. **Landlock defense-in-depth / filesystem-only tier (**Planned**):** Linux
   Landlock rulesets may be layered inside `bwrap` (or offered as a separate
   opt-in filesystem-only tier when user namespaces are disabled), but Landlock
   alone cannot isolate PIDs, IPC, signals, or UDP/abstract sockets and must
   **never** silently substitute for `sandbox = "strict"`.

---

## 4. Protocol Evolution (`api = 2` & Hardened Installs — Shipped)

API 1 remains supported alongside API 2 (`api = 1` vs `api = 2` in `plugin.toml`).
The host negotiates each package's declared version via `NAARCHY_API` and the
initial `hello` line; `api = 1` packages stay strictly read-only (any `action`
field is ignored and no `invoke` lines are ever written to stdin).

### 4.1 Click Actions (**Shipped**)

API 2 activities gain an optional structured `action` field:

```json
{"type":"activity","id":"pr-12","title":"CI failed","detail":"naarchy #12","action":{"kind":"url","url":"https://github.com/..."}}
{"type":"activity","id":"t3-9","title":"t3-live","detail":"needs approval","action":{"kind":"invoke","token":"focus-9"}}
```

- `kind = "url"`: host strictly validates lowercase `https://` or `http://` scheme,
  printable ASCII graphic bytes (`0x21..=0x7E`, rejecting whitespace, control/bidi
  characters, RFC 3986 unsafe characters, leading `-`, authority userinfo `@`,
  malformed hosts/ports, local `file://` URIs, and URLs over 2,048 bytes),
  rate-limits clicks per plugin, and opens via `xdg-open` using direct argv (no
  shell). Click actions never accept or execute arbitrary shell commands (`sh -c`).
- `kind = "invoke"`: host validates bounded `id` and `token` (1–128 bytes,
  non-blank, no control/bidi characters), enforces a per-plugin rate limit (4/sec),
  and writes one atomic (`<= PIPE_BUF`) newline-delimited JSON line off the GTK
  main thread to the plugin's `O_NONBLOCK` stdin:
  `{"type":"invoke","id":"t3-9","token":"focus-9","seq":17}\n`. Full pipes
  (`WouldBlock`) drop cleanly without wedging supervision or the UI; broken pipes
  drop the host's stdin handle cleanly.
- Invalid or unknown `action` payloads degrade to `None` so the activity remains
  safe, non-clickable text. In the island pill, actionable activities render as a
  keyboard-activatable (`Enter`/`Space`) button with a contrast-checked focus ring
  on the black capsule and a plain-text accessible description; hovering the action
  button keeps the pill open even when `behavior.hover_open = true`.

### 4.2 Home Widget Slot & Activity Drawer (**Shipped**)

- **`slot = "home-widget"` (`api = 2` only):** allows a plugin package to publish
  one compact native card on Home carrying up to **8** bounded key/value rows:

  ```json
  {"type":"widget","id":"sys","title":"System","priority":40,"rows":[{"key":"CPU","value":"18%"},{"key":"Deploy","value":"green","action":{"kind":"url","url":"https://example.com"}}]}
  {"type":"clear"}
  ```

  - `slot = "home-widget"` requires `api = 2` (rejected at `manifest::parse`
    under `api = 1`), enforces strict slot isolation (`home-widget` ignores
    `activity` messages; `live-activity` ignores `widget` messages), and applies
    `#[serde(deny_unknown_fields)]` on both the `widget` payload and each row
    (rejecting any `css`, `markup`, `html`, or `color` keys fail-closed).
  - Row counts (`1..=8`), `id` (optional, defaults to `"widget"`, explicit
    invalid `id` fails closed), `title` (`<= 48` chars), `icon` (`<= 4` chars),
    `key` (`<= 32` chars), and `value` (`<= 96` chars) are bounded and sanitized
    (stripping ANSI/OSC/C1-CSI escapes, bidi/zero-width/control characters, and
    bounded HTML/Pango tags while preserving safe non-tag literals like
    `"< 5ms"` and rejecting deeply nested tag-smuggling payloads fail-closed).
  - **Native GTK4 rendering invariant:** Home widget cards and rows render
    exclusively through Naarchy's native GTK4 widgets (`gtk4::Label` with
    explicit `use_markup = false`, native containers, and theme tokens) — never
    raw Pango markup, HTML, or plugin CSS. Cards always display host-validated
    plugin attribution (`manifest.name`), sort deterministically by
    `(priority DESC, plugin ASC)`, and omit the entire section cleanly when no
    cards are active (zero empty chrome).
  - **Optional API 2 row actions & sandbox parity:** rows may attach an optional
    validated `api = 2` `url` or `invoke` action sharing the exact same
    `xdg-open` allowlist, rate limiters, active-`Board` membership verification,
    and `O_NONBLOCK` stdin delivery as live activities. Under `sandbox = "strict"`
    without `permissions = ["network"]`, `Action::Url` degrades to `None` on
    both slots to prevent click-mediated exfiltration while keeping `invoke`
    functional. `sandbox = "strict"`, `plugins.require_sandbox = true`,
    generation fencing, and lifecycle cleanup on stop/disable/crash/reload
    clear Home widget rows immediately (zero stale rows).
- **Multi-activity drawer view (`+N` overflow & `Plugins` tab):**
  - Clicking `+N` on the island pill (or opening the `Plugins` tab / running
    `naarchy tab plugins`) opens the **Live activities** drawer view listing
    **all active plugin items across all running plugins**, sorted by the exact
    same shared pure comparator (`cmp_activity_priority`: `priority DESC`,
    `started_at ASC`, `plugin ASC`, `id ASC`) used by the island headline.
  - Every row displays plugin source attribution, cached sandbox badge
    (`Sandbox: strict`, `Sandbox: strict (network)`, or `Unsandboxed`),
    plain-text `"Urgent"` badge when `priority >= 50`, live 1 Hz elapsed time
    updated in-place without dropping keyboard focus, and clickable `api = 2`
    `url`/`invoke` actions with transparent destination-host tooltips.
  - A per-plugin stdout token bucket (64-message burst, 32/s refill; plugin-wide
    `clear` always passes through) and per-batch UI coalescing prevent noisy
    plugins from wedging GTK or growing event queues unboundedly.

### 4.3 Per-Plugin Preferences UI (**Shipped**)

Native Preferences includes a **Plugins** section showing each discovered package:

- Name, version, description, sandbox badge (`Sandbox: strict`,
  `Sandbox: strict (network)`, or `Unsandboxed`), and live generation-fenced
  state (`Running`, `Disabled`, `Stopped`, `Sandbox blocked`, `Invalid`)
  rendered in plain text with WCAG 2.1 AA contrast tokens (never relying solely
  on color or Nerd Font glyphs), plus a live **Require plugin sandbox** toggle
  in Features.
- Per-plugin enable/disable switch running off the GTK main thread via the same
  hardened `.disabled` helper (`O_NOFOLLOW | O_NONBLOCK`, `0o600`, ownership and
  symlink checks) and reconciling live without restarting Naarchy or losing
  keyboard focus across live status transitions.
- **Reload plugins** button calling the live loader directly and announcing
  completion via `AccessibleRole::Status`.
- Last sanitized log/error line sourced only from redacted manifest errors,
  structured supervisor lifecycle events, and non-Debug protocol `log` messages
  (ANSI/OSC/bidi/control-char stripped, capped at 160 chars; raw child `stderr`
  remains debug-log only so stack traces and secrets never leak into the UI).

### 4.4 Pinned Git-URL Package Installation (**Shipped**, Pre-Checksum RCE Hardening)

`naarchy plugin install https://... --rev <40-hex-sha> [--sha256 <hex>] [--force]`
enforces strict pre-checksum RCE hardening so fetching untrusted repositories
**cannot execute arbitrary code prior to hash verification**:

1. **Strict CLI, URL, revision, and digest validation (`src/plugins/remote.rs` & `src/plugins/cli.rs`):**
   - Accepts only exact lowercase `https://` Git repository URLs (`<= 2,048` bytes,
     printable ASCII graphic bytes, no leading `-`, no embedded credentials `@`,
     no query strings `?` or fragments `#`, valid IPv4 / bracketed IPv6 / RFC 1123
     hostname rejecting legacy numeric-TLD IPv4 encodings, and a non-empty normalized
     path without `.`, `..`, empty segments, or percent-encoded control bytes).
     Rejects `file://`, `ext::`, `ssh://`, `git://`, `http://`, `ftp://`, and
     SCP-style `git@host:repo` with static errors that never echo credentials.
   - Requires an immutable 40-character hexadecimal Git commit SHA via `--rev`
     (normalized to lowercase; rejects branches, tags, `HEAD`, short SHAs, and
     leading `-`), validates optional `--sha256` (64 hex chars, case-insensitive,
     normalized to lowercase), and fails closed if `--rev` or `--sha256` is passed
     with a local directory path.
   - Passes `--` before `<url>` on `git fetch` and resolves `git` system-first
     (`/usr/bin/git`, `/bin/git`, then absolute `PATH` segments) with owner and
     no-`go-w` checks on both the binary and parent directories.
2. **Isolated private `0o700` workspace & locked-down `git` environment:**
   - Allocates a CSPRNG-named private `0o700` staging workspace (`O_NOFOLLOW` +
     `fchmod`) outside `plugins/` (rejecting non-sticky writable `TMPDIR` or
     anything overlapping `plugins/`), cleaned up via RAII `Drop` on both success
     and failure (restoring `0o700` on owned read-only subdirs before removal).
   - Spawns every `git` command with `Command::env_clear()`, `.current_dir` inside
     an isolated empty `0o700` `HOME`/`XDG_CONFIG_HOME`, `cloexec_inherited_fds()`,
     `process_group(0)`, wall-clock `SIGKILL` watchdogs (`-pgid` signaled only
     while unreaped), bounded pipe drainers, and a 128 MiB whole-workspace fetch
     disk-bomb cap:
     - Env allowlist: `PATH=/usr/bin:/bin`, isolated `HOME`, `XDG_CONFIG_HOME`,
       `TMPDIR`, `GIT_CEILING_DIRECTORIES`, `LC_ALL=C`, `TZ=UTC`,
       `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_SYSTEM=/dev/null`,
       `GIT_CONFIG_NOSYSTEM=1`, `GIT_TERMINAL_PROMPT=0`,
       `GIT_ALLOW_PROTOCOL=https`, `GIT_SSH=/bin/false`,
       `GIT_SSH_COMMAND=/bin/false`, `GIT_ASKPASS=/bin/false`,
       `GIT_ATTR_NOSYSTEM=1`, `GIT_NO_REPLACE_OBJECTS=1`.
     - Config allowlist (`--no-pager` plus explicit `-c` flags on every call):
       `protocol.allow=never`, `protocol.https.allow=always`,
       `http.followRedirects=initial`, `http.sslVerify=true`,
       `http.emptyAuth=false`, `http.cookieFile=`, `core.hooksPath=/dev/null`,
       `core.symlinks=false`, `core.fsmonitor=false`, `core.askPass=/bin/false`,
       `core.sshCommand=/bin/false`, `core.pager=`, `core.autocrlf=false`,
       `core.attributesFile=/dev/null`, `filter.lfs.smudge=`,
       `filter.lfs.process=`, `submodule.recurse=false`,
       `transfer.fsckObjects=true`, `fetch.fsckObjects=true`,
       `credential.helper=`, `gc.auto=0`, `maintenance.auto=false`,
       `maintenance.autoDetach=false`, `fetch.writeCommitGraph=false`,
       `tar.umask=0002`, `init.defaultBranch=main`.
3. **Bare fetch, `FETCH_HEAD` verification, pre-unpack SHA-256, and safe tar extraction (`src/plugins/archive.rs`):**
   - Runs `git init --bare --quiet --template= --object-format=sha1 -- <repo>`,
     `git --git-dir=<repo> fetch --depth 1 --no-tags --no-recurse-submodules -- <url> <sha>`,
     and verifies **both** that `FETCH_HEAD` (`O_NOFOLLOW | O_NONBLOCK`, `<= 16 KiB`)
     contains a single line starting with `<sha>\t` **and** that
     `git rev-parse --verify --quiet FETCH_HEAD^{commit}` equals `<sha>` (rejecting
     blobs, trees, and annotated tags).
   - Streams deterministic `git archive --format=tar <sha>` (never running a
     working-tree checkout or smudge filter) through a pure-Rust FIPS 180-4
     `Sha256` hasher into a private `0o600` (`O_CREAT | O_EXCL | O_NOFOLLOW`)
     staging archive capped at 80 MiB, prints the computed `Archive SHA-256`,
     and verifies `--sha256` in constant time (`ct_eq_32`) **before** extracting
     a single byte.
   - Rewinds the exact same open archive fd and unpacks via a safe streaming
     POSIX ustar/PAX (`x`/`g`) extractor that rejects symlinks, hardlinks, FIFOs,
     char/block devices, `GNU.sparse.*` attributes, `linkpath`, global `path`/`size`
     overrides, absolute/Windows/control/bidi/traversal/`.git` paths, duplicate or
     colliding entries, truncated/trailing non-zero archives, > 4,096 files,
     > 4,096 directories, depth > 16, and > 64 MiB tar bombs (checked before
     reading payload bytes), writing owner-only `0o700`/`0o600` files via
     `O_NOFOLLOW` + `fchmod`, skipping top-level `.disabled` subtrees, then
     validating via `manifest::load` and delegating to the existing same-FS
     atomic swap and `.disabled`-preserving installer.

---

## 5. Accessibility Invariants

Every shipped and planned plugin surface must uphold these invariants:

1. **Theme & contrast ownership.** Plugin text renders strictly through Naarchy's
   active theme palette tokens (enforcing WCAG 2.1 AA >= 4.5:1 contrast across both
   dark and light Omarchy themes). Plugins cannot supply arbitrary hex colors,
   opacity overrides, or raw CSS.
2. **Reduced motion.** When `appearance.reduce_motion = true` (or GTK animations
   are disabled), plugin appearance/disappearance uses immediate updates without
   spring transitions or pulsing indicators; elapsed timestamps tick at 1 Hz text-only.
3. **Sanitized, bounded copy.** Control characters are replaced with spaces;
   `title` (<= 48 chars), `detail` (<= 96 chars), and `icon` (<= 4 chars) are
   truncated on character boundaries so screen readers and Pango layouts stay
   predictable.
4. **Screen-reader & keyboard semantics.**
   - Native Preferences is resizable (`>= 420x360` minimum) for large fonts and
     150%–200% scaling, uses `AccessibleRole::Status` plus `announce(...)` for save
     feedback, and associates every feature switch via `LabelledBy` and `DescribedBy`
     stating whether changes apply live or require restart.
   - Shipped API 2 interactive island actions and per-plugin Preferences rows
     provide keyboard activation (`Enter`/`Space`), visible WCAG AA focus rings
     (including a black-surface focus ring on the collapsed pill), focus
     preservation across live status updates, and plain-text accessible labels
     (never relying solely on Nerd Font glyphs or color to convey state).
   - Shipped Home widget cards (`slot = "home-widget"`) and the multi-activity
     drawer view (`+N` / `Plugins`) uphold the same keyboard activation, visible
     WCAG 2.1 AA focus rings across all 9 stock palettes, collision-free focus
     preservation across live updates, and plain-text WCAG 2.4.4 accessible
     labels (including destination hosts for URL actions and excluding 1 Hz
     elapsed tickers).

---

## 6. Related Documents

- [Plugins guide & wire protocol](PLUGINS.md)
- [Configuration](CONFIG.md)
- [CLI reference](CLI.md)
- [Roadmap](../ROADMAP.md)
