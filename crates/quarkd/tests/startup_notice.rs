//! A second quarkd that fails to start must not disturb the running
//! one's startup-notice files: `startup_notice::begin` runs only
//! after both listeners are bound.

use std::io::{BufRead, Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Starts quarkd on port 0 and returns the port it bound, read from its
/// log: taking a free port first and handing the number over races, since
/// another process can claim it in between.
fn spawn_quarkd(home: &std::path::Path) -> (Child, u16) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_quarkd"))
        .arg("--home")
        .arg(home)
        .args(["--engine", "stub", "--listen", "127.0.0.1:0"])
        .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        assert!(
            Instant::now() < deadline,
            "quarkd did not log its bound port in 90 s"
        );
        let mut line = String::new();
        match out.read_line(&mut line) {
            Ok(0) => panic!("quarkd exited before logging its bound port"),
            Ok(_) if line.contains("quarkd listening") => {
                let addr = line
                    .split(|c: char| c.is_whitespace())
                    .find_map(|field| field.strip_prefix("addr="))
                    .unwrap_or_else(|| panic!("no addr= in log line: {line}"));
                return (child, addr.rsplit(':').next().unwrap().parse().unwrap());
            }
            Ok(_) => {}
            Err(e) => panic!("reading quarkd output: {e}"),
        }
    }
}

fn healthy(port: u16) -> bool {
    let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    s.set_read_timeout(Some(Duration::from_millis(1000)))
        .unwrap();
    if s.write_all(
        format!("GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )
    .is_err()
    {
        return false;
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 256];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.starts_with(b"HTTP/1.1 200") {
                    return true;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).starts_with("HTTP/1.1 200")
}

fn snapshot(home: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    [
        "previous-run.json",
        "clean-shutdown",
        "last-stop-result",
        "startup-notice.json",
    ]
    .iter()
    .map(|n| (n.to_string(), std::fs::read(home.join(n)).ok()))
    .collect()
}

#[test]
fn a_second_quarkd_that_fails_to_bind_leaves_the_notice_files_alone() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    // The previous run ended in an oom-kill, recorded by ExecStopPost.
    std::fs::write(
        home.join("previous-run.json"),
        // This build's version: another one would read as an update, not a crash.
        format!(
            r#"{{"started_at":"2026-12-26T10:00:00Z","version":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .unwrap();
    std::fs::write(home.join("last-stop-result"), "oom-kill").unwrap();

    struct KillOnDrop(Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let (first_child, port) = spawn_quarkd(home);
    let first = KillOnDrop(first_child);
    let deadline = Instant::now() + Duration::from_secs(90);
    while !healthy(port) {
        assert!(
            Instant::now() < deadline,
            "first quarkd did not answer on {port}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    // The first start legitimately consumed the previous run's files
    // and wrote its own marker and notice.
    let before = snapshot(home);
    assert!(before[0].1.is_some(), "first start wrote a marker");
    assert!(before[3].1.is_some(), "first start wrote a kill notice");

    // A second start on the same home and port fails to bind.
    let mut second = Command::new(env!("CARGO_BIN_EXE_quarkd"))
        .arg("--home")
        .arg(home)
        .args(["--engine", "stub", "--listen", &format!("127.0.0.1:{port}")])
        .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let status = second.wait().unwrap();
    assert!(
        !status.success(),
        "second quarkd should have failed to bind"
    );

    assert_eq!(snapshot(home), before, "failed start touched the files");
    drop(first);
}
