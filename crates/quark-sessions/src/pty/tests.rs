use std::time::Duration;

use quark_core::session::Output;

use super::*;

pub(crate) fn spec(argv: &[&str]) -> SessionSpec {
    SessionSpec {
        task: Some("t-1".into()),
        name: "w".into(),
        cwd: std::env::temp_dir(),
        argv: argv.iter().map(|s| s.to_string()).collect(),
        env: [("QUARK_TEST".to_string(), "hello".to_string())].into(),
        size: TermSize { cols: 40, rows: 10 },
        host: None,
    }
}

/// Reads the stream into a screen model until `want` shows up on it.
pub(crate) async fn read_until(
    stream: &mut Box<dyn OutputStream>,
    screen: &mut vt100::Parser,
    want: &str,
) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !screen.screen().contents().contains(want) {
            match stream.next().await {
                Some(Output::Bytes { data }) => screen.process(&data),
                other => panic!("stream ended before {want:?}: {other:?}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {want:?}: {:?}",
            screen.screen().contents()
        )
    });
}

#[tokio::test]
async fn runs_a_shell_and_streams_its_screen() {
    let sup = PtySupervisor::new();
    let info = sup.create(&spec(&["/bin/sh"])).await.unwrap();
    assert!(info.alive);
    assert_eq!(info.task, Some("t-1".into()));
    let mut stream = sup.attach(&info.id).await.unwrap();
    let mut screen = vt100::Parser::new(10, 40, 0);
    sup.input(&info.id, b"echo \"$QUARK_TEST $TERM\"\n")
        .await
        .unwrap();
    read_until(&mut stream, &mut screen, "hello xterm-256color").await;

    // A snapshot replayed into a fresh emulator shows the same screen as
    // the stream, once the stream has caught up with it.
    let snap = sup.snapshot(&info.id).await.unwrap();
    assert_eq!(snap.size, TermSize { cols: 40, rows: 10 });
    let mut fresh = vt100::Parser::new(10, 40, 0);
    fresh.process(&snap.bytes);
    let want = fresh.screen().contents();
    read_until(&mut stream, &mut screen, &want).await;
    assert_eq!(fresh.screen().contents(), screen.screen().contents());
    assert_eq!(
        fresh.screen().cursor_position(),
        screen.screen().cursor_position()
    );

    // A late viewer starts from a repaint of the current screen.
    let mut late = sup.attach(&info.id).await.unwrap();
    let mut late_screen = vt100::Parser::new(10, 40, 0);
    read_until(&mut late, &mut late_screen, "hello xterm-256color").await;

    sup.resize(&info.id, TermSize { cols: 60, rows: 20 })
        .await
        .unwrap();
    sup.input(&info.id, b"stty size\n").await.unwrap();
    read_until(&mut stream, &mut screen, "20 60").await;

    sup.input(&info.id, b"exit 3\n").await.unwrap();
    let code = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await {
                Some(Output::Exited { code }) => return code,
                Some(_) => {}
                None => panic!("stream ended without an exit"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(code, Some(3));
    assert!(stream.next().await.is_none());
    let listed = sup.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].alive);
    assert_eq!(listed[0].exit_code, Some(3));
    assert!(matches!(
        sup.input(&info.id, b"x").await,
        Err(CoreError::Refused(_))
    ));
    sup.kill(&info.id).await.unwrap();
    assert!(sup.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn input_after_an_early_exit_names_the_code_only() {
    let sup = PtySupervisor::new();
    let info = sup
        .create(&spec(&[
            "/bin/sh",
            "-c",
            "echo 'token sk-1234567890abcdefghij printed'; echo 'last useful line'; exit 3",
        ]))
        .await
        .unwrap();
    // Wait until the supervisor has recorded the exit.
    let mut stream = sup.attach(&info.id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await {
                Some(Output::Exited { code }) => return code,
                Some(_) => {}
                None => panic!("stream ended without an exit"),
            }
        }
    })
    .await
    .unwrap();
    let err = sup.input(&info.id, b"x").await.unwrap_err();
    assert!(matches!(err, CoreError::Refused(_)), "{err:?}");
    // The exit code is named; no screen text is carried in the
    // message, neither harmless lines nor secrets.
    let CoreError::Refused(msg) = err else {
        panic!("expected Refused, got {err:?}")
    };
    assert_eq!(msg, "the program has exited (exit code 3)");
    sup.kill(&info.id).await.unwrap();
}

/// The program sees the requested size from its first instruction, so the
/// terminal must be sized at spawn (macOS 27 refuses to size a pty master
/// before its program side is open).
#[tokio::test]
async fn sizes_the_terminal_at_spawn() {
    let sup = PtySupervisor::new();
    let info = sup
        .create(&spec(&["/bin/sh", "-c", "stty size; sleep 600"]))
        .await
        .unwrap();
    let mut stream = sup.attach(&info.id).await.unwrap();
    let mut screen = vt100::Parser::new(10, 40, 0);
    read_until(&mut stream, &mut screen, "10 40").await;
    sup.kill(&info.id).await.unwrap();
}

#[tokio::test]
async fn kill_ends_the_program() {
    let sup = PtySupervisor::new();
    let info = sup.create(&spec(&["sleep", "600"])).await.unwrap();
    let mut stream = sup.attach(&info.id).await.unwrap();
    sup.kill(&info.id).await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await {
                Some(Output::Exited { code }) => return code,
                Some(_) => {}
                None => panic!("stream ended without an exit"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(ended, Some(128 + 1), "SIGHUP");
    assert!(matches!(
        sup.snapshot(&info.id).await,
        Err(CoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn refuses_bad_specs() {
    let sup = PtySupervisor::new();
    let mut s = spec(&["/bin/sh"]);
    s.size = TermSize { cols: 1, rows: 10 };
    assert!(matches!(sup.create(&s).await, Err(CoreError::Invalid(_))));
    let s = spec(&["/definitely/not/a/program"]);
    assert!(matches!(sup.create(&s).await, Err(CoreError::Backend(_))));
    assert!(matches!(
        sup.attach(&SessionId("nope".into())).await,
        Err(CoreError::NotFound(_))
    ));
}

/// Killing one worker's scope ends only that session: the other session,
/// and the supervisor, keep running, and the scope unit is gone. Skipped
/// where systemd user scopes cannot be made.
#[tokio::test]
async fn killing_one_scope_leaves_the_other_session_running() {
    if !scope::available() {
        return;
    }
    let sup = PtySupervisor::new();
    let victim = sup.create(&spec(&["sleep", "600"])).await.unwrap();
    let survivor = sup.create(&spec(&["sleep", "600"])).await.unwrap();
    let unit = {
        let sessions = sup.inner.sessions.lock().unwrap();
        sessions
            .get(&victim.id)
            .and_then(|s| s.scope.clone())
            .expect("victim runs in a scope")
    };
    let status = std::process::Command::new("systemctl")
        .args(["--user", "kill", "--signal=KILL", &format!("{unit}.scope")])
        .status()
        .unwrap();
    assert!(status.success());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let listed = sup.list().await.unwrap();
            if let Some(v) = listed.iter().find(|s| s.id == victim.id) {
                if !v.alive {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("victim ends when its scope is killed");
    let listed = sup.list().await.unwrap();
    let survivor_info = listed.iter().find(|s| s.id == survivor.id).unwrap();
    assert!(survivor_info.alive, "the other session is untouched");
    // --collect removes the scope unit once its program is gone.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let out = std::process::Command::new("systemctl")
                .args([
                    "--user",
                    "show",
                    &format!("{unit}.scope"),
                    "-p",
                    "ActiveState",
                ])
                .output()
                .unwrap();
            if String::from_utf8_lossy(&out.stdout).contains("ActiveState=inactive") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("no empty scope is left behind");
    sup.kill(&survivor.id).await.unwrap();
}

/// Runs `argv` through a real scoped start, with the first
/// argument replaced by a program that writes the arguments it
/// received to a file, separated by NUL bytes. Returns them as
/// read back.
async fn scoped_start_arguments(
    dir: &std::path::Path,
    argv: &[String],
    env: std::collections::BTreeMap<String, String>,
    want: usize,
) -> Vec<String> {
    let program = dir.join("print-args");
    crate::test_helpers::write_script(
        &program,
        "#!/bin/sh\nout=$1; shift\nfor a in \"$@\"; do printf '%s\\0' \"$a\" >> \"$out\"; done\nsleep 600\n",
    );
    let out = dir.join("printed-args");
    let _ = std::fs::remove_file(&out);
    let mut full = vec![
        program.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    ];
    full.extend(argv.iter().cloned());
    let sup = PtySupervisor::new();
    let info = sup
        .create(&SessionSpec {
            task: Some("t-1".into()),
            name: "w".into(),
            cwd: std::env::temp_dir(),
            argv: full,
            env,
            size: TermSize { cols: 40, rows: 10 },
            host: None,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(bytes) = std::fs::read(&out) {
                let parts: Vec<String> = bytes
                    .split(|b| *b == 0)
                    .filter(|part| !part.is_empty())
                    .map(|part| String::from_utf8_lossy(part).into_owned())
                    .collect();
                if parts.len() == want {
                    sup.kill(&info.id).await.unwrap();
                    return parts;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the program to write its arguments")
}

/// A program started in a systemd scope receives its arguments
/// exactly as written. Skipped where systemd user scopes cannot
/// be made.
#[tokio::test]
async fn scoped_program_receives_its_arguments_as_written() {
    if !scope::available() {
        eprintln!(
            "SKIPPED scoped_program_receives_its_arguments_as_written: no systemd user scopes"
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut env: std::collections::BTreeMap<String, String> =
        [("QUARK_ARGV_NAME".to_string(), "made-up-value".to_string())].into();
    let argv: Vec<String> = [
        "${QUARK_ARGV_NAME}",
        "a${QUARK_ARGV_NAME}b",
        "$QUARK_ARGV_NAME",
        "x $QUARK_ARGV_NAME y",
        "$$",
        "a $$ b",
        "a${QUARK_ARGV_UNSET}b",
        "\\${X}",
        "say \"hi\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let got = scoped_start_arguments(dir.path(), &argv, env.clone(), argv.len()).await;
    assert_eq!(got, argv);
    // With the name unset, the arguments still arrive as written.
    env.remove("QUARK_ARGV_NAME");
    let argv = vec![
        "${QUARK_ARGV_NAME}".to_string(),
        "a${QUARK_ARGV_UNSET}b".to_string(),
    ];
    let got = scoped_start_arguments(dir.path(), &argv, env, argv.len()).await;
    assert_eq!(got, argv);
}

/// A viewer that leaves a quiet session is let go at the next heartbeat; a
/// [`PtyClient`] that stays (with its side shut down, as every client's is)
/// keeps streaming and never sees a heartbeat.
#[tokio::test]
async fn a_quiet_session_lets_go_of_viewers_that_left() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ptyd.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let sup = PtySupervisor::new();
    tokio::spawn(serve_with(listener, sup.clone(), Duration::from_millis(50)));
    // Silent until told otherwise.
    let info = sup.create(&spec(&["/bin/sh"])).await.unwrap();

    // Viewers that attach and go away, as a closed terminal or a restarted
    // quarkd does.
    for _ in 0..5 {
        let mut s = tokio::net::UnixStream::connect(&socket).await.unwrap();
        s.write_all(format!("{{\"op\":\"attach\",\"id\":\"{}\"}}\n", info.id.0).as_bytes())
            .await
            .unwrap();
        let mut lines = BufReader::new(s).lines();
        lines.next_line().await.unwrap().unwrap();
    }
    let client = PtyClient::new(&socket);
    let mut stream = client.attach(&info.id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while sup.viewers(&info.id).unwrap() != 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("viewers that left are let go");

    // Well past several heartbeats, the client that stayed still streams.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(sup.viewers(&info.id).unwrap(), 1);
    let mut screen = vt100::Parser::new(10, 40, 0);
    client.input(&info.id, b"echo still-here\n").await.unwrap();
    read_until(&mut stream, &mut screen, "still-here").await;
    sup.kill(&info.id).await.unwrap();
}
