//! The relay's end, on the remote machine: `quark-relay serve`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quark_core::HostId;
use quark_runtime::{Cmd, Exec, LocalRuntime};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::frame::{self, b64, unb64, ExecRequest, ExecResult, Frame, Hello, Kind, PROTOCOL};

/// Bytes read from a worker's connection per `Data` frame.
const CHUNK: usize = 64 << 10;

type Conns = Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<Vec<u8>>>>>;

/// Serve one link: frames in on `input`, out on `output`, workers'
/// connections accepted on `127.0.0.1:listen_port` (0 picks a free port).
/// Returns when `input` ends, which is how the link closes.
pub async fn serve<R, W>(input: R, output: W, listen_port: u16) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_with(input, output, listen_port, None).await
}

/// What a dial-in relay does with a renewed node token.
pub type OnToken = Box<dyn Fn(String) + Send + Sync>;

/// [`serve`], also handing renewed node tokens to `on_token`.
pub async fn serve_with<R, W>(
    mut input: R,
    output: W,
    listen_port: u16,
    on_token: Option<OnToken>,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let listener = bind(listen_port).await?;
    let port = listener.local_addr()?.port();
    let (tx, mut rx) = mpsc::unbounded_channel::<Frame>();
    let writer = tokio::spawn(async move {
        let mut output = output;
        while let Some(f) = rx.recv().await {
            if frame::write(&mut output, &f).await.is_err() {
                break;
            }
        }
    });
    let _ = tx.send(Frame::json(
        0,
        Kind::Hello,
        &Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            listen_port: port,
        },
    ));

    let conns: Conns = Arc::default();
    let accept = tokio::spawn(accept_loop(listener, tx.clone(), conns.clone()));
    let runtime = Arc::new(LocalRuntime::new(HostId::from("relay")));

    let result = loop {
        // quarkd pings every PING_EVERY; a link this quiet is gone even if
        // the carrier never closed our stdin, and the port must be freed
        // for the next relay.
        let f = match tokio::time::timeout(crate::client::PING_DEAD, frame::read(&mut input)).await
        {
            Ok(Ok(Some(f))) => f,
            Ok(Ok(None)) => break Ok(()),
            Ok(Err(e)) => break Err(e),
            Err(_) => {
                break Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "nothing from quarkd; the link is gone",
                ))
            }
        };
        match f.kind {
            Kind::Exec => {
                let tx = tx.clone();
                let runtime = runtime.clone();
                tokio::spawn(async move {
                    let result = match f.parse::<ExecRequest>() {
                        Ok(req) => run(runtime.as_ref(), req).await,
                        Err(e) => ExecResult {
                            error: Some(format!("unreadable request: {e}")),
                            ..Default::default()
                        },
                    };
                    let _ = tx.send(Frame::json(f.chan, Kind::ExecDone, &result));
                });
            }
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
            Kind::Token => {
                if let (Some(f2), Ok(t)) = (&on_token, String::from_utf8(f.payload)) {
                    f2(t);
                }
            }
            _ => {}
        }
    };
    accept.abort();
    conns.lock().unwrap().clear();
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
    result
}

/// The listen port. A fixed port may still be held by the relay of a link
/// that just ended, which lets go once it notices; wait for it a while.
async fn bind(port: u16) -> std::io::Result<TcpListener> {
    let deadline = tokio::time::Instant::now() + BIND_WAIT;
    loop {
        match TcpListener::bind(("127.0.0.1", port)).await {
            Err(e)
                if port != 0
                    && e.kind() == std::io::ErrorKind::AddrInUse
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            other => return other,
        }
    }
}

/// Longest to wait for a fixed listen port to come free.
const BIND_WAIT: Duration = Duration::from_secs(20);

async fn run(runtime: &LocalRuntime, req: ExecRequest) -> ExecResult {
    let mut cmd = Cmd::new(req.argv).timeout(Duration::from_millis(req.timeout_ms.max(1)));
    cmd.env = req.env;
    cmd.cwd = req.cwd.map(Into::into);
    if let Some(s) = req.stdin {
        match unb64(&s) {
            Ok(b) => cmd.stdin = Some(b),
            Err(e) => {
                return ExecResult {
                    error: Some(format!("stdin: {e}")),
                    ..Default::default()
                }
            }
        }
    }
    match runtime.run(&cmd).await {
        Ok(out) => ExecResult {
            error: None,
            code: out.code,
            stdout: b64(&out.stdout),
            stderr: b64(&out.stderr),
        },
        Err(e) => ExecResult {
            error: Some(e.to_string()),
            ..Default::default()
        },
    }
}

async fn accept_loop(listener: TcpListener, tx: mpsc::UnboundedSender<Frame>, conns: Conns) {
    // Odd ids are the relay's.
    let next = AtomicU32::new(1);
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let chan = next.fetch_add(2, Ordering::Relaxed);
        let (mut rd, mut wr) = stream.into_split();
        let (ctx, mut crx) = mpsc::unbounded_channel::<Vec<u8>>();
        conns.lock().unwrap().insert(chan, ctx);
        let _ = tx.send(Frame::new(chan, Kind::Open, Vec::new()));
        // quarkd → worker.
        tokio::spawn(async move {
            while let Some(bytes) = crx.recv().await {
                if wr.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            let _ = wr.shutdown().await;
        });
        // Worker → quarkd.
        let tx = tx.clone();
        tokio::spawn(async move {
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
            // Half-close: the worker is done sending. Its write half closes
            // when quarkd's own Close arrives.
            let _ = tx.send(Frame::new(chan, Kind::Close, Vec::new()));
        });
    }
}
