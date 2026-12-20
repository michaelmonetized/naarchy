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
//! - Handles off-GTK-thread API 2 `invoke` delivery, per-plugin `.disabled`
//!   toggles, and cached live status inventory for native Preferences.

use super::host::{FileStamp, Host, InvokeOutcome, RuntimeStatus, Sink, StatusNotify};
use super::manifest::{self, Permission, SandboxMode, Slot};
use super::protocol::{sanitize_status_line, MAX_STATUS_LOG_CHARS};
use super::sandbox::{self, SandboxDecision, SandboxProbe, SandboxRuntime};
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_RELOAD_COOLDOWN: Duration = Duration::from_millis(250);

/// Live per-package status displayed in native Preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRunState {
    Running,
    Disabled,
    Stopped,
    Blocked,
    Invalid,
}

impl PluginRunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Disabled => "Disabled",
            Self::Stopped => "Stopped",
            Self::Blocked => "Sandbox blocked",
            Self::Invalid => "Invalid",
        }
    }
}

/// Sanitized snapshot of one discovered plugin package + live supervisor state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSummary {
    pub name: String,
    pub version: Option<String>,
    pub description: String,
    pub api: Option<u32>,
    pub slot: Option<Slot>,
    pub sandbox: Option<SandboxMode>,
    pub permissions: Vec<Permission>,
    pub enabled: bool,
    pub state: PluginRunState,
    pub last_log: Option<String>,
}

/// Complete sanitized plugin inventory for Preferences UI (read without disk I/O on GTK).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginInventory {
    pub plugins_enabled: bool,
    pub require_sandbox: bool,
    pub sandbox_available: bool,
    pub sandbox_error: Option<String>,
    pub root_error: Option<String>,
    pub plugins: Vec<PluginSummary>,
}

#[derive(Debug, Clone)]
struct DiscoveredEntry {
    name: String,
    version: Option<String>,
    description: String,
    api: Option<u32>,
    slot: Option<Slot>,
    sandbox: Option<SandboxMode>,
    permissions: Vec<Permission>,
    enabled: bool,
    invalid_error: Option<String>,
    blocked_error: Option<String>,
    limit_error: Option<String>,
}

#[derive(Debug, Clone)]
struct CachedDiscovery {
    plugins_enabled: bool,
    require_sandbox: bool,
    sandbox_available: bool,
    sandbox_error: Option<String>,
    entries: Result<Vec<DiscoveredEntry>, String>,
}

impl Default for CachedDiscovery {
    fn default() -> Self {
        Self {
            plugins_enabled: false,
            require_sandbox: false,
            sandbox_available: true,
            sandbox_error: None,
            entries: Ok(Vec::new()),
        }
    }
}

fn build_inventory(
    discovery: &CachedDiscovery,
    runtime: &HashMap<String, RuntimeStatus>,
) -> PluginInventory {
    let plugins_enabled = discovery.plugins_enabled;
    match &discovery.entries {
        Err(err) => PluginInventory {
            plugins_enabled,
            require_sandbox: discovery.require_sandbox,
            sandbox_available: discovery.sandbox_available,
            sandbox_error: discovery.sandbox_error.clone(),
            root_error: Some(err.clone()),
            plugins: Vec::new(),
        },
        Ok(entries) => {
            let plugins = entries
                .iter()
                .map(|entry| {
                    // Strict precedence: Invalid > Disabled > !plugins_enabled (Stopped) > Blocked > Running > Stopped
                    let (state, last_log) = if let Some(err) = &entry.invalid_error {
                        (PluginRunState::Invalid, Some(err.clone()))
                    } else if !entry.enabled {
                        (PluginRunState::Disabled, None)
                    } else if !plugins_enabled {
                        (PluginRunState::Stopped, None)
                    } else if let Some(err) = &entry.blocked_error {
                        (PluginRunState::Blocked, Some(err.clone()))
                    } else if let Some(rt) = runtime.get(&entry.name) {
                        if rt.blocked {
                            (PluginRunState::Blocked, rt.last_log.clone())
                        } else if rt.running {
                            (PluginRunState::Running, rt.last_log.clone())
                        } else {
                            (
                                PluginRunState::Stopped,
                                rt.last_log.clone().or_else(|| entry.limit_error.clone()),
                            )
                        }
                    } else {
                        (PluginRunState::Stopped, entry.limit_error.clone())
                    };
                    PluginSummary {
                        name: entry.name.clone(),
                        version: entry.version.clone(),
                        description: entry.description.clone(),
                        api: entry.api,
                        slot: entry.slot,
                        sandbox: entry.sandbox,
                        permissions: entry.permissions.clone(),
                        enabled: entry.enabled,
                        state,
                        last_log,
                    }
                })
                .collect();
            PluginInventory {
                plugins_enabled,
                require_sandbox: discovery.require_sandbox,
                sandbox_available: discovery.sandbox_available,
                sandbox_error: discovery.sandbox_error.clone(),
                root_error: None,
                plugins,
            }
        }
    }
}

struct DiscoveryScan {
    entries: Result<Vec<DiscoveredEntry>, String>,
    packages: Vec<manifest::Package>,
    errors: Vec<(String, String)>,
    sandbox_available: bool,
    sandbox_error: Option<String>,
}

fn discover_entries(
    root: &Path,
    plugins_enabled: bool,
    require_sandbox: bool,
    sandbox_probe: &SandboxProbe,
    fresh_probe: bool,
    cached_runtime: &mut Option<SandboxRuntime>,
) -> DiscoveryScan {
    let found = match super::discover_checked(root) {
        Ok(found) => found,
        Err(error) => {
            let clean = sanitize_status_line(&error, MAX_STATUS_LOG_CHARS);
            return DiscoveryScan {
                entries: Err(clean),
                packages: Vec::new(),
                errors: vec![("<root>".to_string(), error)],
                sandbox_available: cached_runtime
                    .as_ref()
                    .map(SandboxRuntime::is_available)
                    .unwrap_or(true),
                sandbox_error: cached_runtime
                    .as_ref()
                    .and_then(SandboxRuntime::unavailable_reason)
                    .map(|r| sanitize_status_line(r, MAX_STATUS_LOG_CHARS)),
            };
        }
    };

    let has_strict_enabled = found.iter().any(|f| {
        f.enabled
            && f.package
                .as_ref()
                .is_ok_and(|p| p.manifest.sandbox == SandboxMode::Strict)
    });
    if fresh_probe && plugins_enabled && (require_sandbox || has_strict_enabled) {
        *cached_runtime = Some(sandbox_probe.probe());
    }
    let sandbox_available = cached_runtime
        .as_ref()
        .map(SandboxRuntime::is_available)
        .unwrap_or(true);
    let sandbox_error = cached_runtime
        .as_ref()
        .and_then(SandboxRuntime::unavailable_reason)
        .map(|r| sanitize_status_line(r, MAX_STATUS_LOG_CHARS))
        .filter(|s| !s.is_empty());

    let mut entries = Vec::with_capacity(found.len());
    let mut packages = Vec::new();
    let mut errors = Vec::new();
    for f in found {
        match f.package {
            Ok(p) => {
                let name = sanitize_status_line(&p.manifest.name, 64);
                let version =
                    Some(sanitize_status_line(&p.manifest.version, 32)).filter(|v| !v.is_empty());
                let description =
                    sanitize_status_line(&p.manifest.description, MAX_STATUS_LOG_CHARS);
                let api = Some(p.manifest.api);
                let slot = Some(p.manifest.slot);
                let sandbox_mode = p.manifest.sandbox;
                let permissions = p.manifest.permissions.clone();
                let mut blocked_error = None;
                let mut limit_error = None;
                if f.enabled && plugins_enabled {
                    let decision = match (sandbox_mode, cached_runtime.as_ref()) {
                        (SandboxMode::None, _) => sandbox::evaluate_policy(
                            SandboxMode::None,
                            require_sandbox,
                            &SandboxRuntime::Unavailable {
                                reason: String::new(),
                            },
                        ),
                        (SandboxMode::Strict, Some(rt)) => {
                            sandbox::evaluate_policy(SandboxMode::Strict, require_sandbox, rt)
                        }
                        // Cold-cache read-only refresh before reconcile has probed bwrap:
                        // do not falsely mark a newly-dropped strict package Blocked.
                        (SandboxMode::Strict, None) => SandboxDecision::Unsandboxed,
                    };
                    match decision {
                        SandboxDecision::Refused(reason) => {
                            let clean = sanitize_status_line(&reason, MAX_STATUS_LOG_CHARS);
                            errors.push((f.dir_name.clone(), reason));
                            blocked_error = Some(clean);
                        }
                        SandboxDecision::Unsandboxed | SandboxDecision::Sandboxed { .. } => {
                            if packages.len() < super::MAX_ACTIVE_PLUGINS {
                                packages.push(p);
                            } else {
                                let msg = format!(
                                    "limit of {} active plugins reached",
                                    super::MAX_ACTIVE_PLUGINS
                                );
                                errors.push((f.dir_name.clone(), msg.clone()));
                                limit_error = Some(msg);
                            }
                        }
                    }
                }
                entries.push(DiscoveredEntry {
                    name,
                    version,
                    description,
                    api,
                    slot,
                    sandbox: Some(sandbox_mode),
                    permissions,
                    enabled: f.enabled,
                    invalid_error: None,
                    blocked_error,
                    limit_error,
                });
            }
            Err(error) => {
                let clean_name = sanitize_status_line(&f.dir_name, 64);
                let clean_err = sanitize_status_line(&error, MAX_STATUS_LOG_CHARS);
                errors.push((f.dir_name, error));
                entries.push(DiscoveredEntry {
                    name: if clean_name.is_empty() {
                        "plugin".into()
                    } else {
                        clean_name
                    },
                    version: None,
                    description: String::new(),
                    api: None,
                    slot: None,
                    sandbox: None,
                    permissions: Vec::new(),
                    enabled: f.enabled,
                    invalid_error: Some(if clean_err.is_empty() {
                        "invalid plugin package".into()
                    } else {
                        clean_err
                    }),
                    blocked_error: None,
                    limit_error: None,
                });
            }
        }
    }
    DiscoveryScan {
        entries: Ok(entries),
        packages,
        errors,
        sandbox_available,
        sandbox_error,
    }
}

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
    require_sandbox: bool,
    sandbox_probe: SandboxProbe,
    last_sandbox_runtime: Option<SandboxRuntime>,
    last_snapshot: Option<DirectorySnapshot>,
    last_errors: HashMap<String, String>,
    discovery: Arc<Mutex<CachedDiscovery>>,
    status_notify: Option<StatusNotify>,
}

impl LoaderCore {
    #[cfg(test)]
    pub(crate) fn new(plugins_dir: PathBuf, data_root: PathBuf, sink: Sink, enabled: bool) -> Self {
        let discovery = Arc::new(Mutex::new(CachedDiscovery {
            plugins_enabled: enabled,
            ..CachedDiscovery::default()
        }));
        Self::with_shared(
            plugins_dir,
            data_root,
            sink,
            enabled,
            false,
            SandboxProbe::system(),
            discovery,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_shared(
        plugins_dir: PathBuf,
        data_root: PathBuf,
        sink: Sink,
        enabled: bool,
        require_sandbox: bool,
        sandbox_probe: SandboxProbe,
        discovery: Arc<Mutex<CachedDiscovery>>,
        status_notify: Option<StatusNotify>,
    ) -> Self {
        Self {
            plugins_dir,
            host: Host::new_with_policy(
                data_root,
                sink,
                status_notify.clone(),
                require_sandbox,
                sandbox_probe.clone(),
            ),
            enabled,
            require_sandbox,
            sandbox_probe,
            last_sandbox_runtime: None,
            last_snapshot: None,
            last_errors: HashMap::new(),
            discovery,
            status_notify,
        }
    }

    fn notify_status(&self) {
        if let Some(notify) = &self.status_notify {
            notify();
        }
    }

    /// Atomically apply both `features.plugins` and `plugins.require_sandbox`
    /// so simultaneous config edits can never open a fail-open window.
    pub(crate) fn set_policy(&mut self, enabled: bool, require_sandbox: bool) {
        if self.enabled == enabled && self.require_sandbox == require_sandbox {
            return;
        }
        self.enabled = enabled;
        self.require_sandbox = require_sandbox;
        self.host.set_require_sandbox(require_sandbox);
        if enabled {
            self.force_reconcile(false);
        } else {
            self.last_snapshot = None;
            self.last_errors.clear();
            self.host.reconcile_with_runtime(Vec::new(), false, None);
            self.refresh_discovery_only();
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

    /// Force a full scan + reconcile (used on initial start, `SetPolicy`,
    /// and explicit `Verb::PluginReload`). Captures snapshot *before* scanning so
    /// concurrent mid-scan edits are never lost.
    pub(crate) fn force_reconcile(&mut self, restart_exited: bool) {
        if !self.enabled {
            self.refresh_discovery_only();
            return;
        }
        let snap = DirectorySnapshot::capture(&self.plugins_dir, None);
        self.last_snapshot = Some(snap);
        self.scan_and_reconcile(restart_exited);
    }

    /// Read-only discovery scan (starts zero plugins and spawns zero `bwrap` probes;
    /// preserves cached sandbox status when Preferences opens).
    pub(crate) fn refresh_discovery_only(&mut self) {
        let scan = discover_entries(
            &self.plugins_dir,
            self.enabled,
            self.require_sandbox,
            &self.sandbox_probe,
            false,
            &mut self.last_sandbox_runtime,
        );
        if let Ok(mut guard) = self.discovery.lock() {
            guard.plugins_enabled = self.enabled;
            guard.require_sandbox = self.require_sandbox;
            guard.sandbox_available = scan.sandbox_available;
            guard.sandbox_error = scan.sandbox_error;
            guard.entries = scan.entries;
        }
        self.notify_status();
    }

    fn scan_and_reconcile(&mut self, restart_exited: bool) {
        let scan = discover_entries(
            &self.plugins_dir,
            self.enabled,
            self.require_sandbox,
            &self.sandbox_probe,
            true,
            &mut self.last_sandbox_runtime,
        );
        let mut next_errors = HashMap::with_capacity(scan.errors.len());
        for (name, err) in scan.errors {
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
        if let Ok(mut guard) = self.discovery.lock() {
            guard.plugins_enabled = self.enabled;
            guard.require_sandbox = self.require_sandbox;
            guard.sandbox_available = scan.sandbox_available;
            guard.sandbox_error = scan.sandbox_error;
            guard.entries = scan.entries;
        }
        self.host.reconcile_with_runtime(
            scan.packages,
            restart_exited,
            self.last_sandbox_runtime.as_ref(),
        );
        self.notify_status();
    }

    pub(crate) fn invoke(&mut self, plugin: &str, id: &str, token: &str) -> InvokeOutcome {
        if !self.enabled {
            return InvokeOutcome::NotRunning;
        }
        self.host.invoke(plugin, id, token)
    }

    pub(crate) fn set_package_enabled(&mut self, name: &str, enabled: bool) -> Result<(), String> {
        super::cli::set_enabled(name, &self.plugins_dir, enabled)?;
        if self.enabled {
            self.force_reconcile(false);
        } else {
            self.refresh_discovery_only();
        }
        Ok(())
    }

    pub(crate) fn shutdown(&mut self) {
        self.host.shutdown();
    }
}

fn sanitize_log_text(input: &str) -> String {
    sanitize_status_line(input, 512)
}

enum LoaderCmd {
    SetPolicy {
        enabled: bool,
        require_sandbox: bool,
    },
    Reload {
        ack: Option<mpsc::SyncSender<()>>,
        ui_seq: Option<u64>,
    },
    Invoke {
        plugin: String,
        id: String,
        token: String,
    },
    SetPackageEnabled {
        name: String,
        enabled: bool,
        req_id: u64,
    },
    RefreshStatus,
    Shutdown,
}

type RuntimeReader = Arc<dyn Fn() -> HashMap<String, RuntimeStatus> + Send + Sync>;

/// Background plugin hot-reload manager owned by [`crate::app::App`].
pub struct PluginLoader {
    tx: mpsc::Sender<LoaderCmd>,
    discovery: Arc<Mutex<CachedDiscovery>>,
    runtime_reader: RuntimeReader,
    status_dirty: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PluginLoader {
    /// Start the daemon plugin loader. Returns `None` if neither XDG dir nor `HOME`
    /// is an absolute path (fails closed rather than touching `/tmp`).
    pub fn start(
        enabled: bool,
        require_sandbox: bool,
        event_tx: crate::services::EventTx,
    ) -> Option<Self> {
        let plugins_dir = super::plugins_dir_checked()?;
        let data_root = super::host::data_root_checked()?;
        let tx_updates = Mutex::new(event_tx.clone());
        let sink: Sink = Arc::new(move |update| {
            if let Ok(tx) = tx_updates.lock() {
                tx.send(crate::services::Event::Plugin(update));
            }
        });
        Self::start_with_events_and_policy(
            plugins_dir,
            data_root,
            enabled,
            require_sandbox,
            SandboxProbe::system(),
            sink,
            Some(event_tx),
            DEFAULT_POLL_INTERVAL,
            DEFAULT_RELOAD_COOLDOWN,
        )
    }

    #[cfg(test)]
    pub(crate) fn start_in(
        plugins_dir: PathBuf,
        data_root: PathBuf,
        enabled: bool,
        sink: Sink,
        poll_interval: Duration,
        reload_cooldown: Duration,
    ) -> Option<Self> {
        Self::start_with_events_and_policy(
            plugins_dir,
            data_root,
            enabled,
            false,
            SandboxProbe::system(),
            sink,
            None,
            poll_interval,
            reload_cooldown,
        )
    }

    #[cfg(test)]
    pub(crate) fn start_with_events(
        plugins_dir: PathBuf,
        data_root: PathBuf,
        enabled: bool,
        sink: Sink,
        event_tx: Option<crate::services::EventTx>,
        poll_interval: Duration,
        reload_cooldown: Duration,
    ) -> Option<Self> {
        Self::start_with_events_and_policy(
            plugins_dir,
            data_root,
            enabled,
            false,
            SandboxProbe::system(),
            sink,
            event_tx,
            poll_interval,
            reload_cooldown,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_with_events_and_policy(
        plugins_dir: PathBuf,
        data_root: PathBuf,
        enabled: bool,
        require_sandbox: bool,
        sandbox_probe: SandboxProbe,
        sink: Sink,
        event_tx: Option<crate::services::EventTx>,
        poll_interval: Duration,
        reload_cooldown: Duration,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<LoaderCmd>();
        let discovery = Arc::new(Mutex::new(CachedDiscovery {
            plugins_enabled: enabled,
            require_sandbox,
            ..CachedDiscovery::default()
        }));
        let status_dirty = Arc::new(AtomicBool::new(false));
        let status_notify: Option<StatusNotify> = event_tx.as_ref().map(|ev_tx| {
            let dirty = status_dirty.clone();
            let ev_tx = ev_tx.clone();
            Arc::new(move || {
                if !dirty.swap(true, Ordering::SeqCst) {
                    ev_tx.send(crate::services::Event::PluginStatusChanged);
                }
            }) as StatusNotify
        });
        let core = LoaderCore::with_shared(
            plugins_dir,
            data_root,
            sink,
            enabled,
            require_sandbox,
            sandbox_probe,
            discovery.clone(),
            status_notify,
        );
        let runtime_reader: RuntimeReader = Arc::new(core.host.status_snapshot_reader());
        let thread = match std::thread::Builder::new()
            .name("naarchy-plugin-loader".into())
            .spawn(move || {
                run_loop(core, rx, event_tx, poll_interval, reload_cooldown);
            }) {
            Ok(handle) => handle,
            Err(error) => {
                log::warn!("could not start plugin loader: {error}");
                return None;
            }
        };
        Some(Self {
            tx,
            discovery,
            runtime_reader,
            status_dirty,
            thread: Some(thread),
        })
    }

    pub fn set_policy(&self, enabled: bool, require_sandbox: bool) {
        let _ = self.tx.send(LoaderCmd::SetPolicy {
            enabled,
            require_sandbox,
        });
    }

    #[cfg(test)]
    pub fn set_enabled(&self, enabled: bool) {
        self.set_policy(enabled, false);
    }

    pub fn reload(&self, ack: Option<mpsc::SyncSender<()>>) {
        let _ = self.tx.send(LoaderCmd::Reload { ack, ui_seq: None });
    }

    /// Trigger a live reload initiated from native Preferences, emitting
    /// `Event::PluginReloaded(ui_seq)` once reconciliation settles.
    pub fn reload_for_ui(&self, ui_seq: u64) {
        let _ = self.tx.send(LoaderCmd::Reload {
            ack: None,
            ui_seq: Some(ui_seq),
        });
    }

    /// Deliver an API 2 `invoke` action off the GTK main thread.
    pub fn invoke(&self, plugin: String, id: String, token: String) {
        let _ = self.tx.send(LoaderCmd::Invoke { plugin, id, token });
    }

    /// Safely toggle a package's `.disabled` marker off the GTK main thread
    /// and reconcile live. Result arrives asynchronously via `Event::PluginToggleResult`.
    pub fn set_package_enabled(&self, name: String, enabled: bool, req_id: u64) {
        let _ = self.tx.send(LoaderCmd::SetPackageEnabled {
            name,
            enabled,
            req_id,
        });
    }

    /// Request a non-blocking read-only discovery refresh (used when Preferences opens).
    pub fn refresh_status(&self) {
        let _ = self.tx.send(LoaderCmd::RefreshStatus);
    }

    /// Clear the coalescing dirty flag before reading the snapshot on the GTK thread.
    pub fn clear_status_dirty(&self) {
        self.status_dirty.store(false, Ordering::SeqCst);
    }

    /// Read the cached discovery + live generation-fenced supervisor inventory without disk I/O.
    pub fn inventory(&self) -> PluginInventory {
        self.clear_status_dirty();
        let discovery = self.discovery.lock().map(|d| d.clone()).unwrap_or_default();
        let runtime = (self.runtime_reader)();
        build_inventory(&discovery, &runtime)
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

fn flush_acks(
    acks: &mut Vec<mpsc::SyncSender<()>>,
    ui_seqs: &mut Vec<u64>,
    event_tx: Option<&crate::services::EventTx>,
) {
    for ack in acks.drain(..) {
        let _ = ack.try_send(());
    }
    if let Some(tx) = event_tx {
        for seq in ui_seqs.drain(..) {
            tx.send(crate::services::Event::PluginReloaded(seq));
        }
    } else {
        ui_seqs.clear();
    }
}

fn run_loop(
    mut core: LoaderCore,
    rx: mpsc::Receiver<LoaderCmd>,
    event_tx: Option<crate::services::EventTx>,
    poll_interval: Duration,
    reload_cooldown: Duration,
) {
    let mut last_reload: Option<Instant> = None;
    let mut pending_reload: Option<Instant> = None;
    let mut pending_acks: Vec<mpsc::SyncSender<()>> = Vec::new();
    let mut pending_ui_seqs: Vec<u64> = Vec::new();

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
                pending_ui_seqs.clear();
                return;
            }
            Some(LoaderCmd::SetPolicy {
                enabled,
                require_sandbox,
            }) => {
                if !enabled {
                    pending_reload = None;
                }
                core.set_policy(enabled, require_sandbox);
                if enabled {
                    last_reload = Some(Instant::now());
                } else {
                    flush_acks(&mut pending_acks, &mut pending_ui_seqs, event_tx.as_ref());
                }
            }
            Some(LoaderCmd::Reload { ack, ui_seq }) => {
                if !core.enabled {
                    core.refresh_discovery_only();
                    if let Some(ack) = ack {
                        let _ = ack.try_send(());
                    }
                    if let (Some(seq), Some(tx)) = (ui_seq, event_tx.as_ref()) {
                        tx.send(crate::services::Event::PluginReloaded(seq));
                    }
                    continue;
                }
                if let Some(ack) = ack {
                    pending_acks.push(ack);
                }
                if let Some(seq) = ui_seq {
                    pending_ui_seqs.push(seq);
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
                    flush_acks(&mut pending_acks, &mut pending_ui_seqs, event_tx.as_ref());
                }
            }
            Some(LoaderCmd::Invoke { plugin, id, token }) => {
                let outcome = core.invoke(&plugin, &id, &token);
                if !matches!(outcome, InvokeOutcome::Sent { .. }) {
                    log::debug!("plugin {plugin}: invoke {id} not delivered ({outcome:?})");
                }
            }
            Some(LoaderCmd::SetPackageEnabled {
                name,
                enabled,
                req_id,
            }) => {
                let result = core
                    .set_package_enabled(&name, enabled)
                    .map_err(|err| sanitize_status_line(&err, MAX_STATUS_LOG_CHARS));
                if let Some(tx) = event_tx.as_ref() {
                    tx.send(crate::services::Event::PluginToggleResult {
                        name,
                        enabled,
                        req_id,
                        result,
                    });
                }
            }
            Some(LoaderCmd::RefreshStatus) => {
                core.refresh_discovery_only();
            }
            None => {
                if let Some(at) = pending_reload {
                    if Instant::now() >= at {
                        pending_reload = None;
                        core.force_reconcile(true);
                        last_reload = Some(Instant::now());
                        flush_acks(&mut pending_acks, &mut pending_ui_seqs, event_tx.as_ref());
                        continue;
                    }
                }
                core.poll_once();
            }
        }
    }

    core.shutdown();
    pending_acks.clear();
    pending_ui_seqs.clear();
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

    fn install_fixture_api(root: &Path, name: &str, api: u32, body: &str) {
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
                "name = \"{name}\"\nversion = \"1.0\"\ndescription = \"Fixture {name}\"\napi = {api}\nexec = \"bin/run\"\nrestart = \"never\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let prog = dir.join("bin/run");
        std::fs::write(&prog, body).unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn install_fixture(root: &Path, name: &str, body: &str) {
        install_fixture_api(root, name, manifest::API_V1, body);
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

    #[test]
    fn loader_inventory_invoke_and_package_toggle_cover_all_four_states_and_errors() {
        let base =
            std::env::temp_dir().join(format!("naarchy-inv-ldr-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let plugins = base.join("plugins");
        let data = base.join("data");

        // 1) Running API 2 plugin that echoes invoke lines.
        let live_script = r#"#!/bin/sh
read hello
printf '{"type":"activity","id":"live-1","title":"running","action":{"kind":"invoke","token":"go"}}\n'
while IFS= read -r line; do
  printf '{"type":"activity","id":"got","title":"got","detail":"%s"}\n' "$(printf '%s' "$line" | tr '"' "'")"
done
"#;
        install_fixture_api(&plugins, "alpha", manifest::API_V2, live_script);
        // 2) Exited (Stopped) plugin.
        install_fixture_api(
            &plugins,
            "beta",
            manifest::API_V1,
            "#!/bin/sh\nread hello\nprintf '{\"type\":\"log\",\"level\":\"warn\",\"message\":\"one-shot done\"}\\n'\n",
        );
        // 3) Disabled plugin.
        install_fixture_api(
            &plugins,
            "gamma",
            manifest::API_V1,
            "#!/bin/sh\nread hello\n",
        );
        std::fs::write(plugins.join("gamma/.disabled"), b"").unwrap();
        std::fs::set_permissions(
            plugins.join("gamma/.disabled"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        // 4) Invalid plugin (bad api & malformed secret key).
        let broken = plugins.join("delta");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            broken.join("plugin.toml"),
            "name = \"delta\"\nversion = \"1\"\napi = \"secret-xyz\"\nexec = \"run\"\n",
        )
        .unwrap();
        std::fs::set_permissions(
            broken.join("plugin.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        let (ev_tx, ev_rx) = crate::services::EventTx::pair();
        let ev_tx_sink = Mutex::new(ev_tx.clone());
        let sink: Sink = Arc::new(move |u| {
            ev_tx_sink
                .lock()
                .unwrap()
                .send(crate::services::Event::Plugin(u));
        });

        let loader = PluginLoader::start_with_events(
            plugins.clone(),
            data,
            true,
            sink,
            Some(ev_tx),
            Duration::from_secs(60),
            Duration::from_millis(50),
        )
        .unwrap();

        // Wait until alpha reports live and beta finishes cleanly.
        let mut saw_alpha = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(crate::services::Event::Plugin(Update::Upsert { plugin, .. })) =
                ev_rx.recv_timeout(Duration::from_millis(100))
            {
                if plugin == "alpha" {
                    saw_alpha = true;
                }
            }
            if saw_alpha {
                let inv = loader.inventory();
                let beta = inv.plugins.iter().find(|p| p.name == "beta");
                if beta.is_some_and(|b| {
                    b.state == PluginRunState::Stopped
                        && b.last_log.as_deref() == Some("one-shot done")
                }) {
                    break;
                }
            }
        }
        assert!(saw_alpha);

        let inv = loader.inventory();
        assert!(inv.plugins_enabled);
        assert_eq!(inv.root_error, None);
        let find = |n: &str| inv.plugins.iter().find(|p| p.name == n).unwrap();
        assert_eq!(find("alpha").state, PluginRunState::Running);
        assert_eq!(find("alpha").api, Some(2));
        assert_eq!(find("beta").state, PluginRunState::Stopped);
        assert_eq!(find("beta").last_log.as_deref(), Some("one-shot done"));
        assert_eq!(find("gamma").state, PluginRunState::Disabled);
        assert!(!find("gamma").enabled);
        assert_eq!(find("delta").state, PluginRunState::Invalid);
        assert!(
            !find("delta")
                .last_log
                .as_deref()
                .unwrap_or("")
                .contains("secret-xyz"),
            "invalid manifest must never leak raw values"
        );

        // End-to-end PluginLoader::invoke delivers to alpha.
        loader.invoke("alpha".into(), "live-1".into(), "go".into());
        let mut saw_echo = false;
        let invoke_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < invoke_deadline {
            if let Ok(crate::services::Event::Plugin(Update::Upsert { plugin, activity })) =
                ev_rx.recv_timeout(Duration::from_millis(200))
            {
                if plugin == "alpha"
                    && activity.id == "got"
                    && activity.detail.contains("'token':'go'")
                {
                    saw_echo = true;
                    break;
                }
            }
        }
        assert!(saw_echo, "PluginLoader::invoke must reach api = 2 plugin");

        // Toggle alpha off via SetPackageEnabled -> updates .disabled & transitions to Disabled.
        loader.set_package_enabled("alpha".into(), false, 1);
        let toggle_ok = loop {
            match ev_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                crate::services::Event::PluginToggleResult {
                    name,
                    enabled,
                    req_id,
                    result,
                } if name == "alpha" && req_id == 1 => {
                    assert!(!enabled);
                    break result;
                }
                _ => {}
            }
        };
        assert!(toggle_ok.is_ok());
        assert_eq!(
            loader
                .inventory()
                .plugins
                .iter()
                .find(|p| p.name == "alpha")
                .unwrap()
                .state,
            PluginRunState::Disabled
        );

        // Toggle missing target fails cleanly without crashing loader.
        loader.set_package_enabled("nonexistent".into(), false, 2);
        let toggle_err = loop {
            if let crate::services::Event::PluginToggleResult {
                req_id: 2, result, ..
            } = ev_rx.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                break result;
            }
        };
        assert!(toggle_err.is_err());

        // Global features.plugins = false: SetPackageEnabled still updates .disabled without starting plugin,
        // and invoke is a safe no-op.
        loader.set_enabled(false);
        loader.invoke("alpha".into(), "live-1".into(), "go".into());
        loader.set_package_enabled("alpha".into(), true, 3);
        loop {
            if let crate::services::Event::PluginToggleResult {
                req_id: 3, result, ..
            } = ev_rx.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                assert!(result.is_ok());
                break;
            }
        }
        let inv_off = loader.inventory();
        assert!(!inv_off.plugins_enabled);
        let alpha_off = inv_off.plugins.iter().find(|p| p.name == "alpha").unwrap();
        assert!(alpha_off.enabled);
        assert_eq!(alpha_off.state, PluginRunState::Stopped);

        // Group-writable plugins/ root surfaces sanitized root_error in PluginInventory.
        std::fs::set_permissions(&plugins, std::fs::Permissions::from_mode(0o770)).unwrap();
        loader.refresh_status();
        let deadline_err = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline_err {
            if loader.inventory().root_error.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let err_inv = loader.inventory();
        assert!(
            err_inv
                .root_error
                .as_deref()
                .is_some_and(|e| e.contains("chmod go-w")),
            "got {:?}",
            err_inv.root_error
        );
        std::fs::set_permissions(&plugins, std::fs::Permissions::from_mode(0o700)).unwrap();

        loader.shutdown();
    }

    #[test]
    fn loader_live_require_sandbox_toggle_blocks_and_recovers_and_preserves_blocked_on_refresh() {
        let base =
            std::env::temp_dir().join(format!("naarchy-sbx-ldr-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let plugins = base.join("plugins");
        let data = base.join("data");

        let live_script = "#!/bin/sh\nread hello\nprintf '{\"type\":\"activity\",\"id\":\"a\",\"title\":\"ok\"}\\n'\nread _eof\n";
        install_fixture_api(&plugins, "plain", manifest::API_V2, live_script);
        // Install a strict plugin too.
        install_fixture_api(&plugins, "strictp", manifest::API_V2, live_script);
        let strict_manifest = plugins.join("strictp/plugin.toml");
        std::fs::write(
            &strict_manifest,
            "name = \"strictp\"\nversion = \"1.0\"\ndescription = \"Strict fixture\"\napi = 2\nexec = \"bin/run\"\nrestart = \"never\"\nsandbox = \"strict\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&strict_manifest, std::fs::Permissions::from_mode(0o600)).unwrap();

        let (ev_tx, ev_rx) = crate::services::EventTx::pair();
        let ev_tx_sink = Mutex::new(ev_tx.clone());
        let sink: Sink = Arc::new(move |u| {
            ev_tx_sink
                .lock()
                .unwrap()
                .send(crate::services::Event::Plugin(u));
        });

        // Start with bwrap unavailable and require_sandbox = false:
        // "plain" runs, "strictp" is Blocked fail-closed.
        let loader = PluginLoader::start_with_events_and_policy(
            plugins.clone(),
            data,
            true,
            false,
            SandboxProbe::unavailable("bubblewrap (bwrap) not found"),
            sink,
            Some(ev_tx),
            Duration::from_secs(60),
            Duration::from_millis(50),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let _ = ev_rx.recv_timeout(Duration::from_millis(50));
            let inv = loader.inventory();
            let plain_ok = inv
                .plugins
                .iter()
                .any(|p| p.name == "plain" && p.state == PluginRunState::Running);
            let strict_blocked = inv
                .plugins
                .iter()
                .any(|p| p.name == "strictp" && p.state == PluginRunState::Blocked);
            if plain_ok && strict_blocked {
                break;
            }
        }
        let inv1 = loader.inventory();
        assert!(!inv1.require_sandbox);
        assert!(!inv1.sandbox_available);
        assert_eq!(
            inv1.plugins
                .iter()
                .find(|p| p.name == "plain")
                .unwrap()
                .state,
            PluginRunState::Running
        );
        let strict_row = inv1.plugins.iter().find(|p| p.name == "strictp").unwrap();
        assert_eq!(strict_row.state, PluginRunState::Blocked);
        assert_eq!(strict_row.sandbox, Some(SandboxMode::Strict));

        // Opening Preferences triggers RefreshStatus: must preserve Blocked state!
        loader.refresh_status();
        std::thread::sleep(Duration::from_millis(80));
        let inv_after_refresh = loader.inventory();
        assert_eq!(
            inv_after_refresh
                .plugins
                .iter()
                .find(|p| p.name == "strictp")
                .unwrap()
                .state,
            PluginRunState::Blocked,
            "RefreshStatus must never wipe Blocked state"
        );

        // Live toggle require_sandbox = true -> stops & clears "plain" and marks it Blocked!
        loader.set_policy(true, true);
        let deadline2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline2 {
            let _ = ev_rx.recv_timeout(Duration::from_millis(50));
            let inv = loader.inventory();
            if inv.require_sandbox
                && inv
                    .plugins
                    .iter()
                    .any(|p| p.name == "plain" && p.state == PluginRunState::Blocked)
            {
                break;
            }
        }
        let inv2 = loader.inventory();
        assert!(inv2.require_sandbox);
        let plain_blocked = inv2.plugins.iter().find(|p| p.name == "plain").unwrap();
        assert_eq!(plain_blocked.state, PluginRunState::Blocked);
        assert!(plain_blocked
            .last_log
            .as_deref()
            .is_some_and(|l| l.contains("require_sandbox")));

        // Reverse live toggle require_sandbox = false -> "plain" recovers to Running!
        loader.set_policy(true, false);
        let deadline3 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline3 {
            let _ = ev_rx.recv_timeout(Duration::from_millis(50));
            let inv = loader.inventory();
            if !inv.require_sandbox
                && inv
                    .plugins
                    .iter()
                    .any(|p| p.name == "plain" && p.state == PluginRunState::Running)
            {
                break;
            }
        }
        let inv3 = loader.inventory();
        assert!(!inv3.require_sandbox);
        assert_eq!(
            inv3.plugins
                .iter()
                .find(|p| p.name == "plain")
                .unwrap()
                .state,
            PluginRunState::Running
        );

        loader.shutdown();
    }

    #[test]
    fn home_widget_loader_reports_slot_clears_on_disable_and_enforces_sandbox_policy() {
        let base =
            std::env::temp_dir().join(format!("naarchy-ldr-hw-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        let plugins_dir = base.join("plugins");
        let data_root = base.join("data");
        std::fs::create_dir_all(&plugins_dir).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&plugins_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let pkg_dir = plugins_dir.join("hw-card");
        std::fs::create_dir_all(pkg_dir.join("bin")).unwrap();
        std::fs::set_permissions(&pkg_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(pkg_dir.join("bin"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::write(
            pkg_dir.join("plugin.toml"),
            "name = \"hw-card\"\nversion = \"0.1.0\"\napi = 2\nslot = \"home-widget\"\nexec = \"bin/run\"\nrestart = \"never\"\n",
        )
        .unwrap();
        std::fs::set_permissions(
            pkg_dir.join("plugin.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::write(
            pkg_dir.join("bin/run"),
            "#!/bin/sh\nread hello\nprintf '{\"type\":\"widget\",\"title\":\"Host\",\"rows\":[{\"key\":\"CPU\",\"value\":\"9%%\"}]}\\n'\nsleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(
            pkg_dir.join("bin/run"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();

        let (up_tx, up_rx) = mpsc::channel();
        let up_tx = Mutex::new(up_tx);
        let sink: Sink = Arc::new(move |u| {
            if let Ok(tx) = up_tx.lock() {
                let _ = tx.send(u);
            }
        });
        let (ev_tx, ev_rx) = crate::services::EventTx::pair();
        let loader = PluginLoader::start_with_events_and_policy(
            plugins_dir,
            data_root,
            true,
            false,
            SandboxProbe::unavailable("bwrap absent"),
            sink,
            Some(ev_tx),
            Duration::from_secs(60),
            Duration::from_millis(20),
        )
        .unwrap();

        let mut board = crate::plugins::Board::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !board.has_widgets() {
            if let Ok(u) = up_rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        assert!(board.has_widgets());
        let inv = loader.inventory();
        let summary = inv.plugins.iter().find(|p| p.name == "hw-card").unwrap();
        assert_eq!(summary.slot, Some(Slot::HomeWidget));
        assert_eq!(summary.state, PluginRunState::Running);

        // Live toggle require_sandbox = true blocks hw-card and clears its widget rows cleanly.
        loader.set_policy(true, true);
        let deadline2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline2 && board.has_widgets() {
            let _ = ev_rx.try_recv();
            if let Ok(u) = up_rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        assert!(
            !board.has_widgets(),
            "require_sandbox=true must clear stale Home widget rows"
        );
        let inv_blocked = loader.inventory();
        assert_eq!(
            inv_blocked
                .plugins
                .iter()
                .find(|p| p.name == "hw-card")
                .unwrap()
                .state,
            PluginRunState::Blocked
        );

        // Toggle back require_sandbox = false -> widget recovers cleanly.
        loader.set_policy(true, false);
        let deadline3 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline3 && !board.has_widgets() {
            if let Ok(u) = up_rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        assert!(board.has_widgets());

        // Disabling package live clears its widget rows cleanly.
        loader.set_package_enabled("hw-card".into(), false, 1);
        let deadline4 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline4 && board.has_widgets() {
            if let Ok(u) = up_rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        assert!(
            !board.has_widgets(),
            "disabling home-widget must clear its rows"
        );
        loader.shutdown();
    }
}
