//! Notifications, island style.
//!
//! When Naarchy is the notification daemon (`features.notifications`), every
//! notification lands in an [`Inbox`]. The island shows a bell with the count;
//! expanding the island shows the list on Home. A new notification gets one
//! brief "peek" card under the notch (never a pile), unless do-not-disturb is
//! on: then it is only counted.
//!
//! Gestures, everywhere a notification is drawn:
//! - left click: run its default action (the freedesktop `default` key, else
//!   the first action, or Omarchy's `omarchy-exec` command), focus or open the
//!   sending app, and dismiss;
//! - right click (or middle): dismiss.
//!
//! There is no close button.
//!
//! Do-not-disturb is on when Omarchy's shell says so
//! (`$XDG_STATE_HOME/omarchy/notifications/quiet.json`, `"dnd": true`, with
//! legacy `$XDG_STATE_HOME/omarchy/notifications.json` fallback, toggled by
//! `omarchy-toggle-notification-silencing`) or while any client holds a
//! freedesktop notification inhibition (`Inhibit`/`UnInhibit`). Like Omarchy,
//! `omarchy-action` notifications and critical `notify-send` ones still pop.

use super::{hbox, label, vbox, Shared};
use crate::services::{notifd::NotifCmd, Banner, Event};
use gtk4::prelude::*;
use gtk4::{gdk, glib, ApplicationWindow, GestureClick};
use std::cell::Cell;
use std::rc::Rc;

/// Id used for Naarchy's own banners (`naarchy notify`, timer done).
pub const INTERNAL_ID: u32 = u32::MAX - 1;
/// Notifications kept in the list; the oldest beyond this expire.
pub const MAX_INBOX: usize = 50;
const PEEK_DEFAULT_MS: u64 = 6000;
const PEEK_MIN_MS: u64 = 1500;
const PEEK_MAX_MS: u64 = 30_000;

pub const BELL: &str = "\u{f0f3}";
pub const BELL_OFF: &str = "\u{f1f6}";

/// What the island should do with a notification that just arrived.
#[derive(Debug, PartialEq, Eq)]
pub enum Arrival {
    /// Show the peek card.
    Peek,
    /// Do-not-disturb: counted on the bell, no card.
    Silenced,
    /// Not kept and not shown (stale replacement, or transient under DND).
    Dropped,
}

/// The notification list plus do-not-disturb state. Pure data.
#[derive(Default)]
pub struct Inbox {
    items: Vec<Banner>,
    omarchy_dnd: bool,
    inhibited: bool,
}

impl Inbox {
    pub fn dnd(&self) -> bool {
        self.omarchy_dnd || self.inhibited
    }

    /// Returns true when the effective DND state changed.
    pub fn set_omarchy_dnd(&mut self, on: bool) -> bool {
        let before = self.dnd();
        self.omarchy_dnd = on;
        before != self.dnd()
    }

    pub fn set_inhibited(&mut self, on: bool) -> bool {
        let before = self.dnd();
        self.inhibited = on;
        before != self.dnd()
    }

    /// Newest last.
    pub fn items(&self) -> &[Banner] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Record an arrival. Returns what to show and the (id, generation) of
    /// notifications pushed out of the list, which should be closed as expired.
    pub fn arrive(&mut self, b: &Banner) -> (Arrival, Vec<(u32, u64)>) {
        if let Some(old) = self.items.iter().find(|o| o.id == b.id) {
            if old.generation > b.generation {
                return (Arrival::Dropped, Vec::new());
            }
        }
        self.items.retain(|o| o.id != b.id);
        let keep = !is_ephemeral(b);
        let mut evicted = Vec::new();
        if keep {
            self.items.push(b.clone());
            while self.items.len() > MAX_INBOX {
                let old = self.items.remove(0);
                evicted.push((old.id, old.generation));
            }
        }
        let arrival = if !self.dnd() || bypasses_dnd(b) {
            Arrival::Peek
        } else if keep {
            Arrival::Silenced
        } else {
            Arrival::Dropped
        };
        (arrival, evicted)
    }

    /// Remove exactly this generation (a stale close must not remove a replacement).
    pub fn remove(&mut self, id: u32, generation: u64) -> bool {
        let before = self.items.len();
        self.items
            .retain(|o| o.id != id || o.generation != generation);
        before != self.items.len()
    }

    pub fn newest(&self) -> Option<&Banner> {
        self.items.last()
    }

    pub fn ids(&self) -> Vec<(u32, u64)> {
        self.items.iter().map(|b| (b.id, b.generation)).collect()
    }
}

/// Never kept in the list: Naarchy's own banners and `transient` notifications.
pub fn is_ephemeral(b: &Banner) -> bool {
    b.transient || b.id == INTERNAL_ID
}

/// Omarchy's rule: its own action toasts and critical notify-send still pop.
pub fn bypasses_dnd(b: &Banner) -> bool {
    b.app_name == "omarchy-action" || (b.app_name == "notify-send" && b.urgency == 2)
}

/// The affirmative action a left click runs: `default`, else the first one.
pub fn default_action(b: &Banner) -> Option<&str> {
    b.actions
        .iter()
        .find(|(k, _)| k == "default")
        .or_else(|| b.actions.first())
        .map(|(k, _)| k.as_str())
}

/// How long the peek card stays. None: until clicked (critical, no timeout).
pub fn peek_ms(b: &Banner) -> Option<u64> {
    match b.timeout_ms {
        Some(ms) => Some(ms.clamp(PEEK_MIN_MS, PEEK_MAX_MS)),
        None if b.urgency == 2 => None,
        None => Some(PEEK_DEFAULT_MS),
    }
}

const MAX_DND_FILE_BYTES: usize = 256 * 1024;

#[derive(serde::Deserialize)]
struct DndOnly {
    #[serde(default)]
    dnd: Option<bool>,
}

/// Parse Omarchy's `quiet.json` / `notifications.json`; None when absent or unreadable.
pub fn parse_omarchy_dnd(raw: &str) -> Option<bool> {
    serde_json::from_str::<DndOnly>(raw).ok()?.dnd
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DndFormat {
    Quiet,
    Legacy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DndStamp {
    path: std::path::PathBuf,
    dev: u64,
    ino: u64,
    mtime: std::time::SystemTime,
    len: u64,
    mode: u32,
    ctime: i64,
    ctime_nsec: i64,
}

impl DndStamp {
    fn from_meta(path: &std::path::Path, meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            path: path.to_path_buf(),
            dev: meta.dev(),
            ino: meta.ino(),
            mtime: meta.modified().ok()?,
            len: meta.len(),
            mode: meta.mode(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        })
    }

    fn matches(&self, path: &std::path::Path, meta: &std::fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(mtime) = meta.modified() else {
            return false;
        };
        self.path.as_path() == path
            && self.dev == meta.dev()
            && self.ino == meta.ino()
            && self.mtime == mtime
            && self.len == meta.len()
            && self.mode == meta.mode()
            && self.ctime == meta.ctime()
            && self.ctime_nsec == meta.ctime_nsec()
    }
}

/// Validate `<state_root>` (`~/.local/state/omarchy`): Ok(true) if valid existing dir,
/// Ok(false) if missing, Err on symlink / non-dir / wrong owner / group-or-world writable.
fn check_state_root(state_root: &std::path::Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(state_root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "omarchy state root {} is not a real directory",
                        state_root.display()
                    ),
                ));
            }
            if meta.uid() != crate::util::current_uid() || meta.mode() & 0o022 != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "omarchy state root {} has unsafe ownership or permissions (run: chmod go-w {})",
                        state_root.display(),
                        state_root.display()
                    ),
                ));
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Validate `<state_root>/notifications` BEFORE inspecting `quiet.json`.
/// Never silently `chmod`s a group/world-writable directory; on write strips
/// only group/other bits (`mode & 0o700`) so read-only `0o500` dirs stay read-only.
fn check_notifications_dir(
    notif_dir: &std::path::Path,
    tighten_for_write: bool,
) -> std::io::Result<bool> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    match std::fs::symlink_metadata(notif_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "omarchy notifications path {} is not a real directory",
                        notif_dir.display()
                    ),
                ));
            }
            if meta.uid() != crate::util::current_uid() || meta.mode() & 0o022 != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "omarchy notifications directory {} has unsafe ownership or permissions (run: chmod go-w {})",
                        notif_dir.display(),
                        notif_dir.display()
                    ),
                ));
            }
            if tighten_for_write && meta.mode() & 0o077 != 0 {
                let strict = meta.mode() & 0o700;
                std::fs::set_permissions(notif_dir, std::fs::Permissions::from_mode(strict))?;
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

struct DndPaths {
    state_root: std::path::PathBuf,
    notif_dir: std::path::PathBuf,
    quiet_path: std::path::PathBuf,
    legacy_path: std::path::PathBuf,
}

#[derive(Default)]
struct DndState {
    stamp: Option<DndStamp>,
    value: bool,
}

impl DndState {
    fn reset(&mut self) -> bool {
        self.stamp = None;
        self.value = false;
        false
    }

    fn poll_paths(
        &mut self,
        state_root: &std::path::Path,
        notif_dir: &std::path::Path,
        quiet_path: &std::path::Path,
        legacy_path: &std::path::Path,
    ) -> bool {
        match check_state_root(state_root) {
            Ok(true) => {}
            Ok(false) | Err(_) => return self.reset(),
        }
        // Always inspect `notifications/` first (even when cached on legacy) so
        // symlinked parent dirs fail closed and Omarchy 2.x->3.x upgrades switch immediately.
        match check_notifications_dir(notif_dir, false) {
            Ok(true) => self.poll_file(quiet_path),
            Ok(false) => self.poll_file(legacy_path),
            Err(_) => self.reset(),
        }
    }

    fn poll_file(&mut self, path: &std::path::Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if self.stamp.as_ref().is_some_and(|s| s.matches(path, &meta)) {
                    return self.value;
                }
                let stamp = DndStamp::from_meta(path, &meta);
                if !meta.file_type().is_file()
                    || meta.uid() != crate::util::current_uid()
                    || meta.len() > MAX_DND_FILE_BYTES as u64
                {
                    self.stamp = stamp;
                    self.value = false;
                    return false;
                }
                match crate::util::read_file_limited_with_meta(path, MAX_DND_FILE_BYTES, false) {
                    Ok((bytes, fd_meta)) if fd_meta.uid() == crate::util::current_uid() => {
                        self.stamp = DndStamp::from_meta(path, &fd_meta);
                        self.value = std::str::from_utf8(&bytes)
                            .ok()
                            .and_then(parse_omarchy_dnd)
                            .unwrap_or(false);
                    }
                    Ok(_) | Err(_) => {
                        self.stamp = stamp;
                        self.value = false;
                    }
                }
                self.value
            }
            Err(_) => self.reset(),
        }
    }
}

/// Stat-cached reader for Omarchy's `notifications/quiet.json` (with legacy
/// `notifications.json` fallback) `dnd` flag. Strictly read-only.
pub struct DndPollCache {
    paths: Option<DndPaths>,
    state: DndState,
}

impl Default for DndPollCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DndPollCache {
    pub fn new() -> Self {
        let paths = crate::omarchy::state_root().map(|state_root| {
            let notif_dir = state_root.join("notifications");
            let quiet_path = notif_dir.join("quiet.json");
            let legacy_path = state_root.join("notifications.json");
            DndPaths {
                state_root,
                notif_dir,
                quiet_path,
                legacy_path,
            }
        });
        Self {
            paths,
            state: DndState::default(),
        }
    }

    #[cfg(test)]
    fn empty() -> Self {
        Self {
            paths: None,
            state: DndState::default(),
        }
    }

    pub fn poll(&mut self) -> bool {
        let Some(p) = &self.paths else {
            return self.state.reset();
        };
        self.state
            .poll_paths(&p.state_root, &p.notif_dir, &p.quiet_path, &p.legacy_path)
    }

    #[cfg(test)]
    pub(crate) fn poll_in(&mut self, state_root: &std::path::Path) -> bool {
        let notif_dir = state_root.join("notifications");
        let quiet = notif_dir.join("quiet.json");
        let legacy = state_root.join("notifications.json");
        self.state
            .poll_paths(state_root, &notif_dir, &quiet, &legacy)
    }
}

/// Omarchy's state file with `dnd` set, other keys kept. A missing or broken
/// file starts from Omarchy's shape (`{}` for `quiet.json`, `{"version":3}` for legacy).
#[cfg(test)]
pub fn with_omarchy_dnd(raw: Option<&str>, on: bool) -> String {
    let parsed = raw
        .and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok())
        .filter(|v| v.is_object());
    format_omarchy_dnd_value(parsed, on, DndFormat::Legacy)
}

fn format_omarchy_dnd_value(
    parsed: Option<serde_json::Value>,
    on: bool,
    format: DndFormat,
) -> String {
    let mut value = parsed.unwrap_or_else(|| match format {
        DndFormat::Quiet => serde_json::json!({}),
        DndFormat::Legacy => serde_json::json!({ "version": 3 }),
    });
    value["dnd"] = serde_json::Value::Bool(on);
    let mut out = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into());
    out.push('\n');
    out
}

fn backup_corrupt_dnd_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "state path has no filename",
        )
    })?;
    let (backup_path, mut file) = {
        let mut created = None;
        for _ in 0..32 {
            let mut backup_name = name.to_os_string();
            backup_name.push(format!(
                ".recovery-{}-{}-{}",
                crate::util::now_nanos(),
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let candidate = path.with_file_name(backup_name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(crate::util::O_NOFOLLOW)
                .open(&candidate)
            {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        created.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate non-clobbering recovery backup",
            )
        })?
    };
    let write_res = (|| {
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&backup_path);
        return Err(error);
    }
    if let Some(parent) = backup_path.parent() {
        let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
    }
    log::warn!(
        "backed up invalid {} to {}",
        path.display(),
        backup_path.display()
    );
    Ok(())
}

fn read_existing_dnd(path: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::os::unix::fs::MetadataExt;
    match crate::util::read_file_limited_with_meta(path, MAX_DND_FILE_BYTES, false) {
        Ok((bytes, meta)) => {
            if meta.uid() != crate::util::current_uid() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "DND state file is not owned by current user",
                ));
            }
            Ok(Some(bytes))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_dnd_file(
    path: &std::path::Path,
    existing: Option<Vec<u8>>,
    want: Option<bool>,
    format: DndFormat,
) -> std::io::Result<bool> {
    let is_empty = existing
        .as_deref()
        .is_some_and(|bytes| std::str::from_utf8(bytes).is_ok_and(|s| s.trim().is_empty()));
    let parsed = existing
        .as_deref()
        .filter(|_| !is_empty)
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .filter(|v| v.is_object());
    if let (Some(bytes), None) = (existing.as_deref(), &parsed) {
        if !is_empty {
            backup_corrupt_dnd_file(path, bytes)?;
        }
    }
    let current_on = parsed
        .as_ref()
        .and_then(|v| v.get("dnd"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let on = want.unwrap_or(!current_on);
    let out = format_omarchy_dnd_value(parsed, on, format);
    crate::util::atomic_write_private(path, out.as_bytes())?;
    Ok(on)
}

fn create_notifications_dir(notif_dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new().mode(0o700).create(notif_dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            if check_notifications_dir(notif_dir, true)? {
                Ok(())
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

/// Persist do-not-disturb where Omarchy keeps it (`notifications/quiet.json` on
/// Omarchy 3.x, falling back to legacy `notifications.json` when `notifications/`
/// is absent and `notifications.json` exists). Written atomically with `0o600`
/// permissions; invalid non-empty existing files are backed up first and
/// symlink / FIFO / >256 KiB / non-`NotFound` errors abort.
pub(crate) fn set_omarchy_dnd_file_in(
    state_root: &std::path::Path,
    want: Option<bool>,
) -> std::io::Result<bool> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let notif_dir = state_root.join("notifications");
    let quiet_path = notif_dir.join("quiet.json");
    let legacy_path = state_root.join("notifications.json");

    if !check_state_root(state_root)? {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(state_root)?;
        std::fs::set_permissions(state_root, std::fs::Permissions::from_mode(0o755))?;
        create_notifications_dir(&notif_dir)?;
        let existing = read_existing_dnd(&quiet_path)?;
        return write_dnd_file(&quiet_path, existing, want, DndFormat::Quiet);
    }

    if check_notifications_dir(&notif_dir, true)? {
        let existing = read_existing_dnd(&quiet_path)?;
        return write_dnd_file(&quiet_path, existing, want, DndFormat::Quiet);
    }

    // `notifications/` is absent: single-pass open on legacy `notifications.json`.
    if let Some(existing) = read_existing_dnd(&legacy_path)? {
        return write_dnd_file(&legacy_path, Some(existing), want, DndFormat::Legacy);
    }

    // Neither exists: default fresh installs to Omarchy 3.x `notifications/quiet.json`.
    create_notifications_dir(&notif_dir)?;
    let existing = read_existing_dnd(&quiet_path)?;
    write_dnd_file(&quiet_path, existing, want, DndFormat::Quiet)
}

pub fn set_omarchy_dnd_file(want: Option<bool>) -> std::io::Result<bool> {
    let root = crate::omarchy::state_root().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "neither XDG_STATE_HOME nor HOME is set to an absolute path",
        )
    })?;
    set_omarchy_dnd_file_in(&root, want)
}

struct PendingGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Serialized background writer for Omarchy's `notifications/quiet.json` (and legacy fallback).
/// Keeps the GTK loop responsive and prevents toggle races or stale 2s polls.
#[derive(Default)]
pub struct DndWriter {
    tx: Option<std::sync::mpsc::Sender<(Option<bool>, crate::services::EventTx)>>,
    pending: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl DndWriter {
    pub fn is_pending(&self) -> bool {
        self.pending.load(std::sync::atomic::Ordering::Acquire) > 0
    }

    pub fn enqueue(&mut self, want: Option<bool>, event_tx: crate::services::EventTx) {
        if self.tx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<(Option<bool>, crate::services::EventTx)>();
            let pending = self.pending.clone();
            match std::thread::Builder::new()
                .name("naarchy-dnd".into())
                .spawn(move || {
                    while let Ok((want, event_tx)) = rx.recv() {
                        let _guard = PendingGuard(pending.clone());
                        match set_omarchy_dnd_file(want) {
                            Ok(on) => event_tx.send(Event::OmarchyDnd(on)),
                            Err(error) => log::warn!("could not save do-not-disturb: {error}"),
                        }
                    }
                }) {
                Ok(_) => self.tx = Some(tx),
                Err(error) => {
                    log::warn!("could not start do-not-disturb writer: {error}");
                    return;
                }
            }
        }
        let Some(sender) = self.tx.as_ref() else {
            return;
        };
        self.pending
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if sender.send((want, event_tx)).is_err() {
            self.pending
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            self.tx = None;
        }
    }
}

// ---------- gestures ----------

/// Close a notification on the bus and in every view.
pub fn dismiss(shared: &Rc<Shared>, id: u32, generation: u64, reason: u8) {
    if let Some(tx) = shared.ui_tx.borrow().as_ref() {
        tx.send(Event::CloseBanner { id, generation });
    }
    if let Some(tx) = shared.notif_cmd.borrow().as_ref() {
        let _ = tx.send(NotifCmd::Close {
            id,
            reason,
            generation,
        });
    }
}

/// Left click: default action + focus/open the source app, then dismiss.
pub fn activate(shared: &Rc<Shared>, b: &Banner) {
    if b.id == INTERNAL_ID {
        dismiss(shared, b.id, b.generation, 2);
        return;
    }
    if !b.exec.is_empty() {
        spawn_detached(&["sh", "-c", &b.exec]);
        dismiss(shared, b.id, b.generation, 2);
        return;
    }
    let action = default_action(b).map(str::to_string);
    match (&action, shared.notif_cmd.borrow().as_ref()) {
        (Some(key), Some(tx)) => {
            // notifd emits ActionInvoked + NotificationClosed(2) and closes the views.
            let _ = tx.send(NotifCmd::Action {
                id: b.id,
                generation: b.generation,
                key: key.clone(),
            });
            if let Some(tx) = shared.ui_tx.borrow().as_ref() {
                tx.send(Event::CloseBanner {
                    id: b.id,
                    generation: b.generation,
                });
            }
        }
        _ => dismiss(shared, b.id, b.generation, 2),
    }
    focus_source(
        b.desktop_entry.clone(),
        b.app_name.clone(),
        action.is_none(),
    );
}

fn spawn_detached(argv: &[&str]) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    match cmd.spawn() {
        // Reap in the background so the child never lingers as a zombie.
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => log::warn!("notification click: could not run {}: {e}", argv[0]),
    }
}

/// Names to try when focusing the sender: desktop entry, its last dotted
/// segment (`org.mozilla.firefox` → `firefox`), then the app name.
pub fn focus_candidates(entry: &str, app_name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let tail = entry.rsplit('.').next().unwrap_or("");
    for name in [entry, tail, app_name] {
        let name = name.trim();
        let ok = !name.is_empty()
            && name.len() <= 128
            && !name.eq_ignore_ascii_case("naarchy")
            && !name.eq_ignore_ascii_case("notify-send")
            && !name.chars().any(char::is_control);
        if ok && !out.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            out.push(name.to_string());
        }
    }
    out
}

/// Address of the first Hyprland client whose class matches `name`.
pub fn pick_client(clients_json: &str, name: &str) -> Option<String> {
    let clients: Vec<serde_json::Value> = serde_json::from_str(clients_json).ok()?;
    let class_of = |c: &serde_json::Value, key: &str| {
        c.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    clients
        .iter()
        .find(|c| {
            class_of(c, "class").eq_ignore_ascii_case(name)
                || class_of(c, "initialClass").eq_ignore_ascii_case(name)
        })
        .and_then(|c| {
            c.get("address")
                .and_then(|a| a.as_str())
                .map(str::to_string)
        })
}

fn valid_desktop_id(entry: &str) -> bool {
    !entry.is_empty()
        && entry.len() <= 255
        && entry
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn omarchy_focus_helper() -> Option<std::path::PathBuf> {
    crate::omarchy::find_bin("omarchy-hyprland-focus-app")
}

/// Raise the sender's window (Omarchy's helper when present, else Hyprland
/// IPC). When nothing matched and no action was invoked, launch its desktop
/// entry. Runs off the GTK thread.
fn focus_source(entry: String, app_name: String, launch_if_missing: bool) {
    std::thread::spawn(move || {
        let names = focus_candidates(&entry, &app_name);
        let helper = omarchy_focus_helper();
        for name in &names {
            if let Some(helper) = &helper {
                let ok = std::process::Command::new(helper)
                    .arg(name)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if ok {
                    return;
                }
            }
            let address = crate::services::hyprland::request("j/clients")
                .and_then(|json| pick_client(&json, name));
            if let Some(address) = address {
                let reply = crate::services::hyprland::request(&format!(
                    "dispatch focuswindow address:{address}"
                ));
                if reply.as_deref() == Some("ok") {
                    return;
                }
                let lua = format!("dispatch hl.dsp.focus({{ window = \"address:{address}\" }})");
                if crate::services::hyprland::request(&lua).as_deref() == Some("ok") {
                    return;
                }
            }
        }
        if launch_if_missing && valid_desktop_id(&entry) {
            let id = entry.trim_end_matches(".desktop");
            if crate::util::find_in_path("gtk-launch").is_some() {
                spawn_detached(&["gtk-launch", id]);
            }
        }
    });
}

// ---------- widgets ----------

fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// One notification card. The whole card is the click target.
pub fn card(b: &Banner, shared: &Rc<Shared>, body_lines: i32) -> gtk4::Box {
    let card = vbox(2);
    card.add_css_class("na-notice");
    if b.urgency == 2 {
        card.add_css_class("critical");
    }
    card.set_cursor_from_name(Some("pointer"));
    card.set_focusable(true);

    let head = hbox(8);
    let sum = label(&["na-title"], &b.summary);
    sum.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    sum.set_hexpand(true);
    sum.set_xalign(0.0);
    sum.set_single_line_mode(true);
    head.append(&sum);
    if !b.app_name.is_empty() && b.app_name != "naarchy" {
        let app_name = label(&["na-dim"], &b.app_name);
        app_name.set_max_width_chars(14);
        app_name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        app_name.set_single_line_mode(true);
        head.append(&app_name);
    }
    card.append(&head);

    if !b.body.is_empty() && body_lines > 0 {
        let body = label(&["na-dim"], &strip_markup(&b.body));
        body.set_wrap(true);
        body.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        body.set_lines(body_lines);
        body.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        body.set_xalign(0.0);
        card.append(&body);
    }

    let what = default_action(b)
        .and_then(|k| b.actions.iter().find(|(key, _)| key == k))
        .map(|(_, label)| label.as_str())
        .filter(|l| !l.is_empty() && *l != "default")
        .map(|l| format!("{l}. "))
        .unwrap_or_default();
    super::describe(
        &card,
        &format!(
            "{}: {}. {what}Press Enter or click to open, Delete or right-click to dismiss.",
            if b.app_name.is_empty() {
                "Notification"
            } else {
                &b.app_name
            },
            b.summary
        ),
    );

    let key = gtk4::EventControllerKey::new();
    {
        let shared = shared.clone();
        let b = b.clone();
        key.connect_key_pressed(move |_, keyval, _, mods| {
            let blocked = mods.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK,
            );
            if blocked {
                return glib::Propagation::Proceed;
            }
            match keyval {
                gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space => {
                    activate(&shared, &b);
                    glib::Propagation::Stop
                }
                gdk::Key::Delete | gdk::Key::BackSpace => {
                    dismiss(&shared, b.id, b.generation, 2);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    card.add_controller(key);

    let click = GestureClick::new();
    click.set_button(0);
    {
        let shared = shared.clone();
        let b = b.clone();
        click.connect_released(move |g, _n, _x, _y| match g.current_button() {
            gdk::BUTTON_PRIMARY => activate(&shared, &b),
            gdk::BUTTON_SECONDARY | gdk::BUTTON_MIDDLE => dismiss(&shared, b.id, b.generation, 2),
            _ => {}
        });
    }
    card.add_controller(click);
    card
}

struct PeekWin {
    id: u32,
    generation: u64,
    banner: Banner,
    ephemeral: bool,
    win: ApplicationWindow,
    timeout: Rc<Cell<Option<glib::SourceId>>>,
}

impl Drop for PeekWin {
    fn drop(&mut self) {
        if let Some(source) = self.timeout.take() {
            source.remove();
        }
        self.win.destroy();
    }
}

/// The single peek card under the notch.
pub struct Peek {
    app: glib::WeakRef<gtk4::Application>,
    cur: Option<PeekWin>,
}

impl Peek {
    pub fn new(app: &gtk4::Application) -> Self {
        Self {
            app: app.downgrade(),
            cur: None,
        }
    }

    /// Replace whatever is peeking with `b`.
    pub fn show(&mut self, b: &Banner, shared: &Rc<Shared>) {
        self.cur = None;
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let win = ApplicationWindow::builder()
            .application(&app)
            .title("naarchy-notification")
            .decorated(false)
            .resizable(false)
            .default_width(380)
            .build();
        super::setup_layer(&win, None);
        {
            use gtk4_layer_shell::{Edge, LayerShell};
            win.set_margin(Edge::Top, 52);
        }
        let card = card(b, shared, 2);
        card.add_css_class("peek");
        card.set_margin_start(10);
        card.set_margin_end(10);
        card.set_margin_top(6);
        card.set_margin_bottom(10);
        card.set_width_request(360);
        win.set_child(Some(&card));
        let key = gtk4::EventControllerKey::new();
        {
            let shared = shared.clone();
            let b = b.clone();
            key.connect_key_pressed(move |_, keyval, _, mods| {
                let blocked = mods.intersects(
                    gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK,
                );
                if blocked {
                    return glib::Propagation::Proceed;
                }
                match keyval {
                    gdk::Key::Escape | gdk::Key::Delete | gdk::Key::BackSpace => {
                        dismiss(&shared, b.id, b.generation, 2);
                        glib::Propagation::Stop
                    }
                    gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space => {
                        activate(&shared, &b);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }
        win.add_controller(key);
        win.set_opacity(0.0);
        win.present();
        {
            let weak = win.downgrade();
            super::motion::tween(
                &win,
                160,
                move |t| {
                    if let Some(w) = weak.upgrade() {
                        w.set_opacity(t);
                    }
                },
                || {},
            );
        }
        let timeout = Rc::new(Cell::new(None));
        if let Some(ms) = peek_ms(b) {
            let slot = timeout.clone();
            let (id, generation) = (b.id, b.generation);
            let source =
                glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || {
                    slot.set(None);
                    crate::app::peek_expired(id, generation);
                });
            timeout.set(Some(source));
        }
        self.cur = Some(PeekWin {
            id: b.id,
            generation: b.generation,
            banner: b.clone(),
            ephemeral: is_ephemeral(b),
            win,
            timeout,
        });
    }

    /// The peek timed out: collapse into the bell. Ephemeral notifications
    /// are not in the list, so they close as expired. Returns that id.
    pub fn expire(&mut self, id: u32, generation: u64) -> Option<(u32, u64)> {
        let cur = self.cur.as_ref()?;
        if cur.id != id || cur.generation != generation {
            return None;
        }
        let ephemeral = cur.ephemeral;
        self.cur = None;
        ephemeral.then_some((id, generation))
    }

    pub fn hide_if(&mut self, id: u32, generation: u64) {
        if self
            .cur
            .as_ref()
            .is_some_and(|c| c.id == id && c.generation == generation)
        {
            self.cur = None;
        }
    }

    pub fn hide(&mut self) {
        self.cur = None;
    }

    /// The notification on the peek card, if one is showing.
    pub fn current(&self) -> Option<Banner> {
        self.cur.as_ref().map(|c| c.banner.clone())
    }
}

/// The list shown on Home while the island is expanded.
pub struct ListSection {
    root: gtk4::Box,
    bell: gtk4::Label,
    title: gtk4::Label,
    rows: gtk4::Box,
}

impl ListSection {
    pub fn build(shared: &Rc<Shared>) -> Self {
        let root = vbox(6);
        root.add_css_class("na-notices");
        let head = hbox(8);
        let bell = super::decorative_label(&["na-glyph"], BELL);
        let title = label(&["na-title"], "Notifications");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        let hint = label(
            &["na-dim"],
            "Enter/click to open · Del/right-click to dismiss",
        );
        let clear = gtk4::Button::with_label("Clear all");
        clear.set_css_classes(&["na-btn", "ghost"]);
        {
            let shared = shared.clone();
            clear.connect_clicked(move |_| {
                let ids = shared.notices.borrow().ids();
                for (id, generation) in ids {
                    dismiss(&shared, id, generation, 2);
                }
            });
        }
        head.append(&bell);
        head.append(&title);
        head.append(&hint);
        head.append(&clear);
        root.append(&head);
        let rows = vbox(6);
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scroll.set_max_content_height(300);
        scroll.set_propagate_natural_height(true);
        scroll.add_css_class("na-scroll");
        scroll.set_child(Some(&rows));
        root.append(&scroll);
        root.set_visible(false);
        Self {
            root,
            bell,
            title,
            rows,
        }
    }

    pub fn root(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn reload(&self, shared: &Rc<Shared>) {
        while let Some(c) = self.rows.first_child() {
            self.rows.remove(&c);
        }
        let inbox = shared.notices.borrow();
        let items: Vec<Banner> = inbox.items().iter().rev().cloned().collect();
        let dnd = inbox.dnd();
        drop(inbox);
        self.root.set_visible(!items.is_empty());
        super::set_label_text(&self.bell, if dnd { BELL_OFF } else { BELL });
        self.title.set_text(&match (items.len(), dnd) {
            (n, true) => format!("Notifications ({n}) · do not disturb"),
            (n, false) => format!("Notifications ({n})"),
        });
        for b in &items {
            self.rows.append(&card(b, shared, 3));
        }
        // Home is busy; give the list room for up to three cards, scroll the rest.
        if let Some(scroll) = self.rows.parent().and_then(|p| p.parent()) {
            if let Ok(scroll) = scroll.downcast::<gtk4::ScrolledWindow>() {
                scroll.set_min_content_height((items.len().min(3) as i32) * 64);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn banner(id: u32, generation: u64) -> Banner {
        Banner {
            id,
            generation,
            app_name: "Slack".into(),
            icon: String::new(),
            summary: "hi".into(),
            body: String::new(),
            actions: vec![],
            urgency: 1,
            timeout_ms: Some(5000),
            desktop_entry: "com.slack.Slack".into(),
            exec: String::new(),
            transient: false,
        }
    }

    #[test]
    fn arrivals_peek_or_count_under_dnd() {
        let mut inbox = Inbox::default();
        assert_eq!(inbox.arrive(&banner(1, 1)).0, Arrival::Peek);
        assert!(inbox.set_omarchy_dnd(true));
        assert_eq!(inbox.arrive(&banner(2, 2)).0, Arrival::Silenced);
        assert_eq!(inbox.len(), 2);
        // transient under DND: neither shown nor kept
        let mut t = banner(3, 3);
        t.transient = true;
        assert_eq!(inbox.arrive(&t).0, Arrival::Dropped);
        assert_eq!(inbox.len(), 2);
        // Omarchy's bypass rules
        let mut action = banner(4, 4);
        action.app_name = "omarchy-action".into();
        assert_eq!(inbox.arrive(&action).0, Arrival::Peek);
        let mut crit = banner(5, 5);
        crit.app_name = "notify-send".into();
        crit.urgency = 2;
        assert_eq!(inbox.arrive(&crit).0, Arrival::Peek);
        crit.urgency = 1;
        crit.generation = 6;
        assert_eq!(inbox.arrive(&crit).0, Arrival::Silenced);
        // inhibition alone also silences
        assert!(inbox.set_omarchy_dnd(false));
        assert!(inbox.set_inhibited(true));
        assert_eq!(inbox.arrive(&banner(7, 7)).0, Arrival::Silenced);
        assert!(!inbox.set_omarchy_dnd(true), "still DND, no change");
    }

    #[test]
    fn replacements_and_stale_closes_respect_generation() {
        let mut inbox = Inbox::default();
        inbox.arrive(&banner(1, 5));
        assert_eq!(inbox.arrive(&banner(1, 4)).0, Arrival::Dropped);
        inbox.arrive(&banner(1, 9));
        assert_eq!(inbox.len(), 1);
        assert!(!inbox.remove(1, 5), "stale close keeps the replacement");
        assert!(inbox.remove(1, 9));
        assert!(inbox.is_empty());
    }

    #[test]
    fn internal_banners_peek_but_are_not_kept_and_list_is_bounded() {
        let mut inbox = Inbox::default();
        let (arrival, _) = inbox.arrive(&banner(INTERNAL_ID, 1));
        assert_eq!(arrival, Arrival::Peek);
        assert!(inbox.is_empty());
        let mut evicted = Vec::new();
        for i in 0..(MAX_INBOX as u32 + 3) {
            evicted.extend(inbox.arrive(&banner(100 + i, 10 + i as u64)).1);
        }
        assert_eq!(inbox.len(), MAX_INBOX);
        assert_eq!(evicted, vec![(100, 10), (101, 11), (102, 12)]);
        assert_eq!(inbox.items().last().unwrap().id, 100 + MAX_INBOX as u32 + 2);
    }

    #[test]
    fn default_action_prefers_default_key() {
        let mut b = banner(1, 1);
        assert_eq!(default_action(&b), None);
        b.actions = vec![
            ("reply".into(), "Reply".into()),
            ("default".into(), "".into()),
        ];
        assert_eq!(default_action(&b), Some("default"));
        b.actions = vec![
            ("open".into(), "Open".into()),
            ("later".into(), "Later".into()),
        ];
        assert_eq!(default_action(&b), Some("open"));
    }

    #[test]
    fn peek_durations() {
        let mut b = banner(1, 1);
        assert_eq!(peek_ms(&b), Some(5000));
        b.timeout_ms = Some(1);
        assert_eq!(peek_ms(&b), Some(PEEK_MIN_MS));
        b.timeout_ms = None;
        assert_eq!(peek_ms(&b), Some(PEEK_DEFAULT_MS));
        b.urgency = 2;
        assert_eq!(peek_ms(&b), None);
    }

    #[test]
    fn omarchy_dnd_file() {
        assert_eq!(parse_omarchy_dnd(r#"{"version":3,"dnd":true}"#), Some(true));
        assert_eq!(
            parse_omarchy_dnd(r#"{"version":3,"dnd":false}"#),
            Some(false)
        );
        assert_eq!(parse_omarchy_dnd(r#"{"version":3}"#), None);
        assert_eq!(parse_omarchy_dnd("not json"), None);
    }

    #[test]
    fn focus_targets() {
        assert_eq!(
            focus_candidates("org.mozilla.firefox", "Firefox"),
            vec!["org.mozilla.firefox", "firefox"]
        );
        assert_eq!(focus_candidates("", "Slack"), vec!["Slack"]);
        assert!(focus_candidates("", "notify-send").is_empty());
        let clients = r#"[{"address":"0x1","class":"kitty","initialClass":"kitty"},
                          {"address":"0x2","class":"Slack","initialClass":"Slack"}]"#;
        assert_eq!(pick_client(clients, "slack").as_deref(), Some("0x2"));
        assert_eq!(pick_client(clients, "firefox"), None);
        assert_eq!(pick_client("garbage", "slack"), None);
        assert!(valid_desktop_id("org.mozilla.firefox"));
        assert!(!valid_desktop_id("x; rm -rf ~"));
    }

    #[test]
    fn omarchy_dnd_file_round_trip() {
        let on = with_omarchy_dnd(Some(r#"{"version":3,"dnd":false,"x":1}"#), true);
        assert_eq!(parse_omarchy_dnd(&on), Some(true));
        assert!(on.contains("\"x\": 1") && on.contains("\"version\": 3"));
        let fresh = with_omarchy_dnd(None, true);
        assert_eq!(parse_omarchy_dnd(&fresh), Some(true));
        assert!(fresh.contains("\"version\": 3"));
        assert_eq!(
            parse_omarchy_dnd(&with_omarchy_dnd(Some("[1]"), false)),
            Some(false)
        );
    }

    #[test]
    fn newest_is_last_arrival() {
        let mut inbox = Inbox::default();
        assert!(inbox.newest().is_none());
        inbox.arrive(&banner(1, 1));
        inbox.arrive(&banner(2, 2));
        assert_eq!(inbox.newest().map(|b| b.id), Some(2));
    }

    #[test]
    fn markup_is_stripped_and_entities_decoded() {
        assert_eq!(strip_markup("<b>Tom</b> &amp; Jerry"), "Tom & Jerry");
    }

    #[test]
    fn set_omarchy_dnd_file_supports_quiet_json_legacy_fallback_and_hardening() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "naarchy-dnd-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for rel in ["", "omarchy", "omarchy/notifications"] {
                    let p = if rel.is_empty() {
                        self.0.clone()
                    } else {
                        self.0.join(rel)
                    };
                    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
                }
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());

        let state_root = root.join("omarchy");
        let notif_dir = state_root.join("notifications");
        let quiet = notif_dir.join("quiet.json");

        // Fresh missing state_root -> creates 0755 state_root + 0700 notifications/ + 0600 quiet.json without version:3.
        assert!(set_omarchy_dnd_file_in(&state_root, None).unwrap());
        assert_eq!(
            std::fs::metadata(&notif_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&quiet).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let fresh_body = std::fs::read_to_string(&quiet).unwrap();
        assert!(!fresh_body.contains("\"version\""));
        assert_eq!(parse_omarchy_dnd(&fresh_body), Some(true));
        // Toggle true -> false.
        assert!(!set_omarchy_dnd_file_in(&state_root, None).unwrap());

        // Preserves all Omarchy 3.x sibling keys.
        std::fs::write(
            &quiet,
            r#"{"snoozes":{"app":1},"dnd":true,"silencedSince":42,"codesBypassQuiet":true}"#,
        )
        .unwrap();
        assert!(!set_omarchy_dnd_file_in(&state_root, None).unwrap());
        let saved = std::fs::read_to_string(&quiet).unwrap();
        assert!(saved.contains("\"snoozes\""));
        assert!(saved.contains("\"silencedSince\": 42"));
        assert!(saved.contains("\"codesBypassQuiet\": true"));
        assert_eq!(parse_omarchy_dnd(&saved), Some(false));

        // 0-byte and whitespace-only quiet.json (Omarchy storePrepare) skip recovery backup.
        for empty in ["", "  \n\t \n"] {
            std::fs::write(&quiet, empty).unwrap();
            assert!(set_omarchy_dnd_file_in(&state_root, None).unwrap());
            let backups = std::fs::read_dir(&notif_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains(".recovery-"))
                .count();
            assert_eq!(backups, 0, "empty quiet.json must not create backup");
        }

        // Corrupt non-empty JSON is backed up non-clobberingly before replacement.
        std::fs::write(&quiet, b"{not valid json").unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(true)).unwrap());
        std::fs::write(&quiet, b"\xff\xfe").unwrap();
        assert!(!set_omarchy_dnd_file_in(&state_root, Some(false)).unwrap());
        let backups: Vec<_> = std::fs::read_dir(&notif_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("quiet.json.recovery-")
            })
            .collect();
        assert_eq!(backups.len(), 2);
        for b in &backups {
            assert_eq!(
                std::fs::metadata(b.path()).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Oversized (>256 KiB) file aborts without clobbering or creating backup.
        let exact_pad = MAX_DND_FILE_BYTES - r#"{"dnd":true,"p":""}"#.len();
        let exact_json = format!(r#"{{"dnd":true,"p":"{}"}}"#, "a".repeat(exact_pad));
        assert_eq!(exact_json.len(), MAX_DND_FILE_BYTES);
        std::fs::write(&quiet, &exact_json).unwrap();
        assert!(!set_omarchy_dnd_file_in(&state_root, Some(false)).unwrap());

        let over_json = format!(r#"{{"dnd":true,"p":"{}"}}"#, "a".repeat(exact_pad + 1));
        assert_eq!(over_json.len(), MAX_DND_FILE_BYTES + 1);
        std::fs::write(&quiet, &over_json).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(false)).is_err());
        assert_eq!(std::fs::read(&quiet).unwrap().len(), MAX_DND_FILE_BYTES + 1);
        let backup_count = std::fs::read_dir(&notif_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("quiet.json.recovery-")
            })
            .count();
        assert_eq!(backup_count, 2);

        // Read-only (0o500) notifications/ dir stays read-only and aborts without clobbering.
        std::fs::write(&quiet, b"[1, 2, 3]").unwrap();
        std::fs::set_permissions(&notif_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(false)).is_err());
        assert_eq!(
            std::fs::metadata(&notif_dir).unwrap().permissions().mode() & 0o777,
            0o500
        );
        std::fs::set_permissions(&notif_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(std::fs::read(&quiet).unwrap(), b"[1, 2, 3]");

        // Group-writable notifications/ dir is refused with chmod go-w guidance.
        std::fs::set_permissions(&notif_dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        let err = set_omarchy_dnd_file_in(&state_root, Some(true)).unwrap_err();
        assert!(err.to_string().contains("chmod go-w"));
        // Readable 0o750 dir (not group-writable) is tightened to 0o700.
        std::fs::set_permissions(&notif_dir, std::fs::Permissions::from_mode(0o750)).unwrap();
        std::fs::write(&quiet, r#"{"dnd":false}"#).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(true)).unwrap());
        assert_eq!(
            std::fs::metadata(&notif_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );

        // Symlinked quiet.json (regular & dangling) fails closed on write.
        let decoy = root.join("decoy.json");
        std::fs::write(&decoy, r#"{"dnd":false}"#).unwrap();
        std::fs::remove_file(&quiet).unwrap();
        std::os::unix::fs::symlink(&decoy, &quiet).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(true)).is_err());
        std::fs::remove_file(&quiet).unwrap();
        std::os::unix::fs::symlink(root.join("missing-target"), &quiet).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(true)).is_err());
        std::fs::remove_file(&quiet).unwrap();

        // Symlinked notifications/ parent directory fails closed even when quiet.json exists inside target.
        let outside_dir = root.join("outside-notif");
        std::fs::create_dir(&outside_dir).unwrap();
        std::fs::write(outside_dir.join("quiet.json"), r#"{"dnd":true}"#).unwrap();
        std::fs::remove_dir_all(&notif_dir).unwrap();
        std::os::unix::fs::symlink(&outside_dir, &notif_dir).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(false)).is_err());
        std::fs::remove_file(&notif_dir).unwrap();

        // Legacy fallback when notifications/ is absent and notifications.json exists.
        let legacy = state_root.join("notifications.json");
        std::fs::write(&legacy, r#"{"version":3,"dnd":true,"extra":1}"#).unwrap();
        assert!(!set_omarchy_dnd_file_in(&state_root, None).unwrap());
        let leg_body = std::fs::read_to_string(&legacy).unwrap();
        assert!(leg_body.contains("\"version\": 3") && leg_body.contains("\"extra\": 1"));
        assert_eq!(parse_omarchy_dnd(&leg_body), Some(false));
        assert!(!notif_dir.exists());

        // Corrupt legacy notifications.json backs up and replaces; symlinked legacy fails closed.
        std::fs::write(&legacy, b"{broken").unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(true)).unwrap());
        std::fs::remove_file(&legacy).unwrap();
        std::os::unix::fs::symlink(&decoy, &legacy).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(false)).is_err());
        std::fs::remove_file(&legacy).unwrap();

        // Existing state_root with neither notifications/ nor notifications.json creates quiet.json.
        assert!(set_omarchy_dnd_file_in(&state_root, Some(true)).unwrap());
        assert!(quiet.exists());
        assert!(!legacy.exists());

        // Existing notifications/ without quiet.json writes quiet.json and leaves legacy untouched.
        std::fs::remove_file(&quiet).unwrap();
        std::fs::write(&legacy, r#"{"version":3,"dnd":true}"#).unwrap();
        assert!(set_omarchy_dnd_file_in(&state_root, Some(false)).is_ok());
        assert!(quiet.exists());
        assert_eq!(
            parse_omarchy_dnd(&std::fs::read_to_string(&legacy).unwrap()),
            Some(true)
        );

        // Unsafe state_root (0o770, symlink, regular file) fails closed with remediation.
        std::fs::set_permissions(&state_root, std::fs::Permissions::from_mode(0o770)).unwrap();
        let root_err = set_omarchy_dnd_file_in(&state_root, Some(true)).unwrap_err();
        assert!(root_err.to_string().contains("chmod go-w"));
        std::fs::set_permissions(&state_root, std::fs::Permissions::from_mode(0o755)).unwrap();

        let file_root = root.join("not-a-dir");
        std::fs::write(&file_root, "x").unwrap();
        assert!(set_omarchy_dnd_file_in(&file_root, Some(true)).is_err());
        let sym_root = root.join("sym-state");
        std::os::unix::fs::symlink(&outside_dir, &sym_root).unwrap();
        assert!(set_omarchy_dnd_file_in(&sym_root, Some(true)).is_err());
    }

    #[test]
    fn dnd_poll_cache_handles_quiet_precedence_upgrades_caps_and_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "naarchy-dnd-poll-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let state_root = root.join("omarchy");
        std::fs::create_dir_all(&state_root).unwrap();
        std::fs::set_permissions(&state_root, std::fs::Permissions::from_mode(0o755)).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(
                    self.0.join("omarchy/notifications"),
                    std::fs::Permissions::from_mode(0o700),
                );
                let _ = std::fs::set_permissions(
                    self.0.join("omarchy"),
                    std::fs::Permissions::from_mode(0o755),
                );
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());

        let notif_dir = state_root.join("notifications");
        let quiet = notif_dir.join("quiet.json");
        let legacy = state_root.join("notifications.json");
        let mut cache = DndPollCache::empty();
        assert!(!cache.poll_in(&state_root));

        // Legacy fallback when notifications/ absent.
        std::fs::write(&legacy, r#"{"dnd":true }"#).unwrap();
        assert!(cache.poll_in(&state_root));
        assert!(cache.poll_in(&state_root));

        // Creating notifications/ (Omarchy 2.x->3.x upgrade) immediately supersedes cached legacy.
        std::fs::create_dir(&notif_dir).unwrap();
        std::fs::set_permissions(&notif_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!cache.poll_in(&state_root));

        // Equal-length quiet.json ("dnd":false) beats legacy ("dnd":true); atomic update busts stamp reliably.
        std::fs::write(&quiet, r#"{"dnd":false}"#).unwrap();
        assert!(!cache.poll_in(&state_root));
        assert!(set_omarchy_dnd_file_in(&state_root, Some(true)).unwrap());
        assert!(cache.poll_in(&state_root));

        // 0-byte, missing-key, or corrupt quiet.json never falls back to legacy notifications.json.
        for content in ["", r#"{"snoozes":{}}"#, "{broken"] {
            std::fs::write(&quiet, content).unwrap();
            assert!(!cache.poll_in(&state_root), "{content:?}");
        }
        assert_eq!(std::fs::read_dir(&notif_dir).unwrap().count(), 1);

        // Exact MAX_DND_FILE_BYTES accepted; MAX_DND_FILE_BYTES + 1 rejected without fallback.
        let exact_pad = MAX_DND_FILE_BYTES - r#"{"dnd":true,"p":""}"#.len();
        let exact = format!(r#"{{"dnd":true,"p":"{}"}}"#, "a".repeat(exact_pad));
        assert_eq!(exact.len(), MAX_DND_FILE_BYTES);
        std::fs::write(&quiet, &exact).unwrap();
        assert!(cache.poll_in(&state_root));

        let over = format!(r#"{{"dnd":true,"p":"{}"}}"#, "a".repeat(exact_pad + 1));
        assert_eq!(over.len(), MAX_DND_FILE_BYTES + 1);
        std::fs::write(&quiet, &over).unwrap();
        assert!(!cache.poll_in(&state_root));

        // Symlink (regular and dangling) replacing a cached regular quiet.json is rejected.
        std::fs::write(&quiet, r#"{"dnd":true}"#).unwrap();
        assert!(cache.poll_in(&state_root));
        let real = root.join("real.json");
        std::fs::rename(&quiet, &real).unwrap();
        std::os::unix::fs::symlink(&real, &quiet).unwrap();
        assert!(!cache.poll_in(&state_root));
        std::fs::remove_file(&quiet).unwrap();
        std::os::unix::fs::symlink(root.join("no-such"), &quiet).unwrap();
        assert!(!cache.poll_in(&state_root));
        std::fs::remove_file(&quiet).unwrap();

        // Group-writable or symlinked notifications/ fails closed even while legacy has dnd:true.
        std::fs::write(&quiet, r#"{"dnd":true}"#).unwrap();
        assert!(cache.poll_in(&state_root));
        std::fs::set_permissions(&notif_dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(!cache.poll_in(&state_root));
        std::fs::set_permissions(&notif_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(cache.poll_in(&state_root));

        // Group-writable state_root fails closed.
        std::fs::set_permissions(&state_root, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(!cache.poll_in(&state_root));
        std::fs::set_permissions(&state_root, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Symlinked notifications/ fails closed.
        let outside = root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("quiet.json"), r#"{"dnd":true}"#).unwrap();
        std::fs::remove_dir_all(&notif_dir).unwrap();
        std::os::unix::fs::symlink(&outside, &notif_dir).unwrap();
        assert!(!cache.poll_in(&state_root));
        std::fs::remove_file(&notif_dir).unwrap();

        // Removing notifications/ falls back to legacy notifications.json again.
        assert!(cache.poll_in(&state_root));
    }
}
