//! A Quark Cluster's worker host: the real `quark-relay accept` binary
//! serves each connection made to it as a link, the newest winning.

use std::time::Duration;

use quark_relay::Link;
use quark_runtime::Cmd;
use tokio::net::{TcpListener, TcpStream};

async fn connect(addr: &str) -> TcpStream {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match TcpStream::connect(addr).await {
            Ok(s) => return s,
            Err(e) if tokio::time::Instant::now() < deadline => {
                let _ = e;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("the relay never listened: {e}"),
        }
    }
}

#[tokio::test]
async fn each_connection_is_a_link_and_the_newest_wins() {
    // A free port for the relay to accept on.
    let addr = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().to_string()
    };
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let workers_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let mut relay = tokio::process::Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .args(["accept", "--listen", &addr, "--listen-port"])
        .arg(workers_port.to_string())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let s = connect(&addr).await;
    let (r, w) = s.into_split();
    let first = Link::over(r, w, upstream_addr, None, Vec::new())
        .await
        .unwrap();
    assert_eq!(first.listen_port(), workers_port);
    let out = first.exec(&Cmd::new(["echo", "one"])).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "one");

    // The gateway joins again (it restarted, or the core relinked): the old
    // link ends and the new one gets the same workers' port.
    let s = connect(&addr).await;
    let (r, w) = s.into_split();
    let second = Link::over(r, w, upstream_addr, None, Vec::new())
        .await
        .unwrap();
    assert_eq!(second.listen_port(), workers_port);
    let out = second.exec(&Cmd::new(["echo", "two"])).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "two");
    tokio::time::timeout(Duration::from_secs(10), first.closed())
        .await
        .expect("the older link stayed open");

    let _ = relay.kill().await;
}

#[test]
fn accept_listens_only_on_loopback() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .args(["accept", "--listen", "0.0.0.0:8445"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("loopback"));
}
