//! Plugin packages: small programs in any language that put live activities
//! on the island.
//!
//! A package is a directory `~/.config/naarchy/plugins/<name>/` holding a
//! `plugin.toml` manifest and an executable. Naarchy starts each enabled
//! package as a child process, says hello on stdin, and reads JSON lines from
//! stdout (see [`protocol`]). Plugins never run through a shell and can only
//! publish bounded text to the island live-activity slot; packages declaring
//! `sandbox = "strict"` (or all plugins when `plugins.require_sandbox = true`)
//! execute fail-closed inside `bubblewrap` (`bwrap`) with namespace, mount, FD,
//! and environment isolation (see [`sandbox`]).

pub mod cli;
pub mod host;
pub mod loader;
pub mod manifest;
pub mod protocol;
pub mod sandbox;

use protocol::Activity;
use std::path::{Path, PathBuf};

/// A package directory containing this file is skipped at startup and hot reload.
pub const DISABLED_MARKER: &str = ".disabled";
/// Maximum non-hidden top-level package directories scanned under `plugins/`.
pub const MAX_PLUGIN_ENTRIES: usize = 64;
/// Maximum simultaneously supervised plugins.
pub const MAX_ACTIVE_PLUGINS: usize = 32;

/// Checked plugins directory (`$XDG_CONFIG_HOME/naarchy/plugins` or
/// `~/.config/naarchy/plugins`). Returns `None` rather than falling back to `/tmp`.
pub(crate) fn plugins_dir_checked() -> Option<PathBuf> {
    crate::util::config_home().map(|dir| dir.join("naarchy/plugins"))
}

/// Display path for `naarchy plugin path` and `naarchy doctor`.
pub fn plugins_dir() -> PathBuf {
    plugins_dir_checked().unwrap_or_else(|| PathBuf::from("~/.config/naarchy/plugins"))
}

/// Validate the immediate parent of a plugin directory (`~/.config/naarchy` or
/// `~/.local/share/naarchy`): refuses symlinks, non-directories, and foreign
/// owners, while tolerating `0o775` on `umask 0002` distros.
pub(crate) fn check_parent_dir(dir: &Path) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let Some(parent) = dir.parent() else {
        return Ok(true);
    };
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "parent directory {} must be a real directory",
                    parent.display()
                ));
            }
            if meta.uid() != crate::util::current_uid() {
                return Err(format!(
                    "parent directory {} must be owned by you",
                    parent.display()
                ));
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot inspect {}: {error}", parent.display())),
    }
}

/// Validate the `plugins/` root directory itself (and its immediate parent).
/// Returns `Ok(false)` if missing, `Ok(true)` if a real private user-owned dir,
/// or `Err(reason)` if a symlink, non-directory, wrong owner, or group/world-writable.
pub(crate) fn check_root(root: &Path) -> Result<bool, String> {
    if !check_parent_dir(root)? {
        return Ok(false);
    }
    match std::fs::symlink_metadata(root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "plugins directory {} must be a real directory",
                    root.display()
                ));
            }
            if !manifest::private_enough(&meta) {
                return Err(manifest::permission_error("plugins directory", root));
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot inspect {}: {error}", root.display())),
    }
}

/// True only when `.disabled` is definitively absent (`NotFound`). A dangling
/// symlink or permission error fails closed (treated as disabled).
pub(crate) fn is_enabled_dir(dir: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(dir.join(DISABLED_MARKER)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// One directory entry under the plugins directory.
#[derive(Debug)]
pub struct Found {
    pub dir_name: String,
    pub enabled: bool,
    pub package: Result<manifest::Package, String>,
}

/// Validate `root` and discover up to [`MAX_PLUGIN_ENTRIES`] non-hidden
/// package directories, sorted by name.
pub(crate) fn discover_checked(root: &Path) -> Result<Vec<Found>, String> {
    if !check_root(root)? {
        return Ok(Vec::new());
    }
    let entries =
        std::fs::read_dir(root).map_err(|e| format!("cannot read {}: {e}", root.display()))?;
    let mut names: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let dir_name = entry.file_name().to_str()?.to_string();
            if dir_name.starts_with('.') {
                return None;
            }
            Some((dir_name, entry.path()))
        })
        .collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    names.truncate(MAX_PLUGIN_ENTRIES);

    let found = names
        .into_iter()
        .map(|(dir_name, dir)| {
            let package = manifest::load(&dir).and_then(|p| {
                if p.manifest.name == dir_name {
                    Ok(p)
                } else {
                    Err(format!(
                        "directory is {dir_name} but the manifest names {}",
                        p.manifest.name
                    ))
                }
            });
            Found {
                enabled: is_enabled_dir(&dir),
                dir_name,
                package,
            }
        })
        .collect();
    Ok(found)
}

/// Every package directory, sorted by name. Hidden entries are ignored.
#[cfg(test)]
pub fn discover(root: &Path) -> Vec<Found> {
    discover_checked(root).unwrap_or_default()
}

/// Discover runnable packages (capped at [`MAX_ACTIVE_PLUGINS`]) plus any
/// `(name, error)` diagnostics so callers can log warnings without spamming.
#[cfg(test)]
pub(crate) fn runnable_checked(root: &Path) -> (Vec<manifest::Package>, Vec<(String, String)>) {
    let found = match discover_checked(root) {
        Ok(found) => found,
        Err(error) => return (Vec::new(), vec![("<root>".to_string(), error)]),
    };
    let mut packages = Vec::new();
    let mut errors = Vec::new();
    for f in found {
        match f.package {
            Ok(p) if f.enabled => {
                if packages.len() < MAX_ACTIVE_PLUGINS {
                    packages.push(p);
                } else {
                    errors.push((
                        f.dir_name,
                        format!("limit of {MAX_ACTIVE_PLUGINS} active plugins reached"),
                    ));
                }
            }
            Ok(_) => {}
            Err(error) => errors.push((f.dir_name, error)),
        }
    }
    (packages, errors)
}

/// Packages the daemon should start; problems are logged, never fatal.
#[cfg(test)]
pub fn runnable(root: &Path) -> Vec<manifest::Package> {
    let (packages, errors) = runnable_checked(root);
    for (name, error) in errors {
        log::warn!("plugin {name} skipped: {error}");
    }
    packages
}

/// Live activities from every plugin. Main-thread state behind `Shared`.
#[derive(Debug, Default)]
pub struct Board {
    items: Vec<(String, Activity)>,
}

/// What the island shows for plugins right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headline {
    pub plugin: String,
    pub id: String,
    pub icon: String,
    pub text: String,
    /// Stable display summary without the 1 Hz elapsed ticker (for tooltips & screen readers).
    pub stable_label: String,
    pub priority: u8,
    /// Other activities not shown.
    pub more: usize,
    pub action: Option<protocol::Action>,
}

impl Board {
    pub fn apply(&mut self, update: host::Update) {
        match update {
            host::Update::Upsert { plugin, activity } => {
                if let Some(slot) = self
                    .items
                    .iter_mut()
                    .find(|(p, a)| *p == plugin && a.id == activity.id)
                {
                    slot.1 = activity;
                } else if self.items.iter().filter(|(p, _)| *p == plugin).count()
                    < protocol::MAX_ACTIVITIES_PER_PLUGIN
                {
                    self.items.push((plugin, activity));
                }
            }
            host::Update::Clear { plugin, id: None } => self.items.retain(|(p, _)| *p != plugin),
            host::Update::Clear {
                plugin,
                id: Some(id),
            } => self.items.retain(|(p, a)| !(*p == plugin && a.id == id)),
        }
    }

    pub fn clear_all(&mut self) {
        self.items.clear();
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Highest priority wins; ties go to the longest-running activity, then
    /// a stable plugin/id order so the island does not flicker between them.
    pub fn headline(&self, now: u64) -> Option<Headline> {
        let best = self.items.iter().max_by(|(pa, a), (pb, b)| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| {
                    b.started_at
                        .unwrap_or(u64::MAX)
                        .cmp(&a.started_at.unwrap_or(u64::MAX))
                })
                .then_with(|| pb.cmp(pa))
                .then_with(|| b.id.cmp(&a.id))
        })?;
        let a = &best.1;
        let mut stable_parts = vec![a.title.clone()];
        if !a.detail.is_empty() {
            stable_parts.push(a.detail.clone());
        }
        let stable_label = stable_parts.join(" · ");
        let mut parts = stable_parts;
        if let Some(start) = a.started_at {
            parts.push(protocol::elapsed_label(start, now));
        }
        Some(Headline {
            plugin: best.0.clone(),
            id: a.id.clone(),
            icon: if a.icon.is_empty() {
                "\u{f12e}".into() // nf-fa-puzzle_piece
            } else {
                a.icon.clone()
            },
            text: parts.join(" · "),
            stable_label,
            priority: a.priority,
            more: self.items.len() - 1,
            action: a.action.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::host::Update;
    use super::*;

    fn act(id: &str, priority: u8, started_at: Option<u64>) -> Activity {
        Activity {
            id: id.into(),
            icon: String::new(),
            title: format!("t-{id}"),
            detail: "running".into(),
            started_at,
            priority,
            action: None,
        }
    }

    fn up(plugin: &str, a: Activity) -> Update {
        Update::Upsert {
            plugin: plugin.into(),
            activity: a,
        }
    }

    #[test]
    fn headline_prefers_priority_then_oldest() {
        let mut board = Board::default();
        assert_eq!(board.headline(0), None);
        board.apply(up("p", act("new", 40, Some(900))));
        board.apply(up("p", act("old", 40, Some(100))));
        let h = board.headline(1000).unwrap();
        assert_eq!(h.plugin, "p");
        assert_eq!(h.id, "old");
        assert_eq!(h.text, "t-old · running · 15m");
        assert_eq!(h.stable_label, "t-old · running");
        assert_eq!(h.more, 1);
        assert_eq!(h.action, None);

        let mut urgent = act("urgent", 60, None);
        urgent.action = Some(protocol::Action::Url("https://example.com".into()));
        board.apply(up("q", urgent));
        let h2 = board.headline(1000).unwrap();
        assert_eq!(h2.plugin, "q");
        assert_eq!(h2.id, "urgent");
        assert_eq!(h2.text, "t-urgent · running");
        assert_eq!(
            h2.action,
            Some(protocol::Action::Url("https://example.com".into()))
        );

        // Replacing the same id with action=None clears the previous action cleanly.
        board.apply(up("q", act("urgent", 60, None)));
        assert_eq!(board.headline(1000).unwrap().action, None);
    }

    #[test]
    fn upsert_replaces_and_caps_per_plugin() {
        let mut board = Board::default();
        for i in 0..20 {
            board.apply(up("p", act(&i.to_string(), 40, None)));
        }
        board.apply(up("p", act("0", 40, None)));
        assert_eq!(board.items.len(), protocol::MAX_ACTIVITIES_PER_PLUGIN);
        board.apply(up("other", act("x", 40, None)));
        assert_eq!(board.items.len(), protocol::MAX_ACTIVITIES_PER_PLUGIN + 1);
    }

    #[test]
    fn clears_are_scoped_to_their_plugin() {
        let mut board = Board::default();
        board.apply(up("p", act("a", 40, None)));
        board.apply(up("q", act("a", 40, None)));
        board.apply(Update::Clear {
            plugin: "p".into(),
            id: Some("a".into()),
        });
        assert_eq!(board.items.len(), 1);
        board.apply(Update::Clear {
            plugin: "q".into(),
            id: None,
        });
        assert!(board.is_empty());
    }

    #[test]
    fn discovery_reports_bad_packages_root_perms_and_dangling_disabled() {
        use std::os::unix::fs::PermissionsExt;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let base =
            std::env::temp_dir().join(format!("naarchy-disc-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let root = base.join("plugins");
        let good = root.join("good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::create_dir_all(root.join("broken")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        for d in [&base, &root, &good, &root.join("broken")] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(
            good.join("plugin.toml"),
            "name = \"good\"\nversion = \"1\"\napi = 1\nexec = \"run\"\n",
        )
        .unwrap();
        std::fs::set_permissions(
            good.join("plugin.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::write(good.join("run"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(good.join("run"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let found = discover(&root);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].dir_name, "broken");
        assert!(found[0].package.is_err());
        assert!(found[1].package.is_ok());
        assert_eq!(runnable(&root).len(), 1);

        // Dangling .disabled symlink fails closed (disabled).
        std::os::unix::fs::symlink(root.join("missing"), good.join(DISABLED_MARKER)).unwrap();
        assert!(runnable(&root).is_empty());
        std::fs::remove_file(good.join(DISABLED_MARKER)).unwrap();

        // Regular .disabled disables cleanly.
        std::fs::write(good.join(DISABLED_MARKER), "").unwrap();
        assert!(runnable(&root).is_empty());
        std::fs::remove_file(good.join(DISABLED_MARKER)).unwrap();

        // Group-writable root fails closed and reports chmod go-w.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(discover_checked(&root).unwrap_err().contains("chmod go-w"));
        assert!(runnable(&root).is_empty());
    }
}
