//! Dial-in end to end: the real `quark-relay dial` binary, a fake metadata
//! service, and a fake core that checks the knock and links over the same
//! TCP connection.

use std::net::SocketAddr;
use std::time::Duration;

use quark_relay::dial::{read_line, write_line, Answer, Knock};
use quark_relay::Link;
use quark_runtime::Cmd;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn imds(user_data: &'static str) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = if req.starts_with("PUT /latest/api/token") {
                "tok"
            } else if req.starts_with("GET /latest/meta-data/instance-id") {
                "i-0node"
            } else if req.starts_with("GET /latest/user-data") {
                user_data
            } else {
                ""
            };
            let _ = s
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        }
    });
    addr
}

#[tokio::test]
async fn a_node_dials_in_trades_its_nonce_and_keeps_renewed_tokens() {
    let core = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core_addr = core.local_addr().unwrap();
    let user_data: &'static str =
        Box::leak(format!("#quark-node\nCORE={core_addr}\nNONCE=first-boot\n").into_boxed_str());
    let imds = imds(user_data).await;
    let dir = tempfile::tempdir().unwrap();
    let token_file = dir.path().join("node-token");
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();

    let mut node = tokio::process::Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .args(["dial", "--listen-port", "0", "--token-file"])
        .arg(&token_file)
        .env("QUARK_IMDS", imds.to_string())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // First knock: no token yet, so the nonce. Refuse it once to see the
    // node try again.
    let (s, _) = tokio::time::timeout(Duration::from_secs(10), core.accept())
        .await
        .unwrap()
        .unwrap();
    let (r, mut w) = s.into_split();
    let mut r = BufReader::new(r);
    let knock: Knock = read_line(&mut r).await.unwrap();
    assert_eq!(knock.instance, "i-0node");
    assert_eq!(knock.nonce.as_deref(), Some("first-boot"));
    assert!(knock.token.is_none());
    write_line(&mut w, &Answer::refuse("not yet"))
        .await
        .unwrap();
    drop((r, w));

    // Second knock: welcome it with a token and link.
    let (s, _) = tokio::time::timeout(Duration::from_secs(10), core.accept())
        .await
        .unwrap()
        .unwrap();
    let (r, mut w) = s.into_split();
    let mut r = BufReader::new(r);
    let knock: Knock = read_line(&mut r).await.unwrap();
    assert_eq!(knock.nonce.as_deref(), Some("first-boot"));
    write_line(&mut w, &Answer::welcome("tok-1".into()))
        .await
        .unwrap();
    let link = Link::over(r, w, upstream_addr, None, Vec::new())
        .await
        .unwrap();

    let out = link.exec(&Cmd::new(["echo", "hello"])).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello");
    assert_eq!(std::fs::read_to_string(&token_file).unwrap(), "tok-1");

    // A renewal lands in the token file.
    link.send_token("tok-2").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(&token_file).unwrap_or_default() != "tok-2" {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the renewed token never landed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Close the link: the node redials with its token, not the nonce.
    link.close();
    let (s, _) = tokio::time::timeout(Duration::from_secs(10), core.accept())
        .await
        .unwrap()
        .unwrap();
    let (r, _w) = s.into_split();
    let mut r = BufReader::new(r);
    let knock: Knock = read_line(&mut r).await.unwrap();
    assert_eq!(knock.token.as_deref(), Some("tok-2"));
    assert!(knock.nonce.is_none());

    drop(upstream);
    let _ = node.kill().await;
}
