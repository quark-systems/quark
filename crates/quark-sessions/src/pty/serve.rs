//! Serving a [`PtySupervisor`] on a Unix socket.

use std::time::Duration;

use quark_core::session::SessionBackend;
use quark_core::{CoreError, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use super::proto::{decode, Frame, Request, Response};
use super::PtySupervisor;

/// How often an attached connection is sent an empty frame when its
/// program is quiet. A viewer that went away is noticed only when a write to
/// it fails, so without this a quiet session (an idle agent, a waiting shell)
/// keeps every connection that ever attached to it open, one descriptor each,
/// until the supervisor runs out of them.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// Answers connections on `listener` until it fails. Each connection runs
/// on its own task, so a stuck viewer never holds up another.
pub async fn serve(listener: UnixListener, supervisor: PtySupervisor) -> std::io::Result<()> {
    serve_with(listener, supervisor, HEARTBEAT).await
}

/// [`serve`], checking attached viewers every `heartbeat`.
pub async fn serve_with(
    listener: UnixListener,
    supervisor: PtySupervisor,
    heartbeat: Duration,
) -> std::io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let supervisor = supervisor.clone();
        tokio::spawn(async move {
            if let Err(e) = connection(stream, supervisor, heartbeat).await {
                tracing::debug!(error = %e, "pty connection ended");
            }
        });
    }
}

async fn connection(
    stream: UnixStream,
    sup: PtySupervisor,
    heartbeat: Duration,
) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await? {
        let request = match serde_json::from_str::<Request>(&line) {
            Ok(r) => r,
            Err(e) => {
                send(
                    &mut write,
                    &Response::from(CoreError::Invalid(e.to_string())),
                )
                .await?;
                continue;
            }
        };
        if let Request::Attach { id } = request {
            let mut stream = match sup.attach(&id).await {
                Ok(s) => s,
                Err(e) => {
                    send(&mut write, &Response::from(e)).await?;
                    continue;
                }
            };
            send(&mut write, &Response::Done).await?;
            // The client shuts down its side after the request, so reads
            // can't tell a viewer that left from one still watching; a write
            // can. An empty frame is one clients skip.
            let mut tick = tokio::time::interval(heartbeat);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.reset();
            loop {
                tokio::select! {
                    out = stream.next() => match out {
                        Some(out) => send(&mut write, &Frame::from(out)).await?,
                        None => return Ok(()),
                    },
                    _ = tick.tick() => {
                        send(&mut write, &Frame::Bytes { data: String::new() }).await?;
                    }
                }
            }
        }
        let response = handle(&sup, request).await.unwrap_or_else(Response::from);
        send(&mut write, &response).await?;
    }
    Ok(())
}

async fn handle(sup: &PtySupervisor, request: Request) -> Result<Response> {
    Ok(match request {
        Request::Create { spec } => Response::Session(sup.create(&spec).await?),
        Request::Input { id, data } => {
            sup.input(&id, &decode(&data)?).await?;
            Response::Done
        }
        Request::Resize { id, size } => {
            sup.resize(&id, size).await?;
            Response::Done
        }
        Request::Snapshot { id } => sup.snapshot(&id).await?.into(),
        Request::Kill { id } => {
            sup.kill(&id).await?;
            Response::Done
        }
        Request::List => Response::Sessions(sup.list().await?),
        Request::Hello => Response::Hello {
            protocol: super::proto::PROTOCOL,
            version: env!("CARGO_PKG_VERSION").to_string(),
            build: super::BUILD.get().cloned().flatten(),
        },
        Request::Attach { .. } => unreachable!("handled by the connection"),
    })
}

async fn send<T: serde::Serialize>(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    value: &T,
) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    write.write_all(&line).await
}
