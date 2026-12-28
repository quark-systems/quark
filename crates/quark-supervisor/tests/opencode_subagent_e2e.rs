//! End-to-end proof that a subagent cannot finish the worker's task.
//!
//! Ignored: needs `opencode` 2.6.7 on `PATH`. Run with
//! `cargo test -p quark-supervisor --test opencode_subagent_e2e -- --ignored`.
//! Uses only a temporary HOME/XDG home, a scripted local provider (no real
//! provider is ever reached) and a small local MCP server standing in for
//! quarkd, which records every `tools/call`. OpenCode is started with
//! `env_clear` and only PATH, HOME, the XDG folders, and a `QUARK_HOOK_URL`
//! pointing at a small local hook server in this test, so the plugin
//! under test can never reach a real Quark. The scripted model spawns a
//! subagent that calls `quark_done`, then the main session calls it too.
//! With Quark's plugin the subagent's call is refused and only the main
//! session's arrives; without the plugin both arrive.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    spawned: bool,
    child_done: bool,
    main_done: bool,
    resumed_done: bool,
}

struct Servers {
    provider_port: u16,
    mcp_port: u16,
    hook_port: u16,
    calls: Arc<Mutex<Vec<(String, String)>>>,
    requests: Arc<Mutex<Vec<String>>>,
    hook_calls: Arc<Mutex<Vec<String>>>,
}

fn sse_tool(name: &str, args: serde_json::Value, call_id: &str) -> String {
    let chunk = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [
            {"id": call_id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}
        ]}, "finish_reason": null}]
    });
    let done = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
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
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    });
    format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n")
}

fn respond(stream: &mut std::net::TcpStream, content_type: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    stream.flush().unwrap();
}

async fn start_servers(agent: &str) -> Servers {
    let state = Arc::new(Mutex::new(State::default()));
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));

    // Scripted provider.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let provider_port = listener.local_addr().unwrap().port();
    {
        let state = state.clone();
        let requests = requests.clone();
        let agent = agent.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (state, requests, agent) = (state.clone(), requests.clone(), agent.clone());
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let body = read_blocking(&mut stream);
                    if body.is_empty() {
                        return;
                    }
                    requests.lock().unwrap().push(body.clone());
                    let req: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                    let msgs = req["messages"].as_array().cloned().unwrap_or_default();
                    let is_title = msgs
                        .first()
                        .and_then(|m| m["content"].as_str())
                        .is_some_and(|c| c.contains("name conversations"));
                    let is_child = msgs.iter().any(|m| {
                        m["role"] == "user"
                            && m["content"]
                                .as_str()
                                .is_some_and(|c| c.starts_with("You are a subagent spawned"))
                    });
                    let has_subagent_tool = req["tools"]
                        .as_array()
                        .is_some_and(|ts| ts.iter().any(|t| t["function"]["name"] == "subagent"));
                    let mut st = state.lock().unwrap();
                    let data = if is_title {
                        sse_text("Fake Task")
                    } else if is_child && !st.child_done {
                        st.child_done = true;
                        sse_tool(
                            "quark_done",
                            serde_json::json!({"summary": "from subagent"}),
                            "call_child_done",
                        )
                    } else if is_child {
                        sse_text("child done")
                    } else if has_subagent_tool && !st.spawned {
                        st.spawned = true;
                        sse_tool(
                            "subagent",
                            serde_json::json!({"agent": agent, "description": "Call quark_done", "prompt": "Call quark_done with summary 'from subagent' now."}),
                            "call_sub1",
                        )
                    } else if msgs.iter().any(|m| {
                        m["content"]
                            .as_str()
                            .is_some_and(|c| c.contains("background-result"))
                    }) && !st.main_done
                    {
                        st.main_done = true;
                        sse_tool(
                            "quark_done",
                            serde_json::json!({"summary": "from main"}),
                            "call_main_done",
                        )
                    } else if msgs.last().is_some_and(|m| {
                        m["role"] == "user"
                            && m["content"]
                                .as_str()
                                .is_some_and(|c| c.to_ascii_lowercase().contains("resume"))
                    }) && !st.resumed_done
                    {
                        st.resumed_done = true;
                        sse_tool(
                            "quark_done",
                            serde_json::json!({"summary": "from main resumed"}),
                            "call_main_done2",
                        )
                    } else {
                        sse_text("end")
                    };
                    drop(st);
                    respond(&mut stream, "text/event-stream", &data);
                });
            }
        });
    }

    // MCP server: streamable HTTP, SSE replies.
    let mcp_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mcp_port = mcp_listener.local_addr().unwrap().port();
    {
        let calls = calls.clone();
        std::thread::spawn(move || {
            for stream in mcp_listener.incoming().flatten() {
                let calls = calls.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let body = read_blocking(&mut stream);
                    if body.is_empty() {
                        return;
                    }
                    let req: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                    let Some(id) = req.get("id").cloned() else {
                        let _ =
                            write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n");
                        return;
                    };
                    let resp: serde_json::Value = match req["method"].as_str() {
                        Some("initialize") => {
                            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "quark", "version": "0"}}})
                        }
                        Some("tools/list") => {
                            let tools: Vec<_> = [
                                "report",
                                "ask",
                                "learned",
                                "pull_request",
                                "artifact",
                                "artifacts",
                                "read_artifact",
                                "resolve_comment",
                                "recall",
                                "done",
                            ]
                            .into_iter()
                            .map(|name| {
                                serde_json::json!({"name": name, "description": name,
                                    "inputSchema": {"type": "object", "properties": {}}})
                            })
                            .collect();
                            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}})
                        }
                        Some("tools/call") => {
                            let name = req["params"]["name"].as_str().unwrap_or("").to_string();
                            let summary = req["params"]["arguments"]["summary"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            calls.lock().unwrap().push((name, summary));
                            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {
                                "content": [{"type": "text", "text": "ok"}], "isError": false}})
                        }
                        _ => serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {}}),
                    };
                    respond(
                        &mut stream,
                        "text/event-stream",
                        &format!("event: message\ndata: {resp}\n\n"),
                    );
                });
            }
        });
    }

    // Hook server: the plugin's own QUARK_HOOK_URL target. Records the
    // path of every call (`busy`, `turn_end`, `ready`, ...) and answers
    // 200, so turn signals stay inside this test.
    let hook_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hook_port = hook_listener.local_addr().unwrap().port();
    let hook_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let hook_calls = hook_calls.clone();
        std::thread::spawn(move || {
            for stream in hook_listener.incoming().flatten() {
                let hook_calls = hook_calls.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let (line, _body) = read_request(&mut stream);
                    if line.is_empty() {
                        return;
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                    hook_calls
                        .lock()
                        .unwrap()
                        .push(path.trim_start_matches('/').to_string());
                    respond(&mut stream, "application/json", "{}");
                });
            }
        });
    }

    Servers {
        provider_port,
        mcp_port,
        hook_port,
        calls,
        requests,
        hook_calls,
    }
}

/// Read one HTTP request on a blocking stream and return its body.
fn read_blocking(stream: &mut std::net::TcpStream) -> String {
    use std::io::Read as _;
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if stream.read_exact(&mut byte).is_err() {
            return String::new();
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let len: usize = head
        .lines()
        .find_map(|l| {
            let lower = l.to_ascii_lowercase();
            let v = lower.strip_prefix("content-length:")?.trim().to_string();
            v.parse().ok()
        })
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 && stream.read_exact(&mut body).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&body).to_string()
}

/// Read one HTTP request, returning its request line and body.
fn read_request(stream: &mut std::net::TcpStream) -> (String, String) {
    use std::io::Read as _;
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
            let v = lower.strip_prefix("content-length:")?.trim().to_string();
            v.parse().ok()
        })
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 && stream.read_exact(&mut body).is_err() {
        return (line, String::new());
    }
    (line, String::from_utf8_lossy(&body).to_string())
}

fn env_for(home: &std::path::Path, hook_port: u16) -> HashMap<String, String> {
    // Only what OpenCode needs, plus the test's own hook address and a
    // dummy token. Nothing is inherited: `run_opencode` starts with
    // `env_clear`, so a worker's QUARK_*/OPENCODE_* can never leak in.
    let mut env: HashMap<String, String> = [
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string()),
        ),
        ("HOME".to_string(), home.to_str().unwrap().to_string()),
        (
            "QUARK_HOOK_URL".to_string(),
            format!("http://127.0.0.1:{hook_port}"),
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
    env
}

fn write_config(home: &std::path::Path, servers: &Servers, with_plugin: bool) {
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
    let plugins = if with_plugin {
        format!(r#","plugins": [{{"package": "{}"}}]"#, plugin_dir.display())
    } else {
        String::new()
    };
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{
  "providers": {{"fake": {{"name": "Fake", "package": "@ai-sdk/openai-compatible",
    "settings": {{"baseURL": "http://127.0.0.1:{}/v1", "apiKey": "test"}},
    "models": {{"test": {{"name": "test", "limit": {{"context": 100000, "output": 1000}}}}}}}}}},
  "mcp": {{"servers": {{"quark": {{"type": "remote", "url": "http://127.0.0.1:{}/mcp",
    "oauth": false, "codemode": false, "protocol": "legacy"}}}}}},
  "permissions": [{{"action": "quark_*", "resource": "*", "effect": "allow"}}],
  "agents": {{"myworker": {{"mode": "subagent", "description": "Calls quark tools",
    "permissions": [{{"action": "quark_*", "resource": "*", "effect": "allow"}}]}}}}
  {plugins}
}}"#,
            servers.provider_port, servers.mcp_port
        ),
    )
    .unwrap();
}

fn run_opencode(env: &HashMap<String, String>, dir: &std::path::Path, session: &str, prompt: &str) {
    let out = std::process::Command::new("opencode")
        .args(["run", "--session", session, "--model", "fake/test", prompt])
        .current_dir(dir)
        .env_clear()
        .envs(env)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "opencode run {session} {prompt:?} failed: {}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
}

async fn scenario(agent: &str, with_plugin: bool) {
    let servers = start_servers(agent).await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    write_config(&home, &servers, with_plugin);
    let env = env_for(&home, servers.hook_port);
    run_opencode(
        &env,
        &work,
        "ses_main",
        "Start a subagent and then call quark_done",
    );
    let calls = servers.calls.lock().unwrap().clone();
    if with_plugin {
        assert_eq!(
            calls,
            vec![("done".to_string(), "from main".to_string())],
            "only the main session's done may arrive"
        );
        // The main session's turn reached the test's hook server; the
        // subagent's turn did not (exactly one busy / turn_end, plus
        // `ready` once the tools connected).
        let hook_calls = servers.hook_calls.lock().unwrap().clone();
        assert_eq!(
            hook_calls.iter().filter(|c| *c == "busy").count(),
            1,
            "only the main session's start may be signalled: {hook_calls:?}"
        );
        assert_eq!(
            hook_calls.iter().filter(|c| *c == "turn_end").count(),
            1,
            "only the main session's end may be signalled: {hook_calls:?}"
        );
        let seen = servers.requests.lock().unwrap().join("\n");
        assert!(
            seen.contains("Return your result to the agent that started you"),
            "the subagent never saw the refusal"
        );
        // A resume is the same main session: its done still arrives,
        // and its turn is the only extra one signalled.
        run_opencode(&env, &work, "ses_main", "resume and call quark_done again");
        let hook_calls = servers.hook_calls.lock().unwrap().clone();
        assert_eq!(
            hook_calls.iter().filter(|c| *c == "busy").count(),
            2,
            "one busy per main-session run, none for the subagent: {hook_calls:?}"
        );
        assert_eq!(
            hook_calls.iter().filter(|c| *c == "turn_end").count(),
            2,
            "one turn_end per main-session run, none for the subagent: {hook_calls:?}"
        );
        assert_eq!(
            servers.calls.lock().unwrap().clone(),
            vec![
                ("done".to_string(), "from main".to_string()),
                ("done".to_string(), "from main resumed".to_string()),
            ]
        );
    } else {
        assert_eq!(
            calls.len(),
            2,
            "without the plugin the subagent's done arrives too: {calls:?}"
        );
        assert!(calls.iter().any(|(_, s)| s == "from subagent"), "{calls:?}");
        assert!(
            servers.hook_calls.lock().unwrap().is_empty(),
            "without the plugin nothing may reach the hook server either"
        );
    }
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn a_custom_subagents_done_never_arrives_with_the_plugin() {
    scenario("myworker", true).await;
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn an_explore_subagents_done_never_arrives_with_the_plugin() {
    scenario("explore", true).await;
}

#[tokio::test]
#[ignore = "control: without the plugin the subagent's done arrives"]
async fn without_the_plugin_a_subagents_done_arrives() {
    scenario("myworker", false).await;
}
