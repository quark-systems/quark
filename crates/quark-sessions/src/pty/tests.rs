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
                Some(Output::Exited { .. }) => {
                    panic!("the session exited before {want:?} showed up")
                }
                None => panic!("the stream ended before {want:?} showed up"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {want:?} to show up"));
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

/// A real bwrap started with the Sandbox flags (see `base()` in
/// quark-isolation), running `/bin/sleep 60`, through `create`.
#[cfg(target_os = "linux")]
fn sandbox_sleep_argv() -> Vec<String> {
    [
        "/usr/bin/bwrap",
        "--die-with-parent",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--ro-bind",
        "/",
        "/",
        "--dev-bind",
        "/dev",
        "/dev",
        "--proc",
        "/proc",
        "--",
        "/bin/sleep",
        "60",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[cfg(target_os = "linux")]
fn bwrap_can_start() -> bool {
    let mut argv = sandbox_sleep_argv();
    // The probe shape from quark-isolation: only the base flags, running
    // `true`, with networking unshared.
    argv.insert(argv.len() - 3, "--unshare-net".into());
    argv.truncate(argv.len() - 2);
    argv.extend(["/bin/true".into()]);
    std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `--die-with-parent` is tied to the thread that started bwrap, so a
/// program started on a short-lived blocking thread dies when that
/// thread ends. The session's own thread must outlive the program.
#[test]
#[cfg(target_os = "linux")]
fn sandbox_program_survives_the_starting_thread_ending() {
    if !bwrap_can_start() {
        eprintln!("skipping: bwrap cannot start here");
        return;
    }
    survive_case(sandbox_sleep_argv()).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn setpriv_program_survives_the_starting_thread_ending() {
    if !setpriv_has_pdeathsig() {
        eprintln!("skipping: setpriv or its --pdeathsig option is missing");
        return;
    }
    survive_case(setpriv_sleep_argv()).unwrap();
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

#[cfg(target_os = "linux")]
static INNER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Runs one inner case in a fresh test process, so the
/// `systemd-run`-missing variant probes `scope::available()` without
/// `systemd-run` on PATH, unpoisoned by any earlier case in this
/// process. Serialised: few sandboxes at once.
#[cfg(target_os = "linux")]
fn run_inner(case: &str, no_systemd: bool) {
    let _guard = INNER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "pty::tests::sandbox_inner_case",
        "--exact",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("QUARK_PTY_INNER", "1")
    .env("QUARK_PTY_INNER_CASE", case);
    if no_systemd {
        cmd.env("QUARK_PTY_INNER_NO_SYSTEMD", "1");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "inner case {case} (no_systemd={no_systemd}) failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains(&format!("ran {case}")),
        "inner case {case} (no_systemd={no_systemd}) did not run: {combined}"
    );
}

/// The same kernel mechanism as bwrap's `--die-with-parent`, without
/// a sandbox: `setpriv` sets the parent death signal to SIGKILL
/// before exec'ing `/bin/sleep 60`.
#[cfg(target_os = "linux")]
fn setpriv_sleep_argv() -> Vec<String> {
    [
        "/usr/bin/setpriv",
        "--pdeathsig",
        "KILL",
        "--",
        "/bin/sleep",
        "60",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[cfg(target_os = "linux")]
fn setpriv_has_pdeathsig() -> bool {
    // Absolute, like `setpriv_sleep_argv`: the inner case empties
    // PATH before calling this, so a lookup on PATH would miss.
    std::process::Command::new("/usr/bin/setpriv")
        .arg("--help")
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout).contains("--pdeathsig")
                || String::from_utf8_lossy(&out.stderr).contains("--pdeathsig")
        })
        .unwrap_or(false)
}

/// The body of the main test, shared with the inner cases.
#[cfg(target_os = "linux")]
fn survive_case(argv: Vec<String>) -> std::result::Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_keep_alive(Duration::from_millis(200))
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let sup = PtySupervisor::new();
        let mut s = spec(&[]);
        s.argv = argv;
        let info = sup.create(&s).await.map_err(|e| format!("create: {e:?}"))?;
        let mut stream = sup
            .attach(&info.id)
            .await
            .map_err(|e| format!("attach: {e:?}"))?;
        // Well past the 200 ms keep-alive: the starting thread is gone.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let listed = sup.list().await.map_err(|e| format!("list: {e:?}"))?;
        let entry = listed
            .iter()
            .find(|e| e.id == info.id)
            .ok_or_else(|| "session missing from the list".to_string())?;
        if !entry.alive || entry.exit_code.is_some() {
            sup.kill(&info.id).await.ok();
            return Err(format!(
                "sandbox program ended with the starting thread: alive={} exit_code={:?}",
                entry.alive, entry.exit_code
            ));
        }
        sup.kill(&info.id)
            .await
            .map_err(|e| format!("kill: {e:?}"))?;
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match stream.next().await {
                    Some(Output::Exited { code }) => return code,
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await;
        Ok(())
    })
}

/// Sandbox flags plus a writable bind for `dir` (the root bind is
/// read-only), up to and including `--`; the command follows.
#[cfg(target_os = "linux")]
fn sandbox_argv_writable(dir: &std::path::Path) -> Vec<String> {
    let mut argv = sandbox_sleep_argv();
    argv.truncate(argv.len() - 3);
    argv.extend([
        "--bind".into(),
        dir.display().to_string(),
        dir.display().to_string(),
        "--".into(),
    ]);
    argv
}

/// A shell inside the Sandbox whose child touches a marker every
/// 100 ms: ending the session must end the child inside too.
#[cfg(target_os = "linux")]
fn kill_inside_case() -> std::result::Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let marker = dir.path().join("marker");
        let marker_arg = marker.display().to_string();
        let mut argv = sandbox_argv_writable(dir.path());
        argv.extend([
            "/bin/sh".into(),
            "-c".into(),
            "while :; do /usr/bin/touch \"$1\"; /bin/sleep 0.1; done & wait".into(),
            "sh".into(),
            marker_arg,
        ]);
        let sup = PtySupervisor::new();
        let mut s = spec(&[]);
        s.argv = argv;
        let info = sup.create(&s).await.map_err(|e| format!("create: {e:?}"))?;
        let mut stream = sup
            .attach(&info.id)
            .await
            .map_err(|e| format!("attach: {e:?}"))?;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if marker.exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| "child inside never touched the marker".to_string())?;
        sup.kill(&info.id)
            .await
            .map_err(|e| format!("kill: {e:?}"))?;
        let exited = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match stream.next().await {
                    Some(Output::Exited { code }) => return code,
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await
        .map_err(|_| "session did not report its exit".to_string())?;
        assert!(exited.is_some(), "session reported no exit code");
        // The child inside is gone once the marker stops moving.
        let first = std::fs::metadata(&marker)
            .and_then(|m| m.modified())
            .map_err(|e| e.to_string())?;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let second = std::fs::metadata(&marker)
            .and_then(|m| m.modified())
            .map_err(|e| e.to_string())?;
        if first != second {
            return Err("child inside kept touching the marker after kill".into());
        }
        Ok(())
    })
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_inner_case() {
    if std::env::var_os("QUARK_PTY_INNER").is_none() {
        return;
    }
    if std::env::var_os("QUARK_PTY_INNER_NO_SYSTEMD").is_some() {
        // A fresh process: an empty PATH makes the scope probe fail.
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("PATH", dir.path());
        assert!(
            !scope::available(),
            "scope probe should fail without systemd-run on PATH"
        );
    }
    let case = std::env::var("QUARK_PTY_INNER_CASE").unwrap_or_default();
    // The caller-abandoned and end_abandoned cases need neither
    // bwrap nor setpriv.
    let needs_tool = !matches!(case.as_str(), "caller-abandoned" | "end-abandoned");
    if needs_tool && case.starts_with("survive-setpriv") && !setpriv_has_pdeathsig() {
        eprintln!("skipping: setpriv or its --pdeathsig option is missing");
        return;
    }
    if needs_tool && !case.starts_with("survive-setpriv") && !bwrap_can_start() {
        eprintln!("skipping: bwrap cannot start here");
        return;
    }
    let result = match case.as_str() {
        "survive" => survive_case(sandbox_sleep_argv()),
        "survive-setpriv" => survive_case(setpriv_sleep_argv()),
        "kill-inside" => kill_inside_case(),
        "caller-abandoned" => match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt.block_on(caller_abandoned_cases()),
            Err(e) => Err(e.to_string()),
        },
        "end-abandoned" => {
            end_abandoned_program_and_child_case().and_then(|_| end_abandoned_no_group_case())
        }
        other => panic!("unknown inner case {other:?}"),
    };
    if let Err(e) = result {
        panic!("{e}");
    }
    // Proof the case really ran: `cargo test` hides the output of a
    // passing test, so a skip inside would otherwise look like a pass.
    println!("ran {case}");
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_program_survives_the_starting_thread_ending_with_scopes() {
    if !scope::available() || !bwrap_can_start() {
        eprintln!("skipping: systemd scopes or bwrap unavailable");
        return;
    }
    run_inner("survive", false);
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_program_survives_the_starting_thread_ending_without_systemd_run() {
    if !bwrap_can_start() {
        eprintln!("skipping: bwrap cannot start here");
        return;
    }
    run_inner("survive", true);
}

#[test]
#[cfg(target_os = "linux")]
fn setpriv_program_survives_the_starting_thread_ending_with_scopes() {
    if !scope::available() || !setpriv_has_pdeathsig() {
        eprintln!("skipping: systemd scopes or setpriv --pdeathsig unavailable");
        return;
    }
    run_inner("survive-setpriv", false);
}

#[test]
#[cfg(target_os = "linux")]
fn setpriv_program_survives_the_starting_thread_ending_without_systemd_run() {
    if !setpriv_has_pdeathsig() {
        eprintln!("skipping: setpriv or its --pdeathsig option is missing");
        return;
    }
    run_inner("survive-setpriv", true);
}

#[test]
#[cfg(target_os = "linux")]
fn ending_a_sandbox_session_ends_the_program_inside_with_scopes() {
    if !scope::available() || !bwrap_can_start() {
        eprintln!("skipping: systemd scopes or bwrap unavailable");
        return;
    }
    run_inner("kill-inside", false);
}

#[test]
#[cfg(target_os = "linux")]
fn ending_a_sandbox_session_ends_the_program_inside_without_systemd_run() {
    if !bwrap_can_start() {
        eprintln!("skipping: bwrap cannot start here");
        return;
    }
    run_inner("kill-inside", true);
}

#[tokio::test]
async fn a_failed_start_leaves_no_session() {
    let sup = PtySupervisor::new();
    assert!(matches!(
        sup.create(&spec(&["/definitely/not/a/program"])).await,
        Err(CoreError::Backend(_))
    ));
    assert!(sup.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn several_sessions_start_together_and_end_on_their_own() {
    let sup = PtySupervisor::new();
    let s1 = spec(&["/bin/sh", "-c", "sleep 0.3; exit 1"]);
    let s2 = spec(&["/bin/sh", "-c", "sleep 0.3; exit 2"]);
    let s3 = spec(&["/bin/sh", "-c", "sleep 0.3; exit 3"]);
    let (a, b, c) = tokio::join!(sup.create(&s1), sup.create(&s2), sup.create(&s3));
    let infos = [a, b, c]
        .into_iter()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert!(infos.iter().all(|i| i.alive));
    let mut codes = [None, None, None];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let listed = sup.list().await.unwrap();
            for (i, info) in infos.iter().enumerate() {
                if let Some(entry) = listed.iter().find(|e| e.id == info.id) {
                    if !entry.alive {
                        codes[i] = entry.exit_code;
                    }
                }
            }
            if codes.iter().all(|c| c.is_some()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(codes, [Some(1), Some(2), Some(3)]);
    for info in &infos {
        sup.kill(&info.id).await.unwrap();
    }
    assert!(sup.list().await.unwrap().is_empty());
}

/// A panic in the reading part must not end the program, and its end
/// is still recorded. The program prints more than 256 KB after the
/// panic, then waits for a file and ends by itself with exit code 7:
/// the drain after the panic keeps the terminal from filling up, so
/// the end comes. The whole wait is limited to 15 seconds.
#[tokio::test]
async fn a_panic_in_the_reading_part_leaves_the_program_running() {
    let dir = tempfile::tempdir().unwrap();
    let go_file = dir.path().join("go");
    let ready_file = dir.path().join("ready");
    let sup = PtySupervisor::new();
    let scope = scope::available().then(scope::next_session_unit_name);
    let mut spec = spec(&[
        "/bin/sh",
        "-c",
        "echo hello; head -c 300000 /dev/zero | tr '\\0' x; : > \"$2\"; while [ ! -e \"$1\" ]; do sleep 0.05; done; exit 7",
        "sh",
        go_file.display().to_string().as_str(),
        ready_file.display().to_string().as_str(),
    ]);
    spec.name = "panic".into();
    let spawned = spawn::spawn(&spec, scope.as_deref()).unwrap();
    let pid = Pid::from_child(&spawned.child);
    let eff_scope = scope.filter(|_| spawned.scoped);
    let reader = spawned.master.try_clone().unwrap();
    let info = SessionInfo {
        id: SessionId(format!("pty-{}-panic-test", std::process::id())),
        name: spec.name.clone(),
        task: spec.task.clone(),
        alive: true,
        exit_code: None,
        pid: Some(pid.as_raw_nonzero().get() as u32),
    };
    let session = Arc::new(Session {
        info: Mutex::new(info.clone()),
        screen: Mutex::new(vt100::Parser::new(
            spec.size.rows,
            spec.size.cols,
            SCROLLBACK,
        )),
        tx: broadcast::channel(CHANNEL).0,
        master: Mutex::new(spawned.master),
        pid,
        scope: eff_scope,
    });
    sup.inner
        .sessions
        .lock()
        .unwrap()
        .insert(info.id.clone(), session.clone());
    let mut stream = sup.attach(&info.id).await.unwrap();
    let weak = Arc::downgrade(&session);
    std::thread::Builder::new()
        .name(format!("pty {}", info.id.0))
        .spawn(move || pump_panicking_first_read(weak, reader, spawned.child))
        .unwrap();
    // The panic happens on the first read; the program still lives
    // after printing, and ends by itself once told, with no kill. If
    // anything below fails before the file is written, the program
    // is ended first.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let outcome: std::result::Result<(), String> = async {
        loop {
            if ready_file.exists() {
                let listed = sup.list().await.map_err(|e| e.to_string())?;
                let entry = listed
                    .iter()
                    .find(|e| e.id == info.id)
                    .ok_or_else(|| "session missing from the list".to_string())?;
                if entry.alive && entry.exit_code.is_none() {
                    return Ok(());
                }
                return Err(format!("program ended before being told: {entry:?}"));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("program did not finish printing within 15 seconds".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    .await;
    if let Err(e) = outcome {
        sup.kill(&info.id).await.ok();
        panic!("{e}");
    }
    std::fs::write(&go_file, b"").unwrap();
    let exited = tokio::time::timeout(
        deadline.saturating_duration_since(tokio::time::Instant::now()),
        async {
            loop {
                match stream.next().await {
                    Some(Output::Exited { code }) => return code,
                    Some(_) => {}
                    None => return None,
                }
            }
        },
    )
    .await;
    if exited.is_err() {
        sup.kill(&info.id).await.ok();
        panic!("timed out waiting for the program to end");
    }
    let exited = exited.unwrap();
    assert_eq!(exited, Some(7), "its end is recorded");
    let listed = sup.list().await.unwrap();
    let entry = listed.iter().find(|e| e.id == info.id).unwrap();
    assert!(!entry.alive && entry.exit_code == Some(7), "{entry:?}");
    sup.kill(&info.id).await.unwrap();
}

/// A caller that goes away during `create` leaves no program running.
/// The `create` future is polled exactly once; the first poll starts
/// the session's thread, and nobody receives its answer, so the
/// thread must end the program itself. No early return, and no
/// bwrap needed. With `late`, the future is kept until the marker
/// exists (the trap is then set, and the thread is waiting for its
/// session) and only then dropped; without `late`, it is dropped at
/// once, where without scopes the closing terminal may end the
/// program as well, so that case alone does not prove the ending.
async fn caller_abandoned_case(late: bool) -> std::result::Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let marker = dir.path().join("marker");
    let sup = PtySupervisor::new();
    let s = spec(&[
        "/bin/sh",
        "-c",
        "trap '' HUP; while :; do /usr/bin/touch \"$1\"; /bin/sleep 0.1; done",
        "sh",
        marker.display().to_string().as_str(),
    ]);
    let mut future = Box::pin(sup.create(&s));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let _ = std::future::Future::poll(future.as_mut(), &mut cx);
    if late {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !marker.exists() {
            if std::time::Instant::now() >= deadline {
                return Err("marker never appeared".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Let the thread hand back its answer and wait for the
        // session: the marker can appear before `wait_for_scope`
        // returns, and dropping earlier would hit the other branch.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    drop(future);
    // The session's thread ended the program. The start itself may
    // wait about 2 seconds for a slow scope, so poll the marker's
    // time (an `Option`, since without scopes the program can be
    // ended before its first touch) every 200 ms until it has not
    // changed for 3 seconds in a row — `None` throughout counts as
    // unchanged. The 3 seconds are longer than the scope's time-out,
    // so a program that starts late is still seen; without the
    // ending it would go on touching the marker and never settle.
    if !sup.list().await.map_err(|e| e.to_string())?.is_empty() {
        return Err("a session was left behind".into());
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut last = std::fs::metadata(&marker).and_then(|m| m.modified()).ok();
    let mut stable_since = std::time::Instant::now();
    loop {
        if std::time::Instant::now() >= deadline {
            return Err("marker did not settle within 15 seconds".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let now = std::fs::metadata(&marker).and_then(|m| m.modified()).ok();
        if now != last {
            last = now;
            stable_since = std::time::Instant::now();
        } else if stable_since.elapsed() >= Duration::from_secs(3) {
            return Ok(());
        }
    }
}

async fn caller_abandoned_cases() -> std::result::Result<(), String> {
    caller_abandoned_case(true).await?;
    caller_abandoned_case(false).await?;
    Ok(())
}

#[tokio::test]
async fn a_caller_going_away_during_create_leaves_no_program() {
    caller_abandoned_cases().await.unwrap();
}

/// A `run_inner` case for `caller_abandoned_case`, also with
/// `systemd-run` not on PATH.
#[test]
#[cfg(target_os = "linux")]
fn caller_abandoned_without_systemd_run() {
    run_inner("caller-abandoned", true);
}

#[cfg(target_os = "linux")]
fn pid_gone(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    // A zombie counts as gone: in a container without an init the
    // orphan is not reaped. The state is the first field after the
    // parenthesised command name.
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        == Some("Z")
}

#[cfg(target_os = "linux")]
fn wait_pid_gone(pid: u32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !pid_gone(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "process {pid} still running after end_abandoned"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `end_abandoned` ends the program and its own child, with and
/// without a systemd scope, and returns promptly.
#[cfg(target_os = "linux")]
fn end_abandoned_program_and_child_case() -> std::result::Result<(), String> {
    for scoped in [true, false] {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let pidfile = dir.path().join("child.pid");
        let mut spec = spec(&[
            "/bin/sh",
            "-c",
            "/bin/sleep 600 & echo $! > \"$1\"; wait",
            "sh",
            pidfile.display().to_string().as_str(),
        ]);
        spec.cwd = dir.path().to_path_buf();
        let scope = (scoped && scope::available()).then(scope::next_session_unit_name);
        if scoped && scope.is_none() {
            println!("no systemd scope available: the scoped variant runs directly");
        }
        let mut spawned = spawn::spawn(&spec, scope.as_deref()).map_err(|e| e.to_string())?;
        let pid = Pid::from_child(&spawned.child);
        let eff_scope = scope.clone().filter(|_| spawned.scoped);
        if scope.is_some() && !spawned.scoped {
            println!("scoped start fell back to a direct start");
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let child_pid: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&pidfile) {
                if let Ok(pid) = text.trim().parse() {
                    break pid;
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err("child pid file never appeared".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if pid_gone(child_pid) {
            return Err("child should be running before end_abandoned".into());
        }
        let start = std::time::Instant::now();
        end_abandoned(&mut spawned.child, pid, eff_scope);
        if start.elapsed() >= Duration::from_secs(5) {
            return Err("end_abandoned took too long".into());
        }
        wait_pid_gone(pid.as_raw_nonzero().get() as u32);
        wait_pid_gone(child_pid);
        drop(spawned);
    }
    Ok(())
}

/// A child that is not the leader of its process group (a plain
/// `Command`, no setsid) must still be ended, promptly: the group
/// kill finds no such group, so the child itself is killed.
#[cfg(target_os = "linux")]
fn end_abandoned_no_group_case() -> std::result::Result<(), String> {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("600")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = Pid::from_child(&child);
    if pid_gone(pid.as_raw_nonzero().get() as u32) {
        return Err("child should be running before end_abandoned".into());
    }
    let start = std::time::Instant::now();
    end_abandoned(&mut child, pid, None);
    if start.elapsed() >= Duration::from_secs(5) {
        return Err("end_abandoned took too long".into());
    }
    wait_pid_gone(pid.as_raw_nonzero().get() as u32);
    Ok(())
}

#[test]
#[cfg(target_os = "linux")]
fn end_abandoned_ends_the_program_and_its_child() {
    end_abandoned_program_and_child_case().unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn end_abandoned_ends_a_child_that_leads_no_group() {
    end_abandoned_no_group_case().unwrap();
}

/// A `run_inner` case running both `end_abandoned` parts, also with
/// `systemd-run` not on PATH.
#[test]
#[cfg(target_os = "linux")]
fn end_abandoned_without_systemd_run() {
    run_inner("end-abandoned", true);
}
