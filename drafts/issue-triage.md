# Issue & PR Triage (`michaelmonetized/naarchy`)

- **Date:** 2026-12-06
- **Base commit:** `3e0f0b0` (`v0.5.2`)
- **Open Pull Requests:** 0 (PRs #2, #3, #5, #6, and #7 are all merged)
- **Open Issues:** 1 ([#4](https://github.com/michaelmonetized/naarchy/issues/4))

---

## Open Issue #4 — Plugin package system

- **Labels:** `roadmap`, `plugins`
- **Current status:**
  - Proof of concept (API 1, `live-activity` slot, `naarchy plugin` CLI, `t3-live` bundled example) shipped in PR #5 / `v0.5.1`.
  - Follow-up item `` `naarchy doctor` reports plugin problems `` is implemented in this adoption pass (`neon/naarchy-adoption`), along with stricter manifest/intermediate-directory permission validation (`O_NOFOLLOW`, bounded read, `chmod go-w` guidance) and a `Plugins` (`features.plugins`) toggle in native Preferences.
- **Remaining follow-up items keeping #4 open:**
  1. Hot reload: start/stop plugins when packages change without restarting Naarchy.
  2. Click actions on plugin activities (open URL or send verb on stdin).
  3. Home widget slot and dedicated plugin page listing every active item.
  4. Per-plugin Preferences UI (enable/disable individual plugins, live status, last log line).
  5. Optional sandboxing (`bubblewrap` / Landlock) for opt-in plugins.
  6. Plugin index / `naarchy plugin install <git url>` with pinned revisions and checksums.
- **Action:** Keep `#4` open as the roadmap tracking issue. Optionally post the draft comment below once `main` is updated.

---

## Draft comment for Issue #4 (do not post automatically)

> Progress update: `naarchy doctor` now inspects installed plugin packages (enabled, disabled, and invalid packages, plus `chmod go-w` remediation when permissions are too permissive) without modifying disk state, and native Preferences includes a toggle for `features.plugins`.
>
> Keeping this issue open for the remaining plugin roadmap items: hot reload, click actions, Home widget/plugin page, per-plugin Preferences status, optional sandboxing (`bubblewrap`/Landlock), and pinned git-URL installation.
