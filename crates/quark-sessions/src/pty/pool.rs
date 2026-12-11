//! The PTY supervisor quarkd works through, kept on quarkd's own build.
//!
//! `quark-ptyd` outlives quarkd so workers survive a daemon restart, which
//! also means it outlives updates: a supervisor started weeks ago keeps the
//! environment, limits and code it started with, and every worker it starts
//! inherits them. [`PtyPool`] keeps that from happening. When the supervisor
//! on the socket runs another build than the one quarkd would start, its
//! socket is moved aside (`ptyd-old-<pid>.sock`) and a fresh supervisor of
//! the current build takes the socket. New sessions always start on the
//! fresh one. The old one keeps the sessions it has, which stay reachable
//! through the pool, and is stopped once none of them runs any more
//! ([`PtyPool::reap`]). Nothing that runs is killed by an update.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_core::session::{
    OutputStream, SessionBackend, SessionId, SessionInfo, SessionSpec, Snapshot, TermSize,
};
use quark_core::Result;

use super::{build_of, PtyClient, PROTOCOL};

/// The socket the current supervisor listens on, in the run directory.
pub const SOCKET: &str = "ptyd.sock";
/// The prefix of a moved-aside supervisor's socket.
const OLD_PREFIX: &str = "ptyd-old-";
/// How long an old supervisor stays with nothing running before it is
/// stopped, so a worker that just ended is seen ended first.
const IDLE_GRACE: Duration = Duration::from_secs(60);

/// A supervisor of another build, kept until its sessions end.
struct Old {
    client: PtyClient,
    pid: u32,
    /// Since when nothing in it has run.
    idle_since: Option<Instant>,
}

/// The current supervisor plus any older ones still holding sessions.
pub struct PtyPool {
    current: PtyClient,
    old: Mutex<Vec<Old>>,
    /// Which old supervisor holds a session, by its process id.
    owners: Mutex<BTreeMap<SessionId, u32>>,
    idle_grace: Duration,
}

impl PtyPool {
    /// The pool for `run_dir`: the supervisor of `program <args...>`'s build
    /// on [`SOCKET`], started when none is, with older ones moved aside.
    pub async fn start(run_dir: &Path, program: &Path, args: &[&str]) -> Result<Self> {
        Self::start_with_grace(run_dir, program, args, IDLE_GRACE).await
    }

    /// [`PtyPool::start`] with how long an old supervisor may sit idle.
    pub async fn start_with_grace(
        run_dir: &Path,
        program: &Path,
        args: &[&str],
        idle_grace: Duration,
    ) -> Result<Self> {
        let socket = run_dir.join(SOCKET);
        let want = build_of(program);
        let mut old = Vec::new();
        let existing = PtyClient::new(&socket);
        if let Ok(hello) = existing.hello().await {
            let same = hello.protocol == PROTOCOL && want.is_some() && hello.build == want;
            if !same {
                match existing.pid().await {
                    Ok(pid) => {
                        let aside = run_dir.join(format!("{OLD_PREFIX}{pid}.sock"));
                        std::fs::rename(&socket, &aside).map_err(|e| {
                            quark_core::CoreError::Backend(format!(
                                "moving the old PTY supervisor's socket aside: {e}"
                            ))
                        })?;
                        tracing::info!(
                            pid,
                            version = hello.version.as_deref().unwrap_or("unknown"),
                            "the PTY supervisor is from another build: starting a fresh one; \
                             the old one keeps its sessions until they end"
                        );
                        old.push(Old {
                            client: PtyClient::new(aside),
                            pid,
                            idle_since: None,
                        });
                    }
                    Err(e) => tracing::warn!(
                        error = %e,
                        "the PTY supervisor is from another build, but its process is unknown; \
                         keeping it"
                    ),
                }
            }
        }
        // Supervisors moved aside by an earlier quarkd.
        for path in old_sockets(run_dir) {
            if old.iter().any(|o| o.client.socket() == path) {
                continue;
            }
            let client = PtyClient::new(&path);
            match client.pid().await {
                Ok(pid) => old.push(Old {
                    client,
                    pid,
                    idle_since: None,
                }),
                // Nothing listens: it is gone.
                Err(_) => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        let current = PtyClient::start_with(&socket, program, args).await?;
        let pool = Self {
            current,
            old: Mutex::new(old),
            owners: Mutex::new(BTreeMap::new()),
            idle_grace,
        };
        pool.reap().await;
        Ok(pool)
    }

    /// The current supervisor.
    pub fn current(&self) -> &PtyClient {
        &self.current
    }

    /// The process ids of the older supervisors still kept.
    pub fn old_pids(&self) -> Vec<u32> {
        self.old.lock().unwrap().iter().map(|o| o.pid).collect()
    }

    /// Stops each older supervisor that has run nothing for the grace
    /// period, ending its finished sessions first. Call it now and then.
    pub async fn reap(&self) {
        let olds: Vec<(PtyClient, u32)> = self
            .old
            .lock()
            .unwrap()
            .iter()
            .map(|o| (o.client.clone(), o.pid))
            .collect();
        for (client, pid) in olds {
            let sessions = match client.list().await {
                Ok(s) => s,
                Err(_) => {
                    // It went away by itself.
                    self.forget(pid, client.socket());
                    continue;
                }
            };
            let running = sessions.iter().any(|s| s.alive);
            let due = {
                let mut old = self.old.lock().unwrap();
                let Some(o) = old.iter_mut().find(|o| o.pid == pid) else {
                    continue;
                };
                if running {
                    o.idle_since = None;
                    false
                } else {
                    let since = *o.idle_since.get_or_insert_with(Instant::now);
                    sessions.is_empty() || since.elapsed() >= self.idle_grace
                }
            };
            if !due {
                continue;
            }
            for s in &sessions {
                let _ = client.kill(&s.id).await;
            }
            if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            }
            tracing::info!(pid, "stopped the old PTY supervisor: nothing runs in it");
            self.forget(pid, client.socket());
        }
    }

    fn forget(&self, pid: u32, socket: &Path) {
        let _ = std::fs::remove_file(socket);
        self.old.lock().unwrap().retain(|o| o.pid != pid);
        self.owners.lock().unwrap().retain(|_, p| *p != pid);
    }

    /// The supervisor holding session `id`.
    async fn owner(&self, id: &SessionId) -> PtyClient {
        if let Some(c) = self.cached_owner(id) {
            return c;
        }
        // Not seen yet: look through the old ones.
        let olds: Vec<(PtyClient, u32)> = self
            .old
            .lock()
            .unwrap()
            .iter()
            .map(|o| (o.client.clone(), o.pid))
            .collect();
        for (client, pid) in olds {
            if let Ok(list) = client.list().await {
                if list.iter().any(|s| &s.id == id) {
                    self.owners.lock().unwrap().insert(id.clone(), pid);
                    return client;
                }
            }
        }
        self.current.clone()
    }

    fn cached_owner(&self, id: &SessionId) -> Option<PtyClient> {
        let pid = *self.owners.lock().unwrap().get(id)?;
        self.old
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.pid == pid)
            .map(|o| o.client.clone())
    }
}

/// The moved-aside supervisor sockets in `run_dir`.
fn old_sockets(run_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(run_dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(OLD_PREFIX) && n.ends_with(".sock"))
        })
        .collect()
}

#[async_trait]
impl SessionBackend for PtyPool {
    fn name(&self) -> &'static str {
        "pty"
    }

    async fn create(&self, spec: &SessionSpec) -> Result<SessionInfo> {
        self.current.create(spec).await
    }

    async fn attach(&self, id: &SessionId) -> Result<Box<dyn OutputStream>> {
        self.owner(id).await.attach(id).await
    }

    async fn input(&self, id: &SessionId, bytes: &[u8]) -> Result<()> {
        self.owner(id).await.input(id, bytes).await
    }

    async fn resize(&self, id: &SessionId, size: TermSize) -> Result<()> {
        self.owner(id).await.resize(id, size).await
    }

    async fn snapshot(&self, id: &SessionId) -> Result<Snapshot> {
        self.owner(id).await.snapshot(id).await
    }

    async fn kill(&self, id: &SessionId) -> Result<()> {
        self.owner(id).await.kill(id).await
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        let mut all = self.current.list().await?;
        let olds: Vec<(PtyClient, u32)> = self
            .old
            .lock()
            .unwrap()
            .iter()
            .map(|o| (o.client.clone(), o.pid))
            .collect();
        for (client, pid) in olds {
            // An old supervisor that went away took its sessions with it.
            let Ok(list) = client.list().await else {
                continue;
            };
            let mut owners = self.owners.lock().unwrap();
            for s in &list {
                owners.insert(s.id.clone(), pid);
            }
            drop(owners);
            all.extend(list);
        }
        Ok(all)
    }
}
