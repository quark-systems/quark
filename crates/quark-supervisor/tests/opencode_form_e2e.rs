//! A real OpenCode worker's question tool, through Quark's plugin.
//!
//! Ignored: needs `opencode` 2.6.7 on `PATH`. Run with
//! `cargo test -p quark-supervisor --test opencode_form_e2e -- --ignored`.
//! Temporary HOME only, a scripted fake provider, and a local hook
//! server standing in for quarkd: no real provider or session is
//! ever reached. The plugin forwards `form.created` and replies
//! through `ctx.session.form.reply` by id; a cancel goes through
//! `ctx.session.form.cancel`.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Mode {
    #[default]
    Answer,
    Cancel,
}

#[derive(Clone, Default, Debug)]
struct State {
    mode: Mode,
    answered: bool,
    cancelled: bool,
    asked: Vec<String>,
    /// Tool-result messages the provider saw, in order.
    tool_results: Vec<String>,
    /// Whether the plugin forwarded a form_cancelled for a cancel.
    cancel_forwarded: bool,
}

fn sse_tool() -> String {
    let chunk = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [
            {"id": "call_1", "type": "function", "function": {"name": "question",
             "arguments": serde_json::json!({"questions": [{
                 "header": "Pick", "question": "Pick one?",
                 "options": [{"label": "A", "value": "a", "description": "choice A"}],
                 "multiple": false
             }] }).to_string()}}
        ]}, "finish_reason": null}]
    });
    let done = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
    });
    format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n")
}

fn sse_text(text: &str) -> String {
    let chunk = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}]
    });
    let done = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
    });
    format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n")
}

fn read_request(stream: &mut std::net::TcpStream) -> (String, String) {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if stream.read_exact(&mut byte).is_err() {
            return (String::new(), String::new());
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let line = head.lines().next().unwrap_or("").to_string();
    let len: usize = head
        .lines()
        .find_map(|l| {
            let lower = l.to_ascii_lowercase();
            let v = lower.strip_prefix("content-length:")?.trim();
            v.parse().ok()
        })
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 && stream.read_exact(&mut body).is_err() {
        return (line, String::new());
    }
    (line, String::from_utf8_lossy(&body).to_string())
}

fn respond(stream: &mut std::net::TcpStream, status: &str, content_type: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

fn start_provider(state: Arc<Mutex<State>>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let state = state.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let (_, body) = read_request(&mut stream);
                if body.is_empty() {
                    return;
                }
                let req: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                if let Some(ms) = req["messages"].as_array() {
                    for m in ms {
                        if m["role"] == "tool" {
                            state.lock().unwrap().tool_results.push(
                                m["content"]
                                    .as_str()
                                    .map(str::to_string)
                                    .unwrap_or_else(|| {
                                        serde_json::to_string(&m["content"]).unwrap_or_default()
                                    }),
                            );
                        }
                    }
                }
                let has_result = req["messages"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m["role"] == "tool"));
                let data = if has_result {
                    sse_text("done")
                } else {
                    sse_tool()
                };
                respond(&mut stream, "200 OK", "text/event-stream", &data);
            });
        }
    });
    port
}

fn start_hook(state: Arc<Mutex<State>>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let state = state.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let (line, body) = read_request(&mut stream);
                if line.is_empty() {
                    return;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("").to_string();
                let mut st = state.lock().unwrap();
                if method == "POST" {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                        if v["tool"] == "form_asked" {
                            let id = v["form_id"].as_str().unwrap_or("").to_string();
                            st.asked.push(id.clone());
                            // The coordinator answers (or cancels)
                            // once the question has been seen.
                            if st.mode == Mode::Answer {
                                st.answered = true;
                            } else {
                                st.cancelled = true;
                            }
                        }
                        if v["tool"] == "form_cancelled" {
                            st.cancel_forwarded = true;
                        }
                    }
                    respond(&mut stream, "200 OK", "application/json", "{}");
                } else if path.contains("/form-answer/") {
                    if st.answered {
                        respond(
                            &mut stream,
                            "200 OK",
                            "application/json",
                            r#"{"id":"ans_1","answer":{"q0":"a"}}"#,
                        );
                    } else {
                        respond(&mut stream, "404 Not Found", "application/json", "{}");
                    }
                } else if path.contains("/form-cancel/") {
                    if st.cancelled {
                        respond(
                            &mut stream,
                            "200 OK",
                            "application/json",
                            r#"{"id":"can_1","cancel":true}"#,
                        );
                    } else {
                        respond(&mut stream, "404 Not Found", "application/json", "{}");
                    }
                } else {
                    respond(&mut stream, "404 Not Found", "application/json", "{}");
                }
            });
        }
    });
    port
}

struct ChildGuard(std::process::Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn api(env: &HashMap<String, String>, port: u16, password: &str, args: &[&str]) {
    let server = format!("http://127.0.0.1:{port}");
    let mut full = vec!["api", "--server", server.as_str()];
    full.extend_from_slice(args);
    let out = std::process::Command::new("opencode")
        .args(full)
        .env_clear()
        .envs(env)
        .env("OPENCODE_PASSWORD", password)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "api {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Run against `opencode serve`, not `opencode run`: `run` cancels
/// every form itself ("Cancelled a request for input this run
/// cannot answer"), so a passing turn there proves nothing about
/// our answer. On a server the form stays pending until the plugin
/// replies or cancels it, and the provider sees the tool result.
fn run(mode: Mode) -> State {
    let state = Arc::new(Mutex::new(State {
        mode,
        ..Default::default()
    }));
    let provider_port = start_provider(state.clone());
    let hook_port = start_hook(state.clone());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let plugin_dir = home.join("plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../quark-harness/src/opencode_worker.ts"
        ),
        plugin_dir.join("server.ts"),
    )
    .unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{
  "providers": {{"fake": {{"name": "Fake", "package": "@ai-sdk/openai-compatible",
    "settings": {{"baseURL": "http://127.0.0.1:{}/v1", "apiKey": "test"}},
    "models": {{"test": {{"name": "test", "limit": {{"context": 100000, "output": 1000}}}}}}}}}},
  "plugins": [{{"package": "{}"}}]
}}"#,
            provider_port,
            plugin_dir.display()
        ),
    )
    .unwrap();
    let mut env: HashMap<String, String> = [
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string()),
        ),
        ("HOME".to_string(), home.to_str().unwrap().to_string()),
        (
            "QUARK_HOOK_URL".to_string(),
            format!("http://127.0.0.1:{hook_port}/hooks/t1/g1"),
        ),
        ("QUARK_WORKER_TOKEN".to_string(), "test-token".to_string()),
    ]
    .into_iter()
    .collect();
    for (k, v) in [
        ("XDG_DATA_HOME", home.join(".local/share")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local/state")),
        ("XDG_CACHE_HOME", home.join(".cache")),
    ] {
        env.insert(k.to_string(), v.to_str().unwrap().to_string());
    }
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
                r#"{{"id":"ses_form","title":"form","model":{{"providerID":"fake","id":"test"}},"location":{{"directory":"{}"}}}}"#,
                work.display()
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
            "sessionID=ses_form",
            "--data",
            r#"{"id":"msg_form","text":"askme","delivery":"queue"}"#,
        ],
    );
    // Wait until the model got the tool result back.
    for _ in 0..120 {
        let s = state.lock().unwrap();
        if !s.tool_results.is_empty() || s.cancel_forwarded {
            break;
        }
        drop(s);
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let snapshot = state.lock().unwrap().clone();
    snapshot
}

#[test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
fn a_form_is_forwarded_and_answered_by_id() {
    let state = run(Mode::Answer);
    assert!(!state.asked.is_empty(), "plugin never forwarded form_asked");
    assert!(
        state
            .tool_results
            .iter()
            .any(|r| r.contains("=\"a\"") || r.contains("q0") && r.contains("\"a\"")),
        "the model never got the chosen answer in the tool result: {:?}",
        state.tool_results
    );
}

#[test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
fn a_form_cancelled_through_the_api_carries_on() {
    let state = run(Mode::Cancel);
    assert!(!state.asked.is_empty(), "plugin never forwarded form_asked");
    assert!(
        state.cancel_forwarded,
        "the plugin never forwarded the cancel, so the turn did not carry on through our cancel"
    );
    // A cancel ends the turn without a tool result, so the proof
    // is the forwarded cancel above: only our cancel could close
    // the form on a server.
}
