# Roadmap

Direction, not promises. Each item links to its tracking issue when one exists.

## Now

- **Plugin package system (API 1 & API 2 click actions + `slot = "home-widget"` + `+N` multi-activity drawer + opt-in `bubblewrap` sandboxing + dynamic hot reload + Preferences UI)** —
  plugins as packages in `~/.config/naarchy/plugins/<name>/` with a `plugin.toml`
  manifest, any-language programs speaking JSON lines over stdio, a `live-activity`
  slot on the island with clickable `+N` overflow opening the full multi-activity
  drawer (`Plugins` tab), native GTK4 `slot = "home-widget"` key/value cards on
  Home (no raw markup or CSS), API 2 click actions (allowlisted `http://`/`https://`
  URL open or non-blocking rate-limited `invoke` events on stdin), fail-closed opt-in
  `bubblewrap` sandboxing (`sandbox = "strict"`, `permissions = ["network"]`,
  `plugins.require_sandbox`), native Preferences per-plugin status/sandbox/toggle/reload UI,
  dynamic hot reload (2 s watcher + `naarchy plugin reload` with synchronous IPC ack +
  live `features.plugins` / `plugins.require_sandbox` toggles), `naarchy doctor` plugin &
  sandbox diagnostics, commit-pinned `https://` Git-URL package installation
  (`naarchy plugin install <url> --rev <sha> [--sha256 <hex>]` with pre-checksum Git
  RCE hardening), and
  `naarchy plugin install | list | remove | enable | disable | reload | run`.
  Ships with an API 2 T3 Code live-activities plugin (`contrib/plugins/t3-live`).
  See [docs/PLUGINS.md](docs/PLUGINS.md),
  [docs/PLUGIN-SYSTEM-DESIGN.md](docs/PLUGIN-SYSTEM-DESIGN.md), and the tracking
  issue ([#4](https://github.com/michaelmonetized/naarchy/issues/4)).

## Next (plugin system)

- Optional Linux Landlock defense-in-depth / filesystem-only sandbox tier.

## Later

- Curated plugin index / discovery catalog.
- D-Bus surface for long-running services that prefer it over stdio.
