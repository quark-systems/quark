//! Dial-in: a cloud node reaches its core instead of the core reaching it
//! (`docs/engine/remote-nodes.md`).
//!
//! A node on a private subnet has no carrier quarkd can start, so the relay
//! dials out: `quark-relay dial` opens one TCP connection to the core's node
//! port, sends a one-line JSON [`Knock`], reads a one-line [`Answer`], and
//! then speaks the ordinary relay frames over the same connection
//! ([`crate::server::serve_with`] on the node, [`crate::Link::over`] in
//! quarkd). When the link ends it dials again, backing off.
//!
//! The knock carries the node token the core gave it last time or, on a
//! node's first boot or after a stop, the one-time nonce the core put in
//! the instance's user data. The core answers with a fresh node token, which
//! the relay keeps in its token file; the core pushes renewals as
//! [`crate::frame::Kind::Token`] frames before the old one runs out.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::TcpStream;

use crate::frame::PROTOCOL;

/// The longest knock or answer line.
pub const MAX_LINE: u64 = 16 << 10;

/// The port workers reach quarkd on through a node's relay; a worker
/// host's `relay_port` must match it.
pub const DEFAULT_LISTEN_PORT: u16 = 47_311;

/// How long either side waits for the other's line.
pub const LINE_TIMEOUT: Duration = Duration::from_secs(15);

/// The node's first line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Knock {
    pub protocol: u32,
    /// The EC2 instance id (or another backend's machine id).
    pub instance: String,
    /// The node token from the last answer, if the node has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The one-time nonce from the instance's user data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
}

/// The core's answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Answer {
    pub ok: bool,
    /// A fresh node token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Why the core refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Answer {
    pub fn welcome(token: String) -> Self {
        Self {
            ok: true,
            token: Some(token),
            error: None,
        }
    }

    pub fn refuse(why: impl Into<String>) -> Self {
        Self {
            ok: false,
            token: None,
            error: Some(why.into()),
        }
    }
}

/// Read one JSON line, at most [`MAX_LINE`] bytes, within [`LINE_TIMEOUT`].
pub async fn read_line<T, R>(r: &mut R) -> std::io::Result<T>
where
    T: for<'de> Deserialize<'de>,
    R: AsyncBufRead + Unpin,
{
    let mut line = String::new();
    let n = tokio::time::timeout(LINE_TIMEOUT, (&mut *r).take(MAX_LINE).read_line(&mut line))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "no line in time"))??;
    if n == 0 || !line.ends_with('\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "no whole line",
        ));
    }
    serde_json::from_str(line.trim_end())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Write one JSON line.
pub async fn write_line<T: Serialize, W: AsyncWrite + Unpin>(
    w: &mut W,
    v: &T,
) -> std::io::Result<()> {
    let mut b = serde_json::to_vec(v).map_err(std::io::Error::other)?;
    b.push(b'\n');
    w.write_all(&b).await?;
    w.flush().await
}

/// Where a node learns who it is and whom to dial.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    pub instance: String,
    /// `host:port` of the core's node listener.
    pub core: Option<String>,
    pub nonce: Option<String>,
}

/// Parse the `#quark-node` user data quarkd writes:
///
/// ```text
/// #quark-node
/// CORE=core.quark.internal:8444
/// NONCE=…
/// ```
///
/// Anything else (a cloud-init script) yields nothing.
pub fn parse_user_data(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("#quark-node") {
        return (None, None);
    }
    let (mut core, mut nonce) = (None, None);
    for l in lines {
        match l.trim().split_once('=') {
            Some(("CORE", v)) if !v.is_empty() => core = Some(v.to_string()),
            Some(("NONCE", v)) if !v.is_empty() => nonce = Some(v.to_string()),
            _ => {}
        }
    }
    (core, nonce)
}

/// Read the instance id and user data from the EC2 instance metadata
/// service (IMDSv2) at `imds` (`169.254.169.254:80`).
pub async fn from_imds(imds: &str) -> std::io::Result<Identity> {
    let token = http(
        imds,
        "PUT",
        "/latest/api/token",
        &[("X-aws-ec2-metadata-token-ttl-seconds", "300")],
    )
    .await?
    .ok_or_else(|| std::io::Error::other("IMDS gave no session token"))?;
    let auth = [("X-aws-ec2-metadata-token", token.trim())];
    let instance = http(imds, "GET", "/latest/meta-data/instance-id", &auth)
        .await?
        .ok_or_else(|| std::io::Error::other("IMDS gave no instance id"))?;
    // No user data is a 404, not an error.
    let user_data = http(imds, "GET", "/latest/user-data", &auth)
        .await?
        .unwrap_or_default();
    let (core, nonce) = parse_user_data(&user_data);
    Ok(Identity {
        instance: instance.trim().to_string(),
        core,
        nonce,
    })
}

/// A bare HTTP/1.1 request to the link-local metadata service: the body on
/// 200, `None` on 404.
async fn http(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> std::io::Result<Option<String>> {
    let go = async {
        let mut s = TcpStream::connect(addr).await?;
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 0\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).await?;
        let mut buf = Vec::new();
        (&mut s).take(1 << 20).read_to_end(&mut buf).await?;
        Ok::<_, std::io::Error>(buf)
    };
    let buf = tokio::time::timeout(Duration::from_secs(5), go)
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "IMDS timed out"))??;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| std::io::Error::other("IMDS answered without headers"))?;
    let status = head.split_whitespace().nth(1).unwrap_or("");
    match status {
        "200" => {
            // Connection: close and no chunked encoding from IMDS.
            Ok(Some(body.to_string()))
        }
        "404" => Ok(None),
        s => Err(std::io::Error::other(format!(
            "IMDS answered {s} for {path}"
        ))),
    }
}

/// What `quark-relay dial` was told.
#[derive(Debug, Clone)]
pub struct DialConfig {
    /// The core's node listener; if `None`, the user data's `CORE=`.
    pub core: Option<String>,
    /// Workers' connections are accepted on `127.0.0.1:listen_port`.
    pub listen_port: u16,
    /// Where the node token lives between links and reboots.
    pub token_file: PathBuf,
    /// The metadata service; tests point it elsewhere.
    pub imds: String,
}

/// Dial the core for good: one link at a time, redialling with backoff.
pub async fn run(cfg: DialConfig) -> ! {
    let mut wait = Duration::from_secs(1);
    let mut ident: Option<Identity> = None;
    loop {
        if ident.is_none() {
            match from_imds(&cfg.imds).await {
                Ok(i) => ident = Some(i),
                Err(e) => tracing::warn!("instance metadata: {e}"),
            }
        }
        if let Some(i) = &ident {
            match once(&cfg, i).await {
                Ok(Outcome::Served) => wait = Duration::from_secs(1),
                Ok(Outcome::Refused(why)) => {
                    tracing::warn!("the core refused this node: {why}");
                    // A stale token: drop it. A spent nonce: the core will
                    // put a fresh one in the user data when it wakes us.
                    let _ = std::fs::remove_file(&cfg.token_file);
                    ident = None;
                }
                Err(e) => tracing::warn!("dial: {e}"),
            }
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(30));
    }
}

enum Outcome {
    Served,
    Refused(String),
}

async fn once(cfg: &DialConfig, ident: &Identity) -> std::io::Result<Outcome> {
    let core = cfg
        .core
        .clone()
        .or_else(|| ident.core.clone())
        .ok_or_else(|| {
            std::io::Error::other("no core to dial: pass --core or set CORE= in user data")
        })?;
    let token = read_token(&cfg.token_file);
    let knock = Knock {
        protocol: PROTOCOL,
        instance: ident.instance.clone(),
        nonce: if token.is_none() {
            ident.nonce.clone()
        } else {
            None
        },
        token,
    };
    let stream = TcpStream::connect(&core).await?;
    stream.set_nodelay(true)?;
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    write_line(&mut w, &knock).await?;
    let answer: Answer = read_line(&mut r).await?;
    if !answer.ok {
        return Ok(Outcome::Refused(answer.error.unwrap_or_default()));
    }
    if let Some(t) = &answer.token {
        write_token(&cfg.token_file, t);
    }
    tracing::info!(core = %core, "linked to the core");
    let file = cfg.token_file.clone();
    let on_token: crate::server::OnToken = Box::new(move |t| write_token(&file, &t));
    crate::server::serve_with(r, w, cfg.listen_port, Some(on_token)).await?;
    Ok(Outcome::Served)
}

fn read_token(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_token(p: &Path, t: &str) {
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("tmp");
    let ok = {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .and_then(|mut f| f.write_all(t.as_bytes()))
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&tmp, t)
        }
    };
    if ok.and_then(|_| std::fs::rename(&tmp, p)).is_err() {
        tracing::warn!("could not keep the node token in {}", p.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_data_is_ours_or_nothing() {
        let (c, n) = parse_user_data("#quark-node\nCORE=core.quark.internal:8444\nNONCE=abc\n");
        assert_eq!(c.as_deref(), Some("core.quark.internal:8444"));
        assert_eq!(n.as_deref(), Some("abc"));
        assert_eq!(parse_user_data("#!/bin/bash\nCORE=x\n"), (None, None));
        assert_eq!(parse_user_data(""), (None, None));
    }

    #[tokio::test]
    async fn a_line_too_long_or_unterminated_is_refused() {
        let long = format!("{{\"x\":\"{}\"}}\n", "a".repeat(MAX_LINE as usize));
        let mut r = BufReader::new(long.as_bytes());
        assert!(read_line::<serde_json::Value, _>(&mut r).await.is_err());
        let mut r = BufReader::new(&b"{\"ok\":true}"[..]);
        assert!(read_line::<Answer, _>(&mut r).await.is_err());
        let mut r = BufReader::new(&b"{\"ok\":true,\"token\":\"t\"}\n"[..]);
        assert_eq!(
            read_line::<Answer, _>(&mut r).await.unwrap(),
            Answer::welcome("t".into())
        );
    }

    #[tokio::test]
    async fn imds_v2_is_read() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let authed = req.contains("X-aws-ec2-metadata-token: tok");
                let (code, body) = if req.starts_with("PUT /latest/api/token") {
                    ("200 OK", "tok")
                } else if !authed {
                    ("401 Unauthorized", "")
                } else if req.starts_with("GET /latest/meta-data/instance-id") {
                    ("200 OK", "i-0abc")
                } else if req.starts_with("GET /latest/user-data") {
                    ("200 OK", "#quark-node\nCORE=c:1\nNONCE=n1\n")
                } else {
                    ("404 Not Found", "")
                };
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 {code}\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let i = from_imds(&addr).await.unwrap();
        assert_eq!(
            i,
            Identity {
                instance: "i-0abc".into(),
                core: Some("c:1".into()),
                nonce: Some("n1".into())
            }
        );
    }
}
