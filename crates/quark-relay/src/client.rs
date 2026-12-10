//! quarkd's end: start the carrier, speak frames over its stdio.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quark_core::{CoreError, Result};
use quark_runtime::{Cmd, Output};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot, watch};

use crate::frame::{self, b64, unb64, ExecRequest, ExecResult, Frame, Hello, Kind, PROTOCOL};

/// How often each side is pinged, and how long silence may last.
pub const PING_EVERY: Duration = Duration::from_secs(15);
pub const PING_DEAD: Duration = Duration::from_secs(45);
/// Longest to wait for the relay's hello after starting the carrier.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(30);
/// What a command without a timeout gets, as `quark_runtime` gives it.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Extra wait past a command's own timeout for its answer to arrive.
const ANSWER_GRACE: Duration = Duration::from_secs(15);
const CHUNK: usize = 64 << 10;

type Conns = Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<Vec<u8>>>>>;
type Pending = Arc<Mutex<HashMap<u32, oneshot::Sender<ExecResult>>>>;

/// One live link to a relay. When it ends it stays ended: callers start a
/// new one ([`Link::start`]) to reconnect.
pub struct Link {
    tx: mpsc::UnboundedSender<Frame>,
    pending: Pending,
    next: AtomicU32,
    hello: Hello,
    closed: watch::Receiver<bool>,
    closed_tx: Arc<watch::Sender<bool>>,
    child: Mutex<Option<Child>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Link {
    /// Run `carrier` (whose stdio reaches `quark-relay serve` on the
    /// machine) and wait for the relay's hello. Workers' connections to the
    /// relay's listen port are joined to `upstream`, quarkd's own address.
    pub async fn start(carrier: &Cmd, upstream: SocketAddr) -> Result<Arc<Link>> {
        let Some((program, args)) = carrier.argv.split_first() else {
            return Err(CoreError::Invalid("empty carrier".into()));
        };
        let mut c = tokio::process::Command::new(program);
        c.args(args)
            .envs(&carrier.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &carrier.cwd {
            c.current_dir(cwd);
        }
        let mut child = c.spawn().map_err(|e| {
            CoreError::Backend(format!("could not start the relay carrier {program}: {e}"))
        })?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");

        // Whatever the carrier says about itself goes to the log.
        let what = program.clone();
        let log = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                tracing::info!(carrier = %what, "{l}");
            }
        });
        Self::over(stdout, stdin, upstream, Some(child), vec![log]).await
    }

    /// A link over any byte stream that reaches `quark-relay serve`: a
    /// carrier's stdio, or a node's own connection to its core. `child`, if
    /// any, is killed when the link closes; `tasks` are aborted.
    pub async fn over<R, W>(
        mut stdout: R,
        mut stdin: W,
        upstream: SocketAddr,
        child: Option<Child>,
        mut tasks: Vec<tokio::task::JoinHandle<()>>,
    ) -> Result<Arc<Link>>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let hello = match tokio::time::timeout(HELLO_TIMEOUT, frame::read(&mut stdout)).await {
            Ok(Ok(Some(f))) if f.kind == Kind::Hello => f
                .parse::<Hello>()
                .map_err(|e| CoreError::Backend(format!("relay hello: {e}")))?,
            Ok(Ok(other)) => {
                return Err(CoreError::Backend(format!(
                    "relay did not say hello (got {other:?})"
                )))
            }
            Ok(Err(e)) => return Err(CoreError::Backend(format!("relay hello: {e}"))),
            Err(_) => {
                return Err(CoreError::Backend(format!(
                    "no hello from the relay in {}s",
                    HELLO_TIMEOUT.as_secs()
                )))
            }
        };
        if hello.protocol != PROTOCOL {
            return Err(CoreError::Backend(format!(
                "relay speaks protocol {}, quarkd {PROTOCOL}",
                hello.protocol
            )));
        }

        let (tx, mut rx) = mpsc::unbounded_channel::<Frame>();
        let (closed_tx, closed) = watch::channel(false);
        let closed_tx = Arc::new(closed_tx);
        let pending: Pending = Arc::default();
        let conns: Conns = Arc::default();
        let last_heard = Arc::new(Mutex::new(Instant::now()));
        let dead = Arc::new(AtomicBool::new(false));

        let writer = {
            let closed_tx = closed_tx.clone();
            tokio::spawn(async move {
                while let Some(f) = rx.recv().await {
                    if frame::write(&mut stdin, &f).await.is_err() {
                        break;
                    }
                }
                let _ = stdin.shutdown().await;
                let _ = closed_tx.send(true);
            })
        };

        let reader = {
            let (tx, pending, conns, last_heard, closed_tx) = (
                tx.clone(),
                pending.clone(),
                conns.clone(),
                last_heard.clone(),
                closed_tx.clone(),
            );
            tokio::spawn(async move {
                while let Ok(Some(f)) = frame::read(&mut stdout).await {
                    *last_heard.lock().unwrap() = Instant::now();
                    match f.kind {
                        Kind::ExecDone => {
                            let waiter = pending.lock().unwrap().remove(&f.chan);
                            if let (Some(w), Ok(r)) = (waiter, f.parse::<ExecResult>()) {
                                let _ = w.send(r);
                            }
                        }
                        Kind::Open => open(f.chan, upstream, tx.clone(), conns.clone()),
                        Kind::Data => {
                            if let Some(c) = conns.lock().unwrap().get(&f.chan) {
                                let _ = c.send(f.payload);
                            }
                        }
                        Kind::Close => {
                            conns.lock().unwrap().remove(&f.chan);
                        }
                        Kind::Ping => {
                            let _ = tx.send(Frame::new(0, Kind::Pong, Vec::new()));
                        }
                        _ => {}
                    }
                }
                // Waiters see their sender dropped.
                pending.lock().unwrap().clear();
                conns.lock().unwrap().clear();
                let _ = closed_tx.send(true);
            })
        };

        let pinger = {
            let (tx, last_heard, dead, closed_tx) = (
                tx.clone(),
                last_heard.clone(),
                dead.clone(),
                closed_tx.clone(),
            );
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(PING_EVERY);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    if last_heard.lock().unwrap().elapsed() > PING_DEAD {
                        dead.store(true, Ordering::Relaxed);
                        let _ = closed_tx.send(true);
                        break;
                    }
                    if tx.send(Frame::new(0, Kind::Ping, Vec::new())).is_err() {
                        break;
                    }
                }
            })
        };

        Ok(Arc::new(Link {
            tx,
            pending,
            // Even ids are quarkd's.
            next: AtomicU32::new(2),
            hello,
            closed,
            closed_tx,
            child: Mutex::new(child),
            tasks: {
                tasks.extend([writer, reader, pinger]);
                tasks
            },
        }))
    }

    /// The port on the machine that reaches quarkd.
    pub fn listen_port(&self) -> u16 {
        self.hello.listen_port
    }

    /// The relay's version.
    pub fn version(&self) -> &str {
        &self.hello.version
    }

    /// Hand a dial-in node its renewed token.
    pub fn send_token(&self, token: &str) -> Result<()> {
        self.tx
            .send(Frame::new(0, Kind::Token, token.as_bytes().to_vec()))
            .map_err(|_| CoreError::Backend("the relay link is down".into()))
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Resolves once the link has ended.
    pub async fn closed(&self) {
        let mut c = self.closed.clone();
        let _ = c.wait_for(|v| *v).await;
    }

    /// End the link: the carrier is killed and the relay exits.
    pub fn close(&self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.start_kill();
        }
        for t in &self.tasks {
            t.abort();
        }
        // Aborted tasks never say so; waiters on the link learn it here.
        self.pending.lock().unwrap().clear();
        let _ = self.closed_tx.send(true);
    }

    /// Run `cmd` on the machine. As with `quark_runtime::Exec`, `Err` means
    /// it did not run or its outcome is unknown.
    pub async fn exec(&self, cmd: &Cmd) -> Result<Output> {
        if self.is_closed() {
            return Err(CoreError::Backend("the relay link is down".into()));
        }
        let timeout = cmd.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let chan = self.next.fetch_add(2, Ordering::Relaxed);
        let (w, r) = oneshot::channel();
        self.pending.lock().unwrap().insert(chan, w);
        let req = ExecRequest {
            argv: cmd.argv.clone(),
            env: cmd.env.clone(),
            cwd: cmd.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
            stdin: cmd.stdin.as_deref().map(b64),
            timeout_ms: timeout.as_millis() as u64,
        };
        if self.tx.send(Frame::json(chan, Kind::Exec, &req)).is_err() {
            self.pending.lock().unwrap().remove(&chan);
            return Err(CoreError::Backend("the relay link is down".into()));
        }
        let res = match tokio::time::timeout(timeout + ANSWER_GRACE, r).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                return Err(CoreError::Backend(
                    "the relay link ended before the command finished; its outcome is unknown"
                        .into(),
                ))
            }
            Err(_) => {
                self.pending.lock().unwrap().remove(&chan);
                return Err(CoreError::Backend(format!(
                    "no answer from the relay in {}s; the command's outcome is unknown",
                    (timeout + ANSWER_GRACE).as_secs()
                )));
            }
        };
        if let Some(e) = res.error {
            return Err(CoreError::Backend(e));
        }
        let decode =
            |s: &str| unb64(s).map_err(|e| CoreError::Backend(format!("relay output: {e}")));
        Ok(Output {
            code: res.code,
            stdout: decode(&res.stdout)?,
            stderr: decode(&res.stderr)?,
        })
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.close();
    }
}

/// A worker connected to the relay: join it to quarkd.
fn open(chan: u32, upstream: SocketAddr, tx: mpsc::UnboundedSender<Frame>, conns: Conns) {
    let (ctx, mut crx) = mpsc::unbounded_channel::<Vec<u8>>();
    conns.lock().unwrap().insert(chan, ctx);
    tokio::spawn(async move {
        let stream = match TcpStream::connect(upstream).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(%upstream, error = %e, "relay: quarkd refused a worker's connection");
                conns.lock().unwrap().remove(&chan);
                let _ = tx.send(Frame::new(chan, Kind::Close, Vec::new()));
                return;
            }
        };
        let (mut rd, mut wr) = stream.into_split();
        tokio::spawn(async move {
            while let Some(bytes) = crx.recv().await {
                if wr.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            let _ = wr.shutdown().await;
        });
        let mut buf = vec![0u8; CHUNK];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx
                        .send(Frame::new(chan, Kind::Data, buf[..n].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = tx.send(Frame::new(chan, Kind::Close, Vec::new()));
    });
}
