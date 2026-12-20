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

use super::manifest::{self, Manifest, Package, Restart, SandboxMode};
use super::protocol::{self, Message};
use super::sandbox::{self, SandboxDecision, SandboxProbe, SandboxRuntime};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// What the island and Home need to know, tagged with the plugin it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Upsert {
        plugin: String,
        activity: protocol::Activity,
    },
    UpsertWidget {
        plugin: String,
        widget: protocol::HomeWidget,
    },
    Clear {
        plugin: String,
        id: Option<String>,
    },
}

pub type Sink = Arc<dyn Fn(Update) + Send + Sync>;
pub type StatusNotify = Arc<dyn Fn() + Send + Sync>;
pub(crate) type ExitNotify = Arc<dyn Fn() + Send + Sync>;

const STDOUT_BURST_LIMIT: f64 = 64.0;
const STDOUT_REFILL_PER_SEC: f64 = 32.0;

/// Per-plugin token bucket bounding stdout update delivery so a runaway loop
/// cannot flood the unbounded event channel or starve the GTK main loop.
#[derive(Debug)]
pub(crate) struct StdoutRateLimiter {
    burst: f64,
    refill_per_sec: f64,
    tokens: f64,
    last: Instant,
}

impl StdoutRateLimiter {
    pub(crate) fn new(burst: f64, refill_per_sec: f64, now: Instant) -> Self {
        let burst = burst.max(1.0);
        Self {
            burst,
            refill_per_sec: refill_per_sec.max(0.1),
            tokens: burst,
            last: now,
        }
    }

    pub(crate) fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Live supervisor state tracked per active plugin inside [`FencedSink`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeStatus {
    pub running: bool,
    pub blocked: bool,
    pub last_log: Option<String>,
}

/// Result of attempting to dispatch an API 2 `invoke` event to a plugin's stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvokeOutcome {
    Sent { seq: u64 },
    InvalidInput,
    NotRunning,
    UnsupportedApi,
    RateLimited,
    WouldBlock,
    BrokenPipe,
}

pub const ACTION_RATE_LIMIT_MAX: usize = 4;
pub const ACTION_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(1);

/// Per-plugin sliding-window rate limiter shared by `invoke` and URL actions.
#[derive(Debug)]
pub struct ActionRateLimiter {
    max_events: usize,
    window: Duration,
    windows: HashMap<String, VecDeque<Instant>>,
}

impl Default for ActionRateLimiter {
    fn default() -> Self {
        Self::new(ACTION_RATE_LIMIT_MAX, ACTION_RATE_LIMIT_WINDOW)
    }
}

impl ActionRateLimiter {
    pub fn new(max_events: usize, window: Duration) -> Self {
        Self {
            max_events: max_events.max(1),
            window,
            windows: HashMap::new(),
        }
    }

    fn prune(entries: &mut VecDeque<Instant>, now: Instant, window: Duration) {
        while let Some(&oldest) = entries.front() {
            if now.saturating_duration_since(oldest) >= window {
                entries.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn can_accept(&mut self, plugin: &str, now: Instant) -> bool {
        let Some(entries) = self.windows.get_mut(plugin) else {
            return true;
        };
        Self::prune(entries, now, self.window);
        if entries.is_empty() {
            self.windows.remove(plugin);
            return true;
        }
        entries.len() < self.max_events
    }

    pub fn record(&mut self, plugin: &str, now: Instant) {
        let entries = self.windows.entry(plugin.to_string()).or_default();
        Self::prune(entries, now, self.window);
        entries.push_back(now);
    }

    pub fn check_and_record(&mut self, plugin: &str, now: Instant) -> bool {
        if !self.can_accept(plugin, now) {
            return false;
        }
        self.record(plugin, now);
        true
    }

    pub fn retain_plugins(&mut self, active: &HashSet<&str>) {
        self.windows
            .retain(|name, _| active.contains(name.as_str()));
    }

    pub fn clear(&mut self) {
        self.windows.clear();
    }
}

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
const F_GETFL: i32 = 3;
const F_SETFL: i32 = 4;
const PIPE_BUF_LIMIT: usize = 4096;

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

/// Resolved sandbox execution plan embedded into [`PackageFingerprint`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum SandboxPlan {
    Unsandboxed,
    Sandboxed {
        bwrap: PathBuf,
        disable_userns: bool,
    },
}

/// Package identity used by [`Host::reconcile`] to leave unchanged plugins untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFingerprint {
    manifest: Manifest,
    program: PathBuf,
    dir_ino: u64,
    manifest_stamp: FileStamp,
    program_stamp: FileStamp,
    sandbox_plan: SandboxPlan,
}

impl PackageFingerprint {
    fn of(package: &Package, sandbox_plan: SandboxPlan) -> Option<Self> {
        let dir_meta = std::fs::symlink_metadata(&package.dir).ok()?;
        let manifest_stamp = FileStamp::of(&package.dir.join(manifest::MANIFEST_FILE))?;
        let program_stamp = FileStamp::of(&package.program)?;
        Some(Self {
            manifest: package.manifest.clone(),
            program: package.program.clone(),
            dir_ino: dir_meta.ino(),
            manifest_stamp,
            program_stamp,
            sandbox_plan,
        })
    }
}

/// Summary returned by [`Host::reconcile`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub started: Vec<String>,
    pub reloaded: Vec<String>,
    pub stopped: Vec<String>,
    pub blocked: Vec<(String, String)>,
    pub unchanged: usize,
}

struct FencedSink {
    active_gens: HashMap<String, u64>,
    statuses: HashMap<String, RuntimeStatus>,
    sink: Sink,
    status_notify: Option<StatusNotify>,
}

impl FencedSink {
    fn new(sink: Sink, status_notify: Option<StatusNotify>) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            active_gens: HashMap::new(),
            statuses: HashMap::new(),
            sink,
            status_notify,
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
        let notify = if let Ok(mut guard) = gate.lock() {
            guard.active_gens.insert(plugin.to_string(), generation);
            guard
                .statuses
                .insert(plugin.to_string(), RuntimeStatus::default());
            if clear_existing {
                (guard.sink)(Update::Clear {
                    plugin: plugin.to_string(),
                    id: None,
                });
            }
            guard.status_notify.clone()
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn remove_and_clear(gate: &Mutex<Self>, plugin: &str) {
        let notify = if let Ok(mut guard) = gate.lock() {
            guard.active_gens.remove(plugin);
            guard.statuses.remove(plugin);
            (guard.sink)(Update::Clear {
                plugin: plugin.to_string(),
                id: None,
            });
            guard.status_notify.clone()
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn rollback(gate: &Mutex<Self>, plugin: &str, generation: u64) {
        let notify = if let Ok(mut guard) = gate.lock() {
            if guard.active_gens.get(plugin) == Some(&generation) {
                guard.active_gens.remove(plugin);
                guard.statuses.remove(plugin);
                guard.status_notify.clone()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn set_running(gate: &Mutex<Self>, plugin: &str, generation: u64, running: bool) {
        let notify = if let Ok(mut guard) = gate.lock() {
            if guard.active_gens.get(plugin) == Some(&generation) {
                let entry = guard.statuses.entry(plugin.to_string()).or_default();
                let mut changed = false;
                if entry.running != running {
                    entry.running = running;
                    changed = true;
                }
                if running && entry.blocked {
                    entry.blocked = false;
                    changed = true;
                }
                if changed {
                    guard.status_notify.clone()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn set_blocked_with_log(
        gate: &Mutex<Self>,
        plugin: &str,
        generation: u64,
        raw_log: Option<&str>,
    ) {
        let clean = raw_log
            .map(|line| protocol::sanitize_status_line(line, protocol::MAX_STATUS_LOG_CHARS))
            .filter(|s| !s.is_empty());
        let notify = if let Ok(mut guard) = gate.lock() {
            if guard.active_gens.get(plugin) == Some(&generation) {
                let entry = guard.statuses.entry(plugin.to_string()).or_default();
                let mut changed = false;
                if entry.running {
                    entry.running = false;
                    changed = true;
                }
                if !entry.blocked {
                    entry.blocked = true;
                    changed = true;
                }
                if let Some(msg) = clean {
                    if entry.last_log.as_deref() != Some(msg.as_str()) {
                        entry.last_log = Some(msg);
                        changed = true;
                    }
                }
                if changed {
                    guard.status_notify.clone()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn set_policy_blocked(gate: &Mutex<Self>, plugin: &str, raw_reason: &str) {
        let clean = protocol::sanitize_status_line(raw_reason, protocol::MAX_STATUS_LOG_CHARS);
        let notify = if let Ok(mut guard) = gate.lock() {
            guard.active_gens.remove(plugin);
            (guard.sink)(Update::Clear {
                plugin: plugin.to_string(),
                id: None,
            });
            let next = RuntimeStatus {
                running: false,
                blocked: true,
                last_log: (!clean.is_empty()).then_some(clean),
            };
            let changed = guard.statuses.get(plugin) != Some(&next);
            guard.statuses.insert(plugin.to_string(), next);
            if changed {
                guard.status_notify.clone()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn retain_status_keys(gate: &Mutex<Self>, keep: &HashSet<&str>) {
        let notify = if let Ok(mut guard) = gate.lock() {
            let before = guard.statuses.len();
            guard
                .statuses
                .retain(|name, _| keep.contains(name.as_str()));
            if guard.statuses.len() != before {
                guard.status_notify.clone()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn record_log(gate: &Mutex<Self>, plugin: &str, generation: u64, raw: &str) {
        let clean = protocol::sanitize_status_line(raw, protocol::MAX_STATUS_LOG_CHARS);
        if clean.is_empty() {
            return;
        }
        let notify = if let Ok(mut guard) = gate.lock() {
            if guard.active_gens.get(plugin) == Some(&generation) {
                let entry = guard.statuses.entry(plugin.to_string()).or_default();
                if entry.last_log.as_deref() != Some(clean.as_str()) {
                    entry.last_log = Some(clean);
                    guard.status_notify.clone()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn set_stopped_with_log(
        gate: &Mutex<Self>,
        plugin: &str,
        generation: u64,
        raw_log: Option<&str>,
    ) {
        let clean = raw_log
            .map(|line| protocol::sanitize_status_line(line, protocol::MAX_STATUS_LOG_CHARS))
            .filter(|s| !s.is_empty());
        let notify = if let Ok(mut guard) = gate.lock() {
            if guard.active_gens.get(plugin) == Some(&generation) {
                let entry = guard.statuses.entry(plugin.to_string()).or_default();
                let mut changed = false;
                if entry.running {
                    entry.running = false;
                    changed = true;
                }
                if let Some(msg) = clean {
                    if entry.last_log.as_deref() != Some(msg.as_str()) {
                        entry.last_log = Some(msg);
                        changed = true;
                    }
                }
                if changed {
                    guard.status_notify.clone()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn snapshot_statuses(gate: &Mutex<Self>) -> HashMap<String, RuntimeStatus> {
        gate.lock()
            .map(|guard| guard.statuses.clone())
            .unwrap_or_default()
    }
}

struct StopState {
    stopped: bool,
    killed: bool,
    finished: bool,
    sandboxed: bool,
    pgid: Option<u32>,
    stdin: Option<ChildStdin>,
    stdin_nonblock: bool,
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
                sandboxed: false,
                pgid: None,
                stdin: None,
                stdin_nonblock: false,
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
            state.stdin_nonblock = false;
            let had_stdin = state.stdin.take().is_some();
            if let Some(pgid) = state.pgid {
                // Under bubblewrap, SIGTERM terminates bwrap immediately and
                // --die-with-parent SIGKILLs the PID namespace before the plugin
                // can observe stdin EOF and flush /data. Drop stdin first so
                // cooperative sandboxed plugins exit cleanly during stop_grace;
                // uncooperative ones escalate to SIGKILL in force_kill_if_running().
                if !(state.sandboxed && had_stdin) {
                    signal_target(pgid, SIGTERM, self.isolate_pgrp);
                }
            }
            self.cvar.notify_all();
        }
    }

    fn force_kill_if_running(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.killed = true;
            state.stdin_nonblock = false;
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
            state.sandboxed = false;
            state.pgid = None;
            state.stdin_nonblock = false;
            drop(state.stdin.take());
            self.cvar.notify_all();
        }
    }
}

fn set_fd_nonblock(fd: std::os::unix::io::RawFd) -> bool {
    extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    // SAFETY: `fd` is a valid owned pipe file descriptor. C `fcntl` is variadic;
    // `F_GETFL` takes no extra args and `F_SETFL` takes one `c_int` flags arg.
    unsafe {
        let flags = fcntl(fd, F_GETFL);
        if flags < 0 {
            return false;
        }
        fcntl(fd, F_SETFL, flags | crate::util::O_NONBLOCK) >= 0
    }
}

enum PipeWriteError {
    WouldBlock,
    BrokenOrFatal,
}

/// Issue one atomic non-blocking `write(2)` of a single NDJSON line `<= PIPE_BUF`.
/// Never uses `writeln!` or `write_all` so partial JSON frames cannot occur.
fn write_atomic_nonblock(stdin: &mut ChildStdin, payload: &[u8]) -> Result<(), PipeWriteError> {
    if payload.is_empty() || payload.len() > PIPE_BUF_LIMIT {
        return Err(PipeWriteError::BrokenOrFatal);
    }
    loop {
        match stdin.write(payload) {
            Ok(n) if n == payload.len() => return Ok(()),
            Ok(_) => return Err(PipeWriteError::BrokenOrFatal),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                return Err(PipeWriteError::WouldBlock);
            }
            Err(_) => return Err(PipeWriteError::BrokenOrFatal),
        }
    }
}

struct FinishGuard {
    stop: Arc<StopSignal>,
    on_exit: Option<ExitNotify>,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.stop.mark_finished();
        if let Some(cb) = &self.on_exit {
            cb();
        }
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
    api: u32,
    stop: Arc<StopSignal>,
}

pub struct Host {
    data_root: PathBuf,
    gate: Arc<Mutex<FencedSink>>,
    entries: HashMap<String, SupervisedEntry>,
    active_stops: Mutex<Vec<Arc<StopSignal>>>,
    rate_limiter: ActionRateLimiter,
    require_sandbox: Arc<AtomicBool>,
    sandbox_probe: SandboxProbe,
    next_gen: u64,
    next_invoke_seq: u64,
    isolate_pgrp: bool,
    stop_grace: Duration,
    on_exit: Option<ExitNotify>,
}

impl Host {
    /// Create an empty daemon host (process-group isolated).
    #[cfg(test)]
    pub fn new(data_root: PathBuf, sink: Sink) -> Self {
        Self::new_with_policy(data_root, sink, None, false, SandboxProbe::system())
    }

    pub fn new_with_policy(
        data_root: PathBuf,
        sink: Sink,
        status_notify: Option<StatusNotify>,
        require_sandbox: bool,
        sandbox_probe: SandboxProbe,
    ) -> Self {
        Self {
            data_root,
            gate: FencedSink::new(sink, status_notify),
            entries: HashMap::new(),
            active_stops: Mutex::new(Vec::new()),
            rate_limiter: ActionRateLimiter::default(),
            require_sandbox: Arc::new(AtomicBool::new(require_sandbox)),
            sandbox_probe,
            next_gen: 0,
            next_invoke_seq: 0,
            isolate_pgrp: true,
            stop_grace: DEFAULT_STOP_GRACE,
            on_exit: None,
        }
    }

    pub fn set_require_sandbox(&mut self, require_sandbox: bool) {
        self.require_sandbox
            .store(require_sandbox, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn with_stop_grace(mut self, grace: Duration) -> Self {
        self.stop_grace = grace;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_sandbox_policy(
        mut self,
        require_sandbox: bool,
        probe: SandboxProbe,
    ) -> Self {
        self.require_sandbox
            .store(require_sandbox, Ordering::SeqCst);
        self.sandbox_probe = probe;
        self
    }

    /// Start one plugin in the caller's process group (for `naarchy plugin run`
    /// so terminal Ctrl-C reaches the plugin directly). Enforces sandbox policy
    /// fail-closed before spawning so callers never deadlock waiting on stdout.
    #[cfg(test)]
    pub fn start_foreground(
        package: Package,
        data_root: PathBuf,
        require_sandbox: bool,
        sandbox_probe: SandboxProbe,
        sink: Sink,
    ) -> Result<Self, String> {
        Self::start_foreground_with_exit(
            package,
            data_root,
            require_sandbox,
            sandbox_probe,
            sink,
            None,
        )
    }

    pub(crate) fn start_foreground_with_exit(
        package: Package,
        data_root: PathBuf,
        require_sandbox: bool,
        sandbox_probe: SandboxProbe,
        sink: Sink,
        on_exit: Option<ExitNotify>,
    ) -> Result<Self, String> {
        let runtime = if package.manifest.sandbox == SandboxMode::Strict {
            sandbox_probe.probe()
        } else {
            SandboxRuntime::Unavailable {
                reason: String::new(),
            }
        };
        if let SandboxDecision::Refused(reason) =
            sandbox::evaluate_policy(package.manifest.sandbox, require_sandbox, &runtime)
        {
            return Err(reason);
        }
        let mut host = Self {
            data_root,
            gate: FencedSink::new(sink, None),
            entries: HashMap::new(),
            active_stops: Mutex::new(Vec::new()),
            rate_limiter: ActionRateLimiter::default(),
            require_sandbox: Arc::new(AtomicBool::new(require_sandbox)),
            sandbox_probe,
            next_gen: 0,
            next_invoke_seq: 0,
            isolate_pgrp: false,
            stop_grace: DEFAULT_STOP_GRACE,
            on_exit,
        };
        let report = host.reconcile_with_runtime(vec![package], false, Some(&runtime));
        if report.started.is_empty() {
            let reason = report
                .blocked
                .into_iter()
                .next()
                .map(|(_, r)| r)
                .unwrap_or_else(|| "could not start plugin".into());
            return Err(reason);
        }
        Ok(host)
    }

    /// Snapshot live generation-fenced supervisor statuses for every active entry.
    #[cfg(test)]
    pub fn runtime_statuses(&self) -> HashMap<String, RuntimeStatus> {
        FencedSink::snapshot_statuses(&self.gate)
    }

    /// Shared handle to live status map for lock-light reads from `PluginLoader`.
    pub(crate) fn status_snapshot_reader(
        &self,
    ) -> impl Fn() -> HashMap<String, RuntimeStatus> + Send + Sync {
        let gate = self.gate.clone();
        move || FencedSink::snapshot_statuses(&gate)
    }

    /// Deliver one rate-limited, non-blocking API 2 `invoke` NDJSON line to `plugin`'s stdin.
    pub fn invoke(&mut self, plugin: &str, id: &str, token: &str) -> InvokeOutcome {
        self.invoke_at(plugin, id, token, Instant::now())
    }

    pub(crate) fn invoke_at(
        &mut self,
        plugin: &str,
        id: &str,
        token: &str,
        now: Instant,
    ) -> InvokeOutcome {
        if !protocol::valid_id(id) || protocol::validate_invoke_token(token).is_err() {
            return InvokeOutcome::InvalidInput;
        }
        let Some(entry) = self.entries.get(plugin) else {
            return InvokeOutcome::NotRunning;
        };
        if entry.api < manifest::API_V2 {
            return InvokeOutcome::UnsupportedApi;
        }
        if entry.stop.is_stopped() || entry.stop.is_finished() {
            return InvokeOutcome::NotRunning;
        }
        if !self.rate_limiter.can_accept(plugin, now) {
            return InvokeOutcome::RateLimited;
        }
        let seq = self.next_invoke_seq.wrapping_add(1).max(1);
        let Ok(mut payload) = serde_json::to_vec(&protocol::InvokeEvent::new(id, token, seq))
        else {
            return InvokeOutcome::InvalidInput;
        };
        payload.push(b'\n');
        if payload.len() > PIPE_BUF_LIMIT {
            return InvokeOutcome::InvalidInput;
        }

        let write_result = {
            let Ok(mut state) = entry.stop.state.lock() else {
                return InvokeOutcome::NotRunning;
            };
            if state.stopped || state.finished || !state.stdin_nonblock {
                return InvokeOutcome::NotRunning;
            }
            let Some(stdin) = state.stdin.as_mut() else {
                return InvokeOutcome::NotRunning;
            };
            match write_atomic_nonblock(stdin, &payload) {
                Ok(()) => Ok(()),
                Err(PipeWriteError::WouldBlock) => Err(PipeWriteError::WouldBlock),
                Err(PipeWriteError::BrokenOrFatal) => {
                    state.stdin_nonblock = false;
                    drop(state.stdin.take());
                    Err(PipeWriteError::BrokenOrFatal)
                }
            }
        };

        match write_result {
            Ok(()) => {
                self.next_invoke_seq = seq;
                self.rate_limiter.record(plugin, now);
                InvokeOutcome::Sent { seq }
            }
            Err(PipeWriteError::WouldBlock) => {
                log::warn!("plugin {plugin}: stdin full, dropping invoke for {id}");
                InvokeOutcome::WouldBlock
            }
            Err(PipeWriteError::BrokenOrFatal) => {
                log::debug!("plugin {plugin}: stdin closed, dropping invoke for {id}");
                InvokeOutcome::BrokenPipe
            }
        }
    }

    /// Convenience starter used by unit tests.
    #[cfg(test)]
    pub fn start(packages: Vec<Package>, data_root: PathBuf, sink: Sink) -> Self {
        let mut host = Self::new(data_root, sink);
        host.reconcile(packages, false);
        host
    }

    /// Reconcile running plugins against `packages` (probing `bwrap` at most once
    /// when any package needs strict sandboxing).
    #[cfg(test)]
    pub fn reconcile(&mut self, packages: Vec<Package>, restart_exited: bool) -> ReconcileReport {
        self.reconcile_with_runtime(packages, restart_exited, None)
    }

    /// Reconcile running plugins against `packages` using an optional pre-probed
    /// [`SandboxRuntime`] so `LoaderCore` and `Host` probe `bwrap` at most once per cycle.
    ///
    /// - Refused packages (missing/broken `bwrap` or `plugins.require_sandbox = true`
    ///   for `sandbox = "none"`) are excluded fail-closed, stopped if previously running,
    ///   and recorded in `report.blocked` and `RuntimeStatus.blocked`.
    /// - Removed packages are stopped (stdin EOF -> bounded `SIGKILL`) and cleared.
    /// - Modified packages (`PackageFingerprint` diff, including sandbox plan), or exited
    ///   packages when `restart_exited == true`, are stopped and reaped BEFORE starting
    ///   the replacement so old/new instances never race on `$NAARCHY_PLUGIN_DATA`.
    pub fn reconcile_with_runtime(
        &mut self,
        packages: Vec<Package>,
        restart_exited: bool,
        runtime_override: Option<&SandboxRuntime>,
    ) -> ReconcileReport {
        let mut report = ReconcileReport::default();
        let require_sandbox = self.require_sandbox.load(Ordering::SeqCst);
        let needs_strict = packages
            .iter()
            .any(|p| p.manifest.sandbox == SandboxMode::Strict);
        let probed_runtime;
        let runtime = if let Some(rt) = runtime_override {
            rt
        } else if needs_strict {
            probed_runtime = self.sandbox_probe.probe();
            &probed_runtime
        } else {
            probed_runtime = SandboxRuntime::Unavailable {
                reason: String::new(),
            };
            &probed_runtime
        };

        let mut desired: Vec<(Package, PackageFingerprint)> = Vec::new();
        let mut blocked: Vec<(String, String)> = Vec::new();
        let mut seen = HashSet::new();
        for pkg in packages {
            if !seen.insert(pkg.manifest.name.clone()) {
                continue;
            }
            let plan =
                match sandbox::evaluate_policy(pkg.manifest.sandbox, require_sandbox, runtime) {
                    SandboxDecision::Unsandboxed => SandboxPlan::Unsandboxed,
                    SandboxDecision::Sandboxed {
                        bwrap,
                        disable_userns,
                    } => SandboxPlan::Sandboxed {
                        bwrap,
                        disable_userns,
                    },
                    SandboxDecision::Refused(reason) => {
                        log::warn!(
                            "plugin {} refused by sandbox policy: {}",
                            sanitize_log_line(&pkg.manifest.name),
                            sanitize_log_line(&reason)
                        );
                        blocked.push((pkg.manifest.name.clone(), reason));
                        continue;
                    }
                };
            if let Some(fp) = PackageFingerprint::of(&pkg, plan) {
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

        // Fence removed, blocked, & replaced plugins immediately, then stop all in parallel.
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

        // Record fail-closed policy blocks in FencedSink and drop stale status keys.
        for (name, reason) in &blocked {
            FencedSink::set_policy_blocked(&self.gate, name, reason);
        }
        report.blocked = blocked;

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
        let active_names: HashSet<&str> = self.entries.keys().map(String::as_str).collect();
        let mut keep_status = active_names.clone();
        keep_status.extend(report.blocked.iter().map(|(n, _)| n.as_str()));
        FencedSink::retain_status_keys(&self.gate, &keep_status);
        self.rate_limiter.retain_plugins(&active_names);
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
        let api = package.manifest.api;
        let initial_plan = fingerprint.sandbox_plan.clone();
        let stop = StopSignal::new(self.isolate_pgrp);
        FencedSink::register(&self.gate, &name, generation, clear_existing);

        let runner = Runner {
            package,
            data_root: self.data_root.clone(),
            generation,
            gate: self.gate.clone(),
            stop: stop.clone(),
            require_sandbox: self.require_sandbox.clone(),
            sandbox_probe: self.sandbox_probe.clone(),
            initial_plan,
            on_exit: self.on_exit.clone(),
        };
        let thread_name = format!("naarchy-plugin-{name}");
        match std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || runner.supervise())
        {
            Ok(_) => {
                self.entries.insert(
                    name,
                    SupervisedEntry {
                        fingerprint,
                        api,
                        stop,
                    },
                );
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
        let notify = if let Ok(mut guard) = self.gate.lock() {
            let names: Vec<String> = guard.active_gens.keys().cloned().collect();
            guard.active_gens.clear();
            guard.statuses.clear();
            for plugin in names {
                (guard.sink)(Update::Clear { plugin, id: None });
            }
            guard.status_notify.clone()
        } else {
            None
        };
        if let Some(notify) = notify {
            notify();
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
    require_sandbox: Arc<AtomicBool>,
    sandbox_probe: SandboxProbe,
    initial_plan: SandboxPlan,
    on_exit: Option<ExitNotify>,
}

struct RunOutcome {
    success: bool,
    fatal_sandbox: bool,
    error: Option<String>,
}

impl RunOutcome {
    fn fatal_sandbox(reason: impl Into<String>) -> Self {
        Self {
            success: false,
            fatal_sandbox: true,
            error: Some(reason.into()),
        }
    }
}

impl Runner {
    fn supervise(self) {
        let _finish = FinishGuard {
            stop: self.stop.clone(),
            on_exit: self.on_exit.clone(),
        };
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
                        let clean = sanitize_log_line(&error);
                        log::warn!("plugin {name} failed re-validation before restart: {clean}");
                        FencedSink::set_stopped_with_log(
                            &self.gate,
                            &name,
                            self.generation,
                            Some(&clean),
                        );
                        break;
                    }
                }
            }
            attempt += 1;
            let started = Instant::now();
            let outcome = self.run_once(attempt);
            FencedSink::emit_if_current(
                &self.gate,
                &name,
                self.generation,
                Update::Clear {
                    plugin: name.clone(),
                    id: None,
                },
            );
            if outcome.fatal_sandbox {
                if !self.stop.is_stopped() {
                    FencedSink::set_blocked_with_log(
                        &self.gate,
                        &name,
                        self.generation,
                        outcome.error.as_deref(),
                    );
                } else {
                    FencedSink::set_running(&self.gate, &name, self.generation, false);
                }
                break;
            }
            let restart = match self.package.manifest.restart {
                Restart::Never => false,
                Restart::OnFailure => !outcome.success,
                Restart::Always => true,
            };
            if !restart || self.stop.is_stopped() {
                if !self.stop.is_stopped() {
                    FencedSink::set_stopped_with_log(
                        &self.gate,
                        &name,
                        self.generation,
                        outcome.error.as_deref(),
                    );
                } else {
                    FencedSink::set_running(&self.gate, &name, self.generation, false);
                }
                break;
            }
            if started.elapsed() >= HEALTHY_RUN {
                backoff = FIRST_BACKOFF;
            }
            let status_note = match outcome.error {
                Some(err) => format!("{err} (restarting in {}s)", backoff.as_secs()),
                None => format!("restarting in {}s", backoff.as_secs()),
            };
            FencedSink::set_stopped_with_log(
                &self.gate,
                &name,
                self.generation,
                Some(&status_note),
            );
            log::info!("plugin {name} exited; restarting in {}s", backoff.as_secs());
            if self.stop.wait_backoff(backoff) {
                break;
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    fn resolve_launch_plan(&self, attempt: u64) -> Result<SandboxPlan, String> {
        let req = self.require_sandbox.load(Ordering::SeqCst);
        if attempt == 1 {
            if req && self.package.manifest.sandbox == SandboxMode::None {
                return Err(
                    "requires sandbox = \"strict\" (plugins.require_sandbox = true)".into(),
                );
            }
            if self.package.manifest.sandbox == SandboxMode::Strict
                && matches!(self.initial_plan, SandboxPlan::Unsandboxed)
            {
                return Err("sandbox = \"strict\" requires bubblewrap".into());
            }
            return Ok(self.initial_plan.clone());
        }
        let runtime = if self.package.manifest.sandbox == SandboxMode::Strict {
            self.sandbox_probe.probe()
        } else {
            SandboxRuntime::Unavailable {
                reason: String::new(),
            }
        };
        match sandbox::evaluate_policy(self.package.manifest.sandbox, req, &runtime) {
            SandboxDecision::Unsandboxed => Ok(SandboxPlan::Unsandboxed),
            SandboxDecision::Sandboxed {
                bwrap,
                disable_userns,
            } => Ok(SandboxPlan::Sandboxed {
                bwrap,
                disable_userns,
            }),
            SandboxDecision::Refused(reason) => Err(reason),
        }
    }

    fn run_once(&self, attempt: u64) -> RunOutcome {
        let name = &self.package.manifest.name;
        // Enforce sandbox policy fail-closed BEFORE creating plugin data directories.
        let plan = match self.resolve_launch_plan(attempt) {
            Ok(plan) => plan,
            Err(reason) => {
                log::warn!(
                    "plugin {name} refused by sandbox policy: {}",
                    sanitize_log_line(&reason)
                );
                return RunOutcome::fatal_sandbox(reason);
            }
        };

        if let Some(parent) = self.data_root.parent() {
            match super::check_parent_dir(&self.data_root) {
                Ok(true) => {}
                Ok(false) => {
                    if let Err(error) = ensure_private_dir(parent, 0o700) {
                        log::warn!(
                            "plugin {name} data parent unsafe: {}",
                            sanitize_log_line(&error.to_string())
                        );
                        return RunOutcome {
                            success: false,
                            fatal_sandbox: false,
                            error: Some("plugin data parent directory unsafe".into()),
                        };
                    }
                }
                Err(error) => {
                    log::warn!(
                        "plugin {name} data parent unsafe: {}",
                        sanitize_log_line(&error)
                    );
                    return RunOutcome {
                        success: false,
                        fatal_sandbox: false,
                        error: Some("plugin data parent directory unsafe".into()),
                    };
                }
            }
        }
        if let Err(error) = ensure_private_dir(&self.data_root, 0o700) {
            log::warn!(
                "plugin {name} data root unsafe: {}",
                sanitize_log_line(&error.to_string())
            );
            return RunOutcome {
                success: false,
                fatal_sandbox: false,
                error: Some("plugin data directory unsafe".into()),
            };
        }
        let data = self.data_root.join(name);
        if let Err(error) = ensure_private_dir(&data, 0o700) {
            log::warn!(
                "plugin {name} data dir unsafe: {}",
                sanitize_log_line(&error.to_string())
            );
            return RunOutcome {
                success: false,
                fatal_sandbox: false,
                error: Some("plugin data directory unsafe".into()),
            };
        }
        if self.stop.is_stopped() {
            return RunOutcome {
                success: true,
                fatal_sandbox: false,
                error: None,
            };
        }

        let api = self.package.manifest.api;
        let (mut cmd, sandboxed) = match plan {
            SandboxPlan::Sandboxed {
                bwrap,
                disable_userns,
            } => match sandbox::build_bwrap_command(&bwrap, disable_userns, &self.package, &data) {
                Ok(cmd) => (cmd, true),
                Err(reason) => {
                    log::warn!(
                        "plugin {name} sandbox setup refused: {}",
                        sanitize_log_line(&reason)
                    );
                    return RunOutcome::fatal_sandbox(reason);
                }
            },
            SandboxPlan::Unsandboxed => {
                // Belt-and-suspenders guard: never execute unsandboxed if strict or required.
                if self.package.manifest.sandbox == SandboxMode::Strict
                    || self.require_sandbox.load(Ordering::SeqCst)
                {
                    return RunOutcome::fatal_sandbox(
                        "requires sandbox = \"strict\" (plugins.require_sandbox = true)",
                    );
                }
                let mut cmd = Command::new(&self.package.program);
                cmd.args(&self.package.manifest.args)
                    .current_dir(&self.package.dir)
                    .env("NAARCHY_API", api.to_string())
                    .env("NAARCHY_PLUGIN", name)
                    .env("NAARCHY_PLUGIN_DIR", &self.package.dir)
                    .env("NAARCHY_PLUGIN_DATA", &data)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                (cmd, false)
            }
        };
        if self.stop.isolate_pgrp {
            cmd.process_group(0);
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                log::warn!("plugin {name} failed to start: {error}");
                if sandboxed {
                    return RunOutcome::fatal_sandbox(format!(
                        "bubblewrap failed to start ({})",
                        error.kind()
                    ));
                }
                return RunOutcome {
                    success: false,
                    fatal_sandbox: false,
                    error: Some(format!("failed to start ({})", error.kind())),
                };
            }
        };
        let pid = child.id();

        // Set O_NONBLOCK on our write end before sending `hello` so future API 2
        // `invoke` writes are atomic (<= PIPE_BUF) and never block supervision.
        let mut stdin = child.stdin.take();
        let mut stdin_nonblock = false;
        if let Some(input) = stdin.as_mut() {
            stdin_nonblock = set_fd_nonblock(input.as_raw_fd());
            if let Ok(mut hello) = serde_json::to_vec(&protocol::Hello::new(api, name)) {
                hello.push(b'\n');
                let write_ok = if stdin_nonblock {
                    matches!(
                        write_atomic_nonblock(input, &hello),
                        Ok(()) | Err(PipeWriteError::WouldBlock)
                    )
                } else {
                    input.write_all(&hello).is_ok()
                };
                if !write_ok {
                    stdin_nonblock = false;
                    stdin = None;
                }
            }
        }

        // Register (pgid, stdin, sandboxed) under StopSignal; if stopped mid-spawn, terminate cleanly.
        let mut started_live = false;
        if let Ok(mut state) = self.stop.state.lock() {
            state.pgid = Some(pid);
            state.sandboxed = sandboxed;
            if state.killed {
                drop(stdin);
                signal_target(pid, SIGKILL, self.stop.isolate_pgrp);
            } else if state.stopped {
                let had_stdin = stdin.is_some();
                drop(stdin);
                if !(sandboxed && had_stdin) {
                    signal_target(pid, SIGTERM, self.stop.isolate_pgrp);
                }
            } else {
                state.stdin = stdin;
                state.stdin_nonblock = stdin_nonblock;
                started_live = true;
            }
        }
        if started_live {
            FencedSink::set_running(&self.gate, name, self.generation, true);
        }

        if let Some(stderr) = child.stderr.take() {
            let label = name.clone();
            let _ = std::thread::Builder::new()
                .name(format!("naarchy-plugin-{label}-stderr"))
                .spawn(move || drain_stderr(stderr, &label));
        }

        let slot = self.package.manifest.slot;
        let allow_url_actions = self.package.manifest.sandbox != SandboxMode::Strict
            || self
                .package
                .manifest
                .has_permission(manifest::Permission::Network);
        let stdout_handle = child.stdout.take().and_then(|stdout| {
            let plugin = name.clone();
            let gate = self.gate.clone();
            let generation = self.generation;
            std::thread::Builder::new()
                .name(format!("naarchy-plugin-{plugin}-stdout"))
                .spawn(move || {
                    let mut limiter = StdoutRateLimiter::new(
                        STDOUT_BURST_LIMIT,
                        STDOUT_REFILL_PER_SEC,
                        Instant::now(),
                    );
                    read_messages_for(stdout, api, slot, |message| match message {
                        Message::Upsert(mut activity) => {
                            if !allow_url_actions
                                && matches!(activity.action, Some(protocol::Action::Url(_)))
                            {
                                log::debug!(
                                    "plugin {plugin}: stripping URL action (sandbox = strict without network permission)"
                                );
                                activity.action = None;
                            }
                            if !limiter.allow(Instant::now()) {
                                log::debug!("plugin {plugin}: stdout update rate-limited");
                                return;
                            }
                            FencedSink::emit_if_current(
                                &gate,
                                &plugin,
                                generation,
                                Update::Upsert {
                                    plugin: plugin.clone(),
                                    activity,
                                },
                            );
                        }
                        Message::UpsertWidget(mut widget) => {
                            if !allow_url_actions {
                                for row in &mut widget.rows {
                                    if matches!(row.action, Some(protocol::Action::Url(_))) {
                                        log::debug!(
                                            "plugin {plugin}: stripping widget URL action (sandbox = strict without network permission)"
                                        );
                                        row.action = None;
                                    }
                                }
                            }
                            if !limiter.allow(Instant::now()) {
                                log::debug!("plugin {plugin}: stdout widget update rate-limited");
                                return;
                            }
                            FencedSink::emit_if_current(
                                &gate,
                                &plugin,
                                generation,
                                Update::UpsertWidget {
                                    plugin: plugin.clone(),
                                    widget,
                                },
                            );
                        }
                        Message::Clear(id) => {
                            // Plugin-wide clear (id == None) always bypasses the stdout bucket.
                            if id.is_some() && !limiter.allow(Instant::now()) {
                                log::debug!("plugin {plugin}: stdout clear rate-limited");
                                return;
                            }
                            FencedSink::emit_if_current(
                                &gate,
                                &plugin,
                                generation,
                                Update::Clear {
                                    plugin: plugin.clone(),
                                    id,
                                },
                            );
                        }
                        Message::Log { level, message } => {
                            log::log!(level, "plugin {plugin}: {message}");
                            if level != log::Level::Debug {
                                FencedSink::record_log(&gate, &plugin, generation, &message);
                            }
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
                            state.sandboxed = false;
                            state.pgid = None;
                            state.stdin_nonblock = false;
                            drop(state.stdin.take());
                            Some(Ok(status))
                        }
                        Ok(None) => None,
                        Err(e) => {
                            state.sandboxed = false;
                            state.pgid = None;
                            state.stdin_nonblock = false;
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
                state.sandboxed = false;
                state.pgid = None;
                state.stdin_nonblock = false;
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
                    RunOutcome {
                        success: false,
                        fatal_sandbox: false,
                        error: Some(format!("exited with {status}")),
                    }
                } else {
                    RunOutcome {
                        success: status.success(),
                        fatal_sandbox: false,
                        error: None,
                    }
                }
            }
            Err(_) => RunOutcome {
                success: false,
                fatal_sandbox: false,
                error: Some("plugin process failed".into()),
            },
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
    protocol::sanitize_status_line(line, 512)
}

/// Read newline-delimited messages for a specific API version and slot with a
/// hard per-line memory bound. Oversized lines are skipped up to their newline,
/// never buffered whole.
pub fn read_messages_for(
    reader: impl Read,
    api: u32,
    slot: manifest::Slot,
    mut on_message: impl FnMut(Message),
) {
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
            if let Some(message) = protocol::parse_line_for(line.trim_end(), api, slot) {
                on_message(message);
            }
        }
    }
}

/// Read newline-delimited messages for a `live-activity` plugin with a hard
/// per-line memory bound.
#[cfg_attr(not(test), allow(dead_code))]
pub fn read_messages(reader: impl Read, api: u32, on_message: impl FnMut(Message)) {
    read_messages_for(reader, api, manifest::Slot::LiveActivity, on_message);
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

    fn write_pkg_with_api(
        root: &Path,
        name: &str,
        api: u32,
        restart: &str,
        script: &str,
    ) -> Package {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let manifest_path = dir.join("plugin.toml");
        std::fs::write(
            &manifest_path,
            format!(
                "name = \"{name}\"\nversion = \"1\"\napi = {api}\nexec = \"run\"\nrestart = \"{restart}\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let run = dir.join("run");
        std::fs::write(&run, script).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        manifest::load(&dir).unwrap()
    }

    fn write_pkg(root: &Path, name: &str, restart: &str, script: &str) -> Package {
        write_pkg_with_api(root, name, manifest::API_V1, restart, script)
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
        read_messages(&input[..], manifest::API_V2, |m| seen.push(m));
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
        let gate = FencedSink::new(sink, None);
        FencedSink::register(&gate, "p", 1, false);
        FencedSink::set_running(&gate, "p", 1, true);
        // Replace gen 1 -> gen 2 (synchronously emits Clear and resets RuntimeStatus).
        FencedSink::register(&gate, "p", 2, true);
        FencedSink::set_running(&gate, "p", 2, true);
        FencedSink::record_log(&gate, "p", 2, "gen-2 ok");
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
            action: None,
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
        // Dying gen 1 tries to emit stale Upsert/Clear/status/log — ALL MUST be dropped!
        FencedSink::set_stopped_with_log(&gate, "p", 1, Some("gen-1 died"));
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
        let statuses = FencedSink::snapshot_statuses(&gate);
        assert_eq!(
            statuses.get("p"),
            Some(&RuntimeStatus {
                running: true,
                blocked: false,
                last_log: Some("gen-2 ok".into()),
            })
        );
    }

    #[test]
    fn api_v2_invoke_delivers_ndjson_enforces_rate_limits_and_handles_broken_and_full_pipes() {
        let base =
            std::env::temp_dir().join(format!("naarchy-inv-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        // 1) API 2 plugin verifies NAARCHY_API=2 and hello.api==2, emits invoke activity,
        //    then echoes every received invoke line back as an activity detail.
        let v2_script = r#"#!/bin/sh
read hello
case "$hello" in *'"api":2'*) ;; *) exit 3;; esac
[ "$NAARCHY_API" = "2" ] || exit 4
printf '{"type":"log","level":"warn","message":"\\u001b[31mready\\u001b[0m"}\n'
printf 'raw-stderr-secret-must-not-appear\n' >&2
printf '{"type":"activity","id":"item-1","title":"ready","action":{"kind":"invoke","token":"focus-9"}}\n'
while IFS= read -r line; do
  printf '{"type":"activity","id":"echo","title":"invoked","detail":"%s"}\n' "$(printf '%s' "$line" | tr '"' "'")"
done
"#;
        // 2) API 1 plugin verifies hello.api==1 and NAARCHY_API=1, refuses invoke.
        let v1_script = r#"#!/bin/sh
read hello
case "$hello" in *'"api":1'*) ;; *) exit 3;; esac
[ "$NAARCHY_API" = "1" ] || exit 4
printf '{"type":"activity","id":"v1","title":"v1-ok","action":{"kind":"url","url":"https://example.com"}}\n'
read _eof
"#;
        // 3) Plugin that immediately closes stdin (fd 0) to verify broken-pipe resilience.
        let closed_stdin_script = r#"#!/bin/sh
exec 0<&-
printf '{"type":"activity","id":"c","title":"closed-stdin"}\n'
sleep 30
"#;

        let pkg_v2 = write_pkg_with_api(&base, "alpha", manifest::API_V2, "never", v2_script);
        let pkg_v1 = write_pkg_with_api(&base, "legacy", manifest::API_V1, "never", v1_script);
        let pkg_closed = write_pkg_with_api(
            &base,
            "closed",
            manifest::API_V2,
            "never",
            closed_stdin_script,
        );

        let (sink, rx) = test_sink();
        let mut host =
            Host::new(base.join("data"), sink).with_stop_grace(Duration::from_millis(200));
        host.reconcile(vec![pkg_v2, pkg_v1, pkg_closed], false);

        let mut seen = HashSet::new();
        while seen.len() < 3 {
            if let Update::Upsert { plugin, activity } =
                rx.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                if plugin == "legacy" {
                    assert_eq!(activity.action, None, "api = 1 must drop actions");
                }
                if plugin == "alpha" && activity.id == "item-1" {
                    assert_eq!(
                        activity.action,
                        Some(protocol::Action::Invoke {
                            token: "focus-9".into()
                        })
                    );
                }
                seen.insert(plugin);
            }
        }

        // Live RuntimeStatus reflects Running + sanitized Message::Log, never raw stderr.
        let statuses = host.runtime_statuses();
        let alpha_status = statuses.get("alpha").unwrap();
        assert!(alpha_status.running);
        assert_eq!(alpha_status.last_log.as_deref(), Some("ready"));
        assert!(
            !alpha_status
                .last_log
                .as_deref()
                .unwrap_or("")
                .contains("raw-stderr-secret"),
            "raw stderr must never leak into UI status"
        );

        // API 1 plugin refuses invoke; unknown plugin returns NotRunning; bad inputs return InvalidInput.
        let t0 = Instant::now();
        assert_eq!(
            host.invoke_at("legacy", "v1", "tok", t0),
            InvokeOutcome::UnsupportedApi
        );
        assert_eq!(
            host.invoke_at("missing", "x", "tok", t0),
            InvokeOutcome::NotRunning
        );
        assert_eq!(
            host.invoke_at("alpha", "bad\nid", "tok", t0),
            InvokeOutcome::InvalidInput
        );
        assert_eq!(
            host.invoke_at("alpha", "item-1", "bad\ntok", t0),
            InvokeOutcome::InvalidInput
        );

        // API 2 plugin receives 4 monotonic invokes within 1s, 5th is rate-limited,
        // and another plugin ("closed") is NOT affected by alpha's rate limit.
        for expected_seq in 1..=ACTION_RATE_LIMIT_MAX as u64 {
            assert_eq!(
                host.invoke_at("alpha", "item-1", "focus-9", t0),
                InvokeOutcome::Sent { seq: expected_seq }
            );
            let echoed = loop {
                if let Update::Upsert { plugin, activity } =
                    rx.recv_timeout(Duration::from_secs(5)).unwrap()
                {
                    if plugin == "alpha" && activity.id == "echo" {
                        break activity.detail;
                    }
                }
            };
            assert!(
                echoed.contains(&format!("'seq':{expected_seq}")),
                "expected seq {expected_seq} in {echoed}"
            );
            assert!(echoed.contains("'type':'invoke'") && echoed.contains("'token':'focus-9'"));
        }
        assert_eq!(
            host.invoke_at("alpha", "item-1", "focus-9", t0),
            InvokeOutcome::RateLimited
        );
        // After window elapses, alpha accepts again with monotonic seq 5.
        assert_eq!(
            host.invoke_at(
                "alpha",
                "item-1",
                "focus-9",
                t0 + ACTION_RATE_LIMIT_WINDOW + Duration::from_millis(10)
            ),
            InvokeOutcome::Sent { seq: 5 }
        );

        // Closed stdin plugin handles BrokenPipe cleanly without crashing or wedging supervision;
        // subsequent invoke sees NotRunning (stdin dropped cleanly).
        let first_closed = host.invoke_at("closed", "c", "ping", t0);
        assert!(
            matches!(
                first_closed,
                InvokeOutcome::BrokenPipe | InvokeOutcome::NotRunning
            ),
            "got {first_closed:?}"
        );
        assert_eq!(
            host.invoke_at("closed", "c", "ping", t0),
            InvokeOutcome::NotRunning
        );

        // 4) Non-blocking full-pipe WouldBlock safety: a plugin that never reads stdin cannot
        //    block Host::invoke; draining afterward preserves clean uncorrupted NDJSON frames.
        let out_file = base.join("drained.jsonl");
        let full_pipe_script = r#"#!/usr/bin/env python3
import fcntl, signal, sys, time

F_SETPIPE_SZ = 1031
try:
    fcntl.fcntl(0, F_SETPIPE_SZ, 4096)
except OSError:
    pass

sys.stdout.write('{"type":"activity","id":"blk","title":"ready"}\n')
sys.stdout.flush()

def drain(_sig, _frame):
    data = sys.stdin.read()
    with open("__OUT__", "w", encoding="utf-8") as fh:
        fh.write(data)
    sys.exit(0)

signal.signal(signal.SIGTERM, drain)
time.sleep(30)
"#
        .replace("__OUT__", &out_file.to_string_lossy());
        let pkg_full =
            write_pkg_with_api(&base, "full", manifest::API_V2, "never", &full_pipe_script);
        host.reconcile(vec![pkg_full], false);
        loop {
            if let Update::Upsert { plugin, .. } = rx.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                if plugin == "full" {
                    break;
                }
            }
        }
        // Pump invokes advancing virtual clock past rate-limit window until WouldBlock hits.
        let mut t = Instant::now();
        let long_tok = "k".repeat(120);
        let mut saw_would_block = false;
        let wall_start = Instant::now();
        for _ in 0..2000 {
            t += Duration::from_secs(2);
            match host.invoke_at("full", "blk", &long_tok, t) {
                InvokeOutcome::Sent { .. } => {}
                InvokeOutcome::WouldBlock => {
                    saw_would_block = true;
                    break;
                }
                other => panic!("unexpected full-pipe outcome: {other:?}"),
            }
        }
        assert!(
            saw_would_block,
            "expected non-blocking WouldBlock once pipe fills"
        );
        assert!(
            wall_start.elapsed() < Duration::from_secs(2),
            "full-pipe writes must never block"
        );

        // Stop host -> triggers SIGTERM drain handler -> every buffered frame must parse as valid JSON.
        host.shutdown();
        let drained = std::fs::read_to_string(&out_file).unwrap();
        let lines: Vec<&str> = drained.lines().collect();
        assert!(lines.len() >= 2, "expected hello + invoke lines");
        for line in lines {
            let val: serde_json::Value =
                serde_json::from_str(line).expect("every buffered NDJSON frame must be intact");
            assert!(val["type"] == "hello" || val["type"] == "invoke");
        }
    }

    #[test]
    fn runtime_status_reports_stopped_on_clean_exit_and_crash_backoff() {
        let base =
            std::env::temp_dir().join(format!("naarchy-st-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        let (sink, rx) = test_sink();
        let mut host = Host::new(base.join("data"), sink);

        let once_pkg = write_pkg(
            &base,
            "once",
            "never",
            "#!/bin/sh\nread hello\nprintf '{\"type\":\"log\",\"level\":\"info\",\"message\":\"finished cleanly\"}\\n'\n",
        );
        let crash_pkg = write_pkg(&base, "crasher", "always", "#!/bin/sh\nexit 7\n");
        host.reconcile(vec![once_pkg, crash_pkg], false);
        assert!(host.wait_entry_finished("once", Duration::from_secs(5)));
        // Wait until crasher emits its exit Clear (now sleeping in 2s backoff).
        loop {
            if let Update::Clear { plugin, id: None } =
                rx.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                if plugin == "crasher" {
                    break;
                }
            }
        }
        // Small settle for supervise() to record backoff status right after emit_if_current.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let st = host.runtime_statuses();
            if st.get("crasher").is_some_and(|s| {
                !s.running
                    && s.last_log
                        .as_deref()
                        .is_some_and(|l| l.contains("restarting"))
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = host.runtime_statuses();
        let once_st = st.get("once").unwrap();
        assert!(!once_st.running);
        assert_eq!(once_st.last_log.as_deref(), Some("finished cleanly"));
        let crash_st = st.get("crasher").unwrap();
        assert!(!crash_st.running, "backoff plugin must not report Running");
        assert!(
            crash_st
                .last_log
                .as_deref()
                .is_some_and(|l| l.contains("exited") && l.contains("restarting")),
            "got {:?}",
            crash_st.last_log
        );
        host.shutdown();
    }

    #[allow(clippy::too_many_arguments)]
    fn write_pkg_full(
        root: &Path,
        name: &str,
        api: u32,
        restart: &str,
        sandbox: &str,
        permissions: &[&str],
        args: &[&str],
        script: &str,
    ) -> Package {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let perms = permissions
            .iter()
            .map(|p| format!("\"{p}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let args_toml = args
            .iter()
            .map(|a| format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect::<Vec<_>>()
            .join(", ");
        let manifest_path = dir.join("plugin.toml");
        std::fs::write(
            &manifest_path,
            format!(
                "name = \"{name}\"\nversion = \"1\"\napi = {api}\nexec = \"run\"\nargs = [{args_toml}]\nrestart = \"{restart}\"\nsandbox = \"{sandbox}\"\npermissions = [{perms}]\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let run = dir.join("run");
        std::fs::write(&run, script).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        manifest::load(&dir).unwrap()
    }

    #[test]
    fn sandbox_policy_refuses_unsandboxed_and_missing_bwrap_fail_closed_without_running() {
        let base =
            std::env::temp_dir().join(format!("naarchy-sbx-fc-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        let sentinel_none = base.join("none-ran");
        let sentinel_strict = base.join("strict-ran");
        let pkg_none = write_pkg_full(
            &base,
            "unsandboxed",
            manifest::API_V2,
            "always",
            "none",
            &[],
            &[],
            &format!("#!/bin/sh\nprintf ran > '{}'\n", sentinel_none.display()),
        );
        let pkg_strict = write_pkg_full(
            &base,
            "strict-pkg",
            manifest::API_V2,
            "always",
            "strict",
            &[],
            &[],
            &format!("#!/bin/sh\nprintf ran > '{}'\n", sentinel_strict.display()),
        );

        // 1) require_sandbox = true refuses sandbox = "none" fail-closed (never executes binary).
        let (sink, _rx) = test_sink();
        let mut host = Host::new(base.join("data"), sink).with_sandbox_policy(
            true,
            SandboxProbe::unavailable("bubblewrap (bwrap) not found"),
        );
        let report = host.reconcile(vec![pkg_none.clone(), pkg_strict.clone()], false);
        assert!(report.started.is_empty(), "{report:?}");
        assert_eq!(report.blocked.len(), 2, "{report:?}");
        assert!(
            !sentinel_none.exists(),
            "unsandboxed binary must never execute"
        );
        assert!(
            !sentinel_strict.exists(),
            "strict binary must never downgrade"
        );
        assert!(!base.join("data/unsandboxed").exists());
        assert!(!base.join("data/strict-pkg").exists());

        let statuses = host.runtime_statuses();
        let none_st = statuses.get("unsandboxed").unwrap();
        assert!(!none_st.running && none_st.blocked);
        assert!(none_st
            .last_log
            .as_deref()
            .is_some_and(|l| l.contains("require_sandbox")));
        let strict_st = statuses.get("strict-pkg").unwrap();
        assert!(!strict_st.running && strict_st.blocked);
        assert!(strict_st
            .last_log
            .as_deref()
            .is_some_and(|l| l.contains("bwrap")));

        // Host::invoke on a blocked plugin returns NotRunning.
        assert_eq!(
            host.invoke("strict-pkg", "a", "tok"),
            InvokeOutcome::NotRunning
        );

        // 2) start_foreground refuses fail-closed without deadlocking.
        let (fg_sink, _fg_rx) = test_sink();
        let fg_none = Host::start_foreground(
            pkg_none,
            base.join("data"),
            true,
            SandboxProbe::system(),
            fg_sink.clone(),
        );
        assert!(fg_none.is_err());
        let fg_strict = Host::start_foreground(
            pkg_strict,
            base.join("data"),
            false,
            SandboxProbe::unavailable("bubblewrap (bwrap) not found"),
            fg_sink,
        );
        assert!(fg_strict.is_err());
        host.shutdown();
    }

    #[test]
    fn real_bwrap_strict_api2_round_trip_invoke_and_graceful_teardown() {
        let base =
            std::env::temp_dir().join(format!("naarchy-bwrap-rt-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        let script = r#"#!/bin/sh
read hello
case "$hello" in *'"api":2'*) ;; *) exit 3;; esac
[ "$NAARCHY_API" = "2" ] || exit 4
[ "$NAARCHY_PLUGIN_DIR" = "/plugin" ] || exit 5
[ "$NAARCHY_PLUGIN_DATA" = "/data" ] || exit 6
[ "$HOME" = "/data" ] || exit 7
printf 'started' > "$NAARCHY_PLUGIN_DATA/state.txt" || exit 8
printf '{"type":"activity","id":"live","title":"sandboxed","detail":"ready","action":{"kind":"invoke","token":"ping"}}\n'
while IFS= read -r line; do
  printf '{"type":"activity","id":"echo","title":"invoked","detail":"%s"}\n' "$(printf '%s' "$line" | tr '"' "'")"
done
printf 'clean-eof' > "$NAARCHY_PLUGIN_DATA/eof.txt"
"#;
        let pkg = write_pkg_full(
            &base,
            "sbx-api2",
            manifest::API_V2,
            "never",
            "strict",
            &[],
            &[],
            script,
        );

        let (sink, rx) = test_sink();
        let mut host = Host::new(base.join("data"), sink)
            .with_stop_grace(Duration::from_secs(2))
            .with_sandbox_policy(true, SandboxProbe::system());
        let rep = host.reconcile(vec![pkg], false);
        assert_eq!(rep.started, vec!["sbx-api2"]);
        assert!(rep.blocked.is_empty());

        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Update::Upsert { plugin, activity } => {
                assert_eq!(plugin, "sbx-api2");
                assert_eq!(activity.title, "sandboxed");
                assert_eq!(
                    activity.action,
                    Some(protocol::Action::Invoke {
                        token: "ping".into()
                    })
                );
            }
            other => panic!("unexpected {other:?}"),
        }

        // Deliver API 2 invoke through bwrap stdin pipe.
        assert_eq!(
            host.invoke("sbx-api2", "live", "ping"),
            InvokeOutcome::Sent { seq: 1 }
        );
        let echoed = loop {
            if let Update::Upsert { plugin, activity } =
                rx.recv_timeout(Duration::from_secs(10)).unwrap()
            {
                if plugin == "sbx-api2" && activity.id == "echo" {
                    break activity.detail;
                }
            }
        };
        assert!(echoed.contains("'type':'invoke'") && echoed.contains("'token':'ping'"));

        // Capture bwrap outer PID before shutdown, then verify graceful stdin-EOF flush & full reap.
        let bwrap_pid = host
            .entries
            .get("sbx-api2")
            .and_then(|e| e.stop.state.lock().ok().and_then(|s| s.pgid))
            .expect("expected live bwrap pid");

        host.reconcile(vec![], false);
        assert_eq!(
            std::fs::read_to_string(base.join("data/sbx-api2/state.txt")).unwrap(),
            "started"
        );
        assert_eq!(
            std::fs::read_to_string(base.join("data/sbx-api2/eof.txt")).unwrap(),
            "clean-eof",
            "sandboxed plugin must receive graceful stdin EOF to flush /data before kill"
        );
        assert!(
            !Path::new(&format!("/proc/{bwrap_pid}")).exists(),
            "bwrap pid {bwrap_pid} must be fully terminated and reaped"
        );
        host.shutdown();
    }

    #[test]
    fn real_bwrap_strict_enforces_fs_env_and_network_isolation_non_vacuously() {
        use std::net::TcpListener;
        use std::os::unix::net::UnixListener;

        let base = std::env::temp_dir().join(format!(
            "naarchy-bwrap-iso-{}",
            crate::shelf_store::new_id()
        ));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(base.join("fake-config")).unwrap();
        std::fs::create_dir_all(base.join("fake-data")).unwrap();
        std::fs::create_dir_all(base.join("fake-ssh")).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Host-verified decoy files & socket (proving tests are non-vacuous!).
        let decoy_cfg = base.join("fake-config/config.toml");
        let decoy_clip = base.join("fake-data/clipboard.json");
        let decoy_shelf = base.join("fake-data/shelf.json");
        let decoy_ssh = base.join("fake-ssh/id_decoy");
        std::fs::write(&decoy_cfg, "HOST_CFG_SECRET").unwrap();
        std::fs::write(&decoy_clip, "HOST_CLIP_SECRET").unwrap();
        std::fs::write(&decoy_shelf, "HOST_SHELF_SECRET").unwrap();
        std::fs::write(&decoy_ssh, "HOST_SSH_SECRET").unwrap();

        // Decoy file directly in real host /tmp (cleaned up via Drop guard).
        struct FileGuard(PathBuf);
        impl Drop for FileGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let tmp_decoy_name = format!("naarchy-host-decoy-{}", crate::shelf_store::new_id());
        let host_tmp_decoy = PathBuf::from("/tmp").join(&tmp_decoy_name);
        let _decoy_guard = FileGuard(host_tmp_decoy.clone());
        std::fs::write(&host_tmp_decoy, "HOST_TMP_DECOY").unwrap();
        let sbx_tmp_marker = format!("naarchy-sbx-only-{}", crate::shelf_store::new_id());
        let host_sbx_tmp_path = PathBuf::from("/tmp").join(&sbx_tmp_marker);
        let _sbx_tmp_guard = FileGuard(host_sbx_tmp_path.clone());

        // Live Unix socket on host (using short /tmp path well under SUN_LEN).
        let sock_path = PathBuf::from(format!("/tmp/na-iso-{}.sock", crate::shelf_store::new_id()));
        let _sock_guard = FileGuard(sock_path.clone());
        let _unix_listener = UnixListener::bind(&sock_path).unwrap();

        // Verify host can read every decoy & connect to the Unix socket BEFORE launching sandbox.
        assert_eq!(
            std::fs::read_to_string(&decoy_cfg).unwrap(),
            "HOST_CFG_SECRET"
        );
        assert_eq!(
            std::fs::read_to_string(&decoy_clip).unwrap(),
            "HOST_CLIP_SECRET"
        );
        assert_eq!(
            std::fs::read_to_string(&decoy_shelf).unwrap(),
            "HOST_SHELF_SECRET"
        );
        assert_eq!(
            std::fs::read_to_string(&decoy_ssh).unwrap(),
            "HOST_SSH_SECRET"
        );
        assert_eq!(
            std::fs::read_to_string(&host_tmp_decoy).unwrap(),
            "HOST_TMP_DECOY"
        );
        assert!(std::os::unix::net::UnixStream::connect(&sock_path).is_ok());

        // Offline-safe host loopback TCP listener to test network isolation vs --share-net.
        let tcp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp_port = tcp_listener.local_addr().unwrap().port();
        tcp_listener.set_nonblocking(true).unwrap();
        let stop_accept = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop_accept_bg = stop_accept.clone();
        let accepted_bg = accepted.clone();
        let tcp_thread = std::thread::spawn(move || {
            while !stop_accept_bg.load(Ordering::Relaxed) {
                match tcp_listener.accept() {
                    Ok((mut stream, _)) => {
                        accepted_bg.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.write_all(b"OK");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let real_home_ssh = std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(".ssh").to_string_lossy().into_owned())
            .unwrap_or_else(|| "/root/.ssh".into());

        // Python probe script run INSIDE the sandbox verifying every isolation invariant.
        let iso_script = r#"#!/usr/bin/env python3
import json, os, socket, sys

sys.stdin.readline()
cfg_p, clip_p, shelf_p, ssh_p, real_ssh_p, host_tmp_p, sbx_tmp_name, sock_p, tcp_port_s, expect_net = sys.argv[1:11]
tcp_port = int(tcp_port_s)
errors = []

# 1. Host secret files & ~/.ssh must be completely unreadable/invisible.
for label, p in [
    ("cfg", cfg_p), ("clip", clip_p), ("shelf", shelf_p),
    ("decoy_ssh", ssh_p), ("real_ssh", real_ssh_p), ("host_tmp", host_tmp_p),
]:
    if os.path.exists(p):
        errors.append(f"visible:{label}")

# 2. Host Unix socket must be unreachable.
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s.settimeout(0.5)
    s.connect(sock_p)
    errors.append("unix_sock_reachable")
except OSError:
    pass
finally:
    s.close()

# 3. /plugin and / must be read-only; /data and private /tmp must be writable.
for label, p in [("plugin_ro", "/plugin/escape.txt"), ("root_ro", "/escape.txt")]:
    try:
        with open(p, "w") as f:
            f.write("bad")
        errors.append(f"writable:{label}")
    except OSError:
        pass

with open("/data/persisted.txt", "w") as f:
    f.write("data-ok")
with open(os.path.join("/tmp", sbx_tmp_name), "w") as f:
    f.write("tmp-ok")

# 4. Environment must only contain allowlisted keys (no XDG_RUNTIME_DIR, XDG_CONFIG_HOME, canary, etc.).
# bwrap --chdir /plugin also sets PWD=/plugin cleanly.
allowed = {"PATH", "HOME", "TMPDIR", "PWD", "LANG", "TZ", "NAARCHY_API", "NAARCHY_PLUGIN", "NAARCHY_PLUGIN_DIR", "NAARCHY_PLUGIN_DATA"}
extra = sorted(set(os.environ.keys()) - allowed)
if extra:
    errors.append("extra_env:" + ",".join(extra))
if os.environ.get("HOME") != "/data":
    errors.append("bad_home")
if os.environ.get("PWD") not in (None, "/plugin"):
    errors.append("bad_pwd")

# 5. Network namespace check against host loopback TcpListener.
net_ok = False
try:
    with socket.create_connection(("127.0.0.1", tcp_port), timeout=1.0) as conn:
        net_ok = conn.recv(8) == b"OK"
except OSError:
    net_ok = False

if expect_net == "0" and net_ok:
    errors.append("unexpected_network_access")
if expect_net == "1" and not net_ok:
    errors.append("expected_network_access_failed")

# 6. /etc/ssl/private must never be mounted even with network.
if os.path.exists("/etc/ssl/private"):
    errors.append("ssl_private_visible")

detail = "PASS" if not errors else ";".join(errors)
sys.stdout.write(json.dumps({"type": "activity", "id": "iso", "title": "iso", "detail": detail}) + "\n")
sys.stdout.flush()
"#;

        let args_common = [
            decoy_cfg.to_string_lossy().into_owned(),
            decoy_clip.to_string_lossy().into_owned(),
            decoy_shelf.to_string_lossy().into_owned(),
            decoy_ssh.to_string_lossy().into_owned(),
            real_home_ssh,
            host_tmp_decoy.to_string_lossy().into_owned(),
            sbx_tmp_marker.clone(),
            sock_path.to_string_lossy().into_owned(),
            tcp_port.to_string(),
        ];

        // A) Strict plugin WITHOUT network permission: must block loopback TCP (0 connections).
        let mut args_nonet: Vec<&str> = args_common.iter().map(String::as_str).collect();
        args_nonet.push("0");
        let pkg_nonet = write_pkg_full(
            &base,
            "iso-nonet",
            manifest::API_V2,
            "never",
            "strict",
            &[],
            &args_nonet,
            iso_script,
        );
        let (sink, rx) = test_sink();
        let mut host =
            Host::new(base.join("data"), sink).with_sandbox_policy(true, SandboxProbe::system());
        host.reconcile(vec![pkg_nonet], false);
        let detail_nonet = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Update::Upsert { activity, .. } => activity.detail,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            detail_nonet, "PASS",
            "strict no-net isolation failed: {detail_nonet}"
        );
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            0,
            "no-net sandbox must produce 0 host TCP connections"
        );
        assert_eq!(
            std::fs::read_to_string(base.join("data/iso-nonet/persisted.txt")).unwrap(),
            "data-ok"
        );
        assert!(
            !host_sbx_tmp_path.exists(),
            "sandbox /tmp write must not appear on host /tmp"
        );

        // B) Strict plugin WITH permissions = ["network"]: must reach host loopback TCP.
        let mut args_net: Vec<&str> = args_common.iter().map(String::as_str).collect();
        args_net.push("1");
        let pkg_net = write_pkg_full(
            &base,
            "iso-net",
            manifest::API_V2,
            "never",
            "strict",
            &["network"],
            &args_net,
            iso_script,
        );
        host.reconcile(vec![pkg_net], false);
        let detail_net = loop {
            if let Update::Upsert { plugin, activity } =
                rx.recv_timeout(Duration::from_secs(10)).unwrap()
            {
                if plugin == "iso-net" {
                    break activity.detail;
                }
            }
        };
        assert_eq!(
            detail_net, "PASS",
            "strict network isolation failed: {detail_net}"
        );
        assert!(
            accepted.load(Ordering::SeqCst) >= 1,
            "network-permitted sandbox must reach local TcpListener"
        );

        // C) Direct non-vacuous --clearenv check with per-child canary env var (no global set_var).
        let rt = sandbox::probe_system();
        let SandboxRuntime::Available {
            bwrap,
            disable_userns,
        } = rt
        else {
            panic!("expected available bwrap");
        };
        let canary_pkg = write_pkg_full(
            &base,
            "canary",
            manifest::API_V2,
            "never",
            "strict",
            &[],
            &[],
            "#!/bin/sh\nprintf '%s' \"${NAARCHY_TEST_CANARY:-CLEARED}\"\n",
        );
        let canary_data = base.join("data/canary");
        ensure_private_dir(&canary_data, 0o700).unwrap();
        let mut cmd =
            sandbox::build_bwrap_command(&bwrap, disable_userns, &canary_pkg, &canary_data)
                .unwrap();
        cmd.env("NAARCHY_TEST_CANARY", "must-not-leak");
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "CLEARED");

        host.shutdown();
        stop_accept.store(true, Ordering::Relaxed);
        let _ = tcp_thread.join();
    }

    fn write_home_widget_pkg(
        root: &Path,
        name: &str,
        sandbox: &str,
        permissions: &[&str],
        script: &str,
    ) -> Package {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let perms = permissions
            .iter()
            .map(|p| format!("\"{p}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let manifest_path = dir.join(manifest::MANIFEST_FILE);
        std::fs::write(
            &manifest_path,
            format!(
                "name = \"{name}\"\nversion = \"0.1.0\"\napi = 2\nslot = \"home-widget\"\nexec = \"run\"\nrestart = \"never\"\nsandbox = \"{sandbox}\"\npermissions = [{perms}]\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let run = dir.join("run");
        std::fs::write(&run, script).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        manifest::load(&dir).unwrap()
    }

    #[test]
    fn home_widget_lifecycle_slot_isolation_invoke_sandbox_and_rate_limit() {
        let base =
            std::env::temp_dir().join(format!("naarchy-host-hw-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        // 1) Token bucket bounds stdout floods and refills deterministically.
        let t0 = Instant::now();
        let mut bucket = StdoutRateLimiter::new(4.0, 2.0, t0);
        for _ in 0..4 {
            assert!(bucket.allow(t0));
        }
        assert!(
            !bucket.allow(t0),
            "5th immediate burst must be rate-limited"
        );
        assert!(bucket.allow(t0 + Duration::from_millis(550)));
        assert!(!bucket.allow(t0 + Duration::from_millis(550)));

        // 2) Live home-widget script: emits ignored cross-slot activity, then valid widget,
        //    then waits for API 2 invoke on stdin and emits updated widget.
        let script = r#"#!/bin/sh
read hello
printf '{"type":"activity","id":"cross-slot","title":"must-ignore"}\n'
printf '{"type":"widget","id":"hw-1","title":"System","rows":[{"key":"State","value":"initial","action":{"kind":"invoke","token":"ping"}}]}\n'
if read inv; then
  case "$inv" in
    *'"type":"invoke"'*'"id":"hw-1"'*'"token":"ping"'*)
      printf '{"type":"widget","id":"hw-1","title":"System","rows":[{"key":"State","value":"invoked"}]}\n'
      ;;
  esac
fi
sleep 30
"#;
        let pkg = write_home_widget_pkg(&base, "sys-hw", "none", &[], script);

        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(u);
            }
        });
        let mut host = Host::new_with_policy(
            base.join("data"),
            sink,
            None,
            false,
            SandboxProbe::unavailable("bwrap absent"),
        )
        .with_stop_grace(Duration::from_millis(300));
        host.reconcile(vec![pkg.clone()], false);

        let mut board = crate::plugins::Board::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !board.has_widgets() {
            if let Ok(u) = rx.recv_timeout(Duration::from_millis(50)) {
                assert!(
                    !matches!(u, Update::Upsert { .. }),
                    "home-widget plugin must never emit live-activity Upsert: {u:?}"
                );
                board.apply(u);
            }
        }
        assert!(board.has_widgets());
        assert_eq!(board.activity_count(), 0);
        assert_eq!(board.sorted_widgets()[0].widget.rows[0].value, "initial");

        // API 2 invoke works cleanly on home-widget plugin stdin.
        assert!(matches!(
            host.invoke("sys-hw", "hw-1", "ping"),
            InvokeOutcome::Sent { .. }
        ));
        let deadline2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline2
            && board.sorted_widgets()[0].widget.rows[0].value != "invoked"
        {
            if let Ok(u) = rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        assert_eq!(board.sorted_widgets()[0].widget.rows[0].value, "invoked");

        // 3) Flipping require_sandbox = true refuses unsandboxed home-widget and clears its rows.
        host.set_require_sandbox(true);
        let rep_block = host.reconcile(vec![pkg.clone()], false);
        assert_eq!(rep_block.stopped, vec!["sys-hw"]);
        assert_eq!(rep_block.blocked.len(), 1);
        while let Ok(u) = rx.try_recv() {
            board.apply(u);
        }
        assert!(
            board.is_empty(),
            "sandbox policy refusal must clear all Home widget rows"
        );

        // 4) Strict home-widget fails closed when bwrap is unavailable.
        let strict_pkg = write_home_widget_pkg(
            &base,
            "strict-hw",
            "strict",
            &[],
            "#!/bin/sh\nread h\nprintf '{\"type\":\"widget\",\"title\":\"No\",\"rows\":[{\"key\":\"k\",\"value\":\"v\"}]}\\n'\n",
        );
        let rep_strict = host.reconcile(vec![strict_pkg], false);
        assert!(rep_strict.started.is_empty());
        assert_eq!(rep_strict.blocked.len(), 1);

        // 5) Crash/exit immediately emits Clear so zero stale widget rows remain.
        host.set_require_sandbox(false);
        let crash_pkg = write_home_widget_pkg(
            &base,
            "crash-hw",
            "none",
            &[],
            "#!/bin/sh\nread h\nprintf '{\"type\":\"widget\",\"title\":\"Temp\",\"rows\":[{\"key\":\"k\",\"value\":\"v\"}]}\\n'\nexit 1\n",
        );
        host.reconcile(vec![crash_pkg], false);
        assert!(host.wait_entry_finished("crash-hw", Duration::from_secs(5)));
        let mut saw_widget = false;
        while let Ok(u) = rx.try_recv() {
            if matches!(u, Update::UpsertWidget { .. }) {
                saw_widget = true;
            }
            board.apply(u);
        }
        assert!(saw_widget);
        assert!(
            board.is_empty(),
            "crashed home-widget must clear its rows cleanly"
        );

        // 6) Changing slot in plugin.toml triggers reload and clears old Home widget rows.
        let slot_dir = base.join("slot-swap");
        let hw_pkg = write_home_widget_pkg(
            &base,
            "slot-swap",
            "none",
            &[],
            "#!/bin/sh\nread h\nprintf '{\"type\":\"widget\",\"title\":\"Old\",\"rows\":[{\"key\":\"k\",\"value\":\"v\"}]}\\n'\nsleep 30\n",
        );
        host.reconcile(vec![hw_pkg], false);
        let dl = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl && !board.has_widgets() {
            if let Ok(u) = rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        assert!(board.has_widgets());

        std::fs::write(
            slot_dir.join(manifest::MANIFEST_FILE),
            "name = \"slot-swap\"\nversion = \"0.1.0\"\napi = 2\nslot = \"live-activity\"\nexec = \"run\"\nrestart = \"never\"\n",
        )
        .unwrap();
        std::fs::set_permissions(
            slot_dir.join(manifest::MANIFEST_FILE),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::write(
            slot_dir.join("run"),
            "#!/bin/sh\nread h\nprintf '{\"type\":\"widget\",\"title\":\"Cross\",\"rows\":[{\"key\":\"k\",\"value\":\"v\"}]}\\n'\nprintf '{\"type\":\"activity\",\"id\":\"a1\",\"title\":\"NowLive\"}\\n'\nsleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(slot_dir.join("run"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        let swapped_pkg = manifest::load(&slot_dir).unwrap();
        let rep_swap = host.reconcile(vec![swapped_pkg], false);
        assert_eq!(rep_swap.reloaded, vec!["slot-swap"]);
        let dl2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl2 && board.activity_count() == 0 {
            if let Ok(u) = rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        assert!(
            !board.has_widgets(),
            "slot swap must clear old Home widget and ignore cross-slot widget"
        );
        assert_eq!(board.activity_count(), 1);

        host.shutdown();
    }

    #[test]
    fn home_widget_strict_bwrap_roundtrip_and_offline_url_action_boundary() {
        if !sandbox::probe_system().is_available() {
            eprintln!("skipping real bwrap home-widget test: bubblewrap unavailable");
            return;
        }
        let base =
            std::env::temp_dir().join(format!("naarchy-bwrap-hw-{}", crate::shelf_store::new_id()));
        let _cleanup = Cleanup(base.clone());
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();

        let script = r#"#!/bin/sh
read hello
printf '{"type":"widget","id":"s1","title":"SandboxCard","rows":[{"key":"Link","value":"web","action":{"kind":"url","url":"https://example.com"}},{"key":"Cmd","value":"ready","action":{"kind":"invoke","token":"tok-1"}}]}\n'
if read inv; then
  case "$inv" in
    *'"token":"tok-1"'*)
      printf '{"type":"widget","id":"s1","title":"SandboxCard","rows":[{"key":"Cmd","value":"done"}]}\n'
      ;;
  esac
fi
"#;
        let offline_pkg = write_home_widget_pkg(&base, "hw-offline", "strict", &[], script);
        let net_pkg = write_home_widget_pkg(&base, "hw-net", "strict", &["network"], script);

        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(u);
            }
        });
        let mut host =
            Host::new_with_policy(base.join("data"), sink, None, true, SandboxProbe::system());
        host.reconcile(vec![offline_pkg, net_pkg], false);

        let mut board = crate::plugins::Board::default();
        let dl = Instant::now() + Duration::from_secs(10);
        while Instant::now() < dl && board.sorted_widgets().len() < 2 {
            if let Ok(u) = rx.recv_timeout(Duration::from_millis(50)) {
                board.apply(u);
            }
        }
        let widgets = board.sorted_widgets();
        assert_eq!(widgets.len(), 2);
        let offline = widgets.iter().find(|w| w.plugin == "hw-offline").unwrap();
        let online = widgets.iter().find(|w| w.plugin == "hw-net").unwrap();
        // Offline strict sandbox MUST strip Action::Url while preserving Action::Invoke.
        assert_eq!(offline.widget.rows[0].action, None);
        assert_eq!(
            offline.widget.rows[1].action,
            Some(protocol::Action::Invoke {
                token: "tok-1".into()
            })
        );
        // Network-permitted strict sandbox preserves Action::Url cleanly.
        assert_eq!(
            online.widget.rows[0].action,
            Some(protocol::Action::Url("https://example.com".into()))
        );

        // Invoke completes cleanly inside bwrap and clean exit clears widget.
        assert!(matches!(
            host.invoke("hw-offline", "s1", "tok-1"),
            InvokeOutcome::Sent { .. }
        ));
        assert!(host.wait_entry_finished("hw-offline", Duration::from_secs(5)));
        let mut saw_done = false;
        while let Ok(u) = rx.try_recv() {
            if let Update::UpsertWidget { plugin, widget } = &u {
                if plugin == "hw-offline" && widget.rows[0].value == "done" {
                    saw_done = true;
                }
            }
            board.apply(u);
        }
        assert!(saw_done);
        assert!(
            board
                .sorted_widgets()
                .iter()
                .all(|w| w.plugin != "hw-offline"),
            "exited strict bwrap home-widget must clear its rows"
        );

        host.shutdown();
    }
}
