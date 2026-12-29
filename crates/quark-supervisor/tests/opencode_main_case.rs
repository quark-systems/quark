//! The main case, joined: a real OpenCode worker under the real
//! supervisor, on a fake provider. A form opens, a message waits,
//! the coordinator answers by key, the provider sees the answer in
//! the tool result, and then the message arrives.
//!
//! Ignored: needs `opencode` 2.6.7 on `PATH`. Temporary HOME only,
//! carried in the assignment's environment, never the process's.
//! The question tool is allowed for this test only, through the
//! `allow-question-test` feature on `quark-harness`, which a
//! production build never enables.

#![allow(clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};

use quark_core::{ProjectId, TaskId};
use quark_harness::ManifestRegistry;
use quark_sessions::pty::PtySupervisor;
use quark_supervisor::{Supervisor, WorkerUrls};
use quark_systems::TaskState;

use common::{eventually, Env};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Main,
    Subagent,
}

#[derive(Default, Debug)]
struct Seen {
    tool_results: Vec<String>,
    user_texts: Vec<String>,
    /// Every provider-visible arrival, in order: `tool:<result>`
    /// and `user:<text>`, so a delivery can be placed after the
    /// tool result that answered the form.
    order: Vec<String>,
    question_calls: usize,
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

fn sse_tool(name: &str, args: serde_json::Value) -> String {
    let chunk = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [
            {"id": "call_1", "type": "function", "function": {"name": name, "arguments": args.to_string()}}
        ]}, "finish_reason": null}]
    });
    let done = serde_json::json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
    });
    format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n")
}

fn question_args() -> serde_json::Value {
    serde_json::json!({"questions": [{
        "header": "Pick", "question": "Pick one?",
        "options": [{"label": "A", "value": "a", "description": "choice A"}],
        "multiple": false
    }]})
}

async fn fake_provider(scenario: Scenario, seen: Arc<Mutex<Seen>>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let seen = seen.clone();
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
                let mut has_result = false;
                let mut last_user = String::new();
                if let Some(ms) = req["messages"].as_array() {
                    for m in ms {
                        if m["role"] == "tool" {
                            has_result = true;
                            let text =
                                m["content"]
                                    .as_str()
                                    .map(str::to_string)
                                    .unwrap_or_else(|| {
                                        serde_json::to_string(&m["content"]).unwrap_or_default()
                                    });
                            let mut s = seen.lock().unwrap();
                            s.tool_results.push(text.clone());
                            s.order.push(format!("tool:{text}"));
                        }
                        if m["role"] == "user" {
                            if let Some(c) = m["content"].as_str() {
                                last_user = c.to_string();
                            }
                            let mut s = seen.lock().unwrap();
                            let text = m["content"].as_str().unwrap_or_default().to_string();
                            s.user_texts.push(text.clone());
                            s.order.push(format!("user:{text}"));
                        }
                    }
                }
                let data = if has_result {
                    sse_text("done")
                } else if scenario == Scenario::Subagent
                    && !last_user.contains("You are a subagent")
                {
                    // The main session starts a subagent that asks.
                    sse_tool(
                        "subagent",
                        serde_json::json!({"agent": "asker", "description": "ask", "prompt": "askme"}),
                    )
                } else {
                    seen.lock().unwrap().question_calls += 1;
                    sse_tool("question", question_args())
                };
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{data}",
                            data.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    port
}

async fn run(scenario: Scenario) {
    let env = Env::new();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let provider_port = fake_provider(scenario, seen.clone()).await;

    let home = env.dir.path().join("home");
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    // Built as JSON, not a brace-counted template: a hand-counted
    // extra `}` made OpenCode reject the whole file ("rejected
    // malformed JSON"), so the fake provider never loaded and the
    // worker sat on "Model unavailable: fake/test" with zero
    // provider requests.
    let mut config_json = serde_json::json!({
        "providers": {"fake": {
            "name": "Fake",
            "package": "@ai-sdk/openai-compatible",
            "settings": {"baseURL": format!("http://127.0.0.1:{provider_port}/v1"), "apiKey": "test"},
            "models": {"test": {"name": "test", "limit": {"context": 100000, "output": 1000}}},
        }},
    });
    if scenario == Scenario::Subagent {
        // The `agents` key: verified with `opencode debug config`
        // against 2.6.7, which normalizes it to the custom agent.
        config_json["agents"] = serde_json::json!({"asker": {
            "mode": "subagent",
            "prompt": "Ask with the question tool.",
            "tools": {"question": true, "bash": false, "edit": false, "write": false},
            "permissions": [{"action": "question", "resource": "*", "effect": "allow"}],
        }});
    }
    std::fs::write(
        home.join(".config/opencode/opencode.json"),
        serde_json::to_string(&config_json).unwrap(),
    )
    .unwrap();

    let hook_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_port = hook_listener.local_addr().unwrap().port();
    let mut config = env.config();
    config.worker_urls = Some(WorkerUrls {
        base: format!("http://127.0.0.1:{hook_port}"),
    });
    config.ready_timeout = std::time::Duration::from_secs(30);
    let pty = Arc::new(PtySupervisor::new());
    let worktrees = env.worktrees.clone();
    let sup = Supervisor::open(
        env.log(),
        Arc::new(ManifestRegistry::builtin()),
        worktrees,
        pty.clone(),
        Arc::new(common::NativeOnly),
        config,
    )
    .await
    .unwrap();
    let recorder = sup.recorder();
    tokio::spawn(async move {
        let _ = axum::serve(hook_listener, quark_worker::http::router(recorder)).await;
    });

    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let mut req = env.request("t1");
    req.assignment.harness = "opencode".into();
    req.assignment.model = Some("fake/test".into());
    req.assignment.effort = None;
    // The temporary home rides in the assignment, so the PTY
    // session and the launch's catalog check both see it and the
    // test process's own home is untouched.
    for (k, v) in [
        ("HOME", home.clone()),
        ("XDG_DATA_HOME", home.join(".local/share")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local/state")),
        ("XDG_CACHE_HOME", home.join(".cache")),
    ] {
        req.assignment
            .env
            .insert(k.into(), v.to_string_lossy().into_owned());
    }
    sup.spawn(req).await.unwrap();

    // The form opens as a decision (real opencode startup is slow).
    let mut form_key: Option<String> = None;
    for _ in 0..600 {
        sup.tick().await.unwrap();
        form_key = sup
            .task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .iter()
            .find(|k| k.starts_with("form:"))
            .cloned();
        if form_key.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let form_key = form_key.expect("the form never asked");
    // A message waits while the form is open.
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Queued,
        "steer delivered over an open form"
    );
    // The coordinator answers by key; the provider sees the answer
    // in the tool result.
    sup.answer(&p, &t, &form_key, "A", "user", None)
        .await
        .unwrap();
    for _ in 0..120 {
        sup.tick().await.unwrap();
        if seen
            .lock()
            .unwrap()
            .tool_results
            .iter()
            .any(|r| r.contains("=\"A\"") || r.contains("=\"a\""))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(
        seen.lock()
            .unwrap()
            .tool_results
            .iter()
            .any(|r| r.contains("=\"A\"") || r.contains("=\"a\"")),
        "answer never reached the model: {:?}",
        seen.lock().unwrap().tool_results
    );
    // The waiting message now arrives in OpenCode: the provider
    // itself sees "carry on" as a user message, after the tool
    // result carrying the answer. A steer merely leaving the
    // queued state is not arrival.
    eventually("the provider sees the waiting message", async || {
        sup.tick().await.unwrap();
        seen.lock()
            .unwrap()
            .user_texts
            .iter()
            .any(|u| u.contains("carry on"))
    })
    .await;
    let order = seen.lock().unwrap().order.clone();
    let answered = order
        .iter()
        .position(|e| e.starts_with("tool:") && (e.contains("=\"A\"") || e.contains("=\"a\"")))
        .expect("no answered tool result in the provider order");
    let delivered = order
        .iter()
        .position(|e| e.starts_with("user:") && e.contains("carry on"))
        .expect("no delivered 'carry on' in the provider order");
    assert!(
        delivered > answered,
        "the message arrived before the answer: {order:?}"
    );
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn a_form_in_the_main_session_waits_answers_and_then_delivers() {
    run(Scenario::Main).await;
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn a_form_in_a_subagent_session_waits_answers_and_then_delivers() {
    run(Scenario::Subagent).await;
}
