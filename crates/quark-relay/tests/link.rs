//! A real relay over a local carrier: the `quark-relay` binary itself,
//! started as a child process the way `boxd machine exec` would start it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use quark_core::host::{Runtime, RuntimeKind};
use quark_core::HostId;
use quark_relay::{Link, RelayRuntime};
use quark_runtime::{Cmd, Exec, TmuxSessions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn carrier() -> Cmd {
    Cmd::new([env!("CARGO_BIN_EXE_quark-relay"), "serve"])
}

/// An upstream standing in for quarkd: echoes each connection back,
/// uppercased, until the client stops sending.
async fn upstream() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut all = Vec::new();
                s.read_to_end(&mut all).await.unwrap();
                s.write_all(&all.to_ascii_uppercase()).await.unwrap();
                s.shutdown().await.unwrap();
            });
        }
    });
    addr
}

/// A tiny HTTP server standing in for quarkd's worker routes: answers each
/// request with its body uppercased, without waiting for the client to stop
/// sending (real HTTP clients never half-close).
async fn http_upstream() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let body = loop {
                    let n = s.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                    let Some(end) = req.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&req[..end]).to_ascii_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if req.len() >= end + 4 + len {
                        break req[end + 4..end + 4 + len].to_ascii_uppercase();
                    }
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                s.write_all(head.as_bytes()).await.unwrap();
                s.write_all(&body).await.unwrap();
            });
        }
    });
    addr
}

#[tokio::test]
async fn an_http_worker_gets_its_answer_without_half_closing() {
    if std::process::Command::new("curl")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let link = Link::start(&carrier(), http_upstream().await)
        .await
        .unwrap();
    let out = link
        .exec(
            &Cmd::sh(
                "printf ping | curl -sS --max-time 10 --data-binary @- http://127.0.0.1:$1/",
                [link.listen_port().to_string()],
            )
            .timeout(Duration::from_secs(20)),
        )
        .await
        .unwrap();
    assert_eq!(out.stdout_str(), "PING", "{}", out.stderr_str());
}

#[tokio::test]
async fn commands_run_with_stdin_env_cwd_and_exit_codes() {
    let link = Link::start(&carrier(), upstream().await).await.unwrap();
    let dir = std::env::temp_dir();
    let out = link
        .exec(
            &Cmd::sh(
                "printf '%s:%s:' \"$Q\" \"$(pwd)\"; cat; echo oops >&2; exit 3",
                Vec::<String>::new(),
            )
            .env("Q", "v")
            .cwd(&dir)
            .stdin(b"in\x00put".to_vec()),
        )
        .await
        .unwrap();
    assert_eq!(out.code, Some(3));
    let pwd = std::fs::canonicalize(&dir).unwrap();
    assert_eq!(
        out.stdout,
        [format!("v:{}:", pwd.display()).as_bytes(), b"in\x00put"].concat()
    );
    assert_eq!(out.stderr_str(), "oops");
}

#[tokio::test]
async fn a_command_that_cannot_start_or_overruns_is_an_error() {
    let link = Link::start(&carrier(), upstream().await).await.unwrap();
    assert!(link.exec(&Cmd::new(["/no/such/program"])).await.is_err());
    let slow = Cmd::new(["sleep", "5"]).timeout(Duration::from_millis(300));
    assert!(link.exec(&slow).await.is_err());
}

#[tokio::test]
async fn many_commands_share_the_link_at_once() {
    let link = Link::start(&carrier(), upstream().await).await.unwrap();
    let runs = (0..20).map(|i| {
        let link = link.clone();
        async move {
            let out = link
                .exec(&Cmd::sh("sleep 0.$1; echo $1", [i.to_string()]))
                .await
                .unwrap();
            assert_eq!(out.stdout_str().trim(), i.to_string());
        }
    });
    futures_join(runs).await;
}

async fn futures_join<F: std::future::Future<Output = ()> + Send + 'static>(
    fs: impl Iterator<Item = F>,
) {
    let handles: Vec<_> = fs.map(tokio::spawn).collect();
    for h in handles {
        h.await.unwrap();
    }
}

#[tokio::test]
async fn workers_reach_quarkd_through_the_listen_port() {
    let link = Link::start(&carrier(), upstream().await).await.unwrap();
    let port = link.listen_port();
    assert_ne!(port, 0);
    // Two workers at once, one with more than a frame's chunk of data.
    let big = vec![b'a'; 200_000];
    let a = {
        let big = big.clone();
        tokio::spawn(async move {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            s.write_all(&big).await.unwrap();
            s.shutdown().await.unwrap();
            let mut back = Vec::new();
            s.read_to_end(&mut back).await.unwrap();
            back
        })
    };
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(b"hello").await.unwrap();
    s.shutdown().await.unwrap();
    let mut back = Vec::new();
    s.read_to_end(&mut back).await.unwrap();
    assert_eq!(back, b"HELLO");
    assert_eq!(a.await.unwrap(), big.to_ascii_uppercase());
}

#[tokio::test]
async fn closing_ends_the_link_and_commands_fail_fast() {
    let link = Link::start(&carrier(), upstream().await).await.unwrap();
    let rt = RelayRuntime::new(HostId::from("m1"), RuntimeKind::Hosted, link.clone());
    assert!(matches!(
        rt.health().await.unwrap(),
        quark_core::host::Health::Healthy
    ));
    link.close();
    tokio::time::timeout(Duration::from_secs(5), link.closed())
        .await
        .expect("link should end");
    assert!(rt.run(&Cmd::new(["true"])).await.is_err());
    assert!(matches!(
        rt.health().await.unwrap(),
        quark_core::host::Health::Unreachable { .. }
    ));
}

#[tokio::test]
async fn a_carrier_that_is_not_a_relay_is_refused() {
    let err = Link::start(&Cmd::new(["sh", "-c", "echo nope"]), upstream().await)
        .await
        .err()
        .expect("no hello");
    assert!(err.to_string().contains("hello"), "{err}");
}

#[tokio::test]
async fn tmux_sessions_run_over_the_relay() {
    if std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_err()
    {
        return;
    }
    let link = Link::start(&carrier(), upstream().await).await.unwrap();
    let rt: Arc<dyn Exec> = Arc::new(RelayRuntime::new(
        HostId::from("m1"),
        RuntimeKind::Hosted,
        link,
    ));
    let socket = format!("quark-relay-test-{}", std::process::id());
    let sessions = TmuxSessions::with_socket(rt.clone(), socket.clone());
    use quark_core::session::{SessionBackend, SessionSpec};
    let info = sessions
        .create(&SessionSpec {
            task: None,
            name: "relaytest".into(),
            cwd: std::env::temp_dir(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                "echo relayed-$((40+2)); sleep 30".into(),
            ],
            env: Default::default(),
            size: Default::default(),
            host: None,
        })
        .await
        .unwrap();
    let mut seen = String::new();
    for _ in 0..50 {
        let snap = sessions.snapshot(&info.id).await.unwrap();
        seen = String::from_utf8_lossy(&snap.bytes).into_owned();
        if seen.contains("relayed-42") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    sessions.kill(&info.id).await.unwrap();
    let _ = rt
        .run(&Cmd::new(["tmux", "-L", &socket, "kill-server"]))
        .await;
    assert!(seen.contains("relayed-42"), "{seen}");
}

/// Against a real machine: set `QUARK_RELAY_CARRIER` to the carrier, such
/// as `boxd machine exec m --region nyc -- /home/boxd/quark-relay serve`
/// (split on spaces). Skipped otherwise.
#[tokio::test]
async fn live_carrier() {
    let Ok(line) = std::env::var("QUARK_RELAY_CARRIER") else {
        return;
    };
    let started = std::time::Instant::now();
    let link = Link::start(&Cmd::new(line.split_whitespace()), http_upstream().await)
        .await
        .unwrap();
    eprintln!(
        "link up in {:?}, relay {}",
        started.elapsed(),
        link.version()
    );
    let out = link.exec(&Cmd::new(["uname", "-a"])).await.unwrap();
    eprintln!("uname: {}", out.stdout_str().trim());
    let t = std::time::Instant::now();
    for _ in 0..20 {
        link.exec(&Cmd::new(["true"])).await.unwrap();
    }
    eprintln!("20 sequential commands: {:?}", t.elapsed());
    let out = link
        .exec(&Cmd::new(["cat"]).stdin(vec![7u8; 1_000_000]))
        .await
        .unwrap();
    assert_eq!(out.stdout, vec![7u8; 1_000_000]);
    // A worker on the machine reaching quarkd through the listen port.
    let port = link.listen_port().to_string();
    let out = link
        .exec(&Cmd::sh(
            "printf ping | curl -sS --max-time 20 --data-binary @- http://127.0.0.1:$1/",
            [port],
        ))
        .await
        .unwrap();
    eprintln!("worker -> quarkd: {:?}", out.stdout_str());
    assert_eq!(out.stdout_str(), "PING", "{}", out.stderr_str());
}

#[tokio::test]
async fn prepare_trusts_a_claude_workers_folder_on_the_host() {
    let link = Link::start(&carrier(), upstream().await).await.unwrap();
    let config = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let manifest = quark_harness::builtin()
        .iter()
        .find(|m| {
            m.hooks
                .as_ref()
                .is_some_and(|h| h.install == "claude-settings")
        })
        .expect("a Claude Code manifest")
        .as_ref()
        .clone();
    let req = quark_relay::prepare::Request {
        manifest,
        folder: folder.path().to_path_buf(),
        env: [(
            "CLAUDE_CONFIG_DIR".to_string(),
            config.path().to_string_lossy().into_owned(),
        )]
        .into(),
    };
    let out = link
        .exec(
            &Cmd::new([env!("CARGO_BIN_EXE_quark-relay"), "prepare"])
                .stdin(serde_json::to_vec(&req).unwrap()),
        )
        .await
        .unwrap();
    let answer: quark_relay::prepare::Answer =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert_eq!(answer.error, None);
    let state = std::fs::read_to_string(config.path().join(".claude.json")).unwrap();
    assert!(state.contains("hasTrustDialogAccepted"), "{state}");
    assert!(state.contains("hasCompletedOnboarding"), "{state}");
}

#[tokio::test]
async fn a_fixed_listen_port_is_taken_over_by_the_next_link() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let carrier = Cmd::new([
        env!("CARGO_BIN_EXE_quark-relay").to_string(),
        "serve".into(),
        "--listen-port".into(),
        port.to_string(),
    ]);
    let up = upstream().await;
    let first = Link::start(&carrier, up).await.unwrap();
    assert_eq!(first.listen_port(), port);
    // The next link starts while the first still holds the port.
    let next = {
        let carrier = carrier.clone();
        tokio::spawn(async move { Link::start(&carrier, up).await })
    };
    tokio::time::sleep(Duration::from_millis(700)).await;
    first.close();
    let next = next.await.unwrap().unwrap();
    assert_eq!(next.listen_port(), port);
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(b"again").await.unwrap();
    s.shutdown().await.unwrap();
    let mut back = Vec::new();
    s.read_to_end(&mut back).await.unwrap();
    assert_eq!(back, b"AGAIN");
}
