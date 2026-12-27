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

pub(crate) mod archive;
pub mod cli;
pub mod host;
pub mod loader;
pub mod manifest;
pub mod protocol;
pub(crate) mod remote;
pub mod sandbox;

use protocol::{Activity, HomeWidget};
use std::cmp::Ordering;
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

/// Live activities and Home widgets from every plugin. Main-thread state behind `Shared`.
#[derive(Debug, Default)]
pub struct Board {
    items: Vec<(String, Activity)>,
    widgets: Vec<(String, HomeWidget)>,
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
    /// Other live activities not shown (never includes Home widgets).
    pub more: usize,
    pub action: Option<protocol::Action>,
}

/// One live activity formatted for the multi-activity drawer view at a timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityEntry {
    pub plugin: String,
    pub id: String,
    pub icon: String,
    pub title: String,
    pub detail: String,
    pub elapsed: Option<String>,
    /// Stable plain-text summary without the 1 Hz elapsed ticker.
    pub stable_label: String,
    pub priority: u8,
    pub urgent: bool,
    pub action: Option<protocol::Action>,
}

/// One Home widget card paired with its host-validated source plugin name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeWidgetEntry {
    pub plugin: String,
    pub widget: HomeWidget,
}

/// Shared deterministic comparator for live plugin activities used by BOTH the
/// island pill headline (`min_by`) and the multi-activity drawer (`sort_by`) so
/// the two views can never drift.
///
/// Most important activity sorts first (`Ordering::Less`):
/// 1. Higher `priority` (0..=100)
/// 2. Earlier `started_at` (longest-running first; `None` sorts after `Some`)
/// 3. Lexicographically smaller `plugin` name
/// 4. Lexicographically smaller activity `id`
pub fn cmp_activity_priority((pa, a): (&str, &Activity), (pb, b): (&str, &Activity)) -> Ordering {
    b.priority
        .cmp(&a.priority)
        .then_with(|| {
            a.started_at
                .unwrap_or(u64::MAX)
                .cmp(&b.started_at.unwrap_or(u64::MAX))
        })
        .then_with(|| pa.cmp(pb))
        .then_with(|| a.id.cmp(&b.id))
}

/// Strict total order for `slot = "home-widget"` cards on Home:
/// higher `priority` first, then lexicographically smaller `plugin` name.
pub fn cmp_widget_priority((pa, a): (&str, &HomeWidget), (pb, b): (&str, &HomeWidget)) -> Ordering {
    b.priority.cmp(&a.priority).then_with(|| pa.cmp(pb))
}

fn format_activity_entry(plugin: &str, a: &Activity, now: u64) -> ActivityEntry {
    let mut stable_parts = vec![a.title.clone()];
    if !a.detail.is_empty() {
        stable_parts.push(a.detail.clone());
    }
    let stable_label = stable_parts.join(" · ");
    let elapsed = a
        .started_at
        .map(|start| protocol::elapsed_label(start, now));
    ActivityEntry {
        plugin: plugin.to_string(),
        id: a.id.clone(),
        icon: if a.icon.is_empty() {
            "\u{f12e}".into() // nf-fa-puzzle_piece
        } else {
            a.icon.clone()
        },
        title: a.title.clone(),
        detail: a.detail.clone(),
        elapsed,
        stable_label,
        priority: a.priority,
        urgent: a.priority >= 50,
        action: a.action.clone(),
    }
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
            host::Update::UpsertWidget { plugin, widget } => {
                // Match by plugin name ONLY so rotating widget.id replaces in place
                // and updates succeed even at MAX_ACTIVE_PLUGINS.
                if let Some(slot) = self.widgets.iter_mut().find(|(p, _)| *p == plugin) {
                    slot.1 = widget;
                } else if self.widgets.len() < MAX_ACTIVE_PLUGINS {
                    self.widgets.push((plugin, widget));
                }
            }
            host::Update::Clear { plugin, id: None } => {
                self.items.retain(|(p, _)| *p != plugin);
                self.widgets.retain(|(p, _)| *p != plugin);
            }
            host::Update::Clear {
                plugin,
                id: Some(id),
            } => {
                self.items.retain(|(p, a)| !(*p == plugin && a.id == id));
                self.widgets.retain(|(p, w)| !(*p == plugin && w.id == id));
            }
        }
    }

    pub fn clear_all(&mut self) {
        self.items.clear();
        self.widgets.clear();
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.widgets.is_empty()
    }

    pub fn activity_count(&self) -> usize {
        self.items.len()
    }

    #[cfg(test)]
    pub fn has_widgets(&self) -> bool {
        !self.widgets.is_empty()
    }

    /// True if `(plugin, id, action)` currently exists in either an active live
    /// activity or an active Home widget row. Used to block stale/racing clicks
    /// after plugin clear, removal, slot reload, or sandbox policy refusal.
    pub fn has_active_action(&self, plugin: &str, id: &str, action: &protocol::Action) -> bool {
        let in_items = self
            .items
            .iter()
            .any(|(p, a)| p == plugin && a.id == id && a.action.as_ref() == Some(action));
        if in_items {
            return true;
        }
        self.widgets.iter().any(|(p, w)| {
            p == plugin
                && w.id == id
                && w.rows.iter().any(|row| row.action.as_ref() == Some(action))
        })
    }

    /// All active live activities across all running plugins, sorted by
    /// [`cmp_activity_priority`] (identical to [`Board::headline`]).
    pub fn sorted_activities(&self, now: u64) -> Vec<ActivityEntry> {
        let mut refs: Vec<(&str, &Activity)> =
            self.items.iter().map(|(p, a)| (p.as_str(), a)).collect();
        refs.sort_by(|a, b| cmp_activity_priority(*a, *b));
        refs.into_iter()
            .map(|(plugin, activity)| format_activity_entry(plugin, activity, now))
            .collect()
    }

    /// All active Home widget cards sorted deterministically by [`cmp_widget_priority`].
    pub fn sorted_widgets(&self) -> Vec<HomeWidgetEntry> {
        let mut refs: Vec<(&str, &HomeWidget)> =
            self.widgets.iter().map(|(p, w)| (p.as_str(), w)).collect();
        refs.sort_by(|a, b| cmp_widget_priority(*a, *b));
        refs.into_iter()
            .map(|(plugin, widget)| HomeWidgetEntry {
                plugin: plugin.to_string(),
                widget: widget.clone(),
            })
            .collect()
    }

    /// Highest priority wins; ties go to the longest-running activity, then
    /// a stable plugin/id order so the island does not flicker between them.
    pub fn headline(&self, now: u64) -> Option<Headline> {
        let (plugin, a) = self
            .items
            .iter()
            .min_by(|(pa, a), (pb, b)| cmp_activity_priority((pa, a), (pb, b)))?;
        let entry = format_activity_entry(plugin, a, now);
        let text = match &entry.elapsed {
            Some(elapsed) => format!("{} · {}", entry.stable_label, elapsed),
            None => entry.stable_label.clone(),
        };
        Some(Headline {
            plugin: entry.plugin,
            id: entry.id,
            icon: entry.icon,
            text,
            stable_label: entry.stable_label,
            priority: entry.priority,
            more: self.items.len().saturating_sub(1),
            action: entry.action,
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
    fn board_home_widgets_isolation_replacement_cleanup_and_sorting_parity() {
        let widget =
            |id: &str, title: &str, prio: u8, act: Option<protocol::Action>| protocol::HomeWidget {
                id: id.into(),
                icon: String::new(),
                title: title.into(),
                priority: prio,
                rows: vec![protocol::HomeWidgetRow {
                    key: "Status".into(),
                    value: "ok".into(),
                    action: act,
                }],
            };

        let mut board = Board::default();
        // Multi-plugin activities with priority, started_at, plugin, and id ties.
        board.apply(up("beta", act("b2", 40, Some(200))));
        board.apply(up("alpha", act("a2", 40, Some(200))));
        board.apply(up("alpha", act("a1", 40, Some(200))));
        board.apply(up("beta", act("b1", 40, Some(100))));
        board.apply(up("zeta", act("z1", 80, None)));
        board.apply(up("gamma", act("g1", 80, Some(500))));

        // Adding Home widgets MUST NOT affect headline() or +N overflow count.
        let url_act = protocol::Action::Url("https://example.com/sys".into());
        board.apply(Update::UpsertWidget {
            plugin: "sys".into(),
            widget: widget("w1", "System", 40, Some(url_act.clone())),
        });
        board.apply(Update::UpsertWidget {
            plugin: "deploy".into(),
            widget: widget("w2", "Deploy", 70, None),
        });
        assert!(board.has_widgets());
        assert!(board.has_active_action("sys", "w1", &url_act));
        assert!(!board.has_active_action("sys", "wrong-id", &url_act));

        // Exact parity between island headline() and drawer sorted_activities().
        let now = 1000;
        let all = board.sorted_activities(now);
        let head = board.headline(now).unwrap();
        assert_eq!(all.len(), 6);
        assert_eq!(head.more, all.len() - 1);
        assert_eq!(head.plugin, all[0].plugin);
        assert_eq!(head.id, all[0].id);
        assert_eq!(head.priority, all[0].priority);
        let order: Vec<(&str, &str)> = all
            .iter()
            .map(|e| (e.plugin.as_str(), e.id.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![
                ("gamma", "g1"), // prio 80, Some(500)
                ("zeta", "z1"),  // prio 80, None
                ("beta", "b1"),  // prio 40, Some(100)
                ("alpha", "a1"), // prio 40, Some(200), alpha < beta, a1 < a2
                ("alpha", "a2"),
                ("beta", "b2"),
            ]
        );

        // Home widgets sort deterministically: priority DESC, then plugin ASC.
        let widgets = board.sorted_widgets();
        assert_eq!(widgets.len(), 2);
        assert_eq!(widgets[0].plugin, "deploy");
        assert_eq!(widgets[1].plugin, "sys");

        // Rotating widget.id for the same plugin replaces in place (never creates a 2nd card),
        // even when at MAX_ACTIVE_PLUGINS.
        board.apply(Update::UpsertWidget {
            plugin: "sys".into(),
            widget: widget("w1-rotated", "System v2", 40, None),
        });
        assert_eq!(board.sorted_widgets().len(), 2);
        assert_eq!(board.sorted_widgets()[1].widget.title, "System v2");
        assert!(!board.has_active_action("sys", "w1", &url_act));

        // Clear with non-matching id keeps widget; matching id clears only that plugin's widget.
        board.apply(Update::Clear {
            plugin: "sys".into(),
            id: Some("other".into()),
        });
        assert_eq!(board.sorted_widgets().len(), 2);
        board.apply(Update::Clear {
            plugin: "sys".into(),
            id: Some("w1-rotated".into()),
        });
        assert_eq!(board.sorted_widgets().len(), 1);
        assert_eq!(board.sorted_widgets()[0].plugin, "deploy");

        // Fill up to MAX_ACTIVE_PLUGINS and verify in-place replacement still works while extra is capped.
        for i in 0..MAX_ACTIVE_PLUGINS + 5 {
            board.apply(Update::UpsertWidget {
                plugin: format!("p{i:02}"),
                widget: widget("w", "Card", 40, None),
            });
        }
        assert_eq!(board.sorted_widgets().len(), MAX_ACTIVE_PLUGINS);
        board.apply(Update::UpsertWidget {
            plugin: "deploy".into(),
            widget: widget("w2-new", "Deploy Updated", 90, None),
        });
        assert_eq!(board.sorted_widgets()[0].widget.title, "Deploy Updated");

        // clear_all() clears BOTH activities and Home widgets.
        board.clear_all();
        assert!(board.is_empty());
        assert!(!board.has_widgets());
        assert_eq!(board.headline(now), None);
        assert!(board.sorted_activities(now).is_empty());
        assert!(board.sorted_widgets().is_empty());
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
