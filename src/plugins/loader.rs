//! Dynamic plugin package loader: keeps [`Host`] synchronized with
//! `~/.config/naarchy/plugins/` without restarting Naarchy.
//!
//! Runs on a single lightweight `naarchy-plugin-loader` thread owned by `App`.
//! - When `features.plugins = false`, blocks on `rx.recv()` (0 idle wakeups/sec).
//! - When `features.plugins = true`, takes a strictly 1-level non-recursive
//!   [`DirectorySnapshot`] every 2 seconds (1-`lstat` empty/missing fast path,
//!   ignoring `.`-prefixed staging directories and omitting package `dir.mtime`
//!   so Python `__pycache__` writes never cause spurious reloads).
//! - Coalesces `Verb::PluginReload` bursts with a 250ms trailing-edge cooldown,
//!   signaling any attached `SyncSender<()>` acks only after reconcile finishes.

use super::host::{FileStamp, Host, Sink};
use super::manifest;
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_RELOAD_COOLDOWN: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirIdentity {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
}

impl DirIdentity {
    fn from_meta(m: &std::fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode(),
            uid: m.uid(),
        }
    }

    fn of(path: &Path) -> Option<Self> {
        std::fs::symlink_metadata(path)
            .ok()
            .map(|m| Self::from_meta(&m))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EntrySnapshot {
    name: String,
    dir: DirIdentity,
    disabled: Option<FileStamp>,
    manifest: Option<FileStamp>,
    exec_rel: Option<PathBuf>,
    exec_parents: Vec<Option<DirIdentity>>,
    exec_file: Option<FileStamp>,
}

/// Cheap, strictly non-recursive snapshot of `plugins_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DirectorySnapshot {
    Missing,
    Unreadable(Option<DirIdentity>),
    Empty {
        root: DirIdentity,
        mtime: (i64, i64),
    },
    Populated {
        root: DirIdentity,
        entries: Vec<EntrySnapshot>,
    },
}

impl DirectorySnapshot {
    fn capture(root: &Path, prev: Option<&Self>) -> Self {
        match super::check_parent_dir(root) {
            Ok(true) => {}
            Ok(false) => return Self::Missing,
            Err(_) => return Self::Unreadable(None),
        }
        let meta = match std::fs::symlink_metadata(root) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::Missing,
            Err(_) => return Self::Unreadable(None),
        };
        let root_id = DirIdentity::from_meta(&meta);
        if meta.file_type().is_symlink() || !meta.is_dir() || !manifest::private_enough(&meta) {
            return Self::Unreadable(Some(root_id));
        }
        let mtime = (meta.mtime(), meta.mtime_nsec());
        // 1-lstat fast path when `plugins/` was previously empty and root metadata is unchanged.
        if let Some(Self::Empty {
            root: prev_root,
            mtime: prev_mtime,
        }) = prev
        {
            if prev_root == &root_id && prev_mtime == &mtime {
                return Self::Empty {
                    root: root_id,
                    mtime,
                };
            }
        }

        let Ok(read_dir) = std::fs::read_dir(root) else {
            return Self::Unreadable(Some(root_id));
        };
        let mut dirs: Vec<(String, PathBuf)> = Vec::new();
        for entry in read_dir.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if let Ok(ft) = entry.file_type() {
                if !ft.is_dir() {
                    continue;
                }
            }
            dirs.push((name, entry.path()));
        }
        if dirs.is_empty() {
            return Self::Empty {
                root: root_id,
                mtime,
            };
        }
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        dirs.truncate(super::MAX_PLUGIN_ENTRIES);

        let prev_entries = match prev {
            Some(Self::Populated { entries, .. }) => entries.as_slice(),
            _ => &[],
        };

        let mut entries = Vec::with_capacity(dirs.len());
        for (name, dir_path) in dirs {
            let Ok(dir_meta) = std::fs::symlink_metadata(&dir_path) else {
                continue;
            };
            if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
                continue;
            }
            let disabled = FileStamp::of(&dir_path.join(super::DISABLED_MARKER));
            let manifest_stamp = FileStamp::of(&dir_path.join(manifest::MANIFEST_FILE));
            let prev_entry = prev_entries
                .binary_search_by(|e| e.name.as_str().cmp(name.as_str()))
                .ok()
                .map(|idx| &prev_entries[idx]);
            // Stat-only steady-state polling: only open/parse plugin.toml when its stamp changed.
            let exec_rel = if manifest_stamp.is_none() {
                None
            } else if prev_entry.is_some_and(|e| e.manifest == manifest_stamp) {
                prev_entry.and_then(|e| e.exec_rel.clone())
            } else {
                manifest::peek_exec_rel(&dir_path)
            };
            let mut exec_parents = Vec::new();
            let mut exec_file = None;
            if let Some(rel_exec) = exec_rel.as_deref() {
                let parts: Vec<_> = rel_exec
                    .components()
                    .filter_map(|c| match c {
                        Component::Normal(part) => Some(part),
                        _ => None,
                    })
                    .collect();
                let mut cursor = dir_path.clone();
                for (idx, part) in parts.iter().enumerate() {
                    cursor.push(part);
                    if idx + 1 == parts.len() {
                        exec_file = FileStamp::of(&cursor);
                    } else {
                        exec_parents.push(DirIdentity::of(&cursor));
                    }
                }
            }
            entries.push(EntrySnapshot {
                name,
                dir: DirIdentity::from_meta(&dir_meta),
                disabled,
                manifest: manifest_stamp,
                exec_rel,
                exec_parents,
                exec_file,
            });
        }
        Self::Populated {
            root: root_id,
            entries,
        }
    }
}

/// Synchronous core driving [`DirectorySnapshot`] diffing and [`Host::reconcile`].
/// Exposed to tests for deterministic millisecond verification without sleeps.
pub(crate) struct LoaderCore {
    plugins_dir: PathBuf,
    host: Host,
    enabled: bool,
    last_snapshot: Option<DirectorySnapshot>,
    last_errors: HashMap<String, String>,
}

impl LoaderCore {
    pub(crate) fn new(plugins_dir: PathBuf, data_root: PathBuf, sink: Sink, enabled: bool) -> Self {
        Self {
            plugins_dir,
            host: Host::new(data_root, sink),
            enabled,
            last_snapshot: None,
            last_errors: HashMap::new(),
        }
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.force_reconcile(false);
        } else {
            self.last_snapshot = None;
            self.last_errors.clear();
            self.host.reconcile(Vec::new(), false);
        }
    }

    /// Capture snapshot first, then reconcile only if directory metadata changed.
    pub(crate) fn poll_once(&mut self) -> bool {
        if !self.enabled {
            return false;
        }
        let snap = DirectorySnapshot::capture(&self.plugins_dir, self.last_snapshot.as_ref());
        if self.last_snapshot.as_ref() == Some(&snap) {
            return false;
        }
        self.last_snapshot = Some(snap);
        self.scan_and_reconcile(false);
        true
    }

    /// Force a full scan + reconcile (used on initial start, `SetEnabled(true)`,
    /// and explicit `Verb::PluginReload`). Captures snapshot *before* scanning so
    /// concurrent mid-scan edits are never lost.
    pub(crate) fn force_reconcile(&mut self, restart_exited: bool) {
        if !self.enabled {
            return;
        }
        let snap = DirectorySnapshot::capture(&self.plugins_dir, None);
        self.last_snapshot = Some(snap);
        self.scan_and_reconcile(restart_exited);
    }

    fn scan_and_reconcile(&mut self, restart_exited: bool) {
        let (packages, errors) = super::runnable_checked(&self.plugins_dir);
        let mut next_errors = HashMap::with_capacity(errors.len());
        for (name, err) in errors {
            if self.last_errors.get(&name) != Some(&err) {
                log::warn!(
                    "plugin {} skipped: {}",
                    sanitize_log_text(&name),
                    sanitize_log_text(&err)
                );
            }
            next_errors.insert(name, err);
        }
        self.last_errors = next_errors;
        self.host.reconcile(packages, restart_exited);
    }

    pub(crate) fn shutdown(&mut self) {
        self.host.shutdown();
    }
}

fn sanitize_log_text(input: &str) -> String {
    input
        .chars()
        .take(512)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

enum LoaderCmd {
    SetEnabled(bool),
    Reload(Option<mpsc::SyncSender<()>>),
    Shutdown,
}

/// Background plugin hot-reload manager owned by [`crate::app::App`].
pub struct PluginLoader {
    tx: mpsc::Sender<LoaderCmd>,
    thread: Option<JoinHandle<()>>,
}

impl PluginLoader {
    /// Start the daemon plugin loader. Returns `None` if neither XDG dir nor `HOME`
    /// is an absolute path (fails closed rather than touching `/tmp`).
    pub fn start(enabled: bool, event_tx: crate::services::EventTx) -> Option<Self> {
        let plugins_dir = super::plugins_dir_checked()?;
        let data_root = super::host::data_root_checked()?;
        let tx = std::sync::Mutex::new(event_tx);
        let sink: Sink = std::sync::Arc::new(move |update| {
            if let Ok(tx) = tx.lock() {
                tx.send(crate::services::Event::Plugin(update));
            }
        });
        Self::start_in(
            plugins_dir,
            data_root,
            enabled,
            sink,
            DEFAULT_POLL_INTERVAL,
            DEFAULT_RELOAD_COOLDOWN,
        )
    }

    pub(crate) fn start_in(
        plugins_dir: PathBuf,
        data_root: PathBuf,
        enabled: bool,
        sink: Sink,
        poll_interval: Duration,
        reload_cooldown: Duration,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<LoaderCmd>();
        let thread = match std::thread::Builder::new()
            .name("naarchy-plugin-loader".into())
            .spawn(move || {
                run_loop(
                    LoaderCore::new(plugins_dir, data_root, sink, enabled),
                    rx,
                    poll_interval,
                    reload_cooldown,
                );
            }) {
            Ok(handle) => handle,
            Err(error) => {
                log::warn!("could not start plugin loader: {error}");
                return None;
            }
        };
        Some(Self {
            tx,
            thread: Some(thread),
        })
    }

    pub fn set_enabled(&self, enabled: bool) {
        let _ = self.tx.send(LoaderCmd::SetEnabled(enabled));
    }

    pub fn reload(&self, ack: Option<mpsc::SyncSender<()>>) {
        let _ = self.tx.send(LoaderCmd::Reload(ack));
    }

    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        let _ = self.tx.send(LoaderCmd::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PluginLoader {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn flush_acks(acks: &mut Vec<mpsc::SyncSender<()>>) {
    for ack in acks.drain(..) {
        let _ = ack.try_send(());
    }
}

fn run_loop(
    mut core: LoaderCore,
    rx: mpsc::Receiver<LoaderCmd>,
    poll_interval: Duration,
    reload_cooldown: Duration,
) {
    let mut last_reload: Option<Instant> = None;
    let mut pending_reload: Option<Instant> = None;
    let mut pending_acks: Vec<mpsc::SyncSender<()>> = Vec::new();

    if core.enabled {
        core.force_reconcile(false);
        last_reload = Some(Instant::now());
    }

    loop {
        let cmd = if !core.enabled {
            // Disabled: block indefinitely with 0 idle wakeups/sec.
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        } else {
            let wait = if let Some(at) = pending_reload {
                at.saturating_duration_since(Instant::now())
                    .min(poll_interval)
            } else {
                poll_interval
            };
            match rx.recv_timeout(wait) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };

        match cmd {
            Some(LoaderCmd::Shutdown) => {
                core.shutdown();
                pending_acks.clear();
                return;
            }
            Some(LoaderCmd::SetEnabled(enabled)) => {
                if !enabled {
                    pending_reload = None;
                }
                core.set_enabled(enabled);
                if enabled {
                    last_reload = Some(Instant::now());
                } else {
                    flush_acks(&mut pending_acks);
                }
            }
            Some(LoaderCmd::Reload(ack)) => {
                if !core.enabled {
                    if let Some(ack) = ack {
                        let _ = ack.try_send(());
                    }
                    continue;
                }
                if let Some(ack) = ack {
                    pending_acks.push(ack);
                }
                let now = Instant::now();
                let due = last_reload
                    .map(|prev| prev + reload_cooldown)
                    .filter(|&target| target > now);
                if let Some(target) = due {
                    pending_reload = Some(target);
                } else {
                    pending_reload = None;
                    core.force_reconcile(true);
                    last_reload = Some(Instant::now());
                    flush_acks(&mut pending_acks);
                }
            }
            None => {
                if let Some(at) = pending_reload {
                    if Instant::now() >= at {
                        pending_reload = None;
                        core.force_reconcile(true);
                        last_reload = Some(Instant::now());
                        flush_acks(&mut pending_acks);
                        continue;
                    }
                }
                core.poll_once();
            }
        }
    }

    core.shutdown();
    pending_acks.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::host::Update;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(
                self.0.join("plugins"),
                std::fs::Permissions::from_mode(0o700),
            );
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn install_fixture(root: &Path, name: &str, body: &str) {
        std::fs::create_dir_all(root).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(dir.join("bin"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let manifest_path = dir.join("plugin.toml");
        std::fs::write(
            &manifest_path,
            format!(
                "name = \"{name}\"\nversion = \"1\"\napi = 1\nexec = \"bin/run\"\nrestart = \"never\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let prog = dir.join("bin/run");
        std::fs::write(&prog, body).unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn loader_core_discovers_hot_install_disable_chmod_fix_invalidation_and_removal() {
        let base =
            std::env::temp_dir().join(format!("naarchy-ldr-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let plugins = base.join("plugins");
        let data = base.join("data");

        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u| {
            let _ = tx.lock().unwrap().send(u);
        });

        // Start with non-existent plugins_dir.
        let mut core = LoaderCore::new(plugins.clone(), data, sink, true);
        assert!(core.poll_once()); // Missing recorded.
        assert!(!core.poll_once()); // Unchanged missing fast-path.

        // Install plugin live -> poll_once starts it immediately.
        let script_v1 = "#!/bin/sh\nread hello\nprintf '{\"type\":\"activity\",\"id\":\"a\",\"title\":\"v1\",\"detail\":\"'\"$$\"'\"}\\n'\nread _eof\n";
        install_fixture(&plugins, "demo", script_v1);
        assert!(core.poll_once());
        let pid1 = match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Update::Upsert { plugin, activity } => {
                assert_eq!(plugin, "demo");
                assert_eq!(activity.title, "v1");
                activity.detail
            }
            other => panic!("unexpected {other:?}"),
        };
        assert!(!core.poll_once());

        // Writing runtime __pycache__ inside demo/ or demo/bin/ does NOT trigger spurious reload.
        std::fs::create_dir_all(plugins.join("demo/__pycache__")).unwrap();
        std::fs::create_dir_all(plugins.join("demo/bin/__pycache__")).unwrap();
        assert!(!core.poll_once());

        // Disable via .disabled -> stops & clears immediately.
        std::fs::write(plugins.join("demo/.disabled"), b"").unwrap();
        assert!(core.poll_once());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Clear {
                plugin: "demo".into(),
                id: None
            }
        );

        // Re-enable -> starts again.
        std::fs::remove_file(plugins.join("demo/.disabled")).unwrap();
        assert!(core.poll_once());
        let pid2 = match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Update::Upsert { activity, .. } => activity.detail,
            other => panic!("unexpected {other:?}"),
        };
        assert_ne!(pid1, pid2);

        // Invalidate permissions (chmod 664 plugin.toml) -> stops running plugin & clears.
        std::fs::set_permissions(
            plugins.join("demo/plugin.toml"),
            std::fs::Permissions::from_mode(0o664),
        )
        .unwrap();
        assert!(core.poll_once());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Clear {
                plugin: "demo".into(),
                id: None
            }
        );

        // Fix chmod 600 plugin.toml + chmod 644 bin/run -> still invalid, then chmod 700 bin/run recovers!
        std::fs::set_permissions(
            plugins.join("demo/bin/run"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        std::fs::set_permissions(
            plugins.join("demo/plugin.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert!(core.poll_once());
        assert!(rx.try_recv().is_err());

        std::fs::set_permissions(
            plugins.join("demo/bin/run"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        assert!(core.poll_once());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Upsert { ref plugin, .. } if plugin == "demo"
        ));

        // Making plugins/ root group-writable stops running plugins; restoring 0o700 recovers live.
        std::fs::set_permissions(&plugins, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(core.poll_once());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Clear {
                plugin: "demo".into(),
                id: None
            }
        );
        std::fs::set_permissions(&plugins, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(core.poll_once());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Upsert { ref plugin, .. } if plugin == "demo"
        ));

        // Live removal stops and clears.
        std::fs::remove_dir_all(plugins.join("demo")).unwrap();
        assert!(core.poll_once());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Clear {
                plugin: "demo".into(),
                id: None
            }
        );
        core.shutdown();
    }

    #[test]
    fn plugin_loader_honors_disabled_state_and_coalesces_trailing_reloads_with_ack() {
        let base =
            std::env::temp_dir().join(format!("naarchy-lth-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let plugins = base.join("plugins");
        let data = base.join("data");
        let script = "#!/bin/sh\nread hello\nprintf '{\"type\":\"activity\",\"id\":\"a\",\"title\":\"live\"}\\n'\nread _eof\n";
        install_fixture(&plugins, "demo", script);

        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u| {
            let _ = tx.lock().unwrap().send(u);
        });

        // Start disabled with long poll interval so reloads are solely driven by IPC/set_enabled.
        let loader = PluginLoader::start_in(
            plugins.clone(),
            data,
            false,
            sink,
            Duration::from_secs(60),
            Duration::from_millis(120),
        )
        .unwrap();
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        loader.reload(Some(ack_tx));
        ack_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(rx.try_recv().is_err());

        // Enable live -> plugin starts.
        loader.set_enabled(true);
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Upsert { ref plugin, .. } if plugin == "demo"
        ));

        // Reload #1 settles last_reload; then burst of TWO reloads inside cooldown coalesces trailing-edge.
        let (ack1_tx, ack1_rx) = mpsc::sync_channel(1);
        loader.reload(Some(ack1_tx));
        ack1_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        std::fs::write(plugins.join("demo/.disabled"), b"").unwrap();
        let (ack2_tx, ack2_rx) = mpsc::sync_channel(1);
        let (ack3_tx, ack3_rx) = mpsc::sync_channel(1);
        loader.reload(Some(ack2_tx));
        loader.reload(Some(ack3_tx));
        assert!(
            ack2_rx.try_recv().is_err(),
            "burst reload within cooldown must defer to trailing edge"
        );
        ack2_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        ack3_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Clear {
                plugin: "demo".into(),
                id: None
            }
        );

        // Re-enable, then disable via live features.plugins=false toggle -> stops plugin & emits Clear.
        std::fs::remove_file(plugins.join("demo/.disabled")).unwrap();
        let (ack4_tx, ack4_rx) = mpsc::sync_channel(1);
        loader.reload(Some(ack4_tx));
        ack4_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Upsert { ref plugin, .. } if plugin == "demo"
        ));
        loader.set_enabled(false);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Clear {
                plugin: "demo".into(),
                id: None
            }
        );

        loader.shutdown();
    }
}
