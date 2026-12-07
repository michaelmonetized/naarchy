# Issue & PR Triage (`michaelmonetized/naarchy`)

- **Date:** 2026-12-07
- **Base commit:** `ca74b64` (`v0.5.3`; `main` prepared for `v0.5.4`)
- **Open Pull Requests:** 0 (PRs #2, #3, #5, #6, and #7 are all merged)
- **Open Issues:** 1 ([#4](https://github.com/michaelmonetized/naarchy/issues/4))

---

## Open Issue #4 — Plugin package system

- **Labels:** `roadmap`, `plugins`
- **Current status:**
  - Proof of concept (API 1, `live-activity` slot, `naarchy plugin` CLI, `t3-live` bundled example) shipped in PR #5 / `v0.5.1`.
  - `naarchy doctor` plugin diagnostics, stricter manifest/intermediate-directory permission checks, and the native Preferences `Plugins` toggle shipped in `v0.5.3`.
  - Authoritative architecture design document (`docs/PLUGIN-SYSTEM-DESIGN.md`) and dynamic hot-reload loader (`Host::reconcile`, `PluginLoader`, `naarchy plugin reload` with synchronous IPC ack, live `features.plugins` toggle, clean `SIGINT`/`SIGTERM` plugin shutdown, and hardened CLI/root checks) are now implemented on `main` for `v0.5.4`.
- **Remaining follow-up items keeping #4 open:**
  1. Click actions on plugin activities (allowlisted URL open or `invoke` event on stdin, `api = 2`).
  2. Home widget slot and dedicated plugin page listing every active item.
  3. Per-plugin Preferences UI (enable/disable individual plugins, live status, last sanitized log line).
  4. Optional fail-closed sandboxing (`bubblewrap` / Landlock) for opt-in plugins.
  5. Plugin index / `naarchy plugin install <git url>` with pinned revisions, pre-checksum git RCE hardening, and SHA-256 verification.
- **Action:** Keep `#4` open as the roadmap tracking issue. Optionally post the draft comment below once `main` is updated.

---

## Draft comment for Issue #4 (do not post automatically)

> Progress update: `docs/PLUGIN-SYSTEM-DESIGN.md` now documents the shipped API 1 architecture and API 2 / sandbox roadmap, and dynamic hot reload is now on `main` for `v0.5.4` (`naarchy plugin install|remove|enable|disable|reload` update a running daemon live, manual edits under `~/.config/naarchy/plugins/` reconcile within 2 s, and toggling `features.plugins` in Preferences applies immediately without restarting).
>
> Keeping this issue open for the remaining plugin roadmap items: click actions (`api = 2`), Home widget/plugin page, per-plugin Preferences status, optional fail-closed sandboxing (`bubblewrap`/Landlock), and pinned git-URL installation.
