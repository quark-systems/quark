//! Real-OpenCode proof through the supervisor: a `mini` worker
//! whose own `serve --stdio` child is stopped by its pid is
//! recovered on the same session id.
//!
//! Ignored: needs `opencode` 2.6.7 on `PATH`. Uses only a temporary
//! HOME/XDG home and a scripted local provider; `env_clear` is not
//! possible through the PTY backend, so the test sets HOME and the
//! XDG folders in its own process before spawning, and the child
//! inherits only those. The serve child is found only as a
//! descendant of the saved session pid, and only stopped while
//! that root is still running. Never run without approval.
//! Run with
//! `cargo test -p quark-supervisor --test opencode_server_real -- --ignored`.

#![allow(dead_code, clippy::unwrap_used)]

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use common::{Env, NativeOnly};
use quark_core::session::SessionBackend;
use quark_core::{IsolationMode, ProjectId, TaskId};
use quark_harness::ManifestRegistry;
use quark_sessions::pty::PtySupervisor;
use quark_supervisor::{Assignment, SpawnRequest, Supervisor};

fn descendants(root: u32) -> HashMap<u32, u32> {
    let mut parent: HashMap<u32, u32> = HashMap::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_str().unwrap_or("").parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some(rest) = stat.rsplit_once(')') {
            if let Some(ppid) = rest.1.split_whitespace().nth(1) {
                if let Ok(ppid) = ppid.parse() {
                    parent.insert(pid, ppid);
                }
            }
        }
    }
    let mut out = HashMap::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        for (child, ppid) in &parent {
            if *ppid == pid {
                out.insert(*child, *ppid);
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

/// The one session this test spawned is present; nothing else is.
struct KnownSession(Arc<Mutex<Option<String>>>);

impl quark_supervisor::Conversations for KnownSession {
    fn exists(
        &self,
        _: &quark_core::harness::HarnessManifest,
        _: &std::path::Path,
        _: &BTreeMap<String, String>,
        _: Option<std::time::SystemTime>,
    ) -> bool {
        false
    }

    fn session_state(
        &self,
        _: &quark_core::harness::HarnessManifest,
        session: &str,
    ) -> quark_harness::opencode::SessionState {
        use quark_harness::opencode::SessionState;
        if self.0.lock().unwrap().as_deref() == Some(session) {
            SessionState::Present
        } else {
            SessionState::Absent
        }
    }
}

/// Ends every session this test's own backend created, also on a
/// panic: through `sessions.kill(id)`, never by searching.
struct SessionGuard {
    sessions: Arc<PtySupervisor>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let sessions = self.sessions.clone();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                if let Ok(list) = sessions.list().await {
                    for info in list {
                        let _ = sessions.kill(&info.id).await;
                    }
                }
            });
        });
        let _ = handle.join();
    }
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn a_dead_server_is_recovered_on_the_same_session() {
    // This test runs inside a Quark worker: strip every inherited
    // Quark/OpenCode variable (names only, never values) before
    // anything else, so the child's signals reach no running Quark.
    let names: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .filter(|name| name.starts_with("QUARK_") || name.starts_with("OPENCODE"))
        .collect();
    for name in &names {
        std::env::remove_var(name);
    }
    assert!(
        std::env::vars_os()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .all(|name| !name.starts_with("QUARK_") && !name.starts_with("OPENCODE")),
        "a QUARK_* or OPENCODE* variable is still set"
    );
    // Scripted provider: always answers with plain text.
    let requests = Arc::new(Mutex::new(0usize));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    {
        let requests = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let requests = requests.clone();
                std::thread::spawn(move || {
                    use std::io::{Read as _, Write as _};
                    let mut stream = stream;
                    let mut buf = Vec::new();
                    let mut byte = [0u8; 1];
                    while stream.read_exact(&mut byte).is_ok() {
                        buf.push(byte[0]);
                        if buf.ends_with(b"\r\n\r\n") {
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse().ok())
                        })
                        .unwrap_or(0);
                    let mut body = vec![0u8; len];
                    let _ = stream.read_exact(&mut body);
                    *requests.lock().unwrap() += 1;
                    // Hold the answer, so the kill lands mid-turn.
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    let chunk = serde_json::json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"test",
                        "choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]});
                    let done = serde_json::json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"test",
                        "choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}});
                    let data = format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n");
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{data}",
                        data.len()
                    );
                });
            }
        });
    }

    let env = Env::new();
    let home = env.dir.path().join("home");
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    std::fs::write(
        home.join(".config/opencode/opencode.json"),
        r#"{"providers":{"fake":{"name":"Fake","package":"@ai-sdk/openai-compatible",
            "settings":{"baseURL":"http://127.0.0.1:PORT/v1","apiKey":"test"},
            "models":{"test":{"name":"test","limit":{"context":100000,"output":1000}}}}}}"#
            .replace("PORT", &port.to_string()),
    )
    .unwrap();
    // The PTY backend inherits this process's environment.
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_RUNTIME_DIR", home.join("runtime"));
    for (k, v) in [
        ("XDG_DATA_HOME", home.join(".local/share")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local/state")),
        ("XDG_CACHE_HOME", home.join(".cache")),
    ] {
        std::env::set_var(k, v);
    }
    let mut config = env.config();
    config.opencode_db = Some(home.join(".local/share/opencode/opencode.db"));
    // Production uses the real 15 s interval; zero makes this test fast.
    config.server_check_every = std::time::Duration::ZERO;
    config.ready_timeout = std::time::Duration::from_secs(20);
    let sessions = Arc::new(PtySupervisor::new());
    let _guard = SessionGuard {
        sessions: sessions.clone(),
    };
    let known = Arc::new(Mutex::new(None::<String>));
    let sup = Supervisor::open(
        env.log(),
        Arc::new(ManifestRegistry::builtin()),
        env.worktrees.clone(),
        sessions.clone() as Arc<dyn SessionBackend>,
        Arc::new(NativeOnly),
        config,
    )
    .await
    .unwrap()
    .with_conversations(Arc::new(KnownSession(known.clone())));
    let req = SpawnRequest {
        project: ProjectId::from("p"),
        task: TaskId::from("t1"),
        assignment: Assignment {
            title: "task t1".into(),
            brief: "Fix the parser.".into(),
            repo: env.repo.clone(),
            branch: "quark/t1".into(),
            base: None,
            harness: "opencode".into(),
            model: Some("fake/test".into()),
            effort: None,
            isolation: IsolationMode::Native,
            policy: Default::default(),
            env: BTreeMap::new(),
            host: None,
        },
    };
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    *known.lock().unwrap() = Some(id.clone());
    // Wait for the serve child under the saved session pid.
    let root = {
        let mut found = None;
        for _ in 0..100 {
            let info = sessions
                .list()
                .await
                .unwrap()
                .into_iter()
                .find(|s| s.id == first.session);
            if let Some(info) = info {
                if let Some(pid) = info.pid {
                    if descendants(pid).keys().any(|c| {
                        let a = argv(*c);
                        a.get(1).is_some_and(|x| x == "serve") && a.iter().any(|x| x == "--stdio")
                    }) {
                        found = Some(pid);
                        break;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        found.expect("no serve --stdio descendant of the session pid")
    };
    // Let the first turn reach the provider and finish, then send
    // a second message and die in the middle of that second turn:
    // its claim moved with this worker's own turn, and recovery
    // must still happen without a hold.
    for _ in 0..100 {
        sup.tick().await.unwrap();
        if *requests.lock().unwrap() >= 1
            && quark_harness::opencode::server_state(root)
                == quark_harness::opencode::ServerState::Present
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        *requests.lock().unwrap() >= 1,
        "the first turn never reached the provider"
    );
    sup.steer(
        &ProjectId::from("p"),
        &TaskId::from("t1"),
        "second message",
        None,
    )
    .await
    .unwrap();
    for _ in 0..100 {
        sup.tick().await.unwrap();
        if *requests.lock().unwrap() >= 2
            && quark_harness::opencode::server_state(root)
                == quark_harness::opencode::ServerState::Present
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        *requests.lock().unwrap() >= 2,
        "the second turn never reached the provider"
    );
    // Read directly before the signal: the first turn's requests
    // must not satisfy the recovery check below.
    let before = *requests.lock().unwrap();
    let serve_pid = descendants(root)
        .keys()
        .copied()
        .find(|pid| {
            let a = argv(*pid);
            a.get(1).is_some_and(|x| x == "serve") && a.iter().any(|x| x == "--stdio")
        })
        .expect("no serve --stdio descendant to stop");
    // Stop only a descendant of the process this test started, and
    // only while that root is still running.
    assert!(
        std::fs::metadata(format!("/proc/{root}")).is_ok(),
        "the session process this test started has exited; stopping nothing"
    );
    assert!(
        descendants(root).contains_key(&serve_pid),
        "the target is no longer a descendant of the saved session pid"
    );
    assert!(std::process::Command::new("kill")
        .args(["-TERM", &serve_pid.to_string()])
        .status()
        .unwrap()
        .success());
    // The supervisor notices and recovers on the same session id.
    let mut recovered = None;
    for _ in 0..60 {
        sup.tick().await.unwrap();
        let current = sup
            .task(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .1
            .current
            .clone();
        if let Some(g) = current {
            if g.id != first.id {
                recovered = Some(g);
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let new = recovered.expect("the worker was not recovered");
    assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
    // Wait, with a time limit, for the recovered worker to reach
    // the provider again: generation appearing is not receipt.
    let mut reached = false;
    for _ in 0..60 {
        if *requests.lock().unwrap() > before {
            reached = true;
            break;
        }
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(reached, "the recovered worker never reached the provider");
    // The old screen process is gone, exactly one session is live,
    // and no second new generation was recorded.
    assert!(
        std::fs::metadata(format!("/proc/{root}")).is_err(),
        "the old screen process is still running"
    );
    let live: Vec<_> = sessions
        .list()
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.alive)
        .collect();
    assert_eq!(live.len(), 1, "expected exactly one live session: {live:?}");
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .1
            .current
            .as_ref()
            .unwrap()
            .id,
        new.id,
        "a second new generation was recorded"
    );
    // Nothing of the saved root is left for the guard to find.
    assert!(
        descendants(root).is_empty(),
        "descendants of {root} were left running"
    );
}
