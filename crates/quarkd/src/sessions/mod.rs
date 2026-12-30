//! Terminal sessions: coordinator and worker panes streamed from tmux.
//!
//! quarkd runs one private tmux server for Quark, on
//! `<quark home>/run/tmux/quark`. The command center and every Project
//! coordinator run on it: engine calls get [`Sessions::tmux_env`] as `TMUX`,
//! and firstmate creates every window in the server it finds there, so
//! coordinators and the workers they spawn all land on this server.
//! Firstmate records no socket per task, which is why the server is shared
//! rather than one per Project.
//!
//! For every session on the server the daemon attaches one tmux control-mode
//! client ([`control`]), which delivers every pane's output as raw bytes.
//! Panes are mapped to terminals by their `session:window` target:
//!
//! - [`Sessions::set_coordinator`] names a Project's coordinator window; its
//!   terminal id is the Project id;
//! - [`Sessions::sync`] names a Project's task windows, from the engine
//!   endpoints in each snapshot; a task's terminal id is the task id.
//!
//! Output from mapped panes becomes `worker.output` events. The first event
//! for a pane is a snapshot of its screen, taken in stream order, and a new
//! snapshot follows whenever output had to be dropped (tmux paused a pane
//! the daemon fell behind on) or old output was pruned. After a daemon
//! restart the server is still running, so terminals reattach where they
//! were and start again from a snapshot.
//!
//! Workers of the native engine run in `quark-ptyd` sessions instead. Their
//! endpoint is `pty:<session id>`, and [`Sessions::with_pty`] serves those
//! terminals from the PTY supervisor ([`pty`]) with the same ids, events,
//! input and resize. Every call below looks at PTY terminals first.

pub mod pty;

pub use quark_sessions::tmux::{control, server};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::Engine as _;
use quark_core::session::{SessionBackend, TermSize};
use quark_systems::{Event, Terminal, TerminalChunkKind, TerminalOutput, TerminalRole};
use tokio::sync::{oneshot, Notify};

use crate::store::{self, Store};
pub use control::ControlError;
use control::{ControlClient, Handler, Reply, Waiter};
use quark_sessions::tmux::snapshot::{
    parse_cursor, render_snapshot, send_keys, Cursor, CURSOR_FORMAT,
};
pub use server::{PaneInfo, Server, ServerError, WindowSpec};

/// Output kept per terminal in the event log.
pub const RETAIN_BYTES: u64 = 2 * 1024 * 1024;
/// Largest `worker.output` chunk the writer builds by merging.
const MAX_CHUNK: usize = 256 * 1024;
/// tmux pauses a pane this many seconds behind and the daemon resyncs it.
const PAUSE_AFTER_SECS: u32 = 5;
/// Bytes typed per `send-keys` command.
const INPUT_CHUNK: usize = 512;
/// Layout notifications arrive in bursts; rescan once per burst.
const RESCAN_DEBOUNCE: Duration = Duration::from_millis(30);
/// Socket name of the shared server under `<run dir>/tmux/`.
const SOCKET_NAME: &str = "quark";

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("terminal sessions are unavailable: {0}")]
    Unavailable(String),
    #[error("terminal not found")]
    NotFound,
    #[error("input sequence {got} is not after {last}")]
    StaleInput { got: u64, last: u64 },
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error(transparent)]
    Control(#[from] ControlError),
    #[error(transparent)]
    Store(#[from] store::StoreError),
}

/// A task and its engine endpoint: a tmux `session:window` target, or a
/// PTY session as [`pty::target`] writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskTarget {
    pub task_id: String,
    pub target: String,
}

/// The daemon's terminal sessions. Cheap to clone.
#[derive(Clone)]
pub struct Sessions {
    shared: Option<Arc<Shared>>,
    /// Worker terminals on the PTY supervisor, when the native engine runs.
    pty: Option<Arc<pty::PtyHub>>,
    reason: Arc<str>,
}

struct Shared {
    hub: Arc<Hub>,
    runtime: tokio::runtime::Handle,
}

impl Sessions {
    /// Sessions backed by the `tmux` binary, with the server socket under
    /// `run_dir`. Output is written to `store` by a dedicated thread. Must be
    /// called from within a Tokio runtime.
    pub fn new(
        tmux: impl Into<PathBuf>,
        run_dir: impl Into<PathBuf>,
        store: Arc<Store>,
    ) -> Result<Self, SessionError> {
        let server = Server::new(tmux, run_dir.into().join("tmux").join(SOCKET_NAME))?;
        let (sink, rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            hub: Hub::start(server, sink),
            runtime: tokio::runtime::Handle::current(),
        });
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("terminal-output".into())
            .spawn(move || {
                write_output(
                    rx,
                    store.clone(),
                    |terminal_id| {
                        if let Some(shared) = weak.upgrade() {
                            resnapshot(&shared, terminal_id);
                        }
                    },
                    |terminal_id, keep| store.prune_terminal_output(terminal_id, keep),
                    |terminal_id| store.first_terminal_output_is_snapshot(terminal_id),
                    Duration::from_secs(10),
                )
            })
            .expect("spawn terminal output writer");
        Ok(Self {
            shared: Some(shared),
            pty: None,
            reason: Arc::from(""),
        })
    }

    /// Sessions that report `reason` for every tmux call, e.g. without tmux.
    pub fn disabled(reason: impl Into<String>) -> Self {
        Self {
            shared: None,
            pty: None,
            reason: Arc::from(reason.into()),
        }
    }

    /// Also serves terminals of tasks whose endpoint is a session of
    /// `backend`, the PTY supervisor. Their output is written to `store` by
    /// a writer thread of their own. Must be called from within a Tokio
    /// runtime, before the sessions are cloned.
    pub fn with_pty(mut self, backend: Arc<dyn SessionBackend>, store: Arc<Store>) -> Self {
        let (sink, rx) = std::sync::mpsc::channel();
        let hub = pty::PtyHub::new(backend, sink);
        let weak = Arc::downgrade(&hub);
        std::thread::Builder::new()
            .name("pty-terminal-output".into())
            .spawn(move || {
                write_output(
                    rx,
                    store.clone(),
                    |terminal_id| {
                        if let Some(hub) = weak.upgrade() {
                            hub.resnapshot(terminal_id);
                        }
                    },
                    |terminal_id, keep| store.prune_terminal_output(terminal_id, keep),
                    |terminal_id| store.first_terminal_output_is_snapshot(terminal_id),
                    Duration::from_secs(10),
                )
            })
            .expect("spawn PTY terminal output writer");
        self.pty = Some(hub);
        self
    }

    /// The tmux hub, for a terminal no PTY session serves. With tmux off
    /// and PTY terminals on, such a terminal does not exist.
    fn pane_hub(&self) -> Result<&Arc<Hub>, SessionError> {
        match (&self.shared, &self.pty) {
            (None, Some(_)) => Err(SessionError::NotFound),
            _ => self.hub(),
        }
    }

    /// The PTY hub, when it serves `terminal_id`.
    fn pty_for(&self, terminal_id: &str) -> Option<&Arc<pty::PtyHub>> {
        self.pty.as_ref().filter(|p| p.owns(terminal_id))
    }

    /// Process ids of the running PTY sessions, by endpoint
    /// (`pty:<session id>`, as the engine names a task's terminal). Empty
    /// without the PTY supervisor.
    pub async fn pty_pids(&self) -> HashMap<String, Vec<u32>> {
        match &self.pty {
            Some(hub) => hub.pids().await,
            None => HashMap::new(),
        }
    }

    /// The tmux binary to use: `tmux` from `PATH` unless given, checked by
    /// running `tmux -V`. Disabled sessions when it does not run.
    pub fn detect(tmux: Option<&Path>, run_dir: PathBuf, store: Arc<Store>) -> Self {
        let bin = tmux.map(Path::to_path_buf).unwrap_or_else(|| "tmux".into());
        let version = match std::process::Command::new(&bin).arg("-V").output() {
            Ok(out) if out.status.success() => {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            }
            _ => {
                let reason = format!("{} is not installed or does not run", bin.display());
                tracing::warn!(%reason, "terminal sessions disabled");
                return Self::disabled(reason);
            }
        };
        match Self::new(bin, run_dir, store) {
            Ok(s) => {
                tracing::info!(%version, "terminal sessions enabled");
                s
            }
            Err(e) => {
                tracing::warn!(error = %e, "terminal sessions disabled");
                Self::disabled(e.to_string())
            }
        }
    }

    fn hub(&self) -> Result<&Arc<Hub>, SessionError> {
        self.shared
            .as_ref()
            .map(|s| &s.hub)
            .ok_or_else(|| SessionError::Unavailable(self.reason.to_string()))
    }

    /// The shared tmux server.
    pub fn server(&self) -> Result<&Server, SessionError> {
        Ok(&self.hub()?.server)
    }

    /// The `TMUX` value that points engine calls (and every program they
    /// start) at the shared server. Firstmate only reads the socket path.
    pub fn tmux_env(&self) -> Result<String, SessionError> {
        Ok(format!("{},0,0", self.server()?.socket().display()))
    }

    /// Starts the shared server, with its `quark` session, if it is not
    /// running. Call before the first engine call that opens a window.
    pub async fn ensure_server(&self) -> Result<(), SessionError> {
        let hub = self.hub()?;
        hub.server.ensure_session().await?;
        hub.rescan().await;
        Ok(())
    }

    /// Starts a program in a new window of the `quark` session, starting the
    /// server first if needed. Returns the window's `session:window` target.
    pub async fn start_window(&self, spec: &WindowSpec) -> Result<String, SessionError> {
        let hub = self.hub()?;
        let target = hub.server.start_window(spec).await?;
        hub.rescan().await;
        Ok(target)
    }

    /// Names (or, with `None`, forgets) the window a Project's coordinator
    /// runs in, as the `session:window` target the engine reported.
    pub async fn set_coordinator(
        &self,
        project_id: &str,
        target: Option<String>,
    ) -> Result<(), SessionError> {
        let hub = self.hub()?;
        {
            let mut targets = hub.targets.lock().unwrap();
            targets.retain(|_, r| {
                !(r.project_id == project_id && r.role == TerminalRole::Coordinator)
            });
            if let Some(target) = target {
                targets.insert(
                    target,
                    Owner {
                        project_id: project_id.to_string(),
                        role: TerminalRole::Coordinator,
                        id: project_id.to_string(),
                        title: None,
                    },
                );
            }
        }
        hub.rescan().await;
        Ok(())
    }

    /// Replaces the task endpoints of one Project and reconciles the panes
    /// and PTY sessions. Called after every projection refresh.
    pub async fn sync(&self, project_id: &str, tasks: Vec<TaskTarget>) -> Result<(), SessionError> {
        let (ptys, tasks): (Vec<_>, Vec<_>) = tasks
            .into_iter()
            .partition(|t| pty::parse(&t.target).is_some());
        if let Some(hub) = &self.pty {
            let ptys = ptys
                .into_iter()
                .filter_map(|t| Some((t.task_id, pty::parse(&t.target)?)))
                .collect();
            hub.sync(project_id, ptys);
            if tasks.is_empty() && self.shared.is_none() {
                return Ok(());
            }
        }
        let hub = self.hub()?;
        {
            let mut targets = hub.targets.lock().unwrap();
            targets.retain(|_, r| !(r.project_id == project_id && r.role == TerminalRole::Worker));
            for t in tasks {
                // A target another Project already claims stays with it.
                targets.entry(t.target).or_insert(Owner {
                    project_id: project_id.to_string(),
                    role: TerminalRole::Worker,
                    id: t.task_id,
                    title: None,
                });
            }
        }
        hub.rescan().await;
        Ok(())
    }

    /// Live terminals of one Project, coordinator first.
    pub fn list(&self, project_id: &str) -> Vec<Terminal> {
        let mut out: Vec<Terminal> = self
            .pty
            .as_ref()
            .map(|p| p.list(project_id))
            .unwrap_or_default();
        if let Ok(hub) = self.hub() {
            out.extend(
                hub.panes
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|p| {
                        p.terminal.project_id == project_id
                            && p.terminal.role != TerminalRole::Shell
                    })
                    .map(|p| p.terminal.clone()),
            );
        }
        out.sort_by(|a, b| (a.role as u8, &a.id).cmp(&(b.role as u8, &b.id)));
        out
    }

    pub fn get(&self, terminal_id: &str) -> Result<Terminal, SessionError> {
        if let Some(pty) = self.pty_for(terminal_id) {
            return pty.get(terminal_id);
        }
        let hub = self.pane_hub()?;
        let pane = hub.find(terminal_id)?;
        let panes = hub.panes.lock().unwrap();
        Ok(panes
            .get(&pane)
            .ok_or(SessionError::NotFound)?
            .terminal
            .clone())
    }

    /// Types raw bytes into a terminal. With `seq`, input whose sequence
    /// number is not above the last one applied is refused, so a retried
    /// request is never typed twice.
    pub async fn input(
        &self,
        terminal_id: &str,
        bytes: &[u8],
        seq: Option<u64>,
    ) -> Result<(), SessionError> {
        if let Some(pty) = self.pty_for(terminal_id) {
            return pty.input(terminal_id, bytes, seq).await;
        }
        let hub = self.pane_hub()?;
        let pane = hub.find(terminal_id)?;
        let client = hub.client_for(&pane)?;
        // Hold the input lock while typing so concurrent requests are applied
        // in sequence order or refused.
        let _guard = hub.input_lock.lock().await;
        check_seq(&hub.input_seq, terminal_id, seq)?;
        for chunk in bytes.chunks(INPUT_CHUNK) {
            client.run(&send_keys(&pane, chunk)).await?;
        }
        Ok(())
    }

    /// Resizes a terminal's window. The program gets SIGWINCH and redraws;
    /// the last caller's size wins.
    pub async fn resize(
        &self,
        terminal_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<Terminal, SessionError> {
        if !(2..=1000).contains(&cols) || !(2..=1000).contains(&rows) {
            return Err(SessionError::Invalid(format!(
                "size {cols}x{rows} is out of range"
            )));
        }
        if let Some(pty) = self.pty_for(terminal_id) {
            return pty.resize(terminal_id, TermSize { cols, rows }).await;
        }
        let hub = self.pane_hub()?;
        let pane = hub.find(terminal_id)?;
        let client = hub.client_for(&pane)?;
        let window = {
            let panes = hub.panes.lock().unwrap();
            panes
                .get(&pane)
                .ok_or(SessionError::NotFound)?
                .window_id
                .clone()
        };
        // resize-window also switches this one window to manual sizing; the
        // global `window-size manual` option crashes tmux 3.4.
        client
            .run(&format!("resize-window -t {window} -x {cols} -y {rows}"))
            .await?;
        // On tmux 3.2 a resize through a control client defers the pane's
        // tty size until the client's size is set to match, so the program
        // keeps its old COLUMNS/LINES. Giving the client the new size
        // makes tmux apply it and signal the program at once.
        client
            .run(&format!("refresh-client -C {cols}x{rows}"))
            .await?;
        let mut panes = hub.panes.lock().unwrap();
        let p = panes.get_mut(&pane).ok_or(SessionError::NotFound)?;
        p.terminal.cols = cols;
        p.terminal.rows = rows;
        Ok(p.terminal.clone())
    }

    /// Appends a fresh snapshot of the terminal's screen to the event stream
    /// and returns that event. A client opening a terminal applies it, then
    /// the terminal's `worker.output` events with a greater `seq`.
    pub async fn snapshot(&self, terminal_id: &str) -> Result<Event, SessionError> {
        if let Some(pty) = self.pty_for(terminal_id) {
            return pty.snapshot(terminal_id).await;
        }
        let hub = self.pane_hub()?;
        let pane = hub.find(terminal_id)?;
        let client = hub.client_for(&pane)?;
        let (tx, rx) = oneshot::channel();
        request_snapshot(&client, &pane, Some(tx)).await?;
        rx.await
            .map_err(|_| SessionError::Unavailable("the terminal closed".into()))
    }

    /// The terminal's visible screen as plain text, one line per row, read
    /// with tmux's `capture-pane`. Unlike [`Self::snapshot`] it adds nothing
    /// to the event stream, so it can be read often. A PTY terminal has no
    /// such reading and is `NotFound`.
    pub async fn screen_text(&self, terminal_id: &str) -> Result<String, SessionError> {
        if self.pty_for(terminal_id).is_some() {
            return Err(SessionError::NotFound);
        }
        let pane = self.pane_hub()?.find(terminal_id)?;
        Ok(self
            .server()?
            .run(&["capture-pane", "-p", "-t", pane.as_str()])
            .await?)
    }

    /// Detaches every control client and PTY stream. The tmux server, the
    /// PTY supervisor and their programs keep running, so a later daemon
    /// reattaches to them.
    pub fn detach_all(&self) {
        if let Ok(hub) = self.hub() {
            hub.detach();
        }
        if let Some(pty) = &self.pty {
            pty.detach();
        }
    }
}

/// Refuses input whose sequence number is not above the last one applied
/// to the terminal, and records it otherwise.
fn check_seq(
    last: &Mutex<HashMap<String, u64>>,
    terminal_id: &str,
    seq: Option<u64>,
) -> Result<(), SessionError> {
    let Some(seq) = seq else {
        return Ok(());
    };
    let mut last = last.lock().unwrap();
    let entry = last.entry(terminal_id.to_string()).or_insert(0);
    if seq <= *entry {
        return Err(SessionError::StaleInput {
            got: seq,
            last: *entry,
        });
    }
    *entry = seq;
    Ok(())
}

/// Who a window target belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Owner {
    project_id: String,
    role: TerminalRole,
    /// Terminal id: the task id, the Project id for a coordinator, or `shell-*`.
    id: String,
    /// Optional explicit title (used for workspace shell tabs).
    title: Option<String>,
}

/// The shared server, its control clients and the pane map.
struct Hub {
    server: Server,
    sink: std::sync::mpsc::Sender<Chunk>,
    /// Window target (`session:window`) to owner.
    targets: Mutex<HashMap<String, Owner>>,
    /// Mapped panes by tmux pane id. Shared with the control readers.
    panes: Arc<Mutex<HashMap<String, PaneRoute>>>,
    /// Control clients by tmux session id.
    clients: Mutex<HashMap<String, ControlClient<Tag>>>,
    input_seq: Mutex<HashMap<String, u64>>,
    input_lock: tokio::sync::Mutex<()>,
    rescan_lock: tokio::sync::Mutex<()>,
    layout_changed: Arc<Notify>,
}

#[derive(Debug, Clone)]
struct PaneRoute {
    session_id: String,
    window_id: String,
    terminal: Terminal,
    /// Output is forwarded only once the pane's first snapshot is out.
    live: bool,
    cursor: Option<Cursor>,
}

impl Hub {
    fn start(server: Server, sink: std::sync::mpsc::Sender<Chunk>) -> Arc<Self> {
        let hub = Arc::new(Hub {
            server,
            sink,
            targets: Mutex::new(HashMap::new()),
            panes: Arc::new(Mutex::new(HashMap::new())),
            clients: Mutex::new(HashMap::new()),
            input_seq: Mutex::new(HashMap::new()),
            input_lock: tokio::sync::Mutex::new(()),
            rescan_lock: tokio::sync::Mutex::new(()),
            layout_changed: Arc::new(Notify::new()),
        });
        let weak = Arc::downgrade(&hub);
        let notify = hub.layout_changed.clone();
        tokio::spawn(async move {
            loop {
                notify.notified().await;
                tokio::time::sleep(RESCAN_DEBOUNCE).await;
                let Some(hub) = weak.upgrade() else { return };
                hub.rescan().await;
            }
        });
        hub
    }

    fn find(&self, terminal_id: &str) -> Result<String, SessionError> {
        self.panes
            .lock()
            .unwrap()
            .iter()
            .find(|(_, p)| p.terminal.id == terminal_id)
            .map(|(pane, _)| pane.clone())
            .ok_or(SessionError::NotFound)
    }

    fn client_for(&self, pane: &str) -> Result<ControlClient<Tag>, SessionError> {
        let session = {
            let panes = self.panes.lock().unwrap();
            panes
                .get(pane)
                .ok_or(SessionError::NotFound)?
                .session_id
                .clone()
        };
        self.clients
            .lock()
            .unwrap()
            .get(&session)
            .filter(|c| !c.is_closed())
            .cloned()
            .ok_or(SessionError::Control(ControlError::Closed))
    }

    /// Reconciles control clients and the pane map with the server.
    async fn rescan(self: &Arc<Self>) {
        let _guard = self.rescan_lock.lock().await;
        let panes = match self.server.list_panes().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "listing tmux panes failed");
                return;
            }
        };

        // One control client per session; drop clients of sessions that are gone.
        let mut sessions: Vec<&str> = panes.iter().map(|p| p.session_id.as_str()).collect();
        sessions.sort();
        sessions.dedup();
        let mut fresh = Vec::new();
        {
            let mut clients = self.clients.lock().unwrap();
            clients.retain(|id, c| {
                let keep = sessions.contains(&id.as_str()) && !c.is_closed();
                if !keep {
                    c.detach();
                }
                keep
            });
            for session in &sessions {
                if clients.contains_key(*session) {
                    continue;
                }
                let handler = PaneHandler {
                    session_id: session.to_string(),
                    panes: self.panes.clone(),
                    sink: self.sink.clone(),
                    layout_changed: self.layout_changed.clone(),
                    hub: Arc::downgrade(self),
                };
                match ControlClient::attach(
                    self.server.tmux(),
                    self.server.socket(),
                    session,
                    PAUSE_AFTER_SECS,
                    handler,
                ) {
                    Ok(c) => {
                        tracing::info!(session, "attached tmux control client");
                        clients.insert(session.to_string(), c);
                        fresh.push(session.to_string());
                    }
                    Err(e) => {
                        tracing::warn!(session, error = %e, "tmux control attach failed")
                    }
                }
            }
        }

        // The first pane of each window is the terminal.
        let mut first: HashMap<&str, &PaneInfo> = HashMap::new();
        for p in &panes {
            first
                .entry(p.window_id.as_str())
                .and_modify(|cur| {
                    if p.pane_index < cur.pane_index {
                        *cur = p;
                    }
                })
                .or_insert(p);
        }
        let targets = self.targets.lock().unwrap().clone();
        let mut wanted: HashMap<String, PaneRoute> = HashMap::new();
        for p in first.values() {
            let Some(owner) = targets.get(&p.target) else {
                continue;
            };
            let title = owner
                .title
                .as_deref()
                .unwrap_or_else(|| p.target.split_once(':').map_or(p.target.as_str(), |t| t.1));
            wanted.insert(
                p.pane_id.clone(),
                PaneRoute {
                    session_id: p.session_id.clone(),
                    window_id: p.window_id.clone(),
                    terminal: Terminal {
                        id: owner.id.clone(),
                        project_id: owner.project_id.clone(),
                        role: owner.role,
                        task_id: (owner.role == TerminalRole::Worker).then(|| owner.id.clone()),
                        title: title.to_string(),
                        cols: p.cols,
                        rows: p.rows,
                    },
                    live: false,
                    cursor: None,
                },
            );
        }

        let mut new_panes = Vec::new();
        {
            let mut current = self.panes.lock().unwrap();
            current.retain(|pane, route| match wanted.get(pane) {
                Some(w) => w.terminal.id == route.terminal.id && w.session_id == route.session_id,
                None => false,
            });
            for (pane, route) in wanted {
                match current.get_mut(&pane) {
                    Some(cur) => {
                        cur.terminal.cols = route.terminal.cols;
                        cur.terminal.rows = route.terminal.rows;
                        cur.terminal.title = route.terminal.title;
                        cur.window_id = route.window_id;
                        // A freshly attached client has not sent this pane yet.
                        if fresh.contains(&cur.session_id) {
                            cur.live = false;
                            new_panes.push((pane, cur.session_id.clone()));
                        }
                    }
                    None => {
                        new_panes.push((pane.clone(), route.session_id.clone()));
                        current.insert(pane, route);
                    }
                }
            }
        }

        for (pane, session) in new_panes {
            let client = self.clients.lock().unwrap().get(&session).cloned();
            if let Some(client) = client {
                if let Err(e) = request_snapshot(&client, &pane, None).await {
                    tracing::warn!(pane, error = %e, "snapshot request failed");
                }
            }
        }
    }

    fn detach(&self) {
        for (_, c) in self.clients.lock().unwrap().drain() {
            c.detach();
        }
        self.panes.lock().unwrap().clear();
    }
}

/// Context for replies the control reader handles in stream order.
enum Tag {
    Cursor(String),
    Screen(String, Option<oneshot::Sender<Event>>),
}

/// Asks for the pane's cursor state and screen. Their replies arrive in
/// stream order: output before them is part of the capture, output after
/// them follows the snapshot.
async fn request_snapshot(
    client: &ControlClient<Tag>,
    pane: &str,
    done: Option<oneshot::Sender<Event>>,
) -> Result<(), ControlError> {
    client
        .send(
            &format!("display-message -p -t {pane} '{CURSOR_FORMAT}'"),
            Waiter::Reader(Tag::Cursor(pane.to_string())),
        )
        .await?;
    client
        .send(
            &format!("capture-pane -p -e -t {pane}"),
            Waiter::Reader(Tag::Screen(pane.to_string(), done)),
        )
        .await
}

struct PaneHandler {
    session_id: String,
    panes: Arc<Mutex<HashMap<String, PaneRoute>>>,
    sink: std::sync::mpsc::Sender<Chunk>,
    layout_changed: Arc<Notify>,
    hub: Weak<Hub>,
}

impl PaneHandler {
    fn emit(
        &self,
        route: &PaneRoute,
        kind: TerminalChunkKind,
        data: &[u8],
        done: Option<oneshot::Sender<Event>>,
    ) {
        let (cols, rows) = match kind {
            TerminalChunkKind::Snapshot => (Some(route.terminal.cols), Some(route.terminal.rows)),
            TerminalChunkKind::Output => (None, None),
        };
        let _ = self.sink.send(Chunk {
            project_id: route.terminal.project_id.clone(),
            terminal_id: route.terminal.id.clone(),
            role: route.terminal.role,
            task_id: route.terminal.task_id.clone(),
            kind,
            data: data.to_vec(),
            cols,
            rows,
            done,
        });
    }
}

impl Handler for PaneHandler {
    type Tag = Tag;

    fn output(&mut self, pane: &str, data: Vec<u8>) {
        let panes = self.panes.lock().unwrap();
        if let Some(route) = panes.get(pane) {
            if route.live && route.session_id == self.session_id {
                let route = route.clone();
                drop(panes);
                self.emit(&route, TerminalChunkKind::Output, &data, None);
            }
        }
    }

    fn pause(&mut self, client: &ControlClient<Tag>, pane: &str) {
        // The client fell behind and tmux dropped this pane's queued output.
        // Let the pane continue, then resync from a snapshot. In this order
        // nothing is lost: output before the capture is in it, and output
        // after it follows in stream order. Continuing after the capture
        // would let tmux drop whatever the pane wrote in between.
        if let Some(route) = self.panes.lock().unwrap().get_mut(pane) {
            route.live = false;
        }
        tracing::debug!(pane, "tmux paused pane; resyncing");
        let client = client.clone();
        let pane = pane.to_string();
        tokio::spawn(async move {
            let resumed = client
                .send(
                    &format!("refresh-client -A '{pane}:continue'"),
                    Waiter::Discard,
                )
                .await;
            if resumed.is_ok() {
                let _ = request_snapshot(&client, &pane, None).await;
            }
        });
    }

    fn reply(&mut self, tag: Tag, reply: Reply) {
        match tag {
            Tag::Cursor(pane) => {
                let cursor = reply
                    .ok
                    .then(|| reply.lines.first().and_then(|l| parse_cursor(l)))
                    .flatten();
                if let Some(route) = self.panes.lock().unwrap().get_mut(&pane) {
                    route.cursor = cursor;
                    if let Some(c) = cursor {
                        route.terminal.cols = c.cols;
                        route.terminal.rows = c.rows;
                    }
                }
            }
            Tag::Screen(pane, done) => {
                let route = {
                    let mut panes = self.panes.lock().unwrap();
                    let Some(route) = panes.get_mut(&pane) else {
                        return;
                    };
                    if !reply.ok {
                        tracing::warn!(pane, error = %reply.error_text(), "capture-pane failed");
                        return;
                    }
                    route.live = true;
                    route.clone()
                };
                let data = render_snapshot(&reply.lines, route.cursor);
                self.emit(&route, TerminalChunkKind::Snapshot, &data, done);
            }
        }
    }

    fn layout(&mut self) {
        self.layout_changed.notify_one();
    }

    fn closed(&mut self) {
        tracing::info!(session = %self.session_id, "tmux control client closed");
        if let Some(hub) = self.hub.upgrade() {
            hub.clients.lock().unwrap().remove(&self.session_id);
            hub.panes
                .lock()
                .unwrap()
                .retain(|_, r| r.session_id != self.session_id);
            hub.layout_changed.notify_one();
        }
    }
}

/// Terminal bytes on their way to the event log.
struct Chunk {
    project_id: String,
    terminal_id: String,
    role: TerminalRole,
    task_id: Option<String>,
    kind: TerminalChunkKind,
    data: Vec<u8>,
    cols: Option<u16>,
    rows: Option<u16>,
    done: Option<oneshot::Sender<Event>>,
}

/// State of a terminal whose prune may not have left a snapshot first.
/// `pending` says the kept history does not begin with a snapshot yet;
/// `next_recheck` is when a quiet re-check is due and `blocked_until`
/// when a prune may be tried again after one failed; `quiet_checks`
/// counts re-checks made while the terminal stayed quiet, so a
/// terminal that has ended, or a prune that keeps failing, is not
/// re-checked for ever.
#[derive(Debug, Default)]
struct PendingState {
    pending: bool,
    /// When a quiet re-check is due, or `None` when no timer runs.
    next_recheck: Option<std::time::Instant>,
    /// Earliest a prune may be tried again after one failed.
    blocked_until: Option<std::time::Instant>,
    quiet_checks: usize,
}

impl PendingState {
    fn prune_due(&self) -> bool {
        self.blocked_until
            .is_none_or(|at| std::time::Instant::now() >= at)
    }
    fn recheck_due(&self) -> bool {
        self.next_recheck
            .is_some_and(|at| std::time::Instant::now() >= at)
            && self.prune_due()
    }
    fn wait(&self, prune_retry_wait: Duration) -> Duration {
        prune_retry_wait * (1 << self.quiet_checks.min(4))
    }
    fn schedule_recheck(&mut self, prune_retry_wait: Duration) {
        self.next_recheck = Some(std::time::Instant::now() + self.wait(prune_retry_wait));
    }
    fn block(&mut self, prune_retry_wait: Duration) {
        self.blocked_until = Some(std::time::Instant::now() + self.wait(prune_retry_wait));
    }
    /// A prune or first-event check failed: stay pending and schedule
    /// a re-check, bounded in QuietRecheck mode, without asking for a
    /// snapshot. Without this a quiet terminal whose output ended on
    /// the failure would never be looked at again.
    fn handle_error(&mut self, mode: PruneMode, prune_retry_wait: Duration) {
        self.pending = true;
        if mode == PruneMode::QuietRecheck {
            self.quiet_checks += 1;
            if self.quiet_checks >= MAX_QUIET_RECHECKS {
                self.next_recheck = None;
                self.blocked_until = None;
                return;
            }
        }
        self.schedule_recheck(prune_retry_wait);
        self.block(prune_retry_wait);
    }
}

/// Why a prune is running: at the output threshold, when a snapshot
/// landed, or as a quiet re-check of a pending terminal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PruneMode {
    Threshold,
    OnSnapshot,
    QuietRecheck,
}

/// Prunes one terminal and, when the prune may have left raw output
/// first, checks whether the kept history now begins with a snapshot.
/// A prune that cut nothing at the threshold leaves the history alone.
/// A snapshot whose own prune deleted it asks for no new snapshot at
/// once: the next threshold prune or quiet re-check does that. A check
/// error is treated like a failed prune, not as "no".
#[allow(clippy::too_many_arguments)]
fn prune_terminal(
    id: &str,
    states: &mut HashMap<String, PendingState>,
    since_prune: &mut HashMap<String, u64>,
    prune: &impl Fn(&str, u64) -> store::Result<usize>,
    first_is_snapshot: &impl Fn(&str) -> store::Result<bool>,
    resnapshot: &impl Fn(&str),
    prune_retry_wait: Duration,
    mode: PruneMode,
) {
    let deleted = match prune(id, RETAIN_BYTES) {
        Ok(deleted) => deleted,
        Err(e) => {
            tracing::warn!(error = %e, "pruning terminal output failed");
            let state = states.entry(id.to_string()).or_default();
            state.handle_error(mode, prune_retry_wait);
            return;
        }
    };
    if mode == PruneMode::Threshold {
        *since_prune.entry(id.to_string()).or_default() = 0;
    }
    // A prune that cut nothing at the threshold keeps history well
    // below the limit; only the other modes need the first-event check.
    if mode == PruneMode::Threshold && deleted == 0 {
        resnapshot(id);
        return;
    }
    let state = states.entry(id.to_string()).or_default();
    match first_is_snapshot(id) {
        Ok(true) => {
            state.pending = false;
            state.next_recheck = None;
            state.blocked_until = None;
            state.quiet_checks = 0;
            if mode != PruneMode::Threshold {
                *since_prune.entry(id.to_string()).or_default() = 0;
            }
            if mode == PruneMode::Threshold {
                resnapshot(id);
            }
        }
        Ok(false) => {
            state.pending = true;
            match mode {
                PruneMode::Threshold => {
                    state.quiet_checks = 0;
                    state.schedule_recheck(prune_retry_wait);
                    resnapshot(id);
                }
                PruneMode::OnSnapshot => {
                    // Stay pending without asking at once.
                    state.quiet_checks = 0;
                    state.schedule_recheck(prune_retry_wait);
                }
                PruneMode::QuietRecheck => {
                    state.quiet_checks += 1;
                    if state.quiet_checks >= MAX_QUIET_RECHECKS {
                        state.next_recheck = None;
                        return;
                    }
                    state.schedule_recheck(prune_retry_wait);
                    resnapshot(id);
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "checking terminal output failed");
            state.handle_error(mode, prune_retry_wait);
        }
    }
}

/// Re-checks every pending terminal whose time has come, whether or not
/// a chunk just arrived: with other terminals printing, a quiet one
/// must not wait for the channel to go idle.
fn recheck_due(
    states: &mut HashMap<String, PendingState>,
    since_prune: &mut HashMap<String, u64>,
    prune: &impl Fn(&str, u64) -> store::Result<usize>,
    first_is_snapshot: &impl Fn(&str) -> store::Result<bool>,
    resnapshot: &impl Fn(&str),
    prune_retry_wait: Duration,
) {
    let due: Vec<String> = states
        .iter()
        .filter(|(_, s)| s.pending && s.recheck_due() && s.quiet_checks < MAX_QUIET_RECHECKS)
        .map(|(id, _)| id.clone())
        .collect();
    for id in due {
        prune_terminal(
            &id,
            states,
            since_prune,
            &prune,
            &first_is_snapshot,
            &resnapshot,
            prune_retry_wait,
            PruneMode::QuietRecheck,
        );
    }
}

/// The most quiet re-checks a pending terminal gets before it stays
/// pending without a timer. New output or a snapshot starts the count
/// again.
const MAX_QUIET_RECHECKS: usize = 5;

/// Writes output to the store: takes whatever is queued, merges adjacent
/// output for each terminal, appends it in one transaction, and prunes each
/// terminal's old output, asking for a fresh snapshot after pruning
/// (`resnapshot`) so the retained output always starts from a full screen.
fn write_output(
    rx: std::sync::mpsc::Receiver<Chunk>,
    store: Arc<Store>,
    resnapshot: impl Fn(&str),
    prune: impl Fn(&str, u64) -> store::Result<usize>,
    first_is_snapshot: impl Fn(&str) -> store::Result<bool>,
    prune_retry_wait: Duration,
) {
    let mut since_prune: HashMap<String, u64> = HashMap::new();
    let mut states: HashMap<String, PendingState> = HashMap::new();
    // Secrets a worker prints never reach the stored or streamed screen.
    let mut masks: HashMap<String, quark_redact::TerminalMask> = HashMap::new();
    loop {
        // A pending terminal with a re-check due wakes the loop even
        // when no chunk arrives; otherwise block for the next chunk.
        let earliest = states
            .iter()
            .filter(|(_, s)| s.pending)
            .filter_map(|(_, s)| {
                let mut at = s.next_recheck?;
                if let Some(blocked) = s.blocked_until {
                    at = at.max(blocked);
                }
                Some(at)
            })
            .min();
        let first = match earliest {
            Some(at) => {
                match rx.recv_timeout(at.saturating_duration_since(std::time::Instant::now())) {
                    Ok(first) => first,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        recheck_due(
                            &mut states,
                            &mut since_prune,
                            &prune,
                            &first_is_snapshot,
                            &resnapshot,
                            prune_retry_wait,
                        );
                        continue;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(first) => first,
                Err(_) => break,
            },
        };
        let mut batch: Vec<Chunk> = vec![first];
        while let Ok(next) = rx.try_recv() {
            let mergeable = next.kind == TerminalChunkKind::Output
                && next.done.is_none()
                && batch
                    .iter()
                    .rposition(|c| c.terminal_id == next.terminal_id)
                    .is_some_and(|i| {
                        let c = &batch[i];
                        c.kind == TerminalChunkKind::Output
                            && c.data.len() + next.data.len() <= MAX_CHUNK
                    });
            if mergeable {
                let i = batch
                    .iter()
                    .rposition(|c| c.terminal_id == next.terminal_id)
                    .unwrap();
                batch[i].data.extend_from_slice(&next.data);
            } else {
                batch.push(next);
            }
            if batch.len() >= 512 {
                break;
            }
        }

        for c in batch.iter_mut() {
            let mask = masks.entry(c.terminal_id.clone()).or_default();
            if c.kind == TerminalChunkKind::Snapshot {
                mask.reset();
            }
            mask.mask(&mut c.data);
        }
        let rows: Vec<store::TerminalOutput> = batch
            .iter()
            .map(|c| store::TerminalOutput {
                project_id: (!c.project_id.is_empty()).then(|| c.project_id.clone()),
                output: TerminalOutput {
                    terminal_id: c.terminal_id.clone(),
                    role: c.role,
                    task_id: c.task_id.clone(),
                    kind: c.kind,
                    data_b64: base64::engine::general_purpose::STANDARD.encode(&c.data),
                    cols: c.cols,
                    rows: c.rows,
                },
            })
            .collect();
        let events = match store.append_terminal_output(&rows) {
            Ok(events) => events,
            Err(e) => {
                tracing::error!(error = %e, "could not record terminal output");
                continue;
            }
        };
        for (chunk, event) in batch.into_iter().zip(events) {
            if let Some(done) = chunk.done {
                let _ = done.send(event);
            }
            // New output or a snapshot of this terminal starts its
            // quiet re-check count again. A pending terminal whose
            // re-checks are used up has no timer, so give it one; a
            // timer already running is left alone, or steady output
            // would push it away for ever.
            if let Some(state) = states.get_mut(&chunk.terminal_id) {
                state.quiet_checks = 0;
                if state.pending && state.next_recheck.is_none() {
                    state.schedule_recheck(prune_retry_wait);
                }
            }
            if chunk.kind == TerminalChunkKind::Snapshot
                && states.get(&chunk.terminal_id).is_some_and(|s| s.pending)
            {
                // The snapshot a prune asked for has landed: prune again
                // so the retained output starts from it, even if the
                // flood has ended and no further output will trigger a
                // prune. The prune may delete this snapshot when more
                // output after it already exceeds the limit.
                if states
                    .get(&chunk.terminal_id)
                    .is_some_and(|s| s.prune_due())
                {
                    prune_terminal(
                        &chunk.terminal_id,
                        &mut states,
                        &mut since_prune,
                        &prune,
                        &first_is_snapshot,
                        &resnapshot,
                        prune_retry_wait,
                        PruneMode::OnSnapshot,
                    );
                }
                continue;
            }
            let n = since_prune.entry(chunk.terminal_id.clone()).or_default();
            *n += chunk.data.len() as u64;
            if *n >= RETAIN_BYTES / 4
                && states.get(&chunk.terminal_id).is_none_or(|s| s.prune_due())
            {
                prune_terminal(
                    &chunk.terminal_id,
                    &mut states,
                    &mut since_prune,
                    &prune,
                    &first_is_snapshot,
                    &resnapshot,
                    prune_retry_wait,
                    PruneMode::Threshold,
                );
            }
        }
        recheck_due(
            &mut states,
            &mut since_prune,
            &prune,
            &first_is_snapshot,
            &resnapshot,
            prune_retry_wait,
        );
    }
}

/// Requests a snapshot of a terminal from the writer thread. A prune that
/// asks for one and then loses it would keep raw output forever if the
/// flood ends, so re-resolve the pane and client and retry a few times
/// instead of dropping the request on the first failure.
fn resnapshot(shared: &Shared, terminal_id: &str) {
    let hub = shared.hub.clone();
    let terminal_id = terminal_id.to_string();
    shared.runtime.spawn(async move {
        for attempt in 0..8 {
            // A terminal the hub no longer knows has ended: that is
            // normal, not a failure to retry.
            let Ok(pane) = hub.find(&terminal_id) else {
                return;
            };
            let sent = match hub.client_for(&pane) {
                Ok(client) => request_snapshot(&client, &pane, None).await.is_ok(),
                Err(_) => false,
            };
            if sent {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50 * (attempt + 1) as u64))
                .await;
        }
        tracing::warn!(terminal = %terminal_id, "snapshot after prune failed; the next prune will ask again");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk_for(terminal_id: &str, kind: TerminalChunkKind, data: &[u8]) -> Chunk {
        Chunk {
            project_id: String::new(),
            terminal_id: terminal_id.into(),
            role: TerminalRole::Worker,
            task_id: None,
            kind,
            data: data.to_vec(),
            cols: None,
            rows: None,
            done: None,
        }
    }

    fn chunk(kind: TerminalChunkKind, data: &[u8]) -> Chunk {
        chunk_for("t1", kind, data)
    }

    #[test]
    fn a_secret_a_worker_prints_is_masked_before_it_is_kept() {
        quark_redact::remember("worker-printed-Zt83qq");
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(chunk(
            TerminalChunkKind::Output,
            b"$ echo $MY_KEY\r\nworker-printed-Zt83qq\r\n",
        ))
        .unwrap();
        drop(tx);
        write_output(
            rx,
            store.clone(),
            |_| {},
            |id, keep| store.prune_terminal_output(id, keep),
            |id| store.first_terminal_output_is_snapshot(id),
            Duration::from_secs(10),
        );
        let kept: String = store
            .events_after(0, 100)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.payload["data_b64"].as_str().map(str::to_owned))
            .map(|b| {
                String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b).unwrap())
                    .unwrap()
            })
            .collect();
        assert_eq!(kept, format!("$ echo $MY_KEY\r\n{}\r\n", "*".repeat(21)));
    }

    #[test]
    fn a_prune_at_the_end_of_a_flood_still_ends_on_a_snapshot() {
        // More than RETAIN_BYTES of output, then the flood ends. The last
        // prune keeps up to RETAIN_BYTES of pre-snapshot output; only the
        // snapshot the prune asks for can make a replay start from a full
        // screen, so the kept output must end up starting from it even
        // though no further output arrives after it.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..30 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let pending = std::sync::Mutex::new(Some(tx.clone()));
        drop(tx);
        // The resnapshot the prune asks for: answer with a snapshot, then
        // close the channel so write_output returns.
        write_output(
            rx,
            store.clone(),
            |_| {
                if let Some(tx) = pending.lock().unwrap().take() {
                    let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen"));
                }
            },
            |id, keep| store.prune_terminal_output(id, keep),
            |id| store.first_terminal_output_is_snapshot(id),
            Duration::from_secs(10),
        );
        let kept: Vec<_> = store
            .events_after(0, 100_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.payload["terminal_id"] == "t1")
            .collect();
        assert!(!kept.is_empty());
        assert_eq!(
            kept.first().unwrap().payload["kind"].as_str(),
            Some("snapshot"),
            "kept output must start from a snapshot"
        );
    }

    #[test]
    fn a_snapshot_that_a_second_prune_deletes_keeps_the_terminal_pending() {
        // The whole batch is stored before its chunks are handled: flood,
        // snapshot A, then more than RETAIN_BYTES of output. Handling A
        // prunes again, but the cutoff already lies after A, so that prune
        // deletes A itself and the history begins with output. The
        // terminal must stay pending until a later snapshot (B) really
        // becomes the first kept event, even though the next prune cuts
        // nothing and no output arrives after B.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..30 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        tx.send(chunk(TerminalChunkKind::Snapshot, b"screen-a"))
            .unwrap();
        for _ in 0..25 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let pending = std::sync::Mutex::new(Some(tx.clone()));
        drop(tx);
        write_output(
            rx,
            store.clone(),
            |_| {
                // The first snapshot request after the flood is answered
                // with B; the channel then closes.
                if let Some(tx) = pending.lock().unwrap().take() {
                    let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen-b"));
                }
            },
            |id, keep| store.prune_terminal_output(id, keep),
            |id| store.first_terminal_output_is_snapshot(id),
            Duration::from_secs(10),
        );
        let kept: Vec<_> = store
            .events_after(0, 100_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.payload["terminal_id"] == "t1")
            .collect();
        assert!(!kept.is_empty());
        assert_eq!(
            kept.first().unwrap().payload["kind"].as_str(),
            Some("snapshot"),
            "kept output must start from a snapshot"
        );
    }

    #[test]
    fn a_prune_that_cuts_nothing_keeps_history_below_the_limit() {
        // 600 KiB: past the 512 KiB prune threshold, but far below
        // RETAIN_BYTES, so the prune deletes nothing. The snapshot it
        // asks for must not then prune everything before it away.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..6 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let pending = std::sync::Mutex::new(Some(tx.clone()));
        drop(tx);
        write_output(
            rx,
            store.clone(),
            |_| {
                if let Some(tx) = pending.lock().unwrap().take() {
                    let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen"));
                }
            },
            |id, keep| store.prune_terminal_output(id, keep),
            |id| store.first_terminal_output_is_snapshot(id),
            Duration::from_secs(10),
        );
        let kept: Vec<_> = store
            .events_after(0, 100_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.payload["terminal_id"] == "t1")
            .collect();
        let bytes: usize = kept
            .iter()
            .map(|e| {
                base64::engine::general_purpose::STANDARD
                    .decode(e.payload["data_b64"].as_str().unwrap())
                    .unwrap()
                    .len()
            })
            .sum();
        assert_eq!(
            kept.first().unwrap().payload["kind"].as_str(),
            Some("output")
        );
        assert!(
            bytes >= 600_000,
            "history below the limit was dropped: {bytes} bytes"
        );
    }

    #[test]
    fn a_failing_prune_is_retried_after_a_wait_not_on_every_chunk() {
        // Pruning fails from the first snapshot on: the second prune
        // must not be retried on every chunk or snapshot, nor ask for
        // a snapshot because of a failure. Once pruning works again,
        // the retained output starts from the snapshot.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let failing = Arc::new(std::sync::Mutex::new(false));
        let tries = Arc::new(std::sync::Mutex::new(0usize));
        let requests = Arc::new(std::sync::Mutex::new(0usize));
        let (tx, rx) = std::sync::mpsc::channel();
        let pruned = Arc::new(std::sync::Mutex::new(0usize));
        let (failing2, tries2, requests2) = (failing.clone(), tries.clone(), requests.clone());
        let (failing3, pruned2) = (failing.clone(), pruned.clone());
        let tx2 = std::sync::Mutex::new(Some(tx.clone()));
        let store2 = store.clone();
        let store_first = store.clone();
        let handle = std::thread::spawn(move || {
            write_output(
                rx,
                store2.clone(),
                move |_| {
                    *requests2.lock().unwrap() += 1;
                    // From now on, pruning fails.
                    *failing2.lock().unwrap() = true;
                    // Answer with a snapshot, then drop this sender so
                    // the channel closes when the test drops its own.
                    if let Some(tx) = tx2.lock().unwrap().take() {
                        let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen"));
                    }
                },
                move |id, keep| {
                    *tries2.lock().unwrap() += 1;
                    if *failing3.lock().unwrap() {
                        return Err(store::StoreError::Invalid("injected prune failure".into()));
                    }
                    let deleted = store2.prune_terminal_output(id, keep);
                    *pruned2.lock().unwrap() += 1;
                    deleted
                },
                move |id| store_first.first_terminal_output_is_snapshot(id),
                Duration::from_millis(200),
            );
        });
        let block = vec![b'x'; 100_000];
        for _ in 0..30 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        // Wait for the snapshot request, then keep flooding.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while *requests.lock().unwrap() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "no snapshot was requested"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // Let the snapshot's prune fail, then take the baseline once
        // the count has stopped moving: however many prunes ran
        // before it (batching decides), none may run again while the
        // wait lasts.
        let mut baseline = *tries.lock().unwrap();
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let now = *tries.lock().unwrap();
            if now == baseline {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "prune kept running");
            baseline = now;
        }
        // Flood with small chunks sent one by one, so they do not
        // land in one batch, and bound the retries by the time that
        // really passed: at most one try per retry wait, plus one.
        // Demanding "none" would fail on a slow runner, where the
        // wait has already passed before the check runs. The old
        // behaviour tried on every chunk past the limit (dozens
        // here), so this still fails clearly without the wait.
        let started = std::time::Instant::now();
        let small = vec![b'x'; 20_000];
        for _ in 0..50 {
            tx.send(chunk(TerminalChunkKind::Output, &small)).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(20));
        let extra = *tries.lock().unwrap() - baseline;
        let elapsed = started.elapsed();
        assert!(
            extra <= (elapsed.as_millis() / 200) as usize + 1,
            "prune retried too often: {extra} tries in {elapsed:?}"
        );
        assert!(extra < 50, "prune retried on every chunk: {extra} tries");
        assert_eq!(*requests.lock().unwrap(), 1);
        // Pruning works again: once the retry wait is over, a chunk
        // retries and the retained output starts from the snapshot. Keep
        // sending tiny chunks until a prune goes through, since a slow
        // writer may still be working through the flood: it can fail once
        // more and wait again, or retry on what is left of the flood.
        let baseline = *pruned.lock().unwrap();
        *failing.lock().unwrap() = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while *pruned.lock().unwrap() == baseline {
            assert!(
                std::time::Instant::now() < deadline,
                "prune was not retried"
            );
            tx.send(chunk(TerminalChunkKind::Output, b"x")).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(tx);
        handle.join().unwrap();
        let kept: Vec<_> = store
            .events_after(0, 100_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.payload["terminal_id"] == "t1")
            .collect();
        assert_eq!(
            kept.first().unwrap().payload["kind"].as_str(),
            Some("snapshot"),
            "kept output must start from a snapshot once pruning works"
        );
    }

    #[test]
    fn quiet_rechecks_stop_after_a_fixed_number_when_no_snapshot_comes() {
        // Snapshot requests are never answered, as for a terminal that
        // has ended. Quiet re-checks must stop after
        // MAX_QUIET_RECHECKS, not prune and ask for ever.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..30 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let tries = Arc::new(std::sync::Mutex::new(0usize));
        let requests = Arc::new(std::sync::Mutex::new(0usize));
        let (tries2, requests2) = (tries.clone(), requests.clone());
        let store2 = store.clone();
        let store_first = store.clone();
        let handle = std::thread::spawn(move || {
            write_output(
                rx,
                store2.clone(),
                move |_| {
                    *requests2.lock().unwrap() += 1;
                },
                move |id, keep| {
                    *tries2.lock().unwrap() += 1;
                    store2.prune_terminal_output(id, keep)
                },
                move |id| store_first.first_terminal_output_is_snapshot(id),
                Duration::from_millis(20),
            );
        });
        // Wait until exactly the expected number is reached: the
        // flood's five threshold prunes plus MAX_QUIET_RECHECKS quiet
        // re-checks. Then check that it does not grow.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while *tries.lock().unwrap() < 5 + MAX_QUIET_RECHECKS {
            assert!(
                std::time::Instant::now() < deadline,
                "quiet re-checks never reached the bound: {}",
                *tries.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*tries.lock().unwrap(), 5 + MAX_QUIET_RECHECKS);
        // The last re-check stops before asking again.
        assert_eq!(*requests.lock().unwrap(), 5 + MAX_QUIET_RECHECKS - 1);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(*tries.lock().unwrap(), 5 + MAX_QUIET_RECHECKS);
        assert_eq!(*requests.lock().unwrap(), 5 + MAX_QUIET_RECHECKS - 1);
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn small_output_after_rechecks_are_used_up_starts_a_new_recheck() {
        // All five quiet re-checks are used up with no snapshot, so no
        // timer runs. One small output chunk, well below the prune
        // threshold, must start a re-check again; otherwise the raw
        // history stays although new output starts the count again.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..30 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let tries = Arc::new(std::sync::Mutex::new(0usize));
        let requests = Arc::new(std::sync::Mutex::new(0usize));
        let sender = std::sync::Mutex::new(Some(tx.clone()));
        let (tries2, requests2, sender2) = (tries.clone(), requests.clone(), sender);
        let store2 = store.clone();
        let store_first = store.clone();
        let handle = std::thread::spawn(move || {
            write_output(
                rx,
                store2.clone(),
                move |_| {
                    *requests2.lock().unwrap() += 1;
                    // The flood's asks and the five re-checks' asks are
                    // lost; the next request is answered.
                    if *requests2.lock().unwrap() >= 10 {
                        if let Some(tx) = sender2.lock().unwrap().take() {
                            let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen"));
                        }
                    }
                },
                move |id, keep| {
                    *tries2.lock().unwrap() += 1;
                    store2.prune_terminal_output(id, keep)
                },
                move |id| store_first.first_terminal_output_is_snapshot(id),
                Duration::from_millis(20),
            );
        });
        // Wait until exactly the expected number is reached: the
        // flood's five threshold prunes plus MAX_QUIET_RECHECKS quiet
        // re-checks. Then check that it does not grow.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while *tries.lock().unwrap() < 5 + MAX_QUIET_RECHECKS {
            assert!(
                std::time::Instant::now() < deadline,
                "quiet re-checks never reached the bound: {}",
                *tries.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*tries.lock().unwrap(), 5 + MAX_QUIET_RECHECKS);
        // One small chunk, far below the prune threshold.
        tx.send(chunk(TerminalChunkKind::Output, b"y")).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut first = None;
        while std::time::Instant::now() < deadline {
            first = store
                .events_after(0, 100_000)
                .unwrap()
                .into_iter()
                .find(|e| e.payload["terminal_id"] == "t1")
                .map(|e| e.payload["kind"].as_str().unwrap().to_string());
            if first.as_deref() == Some("snapshot") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Assert before joining, so a failure does not hang.
        assert_eq!(
            first.as_deref(),
            Some("snapshot"),
            "small output after the re-checks ran out must rescue the history"
        );
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn a_quiet_pending_terminal_is_rechecked_while_others_print() {
        // Terminal A floods, then goes quiet with its snapshot request
        // lost. Terminal B prints all the time: A's re-check must still
        // happen, and the snapshot it then asks for clears A.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..30 {
            tx.send(chunk_for("a", TerminalChunkKind::Output, &block))
                .unwrap();
        }
        let requests = Arc::new(std::sync::Mutex::new(0usize));
        let sender = std::sync::Mutex::new(Some(tx.clone()));
        let (requests2, sender2) = (requests.clone(), sender);
        let store2 = store.clone();
        let store_first = store.clone();
        let handle = std::thread::spawn(move || {
            write_output(
                rx,
                store2.clone(),
                move |id| {
                    if id != "a" {
                        return;
                    }
                    // The flood's five threshold prunes ask first and
                    // their snapshots are lost; the sixth request, from
                    // a quiet re-check, is answered.
                    *requests2.lock().unwrap() += 1;
                    if *requests2.lock().unwrap() >= 6 {
                        if let Some(tx) = sender2.lock().unwrap().take() {
                            let _ = tx.send(chunk_for("a", TerminalChunkKind::Snapshot, b"screen"));
                        }
                    }
                },
                move |id, keep| store2.prune_terminal_output(id, keep),
                move |id| store_first.first_terminal_output_is_snapshot(id),
                Duration::from_secs(2),
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let mut done = false;
        while std::time::Instant::now() < deadline {
            // B prints every millisecond, so the writer's channel never
            // goes idle and its wait never expires on its own: only a
            // re-check after a batch can rescue A.
            tx.send(chunk_for("b", TerminalChunkKind::Output, b"y"))
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
            let first = store
                .events_after(0, 100_000)
                .unwrap()
                .into_iter()
                .find(|e| e.payload["terminal_id"] == "a")
                .map(|e| e.payload["kind"].as_str().unwrap().to_string());
            if first.as_deref() == Some("snapshot") {
                done = true;
                break;
            }
        }
        drop(tx);
        handle.join().unwrap();
        assert!(
            done,
            "quiet terminal never reached a snapshot while B printed"
        );
        assert_eq!(
            *requests.lock().unwrap(),
            6,
            "one re-check should ask again"
        );
    }

    #[test]
    fn a_snapshot_deleted_by_its_own_prune_asks_no_new_one_at_once() {
        // One batch: flood, snapshot A, more than RETAIN_BYTES of
        // output. Handling A prunes and deletes A. That must not ask
        // for another snapshot at once; only threshold prunes may ask.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..30 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        tx.send(chunk(TerminalChunkKind::Snapshot, b"screen-a"))
            .unwrap();
        for _ in 0..25 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let requests = Arc::new(std::sync::Mutex::new(0usize));
        let pending = std::sync::Mutex::new(Some(tx.clone()));
        let requests2 = requests.clone();
        drop(tx);
        write_output(
            rx,
            store.clone(),
            move |_| {
                *requests2.lock().unwrap() += 1;
                if let Some(tx) = pending.lock().unwrap().take() {
                    let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen-b"));
                }
            },
            |id, keep| store.prune_terminal_output(id, keep),
            |id| store.first_terminal_output_is_snapshot(id),
            Duration::from_secs(10),
        );
        // Five threshold prunes in the flood and four in the output
        // after A; handling A itself asks for none.
        assert_eq!(*requests.lock().unwrap(), 9);
        let first = store
            .events_after(0, 100_000)
            .unwrap()
            .into_iter()
            .find(|e| e.payload["terminal_id"] == "t1")
            .map(|e| e.payload["kind"].as_str().unwrap().to_string());
        assert_eq!(first.as_deref(), Some("snapshot"));
    }

    #[test]
    fn a_check_error_at_the_threshold_stays_pending_and_recovers() {
        // The first-event check fails on the last threshold prune of a
        // flood that has ended. The terminal must stay pending so a
        // quiet re-check asks for a snapshot; without that, the kept
        // history starts with raw output for ever.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..24 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let requests = Arc::new(std::sync::Mutex::new(0usize));
        let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sender = std::sync::Mutex::new(Some(tx.clone()));
        let (requests2, checks2, sender2) = (requests.clone(), checks.clone(), sender);
        let store2 = store.clone();
        let store_first = store.clone();
        let handle = std::thread::spawn(move || {
            write_output(
                rx,
                store2.clone(),
                move |_| {
                    *requests2.lock().unwrap() += 1;
                    // Only a re-check's request is answered: the three
                    // non-cutting prunes asked first, and the cutting
                    // prune's check failed, so it asked for none.
                    if *requests2.lock().unwrap() >= 4 {
                        if let Some(tx) = sender2.lock().unwrap().take() {
                            let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen"));
                        }
                    }
                },
                move |id, keep| store2.prune_terminal_output(id, keep),
                move |id| {
                    // Fail once, on the first check (the only
                    // cutting prune); succeed afterwards.
                    if checks2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        return Err(store::StoreError::Invalid("injected check failure".into()));
                    }
                    store_first.first_terminal_output_is_snapshot(id)
                },
                Duration::from_millis(20),
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let first = store
                .events_after(0, 100_000)
                .unwrap()
                .into_iter()
                .find(|e| e.payload["terminal_id"] == "t1")
                .map(|e| e.payload["kind"].as_str().unwrap().to_string());
            if first.as_deref() == Some("snapshot") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let first = store
            .events_after(0, 100_000)
            .unwrap()
            .into_iter()
            .find(|e| e.payload["terminal_id"] == "t1")
            .map(|e| e.payload["kind"].as_str().unwrap().to_string());
        assert_eq!(
            first.as_deref(),
            Some("snapshot"),
            "kept output must start from a snapshot after a check error"
        );
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn a_prune_error_at_the_threshold_stays_pending_and_recovers() {
        // The prune itself fails on the last threshold prune of a
        // flood that has ended. The terminal must stay pending so a
        // quiet re-check tries again; without that, nothing looks at
        // it until 512 KB more output arrives.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let block = vec![b'x'; 100_000];
        for _ in 0..24 {
            tx.send(chunk(TerminalChunkKind::Output, &block)).unwrap();
        }
        let requests = Arc::new(std::sync::Mutex::new(0usize));
        let prunes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sender = std::sync::Mutex::new(Some(tx.clone()));
        let (requests2, prunes2, sender2) = (requests.clone(), prunes.clone(), sender);
        let store2 = store.clone();
        let store_first = store.clone();
        let handle = std::thread::spawn(move || {
            write_output(
                rx,
                store2.clone(),
                move |_| {
                    *requests2.lock().unwrap() += 1;
                    // Only a re-check's request (the fifth) is answered;
                    // the flood's four asks are lost.
                    if *requests2.lock().unwrap() >= 5 {
                        if let Some(tx) = sender2.lock().unwrap().take() {
                            let _ = tx.send(chunk(TerminalChunkKind::Snapshot, b"screen"));
                        }
                    }
                },
                move |id, keep| {
                    // Fail once, on the fourth prune (the only
                    // cutting one); succeed afterwards.
                    if prunes2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 3 {
                        return Err(store::StoreError::Invalid("injected prune failure".into()));
                    }
                    store2.prune_terminal_output(id, keep)
                },
                move |id| store_first.first_terminal_output_is_snapshot(id),
                Duration::from_millis(20),
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let first = store
                .events_after(0, 100_000)
                .unwrap()
                .into_iter()
                .find(|e| e.payload["terminal_id"] == "t1")
                .map(|e| e.payload["kind"].as_str().unwrap().to_string());
            if first.as_deref() == Some("snapshot") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let first = store
            .events_after(0, 100_000)
            .unwrap()
            .into_iter()
            .find(|e| e.payload["terminal_id"] == "t1")
            .map(|e| e.payload["kind"].as_str().unwrap().to_string());
        assert_eq!(
            first.as_deref(),
            Some("snapshot"),
            "kept output must start from a snapshot after a prune error"
        );
        drop(tx);
        handle.join().unwrap();
    }
}
