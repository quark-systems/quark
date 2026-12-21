//! `quark-ptyd` as its own process: sessions outlive the client that
//! started them, as they must outlive a daemon crash.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{read_exit, read_until, short_dir, spec};
use quark_core::session::{SessionBackend, TermSize};
use quark_core::CoreError;
use quark_sessions::pty::PtyClient;

const PTYD: &str = env!("CARGO_BIN_EXE_quark-ptyd");

/// Stops the `quark-ptyd` serving `socket`, found by its unique socket path.
struct Stop<'a>(&'a Path);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        let _ = std::process::Command::new("pkill")
            .arg("-f")
            .arg(self.0)
            .status();
    }
}

#[tokio::test]
async fn sessions_outlive_the_client() {
    let dir = short_dir();
    let socket = dir.path().join("run").join("ptyd.sock");
    let _stop = Stop(&socket);

    let first = PtyClient::start(&socket, Path::new(PTYD)).await.unwrap();
    let info = first.create(&spec("w", &["/bin/sh"])).await.unwrap();
    first
        .input(&info.id, b"echo first-$((40+2))\n")
        .await
        .unwrap();
    {
        let mut stream = first.attach(&info.id).await.unwrap();
        let mut screen = vt100::Parser::new(24, 80, 0);
        read_until(&mut stream, &mut screen, "first-42").await;
    }
    // The daemon goes away mid-stream.
    drop(first);

    // A new one finds the supervisor already running and the session in it.
    let second = PtyClient::start(&socket, Path::new(PTYD)).await.unwrap();
    let listed = second.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, info.id);
    assert_eq!(listed[0].task, Some("t-1".into()));
    assert!(listed[0].alive);

    let mut stream = second.attach(&info.id).await.unwrap();
    let mut screen = vt100::Parser::new(24, 80, 0);
    read_until(&mut stream, &mut screen, "first-42").await;
    second
        .resize(
            &info.id,
            TermSize {
                cols: 100,
                rows: 30,
            },
        )
        .await
        .unwrap();
    let snap = second.snapshot(&info.id).await.unwrap();
    assert_eq!(
        snap.size,
        TermSize {
            cols: 100,
            rows: 30
        }
    );
    second.input(&info.id, b"exit 7\n").await.unwrap();
    assert_eq!(read_exit(&mut stream).await, Some(7));

    second.kill(&info.id).await.unwrap();
    assert!(matches!(
        second.snapshot(&info.id).await,
        Err(CoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn refuses_a_second_supervisor_and_reports_absence() {
    let dir = short_dir();
    let socket = dir.path().join("ptyd.sock");
    let _stop = Stop(&socket);

    assert!(matches!(
        PtyClient::new(&socket).list().await,
        Err(CoreError::Backend(_))
    ));
    PtyClient::start(&socket, Path::new(PTYD)).await.unwrap();
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(PTYD)
            .arg("--socket")
            .arg(&socket)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("another supervisor"));
    // The first one is still serving.
    assert!(PtyClient::new(&socket).list().await.unwrap().is_empty());
}

#[tokio::test]
async fn hello_names_the_protocol() {
    let dir = short_dir();
    let socket = dir.path().join("run").join("ptyd.sock");
    let _stop = Stop(&socket);

    let client = PtyClient::start(&socket, Path::new(PTYD)).await.unwrap();
    let hello = client.hello().await.unwrap();
    assert_eq!(hello.protocol, quark_sessions::pty::PROTOCOL);
    assert_eq!(hello.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
}

#[tokio::test]
async fn a_supervisor_from_before_hello_speaks_protocol_1() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    // Answers every request the way a 0.1.0 supervisor answers one it
    // can't parse.
    let dir = short_dir();
    let socket = dir.path().join("old.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(_)) = lines.next_line().await {
                let reply =
                    "{\"error\":{\"kind\":\"invalid\",\"message\":\"unknown variant `hello`\"}}\n";
                let _ = write.write_all(reply.as_bytes()).await;
            }
        }
    });

    let hello = PtyClient::new(&socket).hello().await.unwrap();
    assert_eq!(hello.protocol, 1);
    assert_eq!(hello.version, None);
}

/// Stops every `quark-ptyd` whose command line names `dir`.
struct StopAll<'a>(&'a Path);

impl Drop for StopAll<'_> {
    fn drop(&mut self) {
        let _ = std::process::Command::new("pkill")
            .arg("-f")
            .arg(self.0)
            .status();
    }
}

/// An update or rebuild: quarkd finds a supervisor of another build. Its
/// running session keeps running and stays reachable; new sessions start on
/// a fresh supervisor of the current build; the old one is stopped once its
/// sessions end.
#[tokio::test]
async fn a_new_build_gets_a_fresh_supervisor_and_the_old_one_drains() {
    use quark_sessions::pty::PtyPool;

    let dir = short_dir();
    let run = dir.path().join("run");
    let _stop = StopAll(dir.path());
    // Two builds of the supervisor: the same binary written twice.
    let old_bin = dir.path().join("old-ptyd");
    let new_bin = dir.path().join("new-ptyd");
    std::fs::copy(PTYD, &old_bin).unwrap();
    std::fs::copy(PTYD, &new_bin).unwrap();
    // Another test's spawn can fork while a copy is still open for writing;
    // until that child execs it holds the copy's write descriptor, and
    // starting the copy meanwhile fails with ETXTBSY ("Text file busy").
    let start = |bin: PathBuf| {
        let run = run.clone();
        async move {
            for _ in 0..50 {
                match PtyPool::start(&run, &bin, &[]).await {
                    Err(e) if e.to_string().contains("Text file busy") => {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await
                    }
                    r => return r.unwrap(),
                }
            }
            panic!("{} stayed busy", bin.display())
        }
    };

    let before = start(old_bin.clone()).await;
    let old_pid = before.current().pid().await.unwrap();
    let worker = before.create(&spec("w", &["/bin/sh"])).await.unwrap();
    drop(before);

    // The same build again: reused, nothing moved aside.
    let same = start(old_bin.clone()).await;
    assert_eq!(same.current().pid().await.unwrap(), old_pid);
    assert!(same.old_pids().is_empty());
    drop(same);

    let after = PtyPool::start_with_grace(&run, &new_bin, &[], Duration::ZERO)
        .await
        .unwrap();
    let new_pid = after.current().pid().await.unwrap();
    assert_ne!(new_pid, old_pid);
    assert_eq!(after.old_pids(), vec![old_pid]);
    assert!(run.join(format!("ptyd-old-{old_pid}.sock")).exists());

    // The running worker is untouched and still driven through the pool.
    let listed = after.list().await.unwrap();
    assert!(listed.iter().any(|s| s.id == worker.id && s.alive));
    after
        .input(&worker.id, b"echo kept-$((40+2))\n")
        .await
        .unwrap();
    let mut stream = after.attach(&worker.id).await.unwrap();
    let mut screen = vt100::Parser::new(24, 80, 0);
    read_until(&mut stream, &mut screen, "kept-42").await;
    drop(stream);

    // New sessions start on the current build.
    let fresh = after.create(&spec("w2", &["/bin/sh"])).await.unwrap();
    assert!(
        fresh.id.0.starts_with(&format!("pty-{new_pid}-")),
        "{fresh:?}"
    );

    // While the worker runs, the old supervisor stays.
    after.reap().await;
    assert_eq!(after.old_pids(), vec![old_pid]);

    // Once it ends, the old supervisor is stopped and its socket removed.
    after.input(&worker.id, b"exit\n").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            after.reap().await;
            if after.old_pids().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the old supervisor is stopped once nothing runs in it");
    assert!(!run.join(format!("ptyd-old-{old_pid}.sock")).exists());
    tokio::time::timeout(Duration::from_secs(5), async {
        while std::process::Command::new("kill")
            .args(["-0", &old_pid.to_string()])
            .status()
            .unwrap()
            .success()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the old supervisor's process exits");
    // The fresh one keeps serving.
    assert!(after.list().await.unwrap().iter().any(|s| s.id == fresh.id));

    // A later quarkd of the new build finds nothing to move aside.
    let later = start(new_bin.clone()).await;
    assert_eq!(later.current().pid().await.unwrap(), new_pid);
    assert!(later.old_pids().is_empty());
}
