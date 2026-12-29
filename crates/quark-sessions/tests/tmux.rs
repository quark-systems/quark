//! [`TmuxBackend`] against a real private tmux server. Skipped when tmux is
//! not installed.

mod common;

use common::{read_exit, read_until, short_dir, spec};
use quark_core::session::{SessionBackend, TermSize};
use quark_core::CoreError;
use quark_sessions::tmux::server::{Server, WindowSpec};
use quark_sessions::tmux::TmuxBackend;

/// Descendants of `root` by pid, from the parent ids of the
/// processes the test's own session started.
fn descendants(root: u32) -> Vec<u32> {
    let mut parent: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_str().unwrap_or("").parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some(rest) = stat.rsplit_once(')') {
            if let Some(ppid) = rest
                .1
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
            {
                parent.insert(pid, ppid);
            }
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        for (child, ppid) in &parent {
            if *ppid == pid {
                out.push(*child);
                stack.push(*child);
            }
        }
    }
    out
}

fn argv(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| {
            b.split(|x| *x == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Kills this test's private tmux server, also on a panic.
struct ServerGuard(Server);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let server = self.0.clone();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move { server.kill().await });
        });
        let _ = handle.join();
    }
}

#[tokio::test]
async fn list_reports_the_pane_pid_and_its_serve_child() {
    if !tmux_installed() {
        eprintln!("tmux is not installed; skipping");
        return;
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        list_reports_the_pane_pid_and_its_serve_child_inner(),
    )
    .await
    .expect("timed out waiting for the pane pid and its serve child");
}

async fn list_reports_the_pane_pid_and_its_serve_child_inner() {
    let dir = short_dir();
    let bindir = dir.path().join("bin");
    std::fs::create_dir_all(&bindir).unwrap();
    // A stand-in `opencode` whose `serve --stdio` sleeps.
    let fake = bindir.join("opencode");
    // Stay alive as the `serve` process (an `exec` would erase
    // the argv the check looks for).
    std::fs::write(
        &fake,
        "#!/bin/sh\nif [ \"$1\" = serve ]; then sleep 30; fi\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let parent = dir.path().join("parent.sh");
    std::fs::write(
        &parent,
        format!(
            "#!/bin/sh\n\"{}\" serve --stdio --port 0 &\nwait\n",
            fake.display()
        ),
    )
    .unwrap();
    let server = Server::new("tmux", dir.path().join("tmux").join("quark")).unwrap();
    let _guard = ServerGuard(server.clone());
    let tmux = TmuxBackend::new(server.clone());
    let mut s = spec("worker-pid", &["sh", parent.to_str().unwrap()]);
    let path = std::env::var("PATH").unwrap_or_default();
    s.env
        .insert("PATH".to_string(), format!("{}:{}", bindir.display(), path));
    let info = tmux.create(&s).await.unwrap();
    let root = info.pid.expect("the pane pid");
    // Present: a descendant runs `serve --stdio`.
    let mut serve = None;
    for _ in 0..50 {
        serve = descendants(root).into_iter().find(|pid| {
            let a = argv(*pid);
            a.iter().any(|x| x.ends_with("opencode"))
                && a.iter().any(|x| x == "serve")
                && a.iter().any(|x| x == "--stdio")
        });
        if serve.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let serve = serve.expect("no serve --stdio descendant appeared");
    assert_eq!(
        tmux.list()
            .await
            .unwrap()
            .into_iter()
            .find(|x| x.id == info.id)
            .map(|x| x.pid),
        Some(Some(root))
    );
    // Stop only that saved descendant, while the root still runs.
    assert!(std::fs::metadata(format!("/proc/{root}")).is_ok());
    assert!(descendants(root).contains(&serve));
    std::process::Command::new("kill")
        .args(["-TERM", &serve.to_string()])
        .status()
        .unwrap();
    // Gone: no serve child of the saved root remains.
    for _ in 0..50 {
        if !descendants(root).into_iter().any(|pid| {
            let a = argv(pid);
            a.iter().any(|x| x.ends_with("opencode"))
                && a.iter().any(|x| x == "serve")
                && a.iter().any(|x| x == "--stdio")
        }) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!descendants(root).into_iter().any(|pid| {
        let a = argv(pid);
        a.get(1).is_some_and(|x| x == "serve") && a.iter().any(|x| x == "--stdio")
    }));
    // The parent exits with its child; killing is best effort.
    let _ = tmux.kill(&info.id).await;
}

fn tmux_installed() -> bool {
    std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[tokio::test]
async fn drives_sessions_and_finds_them_after_a_restart() {
    if !tmux_installed() {
        eprintln!("tmux is not installed; skipping");
        return;
    }
    let dir = short_dir();
    let server = Server::new("tmux", dir.path().join("tmux").join("quark")).unwrap();
    let tmux = TmuxBackend::new(server.clone());

    let info = tmux.create(&spec("worker-1", &["/bin/sh"])).await.unwrap();
    assert!(info.id.0.starts_with('%'));
    let mut stream = tmux.attach(&info.id).await.unwrap();
    let mut screen = vt100::Parser::new(24, 80, 0);
    tmux.input(&info.id, b"echo tmux-$((40+2))\n")
        .await
        .unwrap();
    read_until(&mut stream, &mut screen, "tmux-42").await;

    let snap = tmux.snapshot(&info.id).await.unwrap();
    assert_eq!(snap.size, TermSize { cols: 80, rows: 24 });
    let mut fresh = vt100::Parser::new(24, 80, 0);
    fresh.process(&snap.bytes);
    assert!(fresh.screen().contents().contains("tmux-42"));

    tmux.resize(
        &info.id,
        TermSize {
            cols: 100,
            rows: 30,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        tmux.snapshot(&info.id).await.unwrap().size,
        TermSize {
            cols: 100,
            rows: 30
        }
    );

    // A daemon restart: a fresh backend on the same server finds the session
    // and the task it runs for.
    tmux.detach_all();
    let again = TmuxBackend::new(server.clone());
    let found = again
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == info.id)
        .expect("session survives");
    assert_eq!(found.name, "worker-1");
    assert_eq!(found.task, Some("t-1".into()));

    let mut stream = again.attach(&info.id).await.unwrap();
    let mut screen = vt100::Parser::new(30, 100, 0);
    read_until(&mut stream, &mut screen, "tmux-42").await;
    again.kill(&info.id).await.unwrap();
    assert_eq!(read_exit(&mut stream).await, None);
    assert!(matches!(
        again.snapshot(&info.id).await,
        Err(CoreError::NotFound(_))
    ));
    server.kill().await;
}

/// A window started while a control client is attached keeps the default
/// size, not the 80x24 tmux assumes for a client with no terminal. On tmux
/// 3.2 `window-size latest` sizes a new window from the attached client;
/// `start_window` resizes it to `default-size` after creating it.
#[tokio::test]
async fn a_window_started_beside_a_control_client_keeps_the_default_size() {
    if !tmux_installed() {
        eprintln!("tmux is not installed; skipping");
        return;
    }
    let dir = short_dir();
    let server = Server::new("tmux", dir.path().join("tmux").join("quark")).unwrap();
    let first = WindowSpec {
        name: "first".into(),
        argv: vec!["sleep".into(), "600".into()],
        ..WindowSpec::default()
    };
    server.start_window(&first).await.unwrap();

    // A control client, as the hub's rescan leaves attached, held open for
    // the whole test: the size bug only shows while it is attached.
    let mut client = std::process::Command::new("tmux")
        .arg("-u")
        .arg("-S")
        .arg(server.socket())
        .args(["-C", "attach-session", "-f", "ignore-size", "-t", "$0"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        client.try_wait().unwrap().is_none(),
        "control client exited"
    );

    let second = WindowSpec {
        name: "second".into(),
        argv: vec!["sleep".into(), "600".into()],
        ..WindowSpec::default()
    };
    server.start_window(&second).await.unwrap();
    let panes = server.list_panes().await.unwrap();
    let second = panes
        .iter()
        .find(|p| p.target == "quark:second")
        .expect("second window listed");
    assert_eq!((second.cols, second.rows), (120, 36));
    let _ = client.kill();
    server.kill().await;
}

/// A pane that outlives its program (here `remain-on-exit`; also a missed
/// SIGCHLD) is listed as ended, with its exit code, so the supervisor
/// relaunches its worker.
#[tokio::test]
async fn a_pane_whose_program_ended_is_not_alive() {
    if !tmux_installed() {
        eprintln!("tmux is not installed; skipping");
        return;
    }
    let dir = short_dir();
    let server = Server::new("tmux", dir.path().join("tmux").join("quark")).unwrap();
    let tmux = TmuxBackend::new(server.clone());

    let info = tmux
        .create(&spec("worker-1", &["/bin/sh", "-c", "read x; exit 3"]))
        .await
        .unwrap();
    server
        .run(&["set-option", "-w", "-t", &info.id.0, "remain-on-exit", "on"])
        .await
        .unwrap();
    let listed = |tmux: TmuxBackend, id| async move {
        tmux.list()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.id == id)
            .unwrap()
    };
    assert!(listed(tmux.clone(), info.id.clone()).await.alive);

    tmux.input(&info.id, b"\r").await.unwrap();
    let mut ended = None;
    for _ in 0..100 {
        let s = listed(tmux.clone(), info.id.clone()).await;
        if !s.alive {
            ended = Some(s);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let ended = ended.expect("the pane reads as ended");
    assert_eq!(ended.exit_code, Some(3));
    server.kill().await;
}

/// Closing the last window ends the server, which answers with errors while
/// it goes. A listing then reads as no panes, and a new window starts. Many
/// servers at once make the gap long enough to hit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lists_and_starts_again_while_the_server_is_stopping() {
    if !tmux_installed() {
        eprintln!("tmux is not installed; skipping");
        return;
    }
    let mut servers = tokio::task::JoinSet::new();
    for _ in 0..16 {
        servers.spawn(async {
            let dir = short_dir();
            let server = Server::new("tmux", dir.path().join("tmux").join("quark")).unwrap();
            let only = WindowSpec {
                name: "only".into(),
                argv: vec!["sleep".into(), "600".into()],
                ..WindowSpec::default()
            };
            for round in 0..20 {
                let target = server
                    .start_window(&only)
                    .await
                    .unwrap_or_else(|e| panic!("round {round}: {e}"));
                server.run(&["kill-window", "-t", &target]).await.unwrap();
                let panes = server.list_panes().await;
                assert!(
                    matches!(&panes, Ok(p) if p.is_empty()),
                    "round {round}: {panes:?}"
                );
            }
        });
    }
    while let Some(done) = servers.join_next().await {
        done.unwrap();
    }
}
