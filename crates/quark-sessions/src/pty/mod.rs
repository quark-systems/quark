//! The PTY supervisor: pseudo-terminals owned by Quark itself.
//!
//! [`PtySupervisor`] starts each program on its own pseudo-terminal in a new
//! session, reads its output on a dedicated thread, and runs every byte
//! through a screen model ([`vt100`]) so a snapshot is the screen as it is
//! now, not a replay of history. Sessions stay in the supervisor after their
//! program exits, with the exit code, until they are killed.
//!
//! The supervisor lives as long as its process. For sessions that outlive
//! the daemon, the `quark-ptyd` binary runs one on a Unix socket
//! ([`serve`]) and the daemon talks to it through [`PtyClient`], which
//! starts `quark-ptyd` when nothing is listening. A daemon crash then drops
//! only connections: the programs keep running and a new daemon finds them
//! with [`SessionBackend::list`]. Losing `quark-ptyd` itself ends its
//! sessions, as losing the tmux server ends tmux's.

mod client;
mod pool;
mod proto;
mod scope;
mod serve;
mod spawn;

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::process::ExitStatusExt as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use quark_core::session::{
    OutputStream, SessionBackend, SessionId, SessionInfo, SessionSpec, Snapshot, TermSize,
};
use quark_core::{CoreError, Result};
use rustix::process::{kill_process_group, Pid, Signal};
use tokio::sync::broadcast;

use crate::stream::{Chunk, Viewer, CHANNEL};
pub use client::{PtyClient, PtydHello};
pub use pool::PtyPool;
pub use proto::PROTOCOL;
pub use serve::{serve, serve_with, HEARTBEAT};

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

/// Run a [`PtySupervisor`] on `socket` until it fails: the body of
/// `quark-ptyd --socket <path>` (and of `quarkd ptyd`). Refuses to start
/// when another supervisor already answers on the socket.
pub async fn run_daemon(socket: &Path) -> std::io::Result<()> {
    if tokio::net::UnixStream::connect(socket).await.is_ok() {
        return Err(std::io::Error::other(format!(
            "another supervisor is listening on {}",
            socket.display()
        )));
    }
    if let Some(dir) = socket
        .parent()
        .filter(|d| !d.as_os_str().is_empty() && !d.exists())
    {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    // Nothing answered, so a socket file left here belongs to a dead one.
    let _ = std::fs::remove_file(socket);
    let listener = tokio::net::UnixListener::bind(socket)?;
    // Before anything can replace the binary: the build this process runs.
    let _ = BUILD.set(std::env::current_exe().ok().and_then(|e| build_of(&e)));
    let (before, after) = crate::limits::raise_open_file_limit();
    tracing::info!(?before, ?after, "open-file limit");
    serve(listener, PtySupervisor::new()).await
}

/// The build this supervisor runs, set once it starts serving as a daemon.
static BUILD: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Names the build of the binary at `path`: its path and when it was
/// written. An update or a rebuild writes a new file, so a supervisor
/// started from the old one names another build than the file now there,
/// even when the release version is the same.
pub fn build_of(path: &Path) -> Option<String> {
    let path = std::fs::canonicalize(path).ok()?;
    let meta = std::fs::metadata(&path).ok()?;
    let written = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}@{written}:{}", path.display(), meta.len()))
}

/// Rows of scrollback each screen model keeps.
const SCROLLBACK: usize = 10_000;
/// How long a killed program has between SIGHUP and SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(3);

/// Pseudo-terminal sessions owned by this process. Cheap to clone.
#[derive(Clone, Default)]
pub struct PtySupervisor {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    sessions: Mutex<BTreeMap<SessionId, Arc<Session>>>,
    next: AtomicU64,
}

struct Session {
    info: Mutex<SessionInfo>,
    /// The screen model. Output is applied and broadcast under this lock,
    /// so a repaint taken under it lines up exactly with the stream.
    screen: Mutex<vt100::Parser>,
    tx: broadcast::Sender<Chunk>,
    master: Mutex<std::fs::File>,
    pid: Pid,
    /// The transient systemd user scope this session runs in, when one
    /// was made; `None` when the session runs in this process's cgroup.
    scope: Option<String>,
}

impl Session {
    fn repaint(&self, screen: &vt100::Parser) -> Vec<u8> {
        let s = screen.screen();
        let mut out = b"\x1bc".to_vec();
        if s.alternate_screen() {
            out.extend_from_slice(b"\x1b[?1049h");
        }
        out.extend_from_slice(&s.state_formatted());
        out
    }

    fn size(screen: &vt100::Parser) -> TermSize {
        let (rows, cols) = screen.screen().size();
        TermSize { cols, rows }
    }
}

impl PtySupervisor {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many viewers are attached to `id`.
    pub fn viewers(&self, id: &SessionId) -> Result<usize> {
        Ok(self.get(id)?.tx.receiver_count())
    }

    fn get(&self, id: &SessionId) -> Result<Arc<Session>> {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("session {}", id.0)))
    }
}

fn check_size(size: TermSize) -> Result<()> {
    if !(2..=1000).contains(&size.cols) || !(2..=1000).contains(&size.rows) {
        return Err(CoreError::Invalid(format!(
            "size {}x{} is out of range",
            size.cols, size.rows
        )));
    }
    Ok(())
}

/// Locks `m`, taking over the guard from a poisoned lock instead of
/// panicking: a panic while holding it must not lose the exit record.
fn lock_poisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Ends a program whose session never came into being (the caller went
/// away, or `create` failed after the program started), the way `kill`
/// ends one but without the grace period: the whole process group or
/// scope, then reaped.
fn end_abandoned(child: &mut std::process::Child, pid: Pid, scope: Option<String>) {
    match scope {
        Some(unit) => {
            if !scope::kill_scoped_program(pid, Signal::KILL) {
                scope::kill_scope(&unit, "KILL");
            }
        }
        None => {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
    // The group or scope kill can find nothing when the child is not
    // the leader of its process group yet (a scoped start that timed
    // out still waiting for its scope): kill the child itself too, so
    // `wait` cannot block while the program goes on to start.
    let _ = child.kill();
    let _ = child.wait();
}

/// Reads a session's output until its program is gone, then records the
/// exit. A panic in the reading part (a poisoned lock, say) is caught
/// and logged without any screen content; reading then continues,
/// throwing the bytes away, so a program that keeps printing does not
/// block on a full terminal, and the thread still waits for the child
/// in every case.
fn pump(session: Weak<Session>, master: std::fs::File, child: std::process::Child) {
    pump_inner(session, master, child, false)
}

#[cfg(test)]
fn pump_panicking_first_read(
    session: Weak<Session>,
    master: std::fs::File,
    child: std::process::Child,
) {
    pump_inner(session, master, child, true)
}

fn pump_inner(
    session: Weak<Session>,
    mut master: std::fs::File,
    mut child: std::process::Child,
    panic_first_read: bool,
) {
    let panic_first_read = std::cell::Cell::new(panic_first_read);
    let read_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            // EIO is how Linux reports that every program-side descriptor closed.
            let n = match master.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if panic_first_read.replace(false) {
                panic!("forced panic in the reading part");
            }
            let Some(s) = session.upgrade() else { break };
            let mut screen = s.screen.lock().unwrap();
            screen.process(&buf[..n]);
            let _ = s.tx.send(Chunk::bytes(buf[..n].to_vec()));
        }
    }));
    if read_result.is_err() {
        tracing::warn!("reading a session's output panicked: discarding the rest of its output");
        // Keep draining, without a lock or the screen, until the end
        // of the output or an error, and stop when the session is gone.
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match master.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if session.upgrade().is_none() {
                        break;
                    }
                }
            }
        }
    }
    let code = child
        .wait()
        .ok()
        .and_then(|st| st.code().or_else(|| st.signal().map(|sig| 128 + sig)));
    if let Some(s) = session.upgrade() {
        let _screen = lock_poisoned(&s.screen);
        {
            let mut info = lock_poisoned(&s.info);
            info.alive = false;
            info.exit_code = code;
        }
        let _ = s.tx.send(Chunk::exited(code));
    }
}

#[async_trait]
impl SessionBackend for PtySupervisor {
    fn name(&self) -> &'static str {
        "pty"
    }

    async fn create(&self, spec: &SessionSpec) -> Result<SessionInfo> {
        check_size(spec.size)?;
        if spec.name.is_empty() {
            return Err(CoreError::Invalid("session name is empty".into()));
        }
        let spec = spec.clone();
        let scope = scope::available().then(scope::next_session_unit_name);
        let n = self.inner.next.fetch_add(1, Ordering::Relaxed) + 1;
        let id = SessionId(format!("pty-{}-{n}", std::process::id()));
        // The whole of `spawn::spawn` runs on the session's own thread,
        // named `pty <id>`, which lives exactly as long as the program.
        // That matters for `--die-with-parent`: bubblewrap ties the flag
        // to the thread that started it, so the thread that started the
        // program must outlive it. `create` only waits on a oneshot,
        // never a blocking wait on a tokio thread.
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let thread_spec = spec.clone();
        std::thread::Builder::new()
            .name(format!("pty {}", id.0))
            .spawn(move || {
                let spec = thread_spec;
                let mut spawned = match spawn::spawn(&spec, scope.as_deref()) {
                    Ok(spawned) => spawned,
                    Err(e) => {
                        let _ = started_tx.send(Err(e));
                        return;
                    }
                };
                let pid = Pid::from_child(&spawned.child);
                let scope = scope.filter(|_| spawned.scoped);
                // One clone for the session (input, resize), one for
                // reading. If either fails the program has started but
                // no session can take it, so end it here and reap it.
                let clones = spawned
                    .master
                    .try_clone()
                    .and_then(|reader| spawned.master.try_clone().map(|master| (reader, master)));
                let (reader, master) = match clones {
                    Ok(clones) => clones,
                    Err(e) => {
                        end_abandoned(&mut spawned.child, pid, scope);
                        let _ = started_tx.send(Err(e));
                        return;
                    }
                };
                if let Err(Ok((pid, scope, _master))) =
                    started_tx.send(Ok((pid, scope.clone(), master)))
                {
                    // `create` has gone away: end the program instead
                    // of leaving it running with no session.
                    end_abandoned(&mut spawned.child, pid, scope);
                    return;
                }
                match ready_rx.blocking_recv() {
                    Ok(weak) => pump(weak, reader, spawned.child),
                    // `create` failed after the program started: end
                    // it, as `kill` would, and reap it.
                    Err(_) => end_abandoned(&mut spawned.child, pid, scope),
                }
            })
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let (pid, scope, master) = started_rx
            .await
            .map_err(|_| {
                CoreError::Backend(
                    "starting the program: the session thread ended before reporting".into(),
                )
            })?
            .map_err(|e| CoreError::Backend(format!("starting the program: {e}")))?;
        let info = SessionInfo {
            id: id.clone(),
            name: spec.name.clone(),
            task: spec.task.clone(),
            alive: true,
            exit_code: None,
            pid: Some(pid.as_raw_nonzero().get() as u32),
        };
        let session = Arc::new(Session {
            info: Mutex::new(info.clone()),
            screen: Mutex::new(vt100::Parser::new(
                spec.size.rows,
                spec.size.cols,
                SCROLLBACK,
            )),
            tx: broadcast::channel(CHANNEL).0,
            master: Mutex::new(master),
            pid,
            scope,
        });
        let weak = Arc::downgrade(&session);
        self.inner
            .sessions
            .lock()
            .unwrap()
            .insert(id.clone(), session);
        if ready_tx.send(weak).is_err() {
            // The session's thread died before it could read: take the
            // session back out, so no session is left without a pump.
            self.inner.sessions.lock().unwrap().remove(&id);
            return Err(CoreError::Backend(
                "starting the program: the session thread ended before reporting".into(),
            ));
        }
        Ok(info)
    }

    async fn attach(&self, id: &SessionId) -> Result<Box<dyn OutputStream>> {
        let s = self.get(id)?;
        let (rx, first) = {
            let screen = s.screen.lock().unwrap();
            let mut first = vec![Chunk::repaint(s.repaint(&screen))];
            let info = s.info.lock().unwrap();
            if !info.alive {
                first.push(Chunk::exited(info.exit_code));
            }
            (s.tx.subscribe(), first)
        };
        let weak = Arc::downgrade(&s);
        let resync = Arc::new(move || {
            if let Some(s) = weak.upgrade() {
                let screen = s.screen.lock().unwrap();
                let _ = s.tx.send(Chunk::repaint(s.repaint(&screen)));
            }
        });
        Ok(Box::new(Viewer::new(rx, first, resync)))
    }

    async fn input(&self, id: &SessionId, bytes: &[u8]) -> Result<()> {
        let s = self.get(id)?;
        if !s.info.lock().unwrap().alive {
            // The kind stays `Refused`, as callers decide by it.
            // Only the exit code is named here; the last screen
            // lines belong to the caller, which redacts them.
            let code = s.info.lock().unwrap().exit_code;
            return Err(CoreError::Refused(format!(
                "the program has exited (exit code {})",
                code.map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".into())
            )));
        }
        let bytes = bytes.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut master = s.master.lock().unwrap();
            master.write_all(&bytes)?;
            master.flush()
        })
        .await
        .map_err(|e| CoreError::Backend(e.to_string()))?
        .map_err(|e| CoreError::Backend(format!("typing into the session: {e}")))
    }

    async fn resize(&self, id: &SessionId, size: TermSize) -> Result<()> {
        check_size(size)?;
        let s = self.get(id)?;
        let mut screen = s.screen.lock().unwrap();
        spawn::set_size(s.master.lock().unwrap().as_fd(), size)
            .map_err(|e| CoreError::Backend(format!("resizing: {e}")))?;
        screen.screen_mut().set_size(size.rows, size.cols);
        Ok(())
    }

    async fn snapshot(&self, id: &SessionId) -> Result<Snapshot> {
        let s = self.get(id)?;
        let screen = s.screen.lock().unwrap();
        Ok(Snapshot {
            size: Session::size(&screen),
            bytes: s.repaint(&screen),
        })
    }

    async fn kill(&self, id: &SessionId) -> Result<()> {
        let s = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| CoreError::NotFound(format!("session {}", id.0)))?;
        if !s.info.lock().unwrap().alive {
            return Ok(());
        }
        match &s.scope {
            Some(unit) => {
                // Signal the program's process group, so everything it
                // started dies with it; `systemctl kill` on the scope
                // is the backup. `--collect` removes the scope unit
                // once the program exits.
                let unit = unit.clone();
                if !scope::kill_scoped_program(s.pid, Signal::HUP) {
                    scope::kill_scope(&unit, "HUP");
                }
                std::thread::spawn(move || {
                    std::thread::sleep(KILL_GRACE);
                    if s.info.lock().unwrap().alive
                        && !scope::kill_scoped_program(s.pid, Signal::KILL)
                    {
                        scope::kill_scope(&unit, "KILL");
                    }
                });
            }
            None => {
                // The program leads its own session and process group.
                let _ = kill_process_group(s.pid, Signal::HUP);
                std::thread::spawn(move || {
                    std::thread::sleep(KILL_GRACE);
                    if s.info.lock().unwrap().alive {
                        let _ = kill_process_group(s.pid, Signal::KILL);
                    }
                });
            }
        }
        Ok(())
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        Ok(self
            .inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| s.info.lock().unwrap().clone())
            .collect())
    }
}

#[cfg(test)]
mod tests;
