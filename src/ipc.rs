//! Private, bounded local command transport and process lifetime lock.
use crate::services::Verb;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const MAX_COMMAND_BYTES: usize = 64 * 1024;
const MAX_CLIENTS: usize = 16;

pub fn socket_path() -> PathBuf {
    crate::util::runtime_dir().join("naarchy.sock")
}

pub(crate) struct IpcCommand {
    pub verb: Verb,
    pub ack: Option<mpsc::SyncSender<()>>,
}

pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    // The lock remains held until after the socket is removed in Drop.
    _lock: File,
}

impl Server {
    pub fn bind() -> io::Result<Option<Self>> {
        Self::bind_at(&socket_path())
    }

    fn bind_at(path: &Path) -> io::Result<Option<Self>> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "IPC socket path has no parent directory",
                )
            })?;
        match std::fs::metadata(parent) {
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("XDG_RUNTIME_DIR ({}) is not a directory", parent.display()),
                    ));
                }
                if meta.uid() != crate::util::current_uid() || meta.mode() & 0o077 != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "runtime directory {} must be owned by you with mode 0700 (fix XDG_RUNTIME_DIR or run: chmod 700 {})",
                            parent.display(),
                            parent.display()
                        ),
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(|err| {
                        io::Error::new(
                            err.kind(),
                            format!(
                                "cannot create runtime directory {} (set a writable XDG_RUNTIME_DIR): {err}",
                                parent.display()
                            ),
                        )
                    })?;
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "cannot access runtime directory {} (check XDG_RUNTIME_DIR): {error}",
                        parent.display()
                    ),
                ));
            }
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(crate::util::O_NOFOLLOW)
            .open(path.with_extension("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
        // Also recognize older daemons that predate the lock file.
        if UnixStream::connect(path).is_ok() {
            return Ok(None);
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(path)?,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "IPC path is not a socket",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Some(Self {
            listener,
            path: path.into(),
            _lock: lock,
        }))
    }

    pub fn listen(&self, tx: mpsc::Sender<IpcCommand>) {
        let listener = self.listener.try_clone().expect("clone IPC listener");
        std::thread::spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                if active.load(Ordering::Relaxed) >= MAX_CLIENTS {
                    continue;
                }
                active.fetch_add(1, Ordering::Relaxed);
                let active = active.clone();
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let _ = receive(stream, &tx);
                    active.fetch_sub(1, Ordering::Relaxed);
                });
            }
        });
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn receive(mut stream: UnixStream, tx: &mpsc::Sender<IpcCommand>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(750)))?;
    stream.set_write_timeout(Some(Duration::from_millis(750)))?;
    let mut line = Vec::new();
    BufReader::new((&stream).take((MAX_COMMAND_BYTES + 1) as u64)).read_until(b'\n', &mut line)?;
    if line.len() > MAX_COMMAND_BYTES || line.last() != Some(&b'\n') {
        stream.write_all(b"error: incomplete or oversized command\n")?;
        return Ok(());
    }
    match serde_json::from_slice::<Verb>(&line) {
        Ok(verb) if valid_verb(&verb) => {
            if matches!(verb, Verb::PluginReload) {
                let (ack_tx, ack_rx) = mpsc::sync_channel::<()>(1);
                if tx
                    .send(IpcCommand {
                        verb,
                        ack: Some(ack_tx),
                    })
                    .is_ok()
                {
                    crate::services::wake_ui();
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                    match ack_rx.recv_timeout(Duration::from_millis(2500)) {
                        Ok(()) => stream.write_all(b"ok\n")?,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            stream.write_all(b"error: plugin reload timed out\n")?
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            stream.write_all(b"error: daemon shutting down\n")?
                        }
                    }
                }
            } else if tx.send(IpcCommand { verb, ack: None }).is_ok() {
                crate::services::wake_ui();
                stream.write_all(b"ok\n")?;
            }
        }
        _ => stream.write_all(b"error: invalid command\n")?,
    }
    Ok(())
}

fn valid_verb(verb: &Verb) -> bool {
    match verb {
        Verb::Timer(seconds) => (1..=crate::ui::timer::MAX_SECS).contains(seconds),
        Verb::Tab(name) => crate::ui::Tab::from_cli(name).is_some(),
        Verb::Hud { value, step, .. } => value.iter().chain(step.iter()).all(|v| v.is_finite()),
        Verb::ShelfAdd(paths) => !paths.is_empty() && paths.len() <= 1024,
        _ => true,
    }
}

pub fn send(verb: &Verb) -> Result<(), String> {
    send_at(&socket_path(), verb)
}

pub(crate) fn send_at(path: &Path, verb: &Verb) -> Result<(), String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|_| "daemon not running (start with: naarchy run)".to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    let read_timeout = if matches!(verb, Verb::PluginReload) {
        Duration::from_secs(4)
    } else {
        Duration::from_secs(2)
    };
    stream
        .set_read_timeout(Some(read_timeout))
        .map_err(|e| e.to_string())?;
    let mut payload = serde_json::to_vec(verb).map_err(|e| e.to_string())?;
    payload.push(b'\n');
    if payload.len() > MAX_COMMAND_BYTES {
        return Err("command exceeds 64 KiB; add fewer files at a time".into());
    }
    stream
        .write_all(&payload)
        .map_err(|e| format!("cannot send command: {e}"))?;
    let mut reply = String::new();
    // Older daemons close without an acknowledgment; retain compatibility.
    BufReader::new(stream.take(256))
        .read_line(&mut reply)
        .map_err(|e| format!("daemon did not acknowledge command: {e}"))?;
    if reply.is_empty() || reply.trim() == "ok" {
        Ok(())
    } else {
        Err(reply.trim().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct RuntimeSandbox(PathBuf);
    impl RuntimeSandbox {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .unwrap();
            Self(dir)
        }
    }
    impl Drop for RuntimeSandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rejects_unsafe_timer_and_unknown_tab() {
        assert!(!valid_verb(&Verb::Timer(0)));
        assert!(!valid_verb(&Verb::Timer(u64::MAX)));
        assert!(valid_verb(&Verb::Timer(1500)));
        assert!(!valid_verb(&Verb::Tab("missing".into())));
    }

    #[test]
    fn exclusive_lock_and_cleanup() {
        let sandbox = RuntimeSandbox::new("naarchy-ipc");
        let path = sandbox.0.join("naarchy.sock");
        let server = Server::bind_at(&path).unwrap().unwrap();
        assert!(Server::bind_at(&path).unwrap().is_none());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(server);
        assert!(!path.exists());
        let replacement = Server::bind_at(&path).unwrap().unwrap();
        drop(replacement);
    }

    #[test]
    fn bind_creates_missing_private_parent_and_rejects_unsafe_parents_or_symlink_lock() {
        let sandbox = RuntimeSandbox::new("naarchy-ipc-hardening");

        // Missing nested parent is created with mode 0700.
        let nested = sandbox.0.join("sub/rt/naarchy.sock");
        let server = Server::bind_at(&nested).unwrap().unwrap();
        assert_eq!(
            std::fs::metadata(nested.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        drop(server);

        // Parent that is a file fails cleanly.
        let blocked = sandbox.0.join("not-a-dir");
        std::fs::write(&blocked, "file").unwrap();
        assert!(Server::bind_at(&blocked.join("naarchy.sock")).is_err());

        // Group-writable parent is rejected with chmod 700 guidance.
        let loose = sandbox.0.join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o770)).unwrap();
        let err = Server::bind_at(&loose.join("naarchy.sock"))
            .err()
            .expect("loose runtime dir must fail");
        assert!(err.to_string().contains("chmod 700"));

        // Symlinked lock file is refused via O_NOFOLLOW.
        let sym_dir = sandbox.0.join("symlock");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&sym_dir)
            .unwrap();
        let target = sandbox.0.join("decoy");
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, sym_dir.join("naarchy.lock")).unwrap();
        assert!(Server::bind_at(&sym_dir.join("naarchy.sock")).is_err());
    }

    #[test]
    fn invalid_json_is_not_queued() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::channel();
        client.write_all(b"not-json\n").unwrap();
        receive(server, &tx).unwrap();
        assert!(rx.try_recv().is_err());
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        assert!(reply.contains("invalid command"));
    }

    #[test]
    fn plugin_reload_round_trips_and_waits_for_sync_ack() {
        use std::sync::atomic::AtomicBool;

        let encoded = serde_json::to_string(&Verb::PluginReload).unwrap();
        let decoded: Verb = serde_json::from_str(&encoded).unwrap();
        assert!(matches!(decoded, Verb::PluginReload));
        assert!(valid_verb(&decoded));

        let sandbox = RuntimeSandbox::new("naarchy-ipc-reload");
        let path = sandbox.0.join("naarchy.sock");
        let server = Server::bind_at(&path).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        server.listen(tx);

        let reconciled = Arc::new(AtomicBool::new(false));
        let reconciled_bg = reconciled.clone();
        let worker = std::thread::spawn(move || {
            let cmd = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(matches!(cmd.verb, Verb::PluginReload));
            let ack = cmd.ack.expect("PluginReload must attach sync ack");
            std::thread::sleep(Duration::from_millis(50));
            reconciled_bg.store(true, Ordering::Release);
            ack.try_send(()).unwrap();

            // Dropping ack without sending reports daemon shutting down cleanly.
            let cmd2 = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(matches!(cmd2.verb, Verb::PluginReload));
            drop(cmd2.ack);
        });

        send_at(&path, &Verb::PluginReload).unwrap();
        assert!(
            reconciled.load(Ordering::Acquire),
            "send_at must not return ok before reconcile ack arrives"
        );
        let err = send_at(&path, &Verb::PluginReload).unwrap_err();
        assert!(err.contains("shutting down"), "got {err}");
        worker.join().unwrap();
        drop(server);
    }

    #[test]
    fn plugins_tab_verb_is_valid_over_ipc() {
        assert!(valid_verb(&Verb::Tab("plugins".into())));
        assert!(valid_verb(&Verb::Tab("activities".into())));
        assert!(!valid_verb(&Verb::Tab("nosuch".into())));
    }
}
