//! Runs each installed plugin as a child process and turns its stdout into
//! [`Update`]s. One supervisor thread per plugin; no shell; process-group
//! isolated in daemon mode (`Host::new`) and foreground-friendly for
//! `naarchy plugin run` (`Host::start_foreground`).
//!
//! Lifecycle invariants:
//! - Every supervised instance gets a host-wide monotonic `generation: u64`.
//! - A single [`FencedSink`] mutex linearizes `active_gens` checks with
//!   `sink(update)` calls so a retired generation can never emit a stale
//!   `Upsert` or `Clear` after removal/replacement.
//! - Supervisors block in Linux `waitid(P_PID, pid, ..., WEXITED | WNOWAIT)`
//!   (0 idle wakeups/sec, <1ms exit detection). Because `WNOWAIT` keeps the
//!   exited child unreaped until `StopSignal` clears `pgid = None` under lock
//!   before `child.wait()`, PID/PGID-reuse signaling is impossible.
//! - Teardown (`Host::reconcile` and `Host::shutdown`) uses one shared parallel
//!   `stop_instances` helper: close `stdin` + `SIGTERM` -> shared ~1s grace ->
//!   caller-driven `SIGKILL` under `StopSignal` lock -> bounded 500ms wait.

use super::manifest::{self, Manifest, Package, Restart};
use super::protocol::{self, Message};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// What the island needs to know, tagged with the plugin it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Upsert {
        plugin: String,
        activity: protocol::Activity,
    },
    Clear {
        plugin: String,
        id: Option<String>,
    },
}

pub type Sink = Arc<dyn Fn(Update) + Send + Sync>;

const FIRST_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// A run this long counts as healthy and resets the backoff.
const HEALTHY_RUN: Duration = Duration::from_secs(60);
const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(1);
const POST_KILL_WAIT: Duration = Duration::from_millis(500);

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const P_PID: i32 = 1;
const WEXITED: i32 = 4;
const WNOWAIT: i32 = 0x0100_0000;

/// Metadata stamp for change detection (includes `mode`/`ctime` so `chmod` diffs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub mode: u32,
    pub uid: u32,
}

impl FileStamp {
    pub(crate) fn of(path: &Path) -> Option<Self> {
        std::fs::symlink_metadata(path)
            .ok()
            .map(|m| Self::from_meta(&m))
    }

    pub(crate) fn from_meta(m: &std::fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.len(),
            mtime: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            ctime: m.ctime(),
            ctime_nsec: m.ctime_nsec(),
            mode: m.mode(),
            uid: m.uid(),
        }
    }
}

/// Package identity used by [`Host::reconcile`] to leave unchanged plugins untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFingerprint {
    manifest: Manifest,
    program: PathBuf,
    dir_ino: u64,
    manifest_stamp: FileStamp,
    program_stamp: FileStamp,
}

impl PackageFingerprint {
    pub(crate) fn of(package: &Package) -> Option<Self> {
        let dir_meta = std::fs::symlink_metadata(&package.dir).ok()?;
        let manifest_stamp = FileStamp::of(&package.dir.join(manifest::MANIFEST_FILE))?;
        let program_stamp = FileStamp::of(&package.program)?;
        Some(Self {
            manifest: package.manifest.clone(),
            program: package.program.clone(),
            dir_ino: dir_meta.ino(),
            manifest_stamp,
            program_stamp,
        })
    }
}

/// Summary returned by [`Host::reconcile`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub started: Vec<String>,
    pub reloaded: Vec<String>,
    pub stopped: Vec<String>,
    pub unchanged: usize,
}

struct FencedSink {
    active_gens: HashMap<String, u64>,
    sink: Sink,
}

impl FencedSink {
    fn new(sink: Sink) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            active_gens: HashMap::new(),
            sink,
        }))
    }

    fn emit_if_current(gate: &Mutex<Self>, plugin: &str, generation: u64, update: Update) {
        if let Ok(guard) = gate.lock() {
            if guard.active_gens.get(plugin) == Some(&generation) {
                (guard.sink)(update);
            }
        }
    }

    fn register(gate: &Mutex<Self>, plugin: &str, generation: u64, clear_existing: bool) {
        if let Ok(mut guard) = gate.lock() {
            guard.active_gens.insert(plugin.to_string(), generation);
            if clear_existing {
                (guard.sink)(Update::Clear {
                    plugin: plugin.to_string(),
                    id: None,
                });
            }
        }
    }

    fn remove_and_clear(gate: &Mutex<Self>, plugin: &str) {
        if let Ok(mut guard) = gate.lock() {
            guard.active_gens.remove(plugin);
            (guard.sink)(Update::Clear {
                plugin: plugin.to_string(),
                id: None,
            });
        }
    }

    fn rollback(gate: &Mutex<Self>, plugin: &str, generation: u64) {
        if let Ok(mut guard) = gate.lock() {
            if guard.active_gens.get(plugin) == Some(&generation) {
                guard.active_gens.remove(plugin);
            }
        }
    }
}

struct StopState {
    stopped: bool,
    killed: bool,
    finished: bool,
    pgid: Option<u32>,
    stdin: Option<ChildStdin>,
}

struct StopSignal {
    state: Mutex<StopState>,
    cvar: Condvar,
    isolate_pgrp: bool,
}

impl StopSignal {
    fn new(isolate_pgrp: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(StopState {
                stopped: false,
                killed: false,
                finished: false,
                pgid: None,
                stdin: None,
            }),
            cvar: Condvar::new(),
            isolate_pgrp,
        })
    }

    fn is_stopped(&self) -> bool {
        self.state.lock().map(|s| s.stopped).unwrap_or(true)
    }

    fn is_finished(&self) -> bool {
        self.state.lock().map(|s| s.finished).unwrap_or(true)
    }

    fn begin_stop(&self) {
        if let Ok(mut state) = self.state.lock() {
            if state.stopped {
                return;
            }
            state.stopped = true;
            drop(state.stdin.take());
            if let Some(pgid) = state.pgid {
                signal_target(pgid, SIGTERM, self.isolate_pgrp);
            }
            self.cvar.notify_all();
        }
    }

    fn force_kill_if_running(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.killed = true;
            drop(state.stdin.take());
            if let Some(pgid) = state.pgid {
                signal_target(pgid, SIGKILL, self.isolate_pgrp);
            }
        }
    }

    fn wait_finished_until(&self, deadline: Instant) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return true;
        };
        while !state.finished {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            match self.cvar.wait_timeout(state, remaining) {
                Ok((next, _)) => state = next,
                Err(_) => return true,
            }
        }
        true
    }

    /// Sleep during crash backoff until `duration` elapses or stop is requested.
    /// Returns `true` when stopped early.
    fn wait_backoff(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        let Ok(mut state) = self.state.lock() else {
            return true;
        };
        while !state.stopped {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            match self.cvar.wait_timeout(state, remaining) {
                Ok((next, _)) => state = next,
                Err(_) => return true,
            }
        }
        true
    }

    fn mark_finished(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.finished = true;
            state.pgid = None;
            drop(state.stdin.take());
            self.cvar.notify_all();
        }
    }
}

struct FinishGuard(Arc<StopSignal>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.mark_finished();
    }
}

fn signal_target(pid: u32, sig: i32, isolate_pgrp: bool) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let Ok(pid_i32) = i32::try_from(pid) else {
        return;
    };
    if isolate_pgrp {
        if pid_i32 > 1 {
            // SAFETY: pid_i32 is a child we spawned with process_group(0) and
            // have not yet reaped (protected by StopSignal mutex + WNOWAIT).
            unsafe {
                kill(-pid_i32, sig);
            }
        }
    } else if pid_i32 >= 1 {
        // SAFETY: pid_i32 is a child we spawned and have not yet reaped.
        unsafe {
            kill(pid_i32, sig);
        }
    }
}

/// Block until child `pid` exits WITHOUT reaping it (`WNOWAIT`), retrying on `EINTR`.
fn waitid_nondestructive(pid: u32) -> std::io::Result<()> {
    extern "C" {
        fn waitid(idtype: i32, id: u32, infop: *mut [u64; 16], options: i32) -> i32;
    }
    let mut siginfo = [0u64; 16];
    loop {
        // SAFETY: `siginfo` is a 128-byte, 8-byte-aligned buffer matching Linux
        // `siginfo_t` on x86_64 and aarch64; `P_PID` waits only on our child `pid`.
        let rc = unsafe { waitid(P_PID, pid, &mut siginfo, WEXITED | WNOWAIT) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

fn stop_instances(targets: &[Arc<StopSignal>], grace: Duration) {
    if targets.is_empty() {
        return;
    }
    for stop in targets {
        stop.begin_stop();
    }
    let grace_deadline = Instant::now() + grace;
    for stop in targets {
        stop.wait_finished_until(grace_deadline);
    }
    let mut stragglers = Vec::new();
    for stop in targets {
        if !stop.is_finished() {
            stop.force_kill_if_running();
            stragglers.push(stop);
        }
    }
    if !stragglers.is_empty() {
        let kill_deadline = Instant::now() + POST_KILL_WAIT;
        for stop in stragglers {
            stop.wait_finished_until(kill_deadline);
        }
    }
}

struct SupervisedEntry {
    fingerprint: PackageFingerprint,
    stop: Arc<StopSignal>,
}

pub struct Host {
    data_root: PathBuf,
    gate: Arc<Mutex<FencedSink>>,
    entries: HashMap<String, SupervisedEntry>,
    active_stops: Mutex<Vec<Arc<StopSignal>>>,
    next_gen: u64,
    isolate_pgrp: bool,
    stop_grace: Duration,
}

impl Host {
    /// Create an empty daemon host (process-group isolated).
    pub fn new(data_root: PathBuf, sink: Sink) -> Self {
        Self {
            data_root,
            gate: FencedSink::new(sink),
            entries: HashMap::new(),
            active_stops: Mutex::new(Vec::new()),
            next_gen: 0,
            isolate_pgrp: true,
            stop_grace: DEFAULT_STOP_GRACE,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_stop_grace(mut self, grace: Duration) -> Self {
        self.stop_grace = grace;
        self
    }

    /// Start one plugin in the caller's process group (for `naarchy plugin run`
    /// so terminal Ctrl-C reaches the plugin directly).
    pub fn start_foreground(package: Package, data_root: PathBuf, sink: Sink) -> Self {
        let mut host = Self {
            data_root,
            gate: FencedSink::new(sink),
            entries: HashMap::new(),
            active_stops: Mutex::new(Vec::new()),
            next_gen: 0,
            isolate_pgrp: false,
            stop_grace: DEFAULT_STOP_GRACE,
        };
        host.reconcile(vec![package], false);
        host
    }

    /// Convenience starter used by unit tests.
    #[cfg(test)]
    pub fn start(packages: Vec<Package>, data_root: PathBuf, sink: Sink) -> Self {
        let mut host = Self::new(data_root, sink);
        host.reconcile(packages, false);
        host
    }

    /// Reconcile running plugins against `packages`.
    ///
    /// - Removed packages are stopped (stdin EOF + `SIGTERM` -> bounded `SIGKILL`)
    ///   and cleared from `Board`.
    /// - Modified packages (`PackageFingerprint` diff), or exited packages when
    ///   `restart_exited == true`, are stopped and reaped BEFORE starting the
    ///   replacement so old/new instances never race on `$NAARCHY_PLUGIN_DATA`.
    /// - Unchanged packages (including cleanly exited `restart = "never"` entries
    ///   when `!restart_exited`) are left untouched.
    pub fn reconcile(&mut self, packages: Vec<Package>, restart_exited: bool) -> ReconcileReport {
        let mut report = ReconcileReport::default();
        let mut desired: Vec<(Package, PackageFingerprint)> = Vec::new();
        let mut seen = HashSet::new();
        for pkg in packages {
            if !seen.insert(pkg.manifest.name.clone()) {
                continue;
            }
            if let Some(fp) = PackageFingerprint::of(&pkg) {
                desired.push((pkg, fp));
            }
        }
        let desired_names: HashSet<&str> = desired
            .iter()
            .map(|(p, _)| p.manifest.name.as_str())
            .collect();

        let mut to_stop_names: Vec<String> = self
            .entries
            .keys()
            .filter(|name| !desired_names.contains(name.as_str()))
            .cloned()
            .collect();
        to_stop_names.sort();

        let mut to_replace: Vec<(Package, PackageFingerprint)> = Vec::new();
        let mut to_start: Vec<(Package, PackageFingerprint)> = Vec::new();
        for (pkg, fp) in desired {
            match self.entries.get(&pkg.manifest.name) {
                None => to_start.push((pkg, fp)),
                Some(existing)
                    if existing.fingerprint != fp
                        || (restart_exited && existing.stop.is_finished()) =>
                {
                    to_replace.push((pkg, fp));
                }
                Some(_) => report.unchanged += 1,
            }
        }

        // Fence removed & replaced plugins immediately, then stop all in parallel.
        let mut stop_signals = Vec::with_capacity(to_stop_names.len() + to_replace.len());
        for name in &to_stop_names {
            FencedSink::remove_and_clear(&self.gate, name);
            if let Some(entry) = self.entries.remove(name) {
                stop_signals.push(entry.stop);
            }
            report.stopped.push(name.clone());
        }
        for (pkg, _) in &to_replace {
            let name = &pkg.manifest.name;
            FencedSink::remove_and_clear(&self.gate, name);
            if let Some(entry) = self.entries.remove(name) {
                stop_signals.push(entry.stop);
            }
        }
        stop_instances(&stop_signals, self.stop_grace);

        // Start replacements (old instances are now reaped & already cleared) and brand-new packages.
        for (pkg, fp) in to_replace {
            let name = pkg.manifest.name.clone();
            if self.spawn_entry(pkg, fp, false) {
                report.reloaded.push(name);
            }
        }
        for (pkg, fp) in to_start {
            let name = pkg.manifest.name.clone();
            if self.spawn_entry(pkg, fp, false) {
                report.started.push(name);
            }
        }

        self.sync_active_stops();
        report
    }

    fn spawn_entry(
        &mut self,
        package: Package,
        fingerprint: PackageFingerprint,
        clear_existing: bool,
    ) -> bool {
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let generation = self.next_gen;
        let name = package.manifest.name.clone();
        let stop = StopSignal::new(self.isolate_pgrp);
        FencedSink::register(&self.gate, &name, generation, clear_existing);

        let runner = Runner {
            package,
            data_root: self.data_root.clone(),
            generation,
            gate: self.gate.clone(),
            stop: stop.clone(),
        };
        let thread_name = format!("naarchy-plugin-{name}");
        match std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || runner.supervise())
        {
            Ok(_) => {
                self.entries
                    .insert(name, SupervisedEntry { fingerprint, stop });
                true
            }
            Err(error) => {
                FencedSink::rollback(&self.gate, &name, generation);
                log::warn!("cannot start plugin supervisor for {name}: {error}");
                false
            }
        }
    }

    fn sync_active_stops(&self) {
        if let Ok(mut stops) = self.active_stops.lock() {
            *stops = self.entries.values().map(|e| e.stop.clone()).collect();
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_entry_finished(&self, name: &str, timeout: Duration) -> bool {
        let Some(entry) = self.entries.get(name) else {
            return true;
        };
        entry.stop.wait_finished_until(Instant::now() + timeout)
    }

    /// Stop supervising and terminate all running plugins in parallel.
    pub fn shutdown(&self) {
        let stops = self
            .active_stops
            .lock()
            .map(|mut s| std::mem::take(&mut *s))
            .unwrap_or_default();
        if let Ok(mut guard) = self.gate.lock() {
            let names: Vec<String> = guard.active_gens.keys().cloned().collect();
            guard.active_gens.clear();
            for plugin in names {
                (guard.sink)(Update::Clear { plugin, id: None });
            }
        }
        stop_instances(&stops, self.stop_grace);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Root of per-plugin private data directories (`<data_dir>/plugins`), failing
/// closed (`None`) instead of falling back to `/tmp`.
pub(crate) fn data_root_checked() -> Option<PathBuf> {
    crate::util::data_dir_checked().map(|dir| dir.join("plugins"))
}

/// Validate that a private directory exists as a non-symlink user-owned dir
/// with no group/world write bits, creating it with `mode` if missing.
pub(crate) fn ensure_private_dir(path: &Path, create_mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("{} is not a real directory", path.display()),
                ));
            }
            if !manifest::private_enough(&meta) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    manifest::permission_error("directory", path),
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(create_mode)
                .create(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(create_mode))?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

struct Runner {
    package: Package,
    data_root: PathBuf,
    generation: u64,
    gate: Arc<Mutex<FencedSink>>,
    stop: Arc<StopSignal>,
}

impl Runner {
    fn supervise(self) {
        let _finish = FinishGuard(self.stop.clone());
        let name = self.package.manifest.name.clone();
        let mut backoff = FIRST_BACKOFF;
        let mut attempt = 0u64;
        while !self.stop.is_stopped() {
            if attempt > 0 {
                let root_ok = self
                    .package
                    .dir
                    .parent()
                    .is_some_and(|r| super::check_root(r).is_ok_and(|ok| ok));
                if !root_ok || !super::is_enabled_dir(&self.package.dir) {
                    break;
                }
                match manifest::load(&self.package.dir) {
                    Ok(loaded)
                        if loaded.program == self.package.program
                            && loaded.manifest == self.package.manifest => {}
                    Ok(_) => break,
                    Err(error) => {
                        log::warn!(
                            "plugin {name} failed re-validation before restart: {}",
                            sanitize_log_line(&error)
                        );
                        break;
                    }
                }
            }
            attempt += 1;
            let started = Instant::now();
            let success = self.run_once();
            FencedSink::emit_if_current(
                &self.gate,
                &name,
                self.generation,
                Update::Clear {
                    plugin: name.clone(),
                    id: None,
                },
            );
            let restart = match self.package.manifest.restart {
                Restart::Never => false,
                Restart::OnFailure => !success,
                Restart::Always => true,
            };
            if !restart || self.stop.is_stopped() {
                break;
            }
            if started.elapsed() >= HEALTHY_RUN {
                backoff = FIRST_BACKOFF;
            }
            log::info!("plugin {name} exited; restarting in {}s", backoff.as_secs());
            if self.stop.wait_backoff(backoff) {
                break;
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    fn run_once(&self) -> bool {
        let name = &self.package.manifest.name;
        if let Some(parent) = self.data_root.parent() {
            match super::check_parent_dir(&self.data_root) {
                Ok(true) => {}
                Ok(false) => {
                    if let Err(error) = ensure_private_dir(parent, 0o700) {
                        log::warn!(
                            "plugin {name} data parent unsafe: {}",
                            sanitize_log_line(&error.to_string())
                        );
                        return false;
                    }
                }
                Err(error) => {
                    log::warn!(
                        "plugin {name} data parent unsafe: {}",
                        sanitize_log_line(&error)
                    );
                    return false;
                }
            }
        }
        if let Err(error) = ensure_private_dir(&self.data_root, 0o700) {
            log::warn!(
                "plugin {name} data root unsafe: {}",
                sanitize_log_line(&error.to_string())
            );
            return false;
        }
        let data = self.data_root.join(name);
        if let Err(error) = ensure_private_dir(&data, 0o700) {
            log::warn!(
                "plugin {name} data dir unsafe: {}",
                sanitize_log_line(&error.to_string())
            );
            return false;
        }
        if self.stop.is_stopped() {
            return true;
        }

        let mut cmd = Command::new(&self.package.program);
        cmd.args(&self.package.manifest.args)
            .current_dir(&self.package.dir)
            .env("NAARCHY_API", manifest::API_VERSION.to_string())
            .env("NAARCHY_PLUGIN", name)
            .env("NAARCHY_PLUGIN_DIR", &self.package.dir)
            .env("NAARCHY_PLUGIN_DATA", &data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.stop.isolate_pgrp {
            cmd.process_group(0);
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                log::warn!("plugin {name} failed to start: {error}");
                return false;
            }
        };
        let pid = child.id();

        // Keep stdin open for the life of the child: EOF means "Naarchy is gone".
        let mut stdin = child.stdin.take();
        if let Some(input) = stdin.as_mut() {
            if let Ok(hello) = serde_json::to_string(&protocol::Hello::new(name)) {
                let _ = writeln!(input, "{hello}");
                let _ = input.flush();
            }
        }

        // Register (pgid, stdin) under StopSignal; if stopped mid-spawn, terminate immediately.
        if let Ok(mut state) = self.stop.state.lock() {
            state.pgid = Some(pid);
            if state.killed {
                drop(stdin);
                signal_target(pid, SIGKILL, self.stop.isolate_pgrp);
            } else if state.stopped {
                drop(stdin);
                signal_target(pid, SIGTERM, self.stop.isolate_pgrp);
            } else {
                state.stdin = stdin;
            }
        }

        if let Some(stderr) = child.stderr.take() {
            let label = name.clone();
            let _ = std::thread::Builder::new()
                .name(format!("naarchy-plugin-{label}-stderr"))
                .spawn(move || drain_stderr(stderr, &label));
        }

        let stdout_handle = child.stdout.take().and_then(|stdout| {
            let plugin = name.clone();
            let gate = self.gate.clone();
            let generation = self.generation;
            std::thread::Builder::new()
                .name(format!("naarchy-plugin-{plugin}-stdout"))
                .spawn(move || {
                    read_messages(stdout, |message| match message {
                        Message::Upsert(activity) => FencedSink::emit_if_current(
                            &gate,
                            &plugin,
                            generation,
                            Update::Upsert {
                                plugin: plugin.clone(),
                                activity,
                            },
                        ),
                        Message::Clear(id) => FencedSink::emit_if_current(
                            &gate,
                            &plugin,
                            generation,
                            Update::Clear {
                                plugin: plugin.clone(),
                                id,
                            },
                        ),
                        Message::Log { level, message } => {
                            log::log!(level, "plugin {plugin}: {message}")
                        }
                    });
                })
                .ok()
        });

        // Wait for child exit with 0 idle wakeups/sec without reaping (`WNOWAIT`).
        // Fallback to locked try_wait only if waitid returns a non-EINTR error
        // (e.g., restricted container seccomp filter), clearing `pgid` under lock
        // atomically with reaping so PID/PGID reuse signaling remains impossible.
        let mut fallback_status = None;
        if waitid_nondestructive(pid).is_err() {
            loop {
                let done = if let Ok(mut state) = self.stop.state.lock() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            state.pgid = None;
                            drop(state.stdin.take());
                            Some(Ok(status))
                        }
                        Ok(None) => None,
                        Err(e) => {
                            state.pgid = None;
                            drop(state.stdin.take());
                            Some(Err(e))
                        }
                    }
                } else {
                    Some(child.wait())
                };
                if let Some(res) = done {
                    fallback_status = Some(res);
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        // Child has exited (still unreaped if waitid succeeded). Sweep any lingering
        // process-group grandchildren while PGID is reserved, then clear `pgid = None`
        // BEFORE calling `child.wait()` so PID/PGID reuse signaling is impossible.
        if fallback_status.is_none() {
            if let Ok(mut state) = self.stop.state.lock() {
                if self.stop.isolate_pgrp {
                    signal_target(pid, SIGKILL, true);
                }
                state.pgid = None;
                drop(state.stdin.take());
            }
        }

        let status = fallback_status.unwrap_or_else(|| child.wait());
        // On clean non-stopped exit, join stdout reader so every emitted message
        // arrives before the exit `Clear`. Never block forced stop on detached readers.
        if !self.stop.is_stopped() {
            if let Some(handle) = stdout_handle {
                let _ = handle.join();
            }
        }

        match status {
            Ok(status) => {
                if !status.success() && !self.stop.is_stopped() {
                    log::warn!("plugin {name} exited with {status}");
                }
                status.success()
            }
            Err(_) => false,
        }
    }
}

/// Bounded, control-char-sanitized stderr reader. Reuses a single buffer,
/// formats only when `Debug` logging is enabled, and drains stderr to `/dev/null`
/// after 10,000 lines instead of closing the pipe and SIGPIPE-killing the plugin.
fn drain_stderr(stderr: impl Read, label: &str) {
    let mut reader = BufReader::new(stderr);
    let mut buf = Vec::with_capacity(512);
    let limit = protocol::MAX_LINE_BYTES as u64 + 1;
    let mut logged = 0usize;
    loop {
        buf.clear();
        match reader.by_ref().take(limit).read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if buf.last() != Some(&b'\n') && buf.len() as u64 >= limit {
            loop {
                buf.clear();
                match reader.by_ref().take(limit).read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if buf.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
        }
        if log::log_enabled!(log::Level::Debug) {
            if let Ok(line) = std::str::from_utf8(&buf) {
                let clean = sanitize_log_line(line);
                if !clean.is_empty() {
                    log::debug!("plugin {label}: {clean}");
                }
            }
        }
        logged += 1;
        if logged >= 10_000 {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
            return;
        }
    }
}

fn sanitize_log_line(line: &str) -> String {
    line.chars()
        .take(512)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Read newline-delimited messages with a hard per-line memory bound.
/// Oversized lines are skipped up to their newline, never buffered whole.
pub fn read_messages(reader: impl Read, mut on_message: impl FnMut(Message)) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::with_capacity(1024);
    loop {
        buf.clear();
        let limit = protocol::MAX_LINE_BYTES as u64 + 1;
        match reader.by_ref().take(limit).read_until(b'\n', &mut buf) {
            Ok(0) => return,
            Ok(_) => {}
            Err(_) => return,
        }
        if buf.last() != Some(&b'\n') && buf.len() as u64 >= limit {
            // Discard the rest of this oversized line.
            loop {
                buf.clear();
                match reader.by_ref().take(limit).read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if buf.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
            continue;
        }
        if let Ok(line) = std::str::from_utf8(&buf) {
            if let Some(message) = protocol::parse_line(line.trim_end()) {
                on_message(message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_pkg(root: &Path, name: &str, restart: &str, script: &str) -> Package {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let manifest_path = dir.join("plugin.toml");
        std::fs::write(
            &manifest_path,
            format!(
                "name = \"{name}\"\nversion = \"1\"\napi = 1\nexec = \"run\"\nrestart = \"{restart}\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let run = dir.join("run");
        std::fs::write(&run, script).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        manifest::load(&dir).unwrap()
    }

    fn test_sink() -> (Sink, std::sync::mpsc::Receiver<Update>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u| {
            let _ = tx.lock().unwrap().send(u);
        });
        (sink, rx)
    }

    #[test]
    fn oversized_lines_are_skipped_without_losing_the_next() {
        let mut input = Vec::new();
        input.extend_from_slice(br#"{"type":"activity","id":"a","title":"first"}"#);
        input.push(b'\n');
        input.extend(std::iter::repeat_n(b'x', protocol::MAX_LINE_BYTES * 3));
        input.push(b'\n');
        input.extend_from_slice(br#"{"type":"clear","id":"a"}"#);
        // No trailing newline: the last line still counts.
        let mut seen = Vec::new();
        read_messages(&input[..], |m| seen.push(m));
        assert_eq!(seen.len(), 2);
        assert!(matches!(&seen[0], Message::Upsert(a) if a.title == "first"));
        assert_eq!(seen[1], Message::Clear(Some("a".into())));
    }

    #[test]
    fn plugin_process_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("naarchy-host-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let package = write_pkg(
            &dir,
            "echo-test",
            "never",
            "#!/bin/sh\nread hello\ncase \"$hello\" in *'\"type\":\"hello\"'*) ;; *) exit 3;; esac\n\
             printf '%s\\n' '{\"type\":\"activity\",\"id\":\"x\",\"title\":\"hi\",\"detail\":\"'\"$NAARCHY_PLUGIN\"'\"}'\n",
        );
        let (sink, rx) = test_sink();
        let host = Host::start(vec![package], dir.join("data"), sink);
        let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        match first {
            Update::Upsert { plugin, activity } => {
                assert_eq!(plugin, "echo-test");
                assert_eq!(activity.detail, "echo-test");
            }
            other => panic!("unexpected {other:?}"),
        }
        // On exit the host clears everything the plugin showed.
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            Update::Clear {
                plugin: "echo-test".into(),
                id: None
            }
        );
        host.shutdown();
    }

    #[test]
    fn reconcile_starts_keeps_unchanged_reloads_and_stops_cleanly() {
        let base =
            std::env::temp_dir().join(format!("naarchy-rec-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        let script = "#!/bin/sh\nread hello\nprintf '{\"type\":\"activity\",\"id\":\"p\",\"title\":\"%s\",\"detail\":\"%s\"}\\n' \"$NAARCHY_PLUGIN\" \"$$\"\nread _eof\n";
        let pkg_a = write_pkg(&base, "alpha", "never", script);
        let pkg_b = write_pkg(&base, "beta", "never", script);

        let (sink, rx) = test_sink();
        let mut host = Host::new(base.join("data"), sink);

        // Start empty -> add alpha.
        let r1 = host.reconcile(vec![pkg_a.clone()], false);
        assert_eq!(r1.started, vec!["alpha"]);
        let pid_a1 = match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Update::Upsert { plugin, activity } => {
                assert_eq!(plugin, "alpha");
                activity.detail
            }
            other => panic!("unexpected {other:?}"),
        };

        // Add beta while alpha stays untouched (same PID, no extra alpha messages).
        let r2 = host.reconcile(vec![pkg_a.clone(), pkg_b.clone()], false);
        assert_eq!(r2.started, vec!["beta"]);
        assert_eq!(r2.unchanged, 1);
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Update::Upsert { plugin, .. } => assert_eq!(plugin, "beta"),
            other => panic!("unexpected {other:?}"),
        }

        // Modify alpha's executable length -> alpha reloads with a new PID while beta stays untouched.
        let updated_script = format!("{script}# v2 modification\n");
        let pkg_a2 = write_pkg(&base, "alpha", "never", &updated_script);
        let r3 = host.reconcile(vec![pkg_a2.clone(), pkg_b.clone()], false);
        assert_eq!(r3.reloaded, vec!["alpha"]);
        assert_eq!(r3.unchanged, 1);

        let mut saw_clear_a = false;
        let mut pid_a2 = None;
        for _ in 0..4 {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Update::Clear { plugin, id: None } if plugin == "alpha" => saw_clear_a = true,
                Update::Upsert { plugin, activity } if plugin == "alpha" => {
                    pid_a2 = Some(activity.detail);
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(saw_clear_a);
        assert_ne!(pid_a2.as_deref(), Some(pid_a1.as_str()));

        // Stop all -> clears both alpha & beta.
        let r4 = host.reconcile(vec![], false);
        assert_eq!(r4.stopped, vec!["alpha", "beta"]);
        let mut cleared = HashSet::new();
        for _ in 0..2 {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Update::Clear { plugin, id: None } => {
                    cleared.insert(plugin);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(cleared.contains("alpha") && cleared.contains("beta"));
    }

    #[test]
    fn stop_delivers_stdin_eof_and_sigkill_unblocks_sigterm_ignoring_plugins() {
        let base =
            std::env::temp_dir().join(format!("naarchy-kill-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        // 1) Cooperative stdin-EOF test: traps SIGTERM so only stdin EOF triggers exit & sentinel.
        let eof_sentinel = base.join("eof-seen");
        let eof_script = format!(
            "#!/bin/sh\ntrap '' TERM\nread hello\nprintf '{{\"type\":\"activity\",\"id\":\"e\",\"title\":\"ready\"}}\\n'\nread _eof\nprintf ok > '{}'\n",
            eof_sentinel.display()
        );
        let pkg_eof = write_pkg(&base, "eof-test", "never", &eof_script);
        let (sink, rx) = test_sink();
        let mut host =
            Host::new(base.join("data"), sink).with_stop_grace(Duration::from_millis(250));
        host.reconcile(vec![pkg_eof], false);
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Upsert { .. }
        ));
        host.reconcile(vec![], false);
        assert!(eof_sentinel.exists(), "stop() must close stdin for EOF");

        // 2) Stubborn plugin ignoring SIGTERM and holding stdout open is killed cleanly via SIGKILL.
        let stubborn_script = "#!/bin/sh\ntrap '' TERM\nread hello\nprintf '{\"type\":\"activity\",\"id\":\"s\",\"title\":\"stubborn\",\"detail\":\"'\"$$\"'\"}\\n'\nexec sleep 60\n";
        let pkg_stub = write_pkg(&base, "stubborn", "never", stubborn_script);
        host.reconcile(vec![pkg_stub], false);
        let stub_pid: i32 = loop {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Update::Upsert { plugin, activity } if plugin == "stubborn" => {
                    break activity.detail.parse().unwrap();
                }
                _ => {}
            }
        };
        let started = Instant::now();
        host.reconcile(vec![], false);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "SIGKILL escalation must finish promptly, took {:?}",
            started.elapsed()
        );
        assert!(
            !Path::new(&format!("/proc/{stub_pid}")).exists(),
            "stubborn pid {stub_pid} must be terminated and reaped by SIGKILL"
        );
    }

    #[test]
    fn backoff_cancellation_and_restart_never_retention() {
        let base =
            std::env::temp_dir().join(format!("naarchy-bo-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        let (sink, rx) = test_sink();
        let mut host = Host::new(base.join("data"), sink);

        // Crashing restart="always" plugin enters 2s backoff; stop cancels in <1s.
        let crash_pkg = write_pkg(&base, "crasher", "always", "#!/bin/sh\nexit 1\n");
        host.reconcile(vec![crash_pkg], false);
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Clear { ref plugin, id: None } if plugin == "crasher"
        ));
        let t0 = Instant::now();
        host.reconcile(vec![], false);
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "backoff cancellation took {:?}",
            t0.elapsed()
        );
        while rx.try_recv().is_ok() {}

        // Cleanly exited restart="never" plugin is retained and NOT respawned on unchanged reconcile.
        let once_pkg = write_pkg(
            &base,
            "once",
            "never",
            "#!/bin/sh\nread hello\nprintf '{\"type\":\"activity\",\"id\":\"o\",\"title\":\"done\"}\\n'\n",
        );
        let r1 = host.reconcile(vec![once_pkg.clone()], false);
        assert_eq!(r1.started, vec!["once"]);
        assert!(
            host.wait_entry_finished("once", Duration::from_secs(5)),
            "once supervisor must finish cleanly"
        );
        let r2 = host.reconcile(vec![once_pkg.clone()], false);
        assert!(r2.started.is_empty() && r2.reloaded.is_empty() && r2.unchanged == 1);
        // Explicit restart_exited = true (Verb::PluginReload) restarts it.
        let r3 = host.reconcile(vec![once_pkg], true);
        assert_eq!(r3.reloaded, vec!["once"]);
        host.shutdown();
    }

    #[test]
    fn fenced_sink_blocks_late_stale_generation_updates() {
        let (sink, rx) = test_sink();
        let gate = FencedSink::new(sink);
        FencedSink::register(&gate, "p", 1, false);
        // Replace gen 1 -> gen 2 (synchronously emits Clear).
        FencedSink::register(&gate, "p", 2, true);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Update::Clear {
                plugin: "p".into(),
                id: None
            }
        );
        // Gen 2 emits its live activity.
        let act2 = protocol::Activity {
            id: "a".into(),
            icon: String::new(),
            title: "gen-2".into(),
            detail: String::new(),
            started_at: None,
            priority: 40,
        };
        FencedSink::emit_if_current(
            &gate,
            "p",
            2,
            Update::Upsert {
                plugin: "p".into(),
                activity: act2.clone(),
            },
        );
        // Dying gen 1 tries to emit a stale Upsert and a stale exit Clear — both MUST be dropped!
        let act1 = protocol::Activity {
            title: "gen-1-stale".into(),
            ..act2.clone()
        };
        FencedSink::emit_if_current(
            &gate,
            "p",
            1,
            Update::Upsert {
                plugin: "p".into(),
                activity: act1,
            },
        );
        FencedSink::emit_if_current(
            &gate,
            "p",
            1,
            Update::Clear {
                plugin: "p".into(),
                id: None,
            },
        );

        let mut board = super::super::Board::default();
        while let Ok(u) = rx.try_recv() {
            board.apply(u);
        }
        assert_eq!(board.headline(0).unwrap().text, "gen-2");
    }
}
