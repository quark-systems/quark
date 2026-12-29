//! End-to-end proof of the quark-2gh wake-up: a finished worker's
//! parent session is settled (it is unmarked once it has spawned a
//! subagent, so the settle is `Skipped`), the subagent stays marked,
//! and a second `serve --service` on the same temporary database
//! resumes the subagent and starts a new turn in the parent. The
//! supervisor's wake-up watch and worktree gate key off exactly
//! this row movement. Ignored: needs `opencode` 2.6.7 on `PATH`.
//! Uses only a temporary HOME/XDG home and a scripted local provider.
//! Every `opencode` child is spawned with `env_clear` and only
//! PATH + the temporary HOME/XDG folders, and is stopped by its
//! saved handle. Database reads use `mode=ro`, never `immutable=1`.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use quark_supervisor::opencode_settle::{settle, SettleOutcome};

type Calls = Arc<Mutex<Vec<(u64, &'static str)>>>;
type Started = Arc<Instant>;

fn elapsed_ms(start: &Started) -> u64 {
    start.elapsed().as_millis() as u64
}

/// Remove every QUARK_*/OPENCODE_* variable from this test process
/// (names only), assert none remains, then point HOME/XDG at `home`.
fn clean_env(home: &std::path::Path) -> std::collections::HashMap<String, String> {
    let names: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| k.starts_with("QUARK_") || k.starts_with("OPENCODE"))
        .collect();
    for name in &names {
        std::env::remove_var(name);
    }
    assert!(
        std::env::vars_os()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .all(|k| !k.starts_with("QUARK_") && !k.starts_with("OPENCODE")),
        "QUARK_/OPENCODE_ variables remain after cleaning"
    );
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let env: Vec<(String, String)> = vec![
        (
            "PATH".into(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into()),
        ),
        ("HOME".into(), home.to_str().unwrap().into()),
        (
            "XDG_DATA_HOME".into(),
            home.join(".local/share").to_str().unwrap().into(),
        ),
        (
            "XDG_CONFIG_HOME".into(),
            home.join(".config").to_str().unwrap().into(),
        ),
        (
            "XDG_STATE_HOME".into(),
            home.join(".local/state").to_str().unwrap().into(),
        ),
        (
            "XDG_CACHE_HOME".into(),
            home.join(".cache").to_str().unwrap().into(),
        ),
        ("XDG_RUNTIME_DIR".into(), run.to_str().unwrap().into()),
    ];
    for (k, v) in &env {
        std::env::set_var(k, v);
    }
    env.into_iter().collect::<std::collections::HashMap<_, _>>()
}

/// Kind of a provider request: parent session, child session, title
/// generation, or anything else.
fn classify(req: &serde_json::Value) -> &'static str {
    let msgs = req["messages"].as_array().cloned().unwrap_or_default();
    if msgs
        .first()
        .and_then(|m| m["content"].as_str())
        .is_some_and(|c| c.contains("name conversations"))
    {
        return "title";
    }
    if msgs.iter().any(|m| {
        m["role"] == "user"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.starts_with("You are a subagent spawned"))
    }) {
        return "child";
    }
    "parent"
}

async fn fake_provider(started: Started, calls: Calls) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let logged_tools = Arc::new(AtomicBool::new(false));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (started, calls, logged_tools) =
                (started.clone(), calls.clone(), logged_tools.clone());
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
                let mut reader = BufReader::new(stream);
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut buf = vec![0u8; len];
                let _ = reader.read_exact(&mut buf).await;
                let mut stream = reader.into_inner();
                let req: serde_json::Value = serde_json::from_slice(&buf).unwrap_or_default();
                let kind = classify(&req);
                if kind == "parent" && !logged_tools.swap(true, Ordering::SeqCst) {
                    for t in req["tools"].as_array().into_iter().flatten() {
                        eprintln!(
                            "FAKE TOOL: {}",
                            serde_json::to_string(t).unwrap_or_default()
                        );
                    }
                }
                calls.lock().unwrap().push((elapsed_ms(&started), kind));
                let last_user = req
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .into_iter()
                    .flatten()
                    .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_str())
                    .unwrap_or("")
                    .to_string();
                let chunk = |delta: serde_json::Value, finish: Option<&str>| {
                    serde_json::json!({
                        "id": "chatcmpl-1", "object": "chat.completion.chunk",
                        "created": 1, "model": "test",
                        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
                    })
                };
                let tool = |name: &str, args: serde_json::Value| {
                    chunk(
                        serde_json::json!({"tool_calls": [{
                            "index": 0, "id": "call_1", "type": "function",
                            "function": {"name": name, "arguments": args.to_string()}
                        }]}),
                        None,
                    )
                };
                let has_tool_result = req
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .into_iter()
                    .flatten()
                    .any(|m| m.get("role").and_then(|r| r.as_str()) == Some("tool"));
                let (first, second) = if has_tool_result {
                    (
                        chunk(serde_json::json!({"content": "done"}), Some("stop")),
                        None,
                    )
                } else if last_user.contains("spawn a subagent") {
                    // A child asked to spawn its own subagent.
                    (
                        tool(
                            "subagent",
                            serde_json::json!({"agent": "general", "description": "grandchild", "prompt": "run sleep 20 with timeout 3000"}),
                        ),
                        Some(chunk(serde_json::json!({}), Some("tool_calls"))),
                    )
                } else if last_user.contains("run sleep 20") {
                    (
                        tool(
                            "shell",
                            serde_json::json!({"command": "sleep 20", "timeout": 20000, "description": "sleep bg"}),
                        ),
                        Some(chunk(serde_json::json!({}), Some("tool_calls"))),
                    )
                } else if last_user.trim() == "sub" {
                    (
                        tool(
                            "subagent",
                            serde_json::json!({"agent": "general", "description": "sleep sub", "prompt": "run sleep 20 with timeout 3000"}),
                        ),
                        Some(chunk(serde_json::json!({}), Some("tool_calls"))),
                    )
                } else if last_user.trim() == "nest" {
                    (
                        tool(
                            "subagent",
                            serde_json::json!({"agent": "general", "description": "nest sub", "prompt": "spawn a subagent that runs sleep 20 with timeout 3000"}),
                        ),
                        Some(chunk(serde_json::json!({}), Some("tool_calls"))),
                    )
                } else {
                    (
                        chunk(serde_json::json!({"content": "done"}), Some("stop")),
                        None,
                    )
                };
                let mut body = format!("data: {}\n\n", first);
                if let Some(finish) = second {
                    body += &format!("data: {}\n\n", finish);
                }
                body += "data: [DONE]\n\n";
                let data = body.into_bytes();
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
                            data.len()
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.write_all(&data).await;
            });
        }
    });
    port
}

/// Run `opencode api ...` in a worker thread, bounded to 15 s.
fn api(env: &std::collections::HashMap<String, String>, port: u16, password: &str, args: &[&str]) {
    let (env, port, password, args) = (
        env.clone(),
        port,
        password.to_string(),
        args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let server = format!("http://127.0.0.1:{port}");
        let mut full = vec!["api".to_string(), "--server".to_string(), server];
        full.extend(args);
        let mut cmd = std::process::Command::new("opencode");
        cmd.args(&full)
            .env_clear()
            .envs(env)
            .env("OPENCODE_PASSWORD", password);
        let out = cmd.output();
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("opencode api timed out")
        .expect("opencode api spawn failed");
    assert!(
        out.status.success(),
        "api call: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Kills the saved child on drop.
struct ChildGuard(std::process::Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start a bare `serve`, waiting (bounded, 15 s) for its password line.
fn start_bare_serve(env: &std::collections::HashMap<String, String>) -> (ChildGuard, u16, String) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = ChildGuard(
        std::process::Command::new("opencode")
            .args([
                "serve",
                "--port",
                &port.to_string(),
                "--hostname",
                "127.0.0.1",
            ])
            .env_clear()
            .envs(env)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(stdout) = child.0.stdout.take() {
        std::thread::spawn(move || {
            use std::io::BufRead;
            let lines = std::io::BufReader::new(stdout).lines();
            for line in lines.map_while(Result::ok) {
                if let Some(pw) = line.split("server password ").nth(1) {
                    let _ = tx.send(pw.split_whitespace().next().unwrap_or("").to_string());
                    return;
                }
            }
        });
    }
    let password = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("bare serve printed no password line within 15 s");
    (child, port, password)
}

/// Start `serve --service` (the person's server). It may print no
/// password line, so readiness is the `service.json` file, asserted
/// inside the temporary home. Returns the guard and the file path.
fn start_service_serve(
    env: &std::collections::HashMap<String, String>,
    tmp: &std::path::Path,
) -> (ChildGuard, std::path::PathBuf) {
    let service_json = std::path::Path::new(&env["XDG_STATE_HOME"]).join("opencode/service.json");
    assert!(
        service_json.starts_with(tmp),
        "service.json {} is not inside the temporary folder",
        service_json.display()
    );
    assert!(
        !service_json.exists(),
        "service.json already existed before the second server started"
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let child = ChildGuard(
        std::process::Command::new("opencode")
            .args([
                "serve",
                "--port",
                &port.to_string(),
                "--hostname",
                "127.0.0.1",
                "--service",
            ])
            .env_clear()
            .envs(env)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    for _ in 0..60 {
        if service_json.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        service_json.exists(),
        "service.json did not appear within 15 s"
    );
    // Keys only, never values (one may be a password).
    if let Ok(text) = std::fs::read_to_string(&service_json) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
            eprintln!(
                "service.json keys: {:?}",
                value
                    .as_object()
                    .map(|o| o.keys().cloned().collect::<Vec<_>>())
            );
        } else {
            eprintln!("service.json is not JSON");
        }
    }
    (child, service_json)
}

/// (id, parent_id, time_suspended, time_busy, time_updated, messages)
#[allow(clippy::type_complexity)]
fn row(
    db: &std::path::Path,
    id: &str,
) -> Option<(String, Option<String>, Option<i64>, Option<i64>, i64, i64)> {
    let con = rusqlite::Connection::open_with_flags(
        format!("file:{}?mode=ro", db.display()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()?;
    con.busy_timeout(Duration::from_secs(2)).ok()?;
    con.query_row(
        "SELECT id, parent_id, time_suspended, time_busy, time_updated,
                (SELECT COUNT(*) FROM session_message WHERE session_id = session_v2.id)
         FROM session_v2 WHERE id = ?1",
        rusqlite::params![id],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        },
    )
    .ok()
}

fn children(db: &std::path::Path, parent: &str) -> Vec<String> {
    let Ok(con) = rusqlite::Connection::open_with_flags(
        format!("file:{}?mode=ro", db.display()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    ) else {
        return vec![];
    };
    let _ = con.busy_timeout(Duration::from_secs(2));
    let Ok(mut stmt) =
        con.prepare("SELECT id FROM session_v2 WHERE parent_id = ?1 ORDER BY time_created")
    else {
        return vec![];
    };
    stmt.query_map(rusqlite::params![parent], |r| r.get::<_, String>(0))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .collect()
}

/// All descendants of `pid`, by walking ppids in /proc.
fn descendants(pid: u32) -> Vec<u32> {
    let mut result = Vec::new();
    let mut frontier = vec![pid];
    while let Some(parent) = frontier.pop() {
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(text) = name.to_str() else { continue };
                let Ok(child) = text.parse::<u32>() else {
                    continue;
                };
                if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) {
                    // comm may contain spaces; ppid follows the last ')'.
                    if let Some(rest) = stat.rsplit_once(')') {
                        let fields: Vec<&str> = rest.1.split_whitespace().collect();
                        // fields[0] = state, fields[1] = ppid
                        if fields.get(1).and_then(|f| f.parse::<u32>().ok()) == Some(parent) {
                            result.push(child);
                            frontier.push(child);
                        }
                    }
                }
            }
        }
    }
    result
}

/// start-time field (22) of /proc/<pid>/stat, to prove identity.
fn start_time(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().nth(19).map(str::to_string)
}

/// At the end: no descendant from `before` may remain; one that does,
/// still the same process by start time, is killed by that pid.
fn assert_no_descendants(left: &[(u32, Option<String>)], label: &str) {
    for (pid, started) in left {
        if start_time(*pid).is_some() && start_time(*pid) == *started {
            eprintln!("{label}: descendant {pid} still alive; killing by pid");
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .status();
            std::thread::sleep(Duration::from_millis(300));
            assert_ne!(
                start_time(*pid).as_deref(),
                started.as_deref(),
                "{label}: {pid} would not die"
            );
        }
    }
}

async fn setup(
    prompt: &str,
) -> (
    tempfile::TempDir,
    std::collections::HashMap<String, String>,
    std::path::PathBuf,
    ChildGuard,
    u16,
    String,
    Calls,
    Started,
) {
    let started = Arc::new(Instant::now());
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let provider_port = fake_provider(started.clone(), calls.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let env = clean_env(&home);
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{"providers":{{"fake":{{"name":"Fake","package":"@ai-sdk/openai-compatible","settings":{{"baseURL":"http://127.0.0.1:{provider_port}/v1","apiKey":"test"}},"models":{{"test":{{"name":"test","limit":{{"context":100000,"output":1000}}}}}}}}}}}}"#
        ),
    )
    .unwrap();
    let (child, serve_port, password) = start_bare_serve(&env);
    let dir = tmp.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let db = home.join(".local/share/opencode/opencode.db");
    api(
        &env,
        serve_port,
        &password,
        &[
            "session.create",
            "--data",
            &format!(
                r#"{{"id":"ses_parent","title":"repro","model":{{"providerID":"fake","id":"test"}},"location":{{"directory":"{}"}}}}"#,
                dir.display()
            ),
        ],
    );
    api(
        &env,
        serve_port,
        &password,
        &[
            "session.prompt",
            "--param",
            "sessionID=ses_parent",
            "--data",
            &format!(r#"{{"id":"msg_{prompt}","text":"{prompt}","delivery":"queue"}}"#),
        ],
    );
    for _ in 0..120 {
        if !children(&db, "ses_parent").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        !children(&db, "ses_parent").is_empty(),
        "no subagent child row appeared"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    eprintln!(
        "[{prompt}] AFTER PROMPT parent={:?}",
        row(&db, "ses_parent")
    );
    for k in children(&db, "ses_parent") {
        eprintln!("[{prompt}] AFTER PROMPT child {k} = {:?}", row(&db, &k));
    }
    (tmp, env, db, child, serve_port, password, calls, started)
}

async fn settle_one_async(db: &std::path::Path, id: &str) -> SettleOutcome {
    let cancel = Arc::new(AtomicBool::new(false));
    settle(db, id, Some(SystemTime::now()), &cancel).await
}

/// Wait up to `secs` for a new parent turn after `from`: a parent
/// provider call, or a moved parent time_busy / message count.
async fn wait_for_parent_turn(
    db: &std::path::Path,
    calls: &Calls,
    from: usize,
    baseline: Option<(Option<i64>, i64)>,
    secs: u64,
) -> bool {
    for _ in 0..(secs * 4) {
        if calls.lock().unwrap().len() > from
            && calls.lock().unwrap()[from..]
                .iter()
                .any(|(_, kind)| *kind == "parent")
        {
            return true;
        }
        if let Some((busy, msgs)) = baseline {
            if let Some((_, _, _, b, _, m)) = row(db, "ses_parent") {
                if b != busy || m != msgs {
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    false
}

fn print_calls(label: &str, calls: &Calls) {
    for (ms, kind) in calls.lock().unwrap().iter() {
        eprintln!("{label} provider call at {ms} ms: {kind}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn a_finished_workers_parent_wakes_when_a_second_server_resumes_its_subagent() {
    let (tmp, env, db, mut first, _port, _pw, calls, started) = setup("sub").await;
    let kids = children(&db, "ses_parent");
    let descendants_before: Vec<(u32, Option<String>)> = descendants(first.0.id())
        .into_iter()
        .map(|p| (p, start_time(p)))
        .collect();
    first.0.kill().unwrap();
    let _ = first.0.wait();
    tokio::time::sleep(Duration::from_millis(500)).await;
    eprintln!("AFTER KILL parent={:?}", row(&db, "ses_parent"));
    for k in &kids {
        eprintln!("AFTER KILL child {k} = {:?}", row(&db, k));
    }
    let outcome = settle_one_async(&db, "ses_parent").await;
    eprintln!(
        "PARENT-ONLY settle outcome={outcome:?} at {} ms",
        elapsed_ms(&started)
    );
    eprintln!("AFTER SETTLE parent={:?}", row(&db, "ses_parent"));
    for k in &kids {
        eprintln!("AFTER SETTLE child {k} = {:?}", row(&db, k));
    }
    assert!(
        matches!(outcome, SettleOutcome::Settled | SettleOutcome::Skipped),
        "unexpected parent-only settle outcome {outcome:?}"
    );
    for k in &kids {
        assert_eq!(
            quark_harness::opencode::suspended_mark(&db, k),
            quark_harness::opencode::SuspendedMark::Marked,
            "child {k} was settled by a parent-only settle"
        );
    }
    let baseline = row(&db, "ses_parent").map(|r| (r.3, r.5));
    let call_mark = calls.lock().unwrap().len();
    let (second, _sj) = start_service_serve(&env, tmp.path());
    let woke = wait_for_parent_turn(&db, &calls, call_mark, baseline, 60).await;
    print_calls("AFTER --service", &calls);
    eprintln!("AFTER --service parent={:?}", row(&db, "ses_parent"));
    for k in &kids {
        eprintln!(
            "AFTER --service child {k} = {:?} suspended={:?}",
            row(&db, k),
            quark_harness::opencode::suspended_mark(&db, k)
        );
    }
    assert!(
        woke,
        "parent did not wake after the second server resumed the subagent"
    );
    let activities = quark_harness::opencode::tree_activity_many(&db, &["ses_parent"]).unwrap();
    assert_eq!(activities.len(), 1);
    assert!(
        activities[0].1.newest_ms.unwrap() > baseline.unwrap().0.unwrap_or(0),
        "no row movement after the wake"
    );
    drop(second);
    assert_no_descendants(&descendants_before, "parent-only");
}
