# Roadmap

Direction, not promises. Each item links to its tracking issue when one exists.

## Now

- **Plugin package system (API 1 + dynamic hot reload)** — plugins as packages in
  `~/.config/naarchy/plugins/<name>/` with a `plugin.toml` manifest, any-language
  programs speaking JSON lines over stdio, a live-activity slot on the island,
  dynamic hot reload (2 s watcher + `naarchy plugin reload` with synchronous IPC
  ack + live `features.plugins` toggle), `naarchy doctor` plugin diagnostics, and
  `naarchy plugin install | list | remove | enable | disable | reload | run`.
  Ships with a T3 Code live-activities plugin (`contrib/plugins/t3-live`).
  See [docs/PLUGINS.md](docs/PLUGINS.md),
  [docs/PLUGIN-SYSTEM-DESIGN.md](docs/PLUGIN-SYSTEM-DESIGN.md), and the tracking
  issue ([#4](https://github.com/michaelmonetized/naarchy/issues/4)).

## Next (plugin system)

- Click actions (`api = 2`): a plugin activity can declare an action Naarchy runs
  on click (allowlisted URL open, or an `invoke` event sent back on stdin).
- A Home widget slot and a plugin page listing every activity, not just the headline.
- Preferences page: enable/disable individual plugins and show their live status and last sanitized log line.
- Optional fail-closed sandboxing (`bubblewrap` / Landlock) for plugins that opt in.

## Later

- Plugin index / `naarchy plugin install <git url>` with pinned revisions and checksums.
- D-Bus surface for long-running services that prefer it over stdio.
