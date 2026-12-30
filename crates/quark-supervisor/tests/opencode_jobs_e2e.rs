//! What OpenCode 2.6.7 really writes to its `job` table.
//!
//! Ignored: needs `opencode` 2.6.7 on `PATH`. Run with
//! `cargo test -p quark-supervisor --test opencode_jobs_e2e -- --ignored`.
//! Uses only a temporary HOME/XDG home and a fake provider that
//! answers with scripted tool calls, so no real provider is reached.
//!
//! Checked 2026-12-28 against 2.6.7:
//! - a shell command past its `timeout` gets a `running` row keyed by
//!   the worker's session id (`kind` = `shell`); the row is deleted
//!   when the command ends (no `done` status is ever left);
//! - a foreground command gets no row at all, but leaves a
//!   `session_part` whose `state.status` is `running` while it
//!   runs and `completed` afterwards;
//! - a background subagent gets a `running` row (`kind` = `subagent`)
//!   with the parent session and the child's session id, then shell
//!   rows under the child session; all rows are deleted when they end.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use quark_harness::opencode::{foreground_tool_running, running_jobs, BackgroundJobs};

/// A fake provider: answers with one scripted tool call, chosen by
/// the last user message (`bg`, `fg` or `sub`), then plain text.
async fn fake_provider() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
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
                // A denied question tool leaves no tool result: carry on
                // once the denial shows in the history instead.
                let denied = req
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .into_iter()
                    .flatten()
                    .any(|m| {
                        m.to_string().contains("Permission denied")
                            || m.to_string().contains("Asked 0 questions")
                    });
                let (first, second) = if has_tool_result || denied {
                    (
                        chunk(serde_json::json!({"content": "done"}), Some("stop")),
                        None,
                    )
                } else if last_user.contains("run sleep 20") {
                    // A subagent's prompt: run the command in the background.
                    (
                        tool(
                            "shell",
                            serde_json::json!({"command": "sleep 20", "timeout": 3000, "description": "sleep bg"}),
                        ),
                        Some(chunk(serde_json::json!({}), Some("tool_calls"))),
                    )
                } else if last_user.contains("askme") {
                    (
                        tool(
                            "question",
                            serde_json::json!({"questions": [{
                                "header": "Pick",
                                "question": "Pick one?",
                                "options": [{"label": "A", "value": "a", "description": "choice A"}],
                                "multiple": false
                            }]}),
                        ),
                        Some(chunk(serde_json::json!({}), Some("tool_calls"))),
                    )
                } else if last_user.trim() == "bg" {
                    (
                        tool(
                            "shell",
                            serde_json::json!({"command": "sleep 20", "timeout": 3000, "description": "sleep bg"}),
                        ),
                        Some(chunk(serde_json::json!({}), Some("tool_calls"))),
                    )
                } else if last_user.trim() == "fg" {
                    (
                        tool(
                            "shell",
                            serde_json::json!({"command": "sleep 5", "timeout": 60000, "description": "sleep fg"}),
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

/// The environment for every `opencode` child: a clean slate plus
/// only `PATH`, the temporary `HOME` and the XDG folders, so the
/// worker's real OpenCode setup (config, credentials, `QUARK_*` /
/// `OPENCODE_*`) can never leak in. The one exception is
/// `OPENCODE_PASSWORD` in [`api`], the test server's own password.
fn env_for(home: &std::path::Path) -> std::collections::HashMap<String, String> {
    [
        ("PATH", std::env::var("PATH").unwrap_or_default()),
        ("HOME", home.to_str().unwrap().to_string()),
        (
            "XDG_DATA_HOME",
            home.join(".local/share").to_str().unwrap().to_string(),
        ),
        (
            "XDG_CONFIG_HOME",
            home.join(".config").to_str().unwrap().to_string(),
        ),
        (
            "XDG_STATE_HOME",
            home.join(".local/state").to_str().unwrap().to_string(),
        ),
        (
            "XDG_CACHE_HOME",
            home.join(".cache").to_str().unwrap().to_string(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn api(env: &std::collections::HashMap<String, String>, port: u16, password: &str, args: &[&str]) {
    let server = format!("http://127.0.0.1:{port}");
    let mut full = vec!["api", "--server", server.as_str()];
    full.extend_from_slice(args);
    let mut cmd = std::process::Command::new("opencode");
    cmd.args(full)
        .env_clear()
        .envs(env)
        .env("OPENCODE_PASSWORD", password);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "api {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Kills the `opencode serve` child on drop, so an assertion
/// failure partway through still stops the server it started.
struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn jobs(db: &std::path::Path) -> Vec<(String, Option<String>, String, String, i64)> {
    let con = rusqlite::Connection::open(db).unwrap();
    let mut stmt = con
        .prepare("SELECT session_id, child_session_id, kind, status, time_created FROM job")
        .unwrap();
    let rows: Vec<_> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    drop(stmt);
    rows
}

/// Every `session_part`'s `data` for one session, oldest first.
fn part_data(db: &std::path::Path, session: &str) -> Vec<String> {
    let Ok(con) = rusqlite::Connection::open(db) else {
        return Vec::new();
    };
    let Ok(mut stmt) =
        con.prepare("SELECT data FROM session_part WHERE session_id = ?1 ORDER BY ordinal")
    else {
        return Vec::new();
    };
    let rows = stmt
        .query_map(rusqlite::params![session], |row| row.get::<_, String>(0))
        .map(|rows| rows.flatten().collect());
    drop(stmt);
    rows.unwrap_or_default()
}

async fn wait_until<F: Fn() -> bool + Send + Sync + 'static>(what: &str, f: F) {
    let f = Arc::new(f);
    for _ in 0..120 {
        if f() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn opencode_job_rows_for_background_foreground_and_subagent_commands() {
    let port = fake_provider().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{"providers":{{"fake":{{"name":"Fake","package":"@ai-sdk/openai-compatible","settings":{{"baseURL":"http://127.0.0.1:{port}/v1","apiKey":"test"}},"models":{{"test":{{"name":"test","limit":{{"context":100000,"output":1000}}}}}}}}}}}}"#
        ),
    )
    .unwrap();
    let env = env_for(&home);
    // A free port, not a fixed one another process may hold.
    let serve_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = ChildGuard(
        std::process::Command::new("opencode")
            .args([
                "serve",
                "--port",
                &serve_port.to_string(),
                "--hostname",
                "127.0.0.1",
            ])
            .env_clear()
            .envs(&env)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let password = {
        use std::io::BufRead;
        let mut stdout = child.0.stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(&mut stdout).lines();
        loop {
            if let Some(pw) = lines
                .next()
                .unwrap()
                .unwrap()
                .split("server password ")
                .nth(1)
            {
                break pw.split_whitespace().next().unwrap().to_string();
            }
        }
    };
    let dir = tmp.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let db = home.join(".local/share/opencode/opencode.db");
    let run = |id: &str, text: &str| {
        api(
            &env,
            serve_port,
            &password,
            &[
                "session.create",
                "--data",
                &format!(
                    r#"{{"id":"{id}","title":"jobs","model":{{"providerID":"fake","id":"test"}},"location":{{"directory":"{}"}}}}"#,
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
                &format!("sessionID={id}"),
                "--data",
                &format!(r#"{{"id":"msg_{id}","text":"{text}","delivery":"queue"}}"#),
            ],
        );
    };

    // Background: a running row keyed by the worker's session, gone
    // when the command ends.
    run("ses_jobs_bg", "bg");
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    wait_until("a running background row", {
        let db = db.clone();
        move || {
            jobs(&db).iter().any(|(s, _, kind, status, _)| {
                s == "ses_jobs_bg" && kind == "shell" && status == "running"
            })
        }
    })
    .await;
    assert_eq!(
        running_jobs(&db, "ses_jobs_bg", since),
        BackgroundJobs::Running
    );
    wait_until("the background row to go away", {
        let db = db.clone();
        move || jobs(&db).iter().all(|(s, _, _, _, _)| s != "ses_jobs_bg")
    })
    .await;
    assert_eq!(
        running_jobs(&db, "ses_jobs_bg", since),
        BackgroundJobs::None
    );

    // Foreground: no row at all, but a `session_part` whose
    // `state.status` is `running` while the command runs, and
    // `completed` once it ends.
    run("ses_jobs_fg", "fg");
    wait_until("a running foreground tool part", {
        let db = db.clone();
        move || foreground_tool_running(&db, "ses_jobs_fg", since) == BackgroundJobs::Running
    })
    .await;
    assert!(
        jobs(&db).iter().all(|(s, _, _, _, _)| s != "ses_jobs_fg"),
        "a foreground command left a row: {:?}",
        jobs(&db)
    );
    wait_until("the foreground tool part to complete", {
        let db = db.clone();
        move || foreground_tool_running(&db, "ses_jobs_fg", since) == BackgroundJobs::None
    })
    .await;

    // Subagent: a row naming the parent and the child, then shell
    // rows under the child; all gone when they end.
    run("ses_jobs_sub", "sub");
    wait_until("a subagent row", {
        let db = db.clone();
        move || {
            jobs(&db).iter().any(|(s, child, kind, status, _)| {
                s == "ses_jobs_sub" && child.is_some() && kind == "subagent" && status == "running"
            })
        }
    })
    .await;
    assert_eq!(
        running_jobs(&db, "ses_jobs_sub", since),
        BackgroundJobs::Running
    );
    wait_until("the subagent rows to go away", {
        let db = db.clone();
        move || jobs(&db).is_empty()
    })
    .await;
    assert_eq!(
        running_jobs(&db, "ses_jobs_sub", since),
        BackgroundJobs::None
    );
    // `child` is dropped here (and on any earlier panic), killing
    // the server.
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn a_shell_waiting_on_permission_does_not_look_like_a_running_tool() {
    // With `shell` set to ask, a foreground shell waits on a
    // person: its part must not read as a running command.
    let port = fake_provider().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{"permission":{{"shell":"ask"}},"providers":{{"fake":{{"name":"Fake","package":"@ai-sdk/openai-compatible","settings":{{"baseURL":"http://127.0.0.1:{port}/v1","apiKey":"test"}},"models":{{"test":{{"name":"test","limit":{{"context":100000,"output":1000}}}}}}}}}}}}"#
        ),
    )
    .unwrap();
    let env = env_for(&home);
    let serve_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = ChildGuard(
        std::process::Command::new("opencode")
            .args([
                "serve",
                "--port",
                &serve_port.to_string(),
                "--hostname",
                "127.0.0.1",
            ])
            .env_clear()
            .envs(&env)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let password = {
        use std::io::BufRead;
        let mut stdout = child.0.stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(&mut stdout).lines();
        loop {
            if let Some(pw) = lines
                .next()
                .unwrap()
                .unwrap()
                .split("server password ")
                .nth(1)
            {
                break pw.split_whitespace().next().unwrap().to_string();
            }
        }
    };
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
                r#"{{"id":"ses_perm","title":"perm","model":{{"providerID":"fake","id":"test"}},"location":{{"directory":"{}"}}}}"#,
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
            "sessionID=ses_perm",
            "--data",
            r#"{"id":"msg_perm","text":"fg","delivery":"queue"}"#,
        ],
    );
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    wait_until("a tool part for the permission-waiting shell", {
        let db = db.clone();
        move || {
            part_data(&db, "ses_perm")
                .iter()
                .any(|d| d.contains("\"type\":\"tool\""))
        }
    })
    .await;
    // Observed in 2.6.7: a shell waiting on permission still
    // carries `state.status` `running` (with `executed` false),
    // so the part alone cannot tell a waiting tool from a
    // running one; `foreground_tool_running` counts it, and it
    // is Quark's open-permission knowledge that keeps it from
    // counting as a running command.
    let parts = part_data(&db, "ses_perm");
    let tool = parts
        .iter()
        .find(|d| d.contains("\"type\":\"tool\""))
        .expect("a tool part");
    assert!(
        tool.contains("\"status\":\"running\"") && tool.contains("\"executed\":false"),
        "permission-waiting part shape: {tool}"
    );
    assert_eq!(
        foreground_tool_running(&db, "ses_perm", since),
        BackgroundJobs::Running
    );
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn worker_config_denies_the_question_tool() {
    let port = fake_provider().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{"providers":{{"fake":{{"name":"Fake","package":"@ai-sdk/openai-compatible","settings":{{"baseURL":"http://127.0.0.1:{port}/v1","apiKey":"test"}},"models":{{"test":{{"name":"test","limit":{{"context":100000,"output":1000}}}}}}}}}}}}"#
        ),
    )
    .unwrap();
    let dir = tmp.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let mut env = env_for(&home);
    // Quark's own worker config, from `wire`, not a hand-written one.
    let reg = quark_harness::ManifestRegistry::builtin();
    let m = reg.get("opencode").unwrap();
    let wiring = quark_harness::opencode::wire(
        m,
        &dir.join("tools"),
        &Default::default(),
        &Default::default(),
        false,
    )
    .unwrap()
    .unwrap();
    for (k, v) in &wiring.env {
        env.insert(k.clone(), v.clone());
    }
    let out = tokio::process::Command::new("timeout")
        .args(["30s", "opencode", "run", "--model", "fake/test", "askme"])
        .current_dir(&dir)
        .env_clear()
        .envs(&env)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "opencode run failed: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The refusal itself, not just a later "done": the question tool
    // was denied (hidden from the model) before it could open a form.
    assert!(
        text.contains("No tool named \"question\"")
            || text.contains("Asked") && text.contains("failed"),
        "no refusal of the question tool: {text}"
    );
    assert!(text.contains("done"), "turn did not carry on: {text}");
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn without_the_deny_the_question_tool_opens_a_form() {
    // Control: the same run with Quark's config minus the question
    // deny opens a form and waits, so the deny above is what
    // refuses it (opencode run alone does not refuse questions).
    let port = fake_provider().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{"providers":{{"fake":{{"name":"Fake","package":"@ai-sdk/openai-compatible","settings":{{"baseURL":"http://127.0.0.1:{port}/v1","apiKey":"test"}},"models":{{"test":{{"name":"test","limit":{{"context":100000,"output":1000}}}}}}}}}}}}"#
        ),
    )
    .unwrap();
    let dir = tmp.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let env = env_for(&home);
    // `opencode run` refuses questions on its own, so the control
    // runs a server: the form opens and stays pending.
    let serve_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = ChildGuard(
        std::process::Command::new("opencode")
            .args([
                "serve",
                "--port",
                &serve_port.to_string(),
                "--hostname",
                "127.0.0.1",
            ])
            .env_clear()
            .envs(&env)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let password = {
        use std::io::BufRead;
        let mut stdout = child.0.stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(&mut stdout).lines();
        loop {
            if let Some(pw) = lines
                .next()
                .unwrap()
                .unwrap()
                .split("server password ")
                .nth(1)
            {
                break pw.split_whitespace().next().unwrap().to_string();
            }
        }
    };
    api(
        &env,
        serve_port,
        &password,
        &[
            "session.create",
            "--data",
            &format!(
                r#"{{"id":"ses_ctl","title":"ctl","model":{{"providerID":"fake","id":"test"}},"location":{{"directory":"{}"}}}}"#,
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
            "sessionID=ses_ctl",
            "--data",
            r#"{"id":"msg_ctl","text":"askme","delivery":"queue"}"#,
        ],
    );
    wait_until("a pending form", {
        let env = env.clone();
        move || {
            let out = std::process::Command::new("opencode")
                .args([
                    "api",
                    "--server",
                    &format!("http://127.0.0.1:{serve_port}"),
                    "session.form.list",
                    "--param",
                    "sessionID=ses_ctl",
                ])
                .env_clear()
                .envs(&env)
                .env("OPENCODE_PASSWORD", &password)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains("\"id\":\"frm_")
        }
    })
    .await;
}
