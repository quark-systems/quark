//! The daemon's side of `quark-ptyd`.

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use quark_core::session::{
    Output, OutputStream, SessionBackend, SessionId, SessionInfo, SessionSpec, Snapshot, TermSize,
};
use quark_core::{CoreError, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::UnixStream;

use super::proto::{decode, encode, error, Frame, Request, Response};

/// How long [`PtyClient::start`] waits for a fresh `quark-ptyd` to listen.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// What a supervisor says about itself ([`PtyClient::hello`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtydHello {
    /// Its wire protocol ([`super::proto::PROTOCOL`] for this build's).
    pub protocol: u32,
    /// Its release version; `None` for a supervisor from before `hello`.
    pub version: Option<String>,
    /// The binary it runs, as [`super::build_of`] names it; `None` for a
    /// supervisor from before 0.4.2.
    pub build: Option<String>,
}

/// A [`SessionBackend`] for the `quark-ptyd` listening on one socket. Every
/// call opens its own connection, so the client recovers by itself when
/// `quark-ptyd` restarts. Cheap to clone.
#[derive(Debug, Clone)]
pub struct PtyClient {
    socket: PathBuf,
}

impl PtyClient {
    /// A client for `socket`, without checking that anything listens.
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    /// A client for `socket`, starting `ptyd` (the `quark-ptyd` binary) on
    /// it first when nothing answers. `quark-ptyd` runs in its own session,
    /// so it and its programs outlive the caller.
    pub async fn start(socket: impl Into<PathBuf>, ptyd: &Path) -> Result<Self> {
        Self::start_with(socket, ptyd, &[]).await
    }

    /// [`PtyClient::start`], running `program <args...> --socket <socket>`,
    /// such as `quarkd ptyd --socket <socket>`.
    pub async fn start_with(
        socket: impl Into<PathBuf>,
        program: &Path,
        args: &[&str],
    ) -> Result<Self> {
        let client = Self::new(socket);
        if client.connect().await.is_ok() {
            return Ok(client);
        }
        // In its own transient systemd user scope when one can be made,
        // so a restart of quarkd.service (KillMode=process) cannot take
        // ptyd and its sessions with it, and a memory kill of the
        // quarkd cgroup does not take ptyd either. Without systemd it
        // starts exactly as before.
        let scoped = super::scope::available();
        let unit = scoped.then(|| super::scope::ptyd_unit_name(&client.socket));
        let mut cmd = if let Some(unit) = &unit {
            let mut cmd = std::process::Command::new("systemd-run");
            cmd.args(super::scope::scope_args(unit, "Quark PTY supervisor"));
            // `systemd-run` execs in the caller's session; `setsid`
            // gives ptyd its own, so it truly outlives quarkd.
            if super::scope::has_program("setsid") {
                cmd.arg("setsid");
            }
            cmd.arg(program).args(args);
            cmd
        } else {
            let mut cmd = std::process::Command::new(program);
            cmd.args(args);
            cmd
        };
        cmd.arg("--socket")
            .arg(&client.socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !scoped {
            // SAFETY: setsid is a single system call, safe between fork and exec.
            unsafe {
                cmd.pre_exec(|| rustix::process::setsid().map(drop).map_err(Into::into));
            }
        }
        let direct = |program: &Path,
                      args: &[&str],
                      socket: &Path|
         -> std::io::Result<std::process::Child> {
            let mut cmd = std::process::Command::new(program);
            cmd.args(args)
                .arg("--socket")
                .arg(socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // SAFETY: setsid is a single system call, safe between fork and exec.
            unsafe {
                cmd.pre_exec(|| rustix::process::setsid().map(drop).map_err(Into::into));
            }
            cmd.spawn()
        };
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) if scoped => {
                tracing::warn!(error = %e, "starting quark-ptyd in a systemd scope failed: starting it directly");
                direct(program, args, &client.socket).map_err(|e| {
                    CoreError::Backend(format!("starting {}: {e}", program.display()))
                })?
            }
            Err(e) => {
                return Err(CoreError::Backend(format!(
                    "starting {}: {e}",
                    program.display()
                )));
            }
        };
        // `systemd-run` spawning is not scope creation succeeding: it
        // may exit at once when the manager rejects the scope, and
        // then ptyd never starts. A child that exits before the unit
        // appears never ran ptyd, so start it directly instead of
        // waiting for a socket that will never appear.
        if let Some(unit) = &unit {
            if super::scope::wait_for_scope(unit, &mut child, super::scope::UNIT_TIMEOUT)
                == super::scope::ScopeWait::ExitedBeforeActive
            {
                tracing::warn!(
                    "starting quark-ptyd in a systemd scope failed: starting it directly"
                );
                child = direct(program, args, &client.socket).map_err(|e| {
                    CoreError::Backend(format!("starting {}: {e}", program.display()))
                })?;
            }
        }
        // Reap it if it exits early; otherwise it outlives us by design.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        let deadline = tokio::time::Instant::now() + START_TIMEOUT;
        loop {
            match client.connect().await {
                Ok(_) => return Ok(client),
                Err(e) if tokio::time::Instant::now() >= deadline => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Which protocol the supervisor at this socket speaks, and its build.
    /// One that predates `hello` answers it as an invalid request: it speaks
    /// protocol 1 and doesn't say its version.
    pub async fn hello(&self) -> Result<PtydHello> {
        match self.request(&Request::Hello).await {
            Ok(Response::Hello {
                protocol,
                version,
                build,
            }) => Ok(PtydHello {
                protocol,
                version: Some(version),
                build,
            }),
            Ok(r) => Err(unexpected(r)),
            Err(CoreError::Invalid(_)) => Ok(PtydHello {
                protocol: 1,
                version: None,
                build: None,
            }),
            Err(e) => Err(e),
        }
    }

    /// The process id of the supervisor listening on the socket.
    pub async fn pid(&self) -> Result<u32> {
        let stream = self.connect().await?;
        stream
            .peer_cred()
            .ok()
            .and_then(|c| c.pid())
            .and_then(|p| u32::try_from(p).ok())
            .ok_or_else(|| CoreError::Backend("the PTY supervisor's process id is unknown".into()))
    }

    async fn connect(&self) -> Result<UnixStream> {
        UnixStream::connect(&self.socket).await.map_err(|e| {
            CoreError::Backend(format!(
                "the PTY supervisor at {} does not answer: {e}",
                self.socket.display()
            ))
        })
    }

    /// Sends one request on a fresh connection; returns its response and
    /// the rest of the connection.
    async fn call(&self, request: &Request) -> Result<(Response, Lines<BufReader<OwnedReadHalf>>)> {
        let stream = self.connect().await?;
        let (read, mut write) = stream.into_split();
        let mut line =
            serde_json::to_vec(request).map_err(|e| CoreError::Invalid(e.to_string()))?;
        line.push(b'\n');
        write.write_all(&line).await.map_err(io)?;
        // One request per connection: shut down our side. The supervisor
        // still answers, and an attach keeps streaming until it fails to
        // write.
        drop(write);
        let mut lines = BufReader::new(read).lines();
        let reply =
            lines.next_line().await.map_err(io)?.ok_or_else(|| {
                CoreError::Backend("the PTY supervisor closed the connection".into())
            })?;
        let response: Response = serde_json::from_str(&reply)
            .map_err(|e| CoreError::Backend(format!("bad reply from the PTY supervisor: {e}")))?;
        if let Response::Error { kind, message } = response {
            return Err(error(kind, message));
        }
        Ok((response, lines))
    }

    async fn request(&self, request: &Request) -> Result<Response> {
        Ok(self.call(request).await?.0)
    }
}

fn io(e: std::io::Error) -> CoreError {
    CoreError::Backend(format!("talking to the PTY supervisor: {e}"))
}

fn unexpected(r: Response) -> CoreError {
    CoreError::Backend(format!(
        "unexpected reply from the PTY supervisor: {}",
        kind_name(&r)
    ))
}

/// The fixed name of a reply's kind, without any of its content.
fn kind_name(r: &Response) -> &'static str {
    match r {
        Response::Done => "done",
        Response::Session(_) => "session",
        Response::Sessions(_) => "sessions",
        Response::Snapshot { .. } => "snapshot",
        Response::Hello { .. } => "hello",
        Response::Error { .. } => "error",
    }
}

struct Remote {
    lines: Lines<BufReader<OwnedReadHalf>>,
}

#[async_trait]
impl OutputStream for Remote {
    async fn next(&mut self) -> Option<Output> {
        loop {
            let line = self.lines.next_line().await.ok()??;
            match serde_json::from_str::<Frame>(&line).ok()? {
                // The supervisor's check that this viewer is still here.
                Frame::Bytes { data } if data.is_empty() => continue,
                frame => return frame.into_output().ok(),
            }
        }
    }
}

#[async_trait]
impl SessionBackend for PtyClient {
    fn name(&self) -> &'static str {
        "pty"
    }

    async fn create(&self, spec: &SessionSpec) -> Result<SessionInfo> {
        match self
            .request(&Request::Create { spec: spec.clone() })
            .await?
        {
            Response::Session(info) => Ok(info),
            r => Err(unexpected(r)),
        }
    }

    async fn attach(&self, id: &SessionId) -> Result<Box<dyn OutputStream>> {
        let (_, lines) = self.call(&Request::Attach { id: id.clone() }).await?;
        Ok(Box::new(Remote { lines }))
    }

    async fn input(&self, id: &SessionId, bytes: &[u8]) -> Result<()> {
        self.request(&Request::Input {
            id: id.clone(),
            data: encode(bytes),
        })
        .await
        .map(drop)
    }

    async fn resize(&self, id: &SessionId, size: TermSize) -> Result<()> {
        self.request(&Request::Resize {
            id: id.clone(),
            size,
        })
        .await
        .map(drop)
    }

    async fn snapshot(&self, id: &SessionId) -> Result<Snapshot> {
        match self.request(&Request::Snapshot { id: id.clone() }).await? {
            Response::Snapshot { size, data } => Ok(Snapshot {
                size,
                bytes: decode(&data)?,
            }),
            r => Err(unexpected(r)),
        }
    }

    async fn kill(&self, id: &SessionId) -> Result<()> {
        self.request(&Request::Kill { id: id.clone() })
            .await
            .map(drop)
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        match self.request(&Request::List).await? {
            Response::Sessions(s) => Ok(s),
            r => Err(unexpected(r)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::proto::ErrorKind;
    use super::*;

    const MARKER: &str = "made-up-terminal-content-7f3a";

    fn info_with_marker() -> SessionInfo {
        SessionInfo {
            id: SessionId(format!("id-{MARKER}")),
            name: format!("name-{MARKER}"),
            task: None,
            alive: true,
            exit_code: None,
            pid: Some(4242),
        }
    }

    fn assert_kind_only(r: Response, kind: &str) {
        let err = unexpected(r);
        let text = err.to_string();
        assert!(!text.contains(MARKER), "marker in error: {text}");
        assert!(
            !text.contains(&encode(MARKER.as_bytes())),
            "encoded marker in error: {text}"
        );
        assert!(
            !text.contains(&format!("{:?}", MARKER.as_bytes())),
            "byte list of marker in error: {text}"
        );
        assert!(
            !text.contains(&format!("{:?}", MARKER)),
            "quoted marker in error: {text}"
        );
        assert!(
            text.ends_with(&format!("unexpected reply from the PTY supervisor: {kind}")),
            "unexpected error text: {text}"
        );
    }

    #[test]
    fn unexpected_names_only_the_kind_of_each_reply() {
        assert_kind_only(Response::Session(info_with_marker()), "session");
        assert_kind_only(Response::Sessions(vec![info_with_marker()]), "sessions");
        assert_kind_only(
            Response::Snapshot {
                size: TermSize { cols: 40, rows: 10 },
                data: encode(MARKER.as_bytes()),
            },
            "snapshot",
        );
        assert_kind_only(
            Response::Hello {
                protocol: 99,
                version: format!("version-{MARKER}"),
                build: Some(format!("build-{MARKER}")),
            },
            "hello",
        );
        assert_kind_only(
            Response::Error {
                kind: ErrorKind::Backend,
                message: format!("message-{MARKER}"),
            },
            "error",
        );
        assert_kind_only(Response::Done, "done");
    }
}
