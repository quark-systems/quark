//! Transcript tap and coordinator chat, end to end through the API.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::{Event, EventType, TaskKind, TaskState};
use quark_transcript::SessionRoots;
use quarkd::api::{self, AppState};
use quarkd::chat::{Delivery, RecordingInput};
use quarkd::engine::{EngineTask, FleetSnapshot, StubEngine};
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    app: Router,
    store: Arc<Store>,
    engine: Arc<StubEngine>,
    chat: Arc<RecordingInput>,
    roots: SessionRoots,
    dir: tempfile::TempDir,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(StubEngine::new());
    let chat = Arc::new(RecordingInput::new());
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(dir.path()),
    ));
    let app = api::router(AppState {
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        store: store.clone(),
        engine: engine.clone(),
        chat: chat.clone(),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(dir.path().join("home")),
    });
    let roots = SessionRoots {
        claude: vec![dir.path().join("claude")],
        codex: vec![dir.path().join("codex")],
        pi: vec![dir.path().join("pi")],
        kiro: vec![dir.path().join("kiro")],
        antigravity: vec![dir.path().join("agy")],
    };
    Harness {
        app,
        store,
        engine,
        chat,
        roots,
        dir,
    }
}

impl Harness {
    fn projector(&self) -> Projector {
        Projector::new(self.store.clone(), self.engine.clone())
            .with_session_roots(self.roots.clone())
    }

    fn events(&self, after: i64) -> Vec<Event> {
        self.store.events_after(after, 1000).unwrap()
    }
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

fn slug(p: &Path) -> String {
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn append(path: &Path, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

fn claude_user(text: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": text}, "timestamp": "2026-10-02T10:00:00Z"})
}

fn claude_reply(text: &str) -> Value {
    json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
}

#[tokio::test]
async fn session_logs_become_coordinator_and_worker_events() {
    let h = harness();
    let workspace = h.dir.path().join("workspace");
    let worktree = h.dir.path().join("worktrees/fix-42");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();

    let (_, project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": workspace})),
    )
    .await;
    let pid = project["id"].as_str().unwrap().to_string();
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![EngineTask {
            id: "fix-42".into(),
            title: "Fix #42".into(),
            kind: Some(TaskKind::Ship),
            state: TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            worktree: Some(worktree.clone()),
            worktree_at: None,
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
            session_ended: false,
            terminal: None,
        }],
    });

    // The coordinator runs Pi in the workspace root; the worker runs Claude
    // Code in its worktree.
    let pi_log = h.dir.path().join(format!(
        "pi/sessions/--{}--/2026-10-02T10-00-00-000Z_s.jsonl",
        workspace
            .to_string_lossy()
            .trim_start_matches('/')
            .replace('/', "-")
    ));
    append(
        &pi_log,
        &[
            json!({"type": "session", "version": 3, "id": "s", "timestamp": "t", "cwd": workspace}),
            json!({"type": "message", "id": "1", "parentId": null, "timestamp": "2026-10-02T10:00:00Z",
                   "message": {"role": "user", "content": "fix #42", "timestamp": 1}}),
        ],
    );
    let claude_log = h
        .dir
        .path()
        .join(format!("claude/projects/{}/w.jsonl", slug(&worktree)));
    append(
        &claude_log,
        &[claude_user("Fix #42"), claude_reply("On it.")],
    );

    let projector = h.projector();
    projector.refresh_all().await.unwrap();
    let events = h.events(0);
    let types: Vec<_> = events.iter().map(|e| e.event_type).collect();
    assert_eq!(
        types,
        vec![
            EventType::ProjectUpdated,
            EventType::TaskCreated,
            EventType::CoordinatorMessage,
            EventType::WorkerTranscript,
            EventType::WorkerTranscript,
        ]
    );
    let tid = events[1].payload["id"].as_str().unwrap();
    assert_eq!(events[2].payload["coordinator_id"], pid.as_str());
    assert_eq!(events[2].payload["entry"]["role"], "user");
    assert_eq!(events[2].payload["entry"]["text"], "fix #42");
    assert_eq!(events[3].payload["task_id"], tid);
    assert_eq!(events[4].payload["entry"]["role"], "assistant");
    assert_eq!(events[4].payload["entry"]["text"], "On it.");
    let last = events.last().unwrap().seq;

    let (status, history) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/transcript"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert_eq!(history[1]["id"], events[4].seq);
    assert_eq!(history[1]["role"], "assistant");
    assert_eq!(history[1]["text"], "On it.");
    let (_, paged) = call(
        &h.app,
        "GET",
        &format!("/v1/tasks/{tid}/transcript?after={}", events[3].seq),
        None,
    )
    .await;
    assert_eq!(paged.as_array().unwrap().len(), 1);
    let (_, chat) = call(
        &h.app,
        "GET",
        &format!("/v1/coordinators/{pid}/messages"),
        None,
    )
    .await;
    assert_eq!(chat.as_array().unwrap().len(), 1);
    assert_eq!(chat[0]["role"], "user");
    let (status, _) = call(&h.app, "GET", "/v1/tasks/tsk_missing/transcript", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Nothing new: nothing emitted.
    projector.refresh_all().await.unwrap();
    assert!(h.events(last).is_empty());

    // Only what was appended is emitted, including after a daemon restart,
    // because the offset is stored with the events.
    append(&claude_log, &[claude_reply("Tests pass.")]);
    let restarted = h.projector();
    restarted.refresh_all().await.unwrap();
    let new = h.events(last);
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].event_type, EventType::WorkerTranscript);
    assert_eq!(new[0].payload["entry"]["text"], "Tests pass.");
}

/// Quark's memory curator and side chats run `codex exec` in the
/// coordinator's directory. Earlier versions read such a run as the
/// coordinator's conversation and stopped reading the real one.
#[tokio::test]
async fn a_coordinators_conversation_comes_back_after_a_one_off_codex_run_was_read_as_it() {
    use quark_systems::{TranscriptEntry, TranscriptRole};
    use quarkd::store::TranscriptSource;

    let h = harness();
    let workspace = h.dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let (_, project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": workspace})),
    )
    .await;
    let pid = project["id"].as_str().unwrap().to_string();
    let source = TranscriptSource::Coordinator {
        project_id: pid.clone(),
    };

    let meta = |source: &str| {
        json!({"timestamp": "2026-11-15T10:00:00.000Z", "type": "session_meta",
               "payload": {"id": source, "cwd": workspace, "source": source}})
    };
    let user = |ts: &str, text: &str| {
        json!({"timestamp": ts, "type": "event_msg", "payload": {"type": "item_completed",
               "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}})
    };
    let reply = |ts: &str, text: &str| {
        json!({"timestamp": ts, "type": "response_item", "payload": {"type": "message",
               "role": "assistant", "content": [{"type": "output_text", "text": text}]}})
    };
    let day = |d: &str| h.dir.path().join("codex/sessions/2026").join(d);
    let session = day("11/15").join("rollout-2026-11-15T10-00-00-a.jsonl");
    append(
        &session,
        &[
            meta("cli"),
            user("2026-11-15T10:00:01.000Z", "Ship it"),
            reply("2026-11-15T10:00:02.000Z", "Shipped."),
        ],
    );
    let run = day("12/26").join("rollout-2026-12-26T03-00-00-b.jsonl");
    append(
        &run,
        &[
            meta("exec"),
            user("2026-12-26T03:00:01.000Z", "Curate the notes."),
            reply("2026-12-26T03:00:02.000Z", "{\"items\": []}"),
        ],
    );

    let texts = || -> Vec<String> {
        h.store
            .transcript(&source, None, 100)
            .unwrap()
            .into_iter()
            .map(|i| i.entry.text)
            .collect()
    };
    h.projector().refresh_all().await.unwrap();
    assert_eq!(texts(), ["Ship it", "Shipped."]);

    // What an earlier version left: the run's entries, and its cursor there.
    let said = |role, text: &str, ts: &str| TranscriptEntry {
        role,
        text: text.into(),
        tool_name: None,
        tool_call_id: None,
        is_error: false,
        truncated: false,
        ts: Some(ts.into()),
        tool: None,
        turn_end: false,
        compaction: None,
    };
    h.store
        .apply_transcript(
            &pid,
            &source,
            &run.to_string_lossy(),
            std::fs::metadata(&run).unwrap().len(),
            &[
                said(
                    TranscriptRole::User,
                    "Curate the notes.",
                    "2026-12-26T03:00:01.000Z",
                ),
                said(
                    TranscriptRole::Assistant,
                    "{\"items\": []}",
                    "2026-12-26T03:00:02.000Z",
                ),
            ],
        )
        .unwrap();
    // Meanwhile the person wrote, which Quark recorded as it typed it in, and
    // the coordinator answered, unread.
    let secret = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    let typed = format!("And now? {secret}");
    let sent = h
        .store
        .new_outbox_message(&pid, &typed, quark_systems::OutboxState::Sending)
        .unwrap();
    h.store.finish_outbox_delivery(&sent.id, Ok(true)).unwrap();
    let typed_at = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    append(
        &session,
        &[
            user(&typed_at, &typed),
            reply(&typed_at, "Nothing left to do."),
        ],
    );
    let before = texts();
    assert!(
        before.contains(&"{\"items\": []}".to_string()),
        "{before:?}"
    );

    h.projector().refresh_all().await.unwrap();
    let after = texts();
    assert_eq!(after.len(), 4, "{after:?}");
    assert_eq!(after[..2], ["Ship it", "Shipped."]);
    assert!(after[2].starts_with("And now?"), "{after:?}");
    assert_eq!(after[3], "Nothing left to do.");
    let kept = h.store.outbox_message(&sent.id).unwrap().text;
    assert!(!kept.contains(&secret), "{kept}");

    // Read on from there, once, and past the next run.
    append(
        &day("12/27").join("rollout-2026-12-27T03-00-00-c.jsonl"),
        &[
            meta("exec"),
            user("2026-12-27T03:00:01.000Z", "Curate again."),
        ],
    );
    h.projector().refresh_all().await.unwrap();
    assert_eq!(texts(), after);
}

#[tokio::test]
async fn a_new_logs_limit_is_news_and_an_old_logs_is_not() {
    use quark_transcript::SessionFormat;
    use quarkd::store::TranscriptSource;
    use quarkd::transcripts::TranscriptTap;

    let h = harness();
    let cwd = h.dir.path().join("workspace");
    std::fs::create_dir_all(&cwd).unwrap();
    let (_, project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": cwd})),
    )
    .await;
    let pid = project["id"].as_str().unwrap().to_string();
    // Both logs' times are before Quark reads them.
    let log = |name: &str, at: &str| {
        let path = h
            .dir
            .path()
            .join(format!("claude/projects/{}/{name}.jsonl", slug(&cwd)));
        append(
            &path,
            &[
                json!({"type": "user", "timestamp": format!("{at}:00Z"),
                       "message": {"role": "user", "content": name}}),
                json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit",
                       "timestamp": format!("{at}:01Z"),
                       "message": {"model": "<synthetic>", "role": "assistant",
                           "content": [{"type": "text", "text": "You've hit your session limit"}]}}),
            ],
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        path
    };
    // A new tap each time: one trusts the log it found for a while.
    let limited = || {
        TranscriptTap::new(h.store.clone(), h.roots.clone())
            .poll(
                &pid,
                TranscriptSource::Coordinator {
                    project_id: pid.clone(),
                },
                &cwd,
                &[SessionFormat::Claude],
                None,
            )
            .unwrap()
            .rate_limit
            .is_some()
    };
    let first = log("first", "2026-10-02T10:00");
    assert!(limited());
    log("second", "2026-10-02T11:00");
    assert!(limited(), "the second log was never read");
    let f = std::fs::File::options().append(true).open(&first).unwrap();
    f.set_modified(std::time::SystemTime::now()).unwrap();
    assert!(!limited(), "the first log's limit was acted on");
}

#[tokio::test]
async fn a_reused_worktree_slot_never_shows_the_previous_tasks_log() {
    let h = harness();
    let workspace = h.dir.path().join("workspace");
    let worktree = h.dir.path().join("pool/3/repo");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": workspace})),
    )
    .await;

    // The task that held the slot before left its conversation there.
    let logs = h
        .dir
        .path()
        .join(format!("claude/projects/{}", slug(&worktree)));
    append(
        &logs.join("earlier.jsonl"),
        &[claude_user("Fix #41"), claude_reply("Done with #41.")],
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
    let took = std::time::SystemTime::now();
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![EngineTask {
            id: "fix-43".into(),
            title: "Fix #43".into(),
            kind: Some(TaskKind::Ship),
            state: TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            worktree: Some(worktree.clone()),
            worktree_at: Some(took),
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
            session_ended: false,
            terminal: None,
        }],
    });
    let projector = h.projector();
    projector.refresh_all().await.unwrap();
    let worker = |events: &[Event]| -> Vec<String> {
        events
            .iter()
            .filter(|e| e.event_type == EventType::WorkerTranscript)
            .map(|e| {
                e.payload["entry"]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            })
            .collect()
    };
    assert!(
        worker(&h.events(0)).is_empty(),
        "attached the earlier task's log"
    );

    // Its own session starts: only that is its transcript.
    std::thread::sleep(std::time::Duration::from_millis(20));
    append(
        &logs.join("mine.jsonl"),
        &[claude_user("Fix #43"), claude_reply("On #43.")],
    );
    let restarted = h.projector();
    restarted.refresh_all().await.unwrap();
    assert_eq!(worker(&h.events(0)), ["Fix #43", "On #43."]);
}

#[tokio::test]
async fn coordinator_messages_are_typed_into_the_session() {
    let h = harness();
    let (status, body) = call(
        &h.app,
        "POST",
        "/v1/coordinators/prj_missing/messages",
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let (_, bare) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Bare"})),
    )
    .await;
    let bare = bare["id"].as_str().unwrap();
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/coordinators/{bare}/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "no_workspace");

    let (_, project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    let pid = project["id"].as_str().unwrap();
    let uri = format!("/v1/coordinators/{pid}/messages");

    for bad in ["   ", "\u{1b}[2Jgotcha"] {
        let (status, body) = call(&h.app, "POST", &uri, Some(json!({"text": bad}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_request");
    }
    assert!(h.chat.sent().is_empty());

    let (status, body) = call(
        &h.app,
        "POST",
        &uri,
        Some(json!({"text": "fix #42 and add tests for the parser"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["coordinator_id"], pid);
    assert_eq!(body["confirmed"], true);
    let sent = h.chat.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0.root, Path::new("/tmp/quark-ws"));
    assert_eq!(sent[0].1, "fix #42 and add tests for the parser");

    h.chat.set_outcome(Ok(Delivery::Unconfirmed));
    let (status, body) = call(&h.app, "POST", &uri, Some(json!({"text": "again"}))).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["confirmed"], false);

    h.chat.set_outcome(Err("pane is gone".into()));
    let (status, body) = call(&h.app, "POST", &uri, Some(json!({"text": "again"}))).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["code"], "delivery_failed");
}

#[tokio::test]
async fn a_message_sent_while_the_coordinator_works_waits_editable() {
    let h = harness();
    let (_, project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    let pid = project["id"].as_str().unwrap().to_string();
    let uri = format!("/v1/coordinators/{pid}/messages");

    // A quiet coordinator takes it at once, even when asked to queue it,
    // and the transcript records it with its id.
    let (status, body) = call(
        &h.app,
        "POST",
        &uri,
        Some(json!({"text": "hi", "queue": true})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "sent");
    let first = body["message_id"].as_str().unwrap().to_string();
    let (_, chat) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(chat[0]["text"], "hi");
    assert_eq!(chat[0]["message_id"], first.as_str());

    // While it works, the message waits.
    h.store.coordinator_says(&pid, "Running the tests").unwrap();
    let (_, body) = call(
        &h.app,
        "POST",
        &uri,
        Some(json!({"text": "and lint", "queue": true})),
    )
    .await;
    assert_eq!(body["state"], "queued");
    let mid = body["message_id"].as_str().unwrap().to_string();
    assert_eq!(h.chat.sent().len(), 1);
    let (_, outbox) = call(
        &h.app,
        "GET",
        &format!("/v1/coordinators/{pid}/outbox"),
        None,
    )
    .await;
    assert_eq!(outbox.as_array().unwrap().len(), 1);
    assert_eq!(outbox[0]["state"], "queued");

    let one = format!("{uri}/{mid}");
    let (status, body) = call(
        &h.app,
        "PATCH",
        &one,
        Some(json!({"text": "and run clippy"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["text"], "and run clippy");
    let (status, _) = call(
        &h.app,
        "PATCH",
        &format!("{uri}/msg_missing"),
        Some(json!({"text": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Send now types it in and records it after what came before.
    let (status, body) = call(&h.app, "POST", &format!("{one}:send"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "sent");
    assert_eq!(h.chat.sent()[1].1, "and run clippy");
    let (_, chat) = call(&h.app, "GET", &uri, None).await;
    let texts: Vec<_> = chat
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["hi", "Running the tests", "and run clippy"]);
    assert_eq!(chat[2]["message_id"], mid.as_str());
    let (status, _) = call(&h.app, "PATCH", &one, Some(json!({"text": "late"}))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A cancelled one never goes in.
    let (_, body) = call(
        &h.app,
        "POST",
        &uri,
        Some(json!({"text": "never mind", "queue": true})),
    )
    .await;
    assert_eq!(body["state"], "queued");
    let gone = body["message_id"].as_str().unwrap();
    let (status, body) = call(&h.app, "DELETE", &format!("{uri}/{gone}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "cancelled");
    let (_, outbox) = call(
        &h.app,
        "GET",
        &format!("/v1/coordinators/{pid}/outbox"),
        None,
    )
    .await;
    assert!(outbox.as_array().unwrap().is_empty());
    assert_eq!(h.chat.sent().len(), 2);
}

#[tokio::test]
async fn without_a_session_client_messages_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(dir.path()),
    ));
    let app = api::router(AppState {
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        store: store.clone(),
        engine: Arc::new(StubEngine::new()),
        chat: Arc::new(quarkd::chat::NoSessions),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(std::env::temp_dir().join("quark-test-home")),
    });
    let (_, project) = call(
        &app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    let pid = project["id"].as_str().unwrap();
    let (status, body) = call(
        &app,
        "POST",
        &format!("/v1/coordinators/{pid}/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "session_unavailable");
}

#[tokio::test]
async fn coordinator_commands_carry_what_the_coordinator_needs() {
    let h = harness();
    let workspace = h.dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let (_, project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": workspace})),
    )
    .await;
    let pid = project["id"].as_str().unwrap().to_string();

    // No message from the user yet: a catch up has nothing to recap from,
    // so it runs as a status report.
    let uri = format!("/v1/coordinators/{pid}/messages");
    let (status, body) = call(&h.app, "POST", &uri, Some(json!({"text": " /ahoy "}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["command"], "status_report");
    let sent = h.chat.sent();
    assert!(
        sent[0]
            .1
            .starts_with("Engine note: The user asked for a status report"),
        "{}",
        sent[0].1
    );
    assert!(sent[0].1.contains("No decisions are open."));
    // The daemon records the note where it was asked for, so its card sits
    // above the reply even when the harness's log never holds it.
    let (_, chat) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(chat.as_array().unwrap().len(), 1, "{chat}");
    assert_eq!(chat[0]["role"], "user");
    assert_eq!(chat[0]["text"], sent[0].1.as_str());
    assert!(chat[0]["message_id"].is_string());

    // The harness's copy is not shown again. The user wrote, then a wake
    // arrived; the wake is not the user.
    let claude_log = h
        .dir
        .path()
        .join(format!("claude/projects/{}/c.jsonl", slug(&workspace)));
    let wake = json!({"type": "user", "timestamp": "2026-10-02T11:00:00Z",
        "message": {"role": "user", "content": format!("Wake {pid}#1: 1 item needs your judgment.")}});
    append(
        &claude_log,
        &[
            claude_user(&sent[0].1),
            claude_reply("Status report: nothing open."),
            claude_user("ship the parser"),
            claude_reply("On it."),
            wake,
        ],
    );
    h.projector().refresh_all().await.unwrap();
    let (_, chat) = call(&h.app, "GET", &uri, None).await;
    let notes = chat
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["text"].as_str().unwrap().starts_with("Engine note:"))
        .count();
    assert_eq!(notes, 1, "{chat}");

    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/coordinators/{pid}:run"),
        Some(json!({"command": "catch_up"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["command"], "catch_up");
    let note = &h.chat.sent()[1].1;
    assert!(
        note.starts_with("Engine note: The user asked to catch up"),
        "{note}"
    );
    assert!(note.contains("was at 2026-10-02T10:00:00Z"), "{note}");
    assert!(note.contains("Nothing notable was logged since then."));

    let (_, body) = call(&h.app, "POST", &uri, Some(json!({"text": "/stow"}))).await;
    assert_eq!(body["command"], "wrap_up");
    assert!(h.chat.sent()[2]
        .1
        .starts_with("Engine note: The user asked you to wrap up"));

    // Anything else is an ordinary message.
    let (_, body) = call(
        &h.app,
        "POST",
        &uri,
        Some(json!({"text": "/stow the logs"})),
    )
    .await;
    assert!(body.get("command").is_none());
    assert_eq!(h.chat.sent()[3].1, "/stow the logs");

    let (status, _) = call(
        &h.app,
        "POST",
        "/v1/coordinators/prj_missing:run",
        Some(json!({"command": "wrap_up"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_bob_workers_conversation_comes_from_bobs_database() {
    let h = harness();
    let workspace = h.dir.path().join("workspace");
    let worktree = h.dir.path().join("worktrees/bob-1");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    let (_, _project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": workspace})),
    )
    .await;
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![EngineTask {
            id: "bob-1".into(),
            title: "Bob task".into(),
            kind: Some(TaskKind::Ship),
            state: TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("bob".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            worktree: Some(worktree.clone()),
            worktree_at: None,
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
            session_ended: false,
            terminal: None,
        }],
    });
    // Bob 2.x's schema: the workspace is named in `project_id`.
    let db = h.dir.path().join("bob.db");
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE tasks (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT,
            directory TEXT NOT NULL, created_at INTEGER NOT NULL,
            task_type TEXT NOT NULL DEFAULT 'normal');
         CREATE TABLE messages (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, role TEXT NOT NULL,
            data TEXT NOT NULL, created_at INTEGER NOT NULL);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO tasks VALUES ('t', ?1, NULL, '', 1793991191309, 'normal')",
        [format!("file:{}", worktree.display())],
    )
    .unwrap();
    // Bob stamps each message with the time it added it, as here.
    let message = |id: &str, mut data: Value| {
        if data.get("_meta").is_none() {
            data["_meta"] = json!({"timestamp": 1793991197009_i64});
        }
        con.execute(
            "INSERT INTO messages VALUES (?1, 't', ?2, ?3, 1793991197009)",
            rusqlite::params![id, data["role"].as_str().unwrap(), data.to_string()],
        )
        .unwrap();
    };
    message(
        "u",
        json!({"role": "user", "content": "Fix the bulk accept"}),
    );
    message("s", json!({"role": "system", "content": "You are Bob"}));
    message(
        "a",
        json!({"role": "assistant", "content": "Reading the code.", "toolCalls": [
            {"id": "c1", "name": "execute_command", "arguments": {"command": "ls"}}]}),
    );

    let projector = h.projector().with_bob_db(db.clone());
    projector.refresh_all().await.unwrap();
    let worker: Vec<_> = h
        .events(0)
        .into_iter()
        .filter(|e| e.event_type == EventType::WorkerTranscript)
        .collect();
    let roles: Vec<_> = worker
        .iter()
        .map(|e| e.payload["entry"]["role"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool_call"]);
    assert_eq!(worker[0].payload["entry"]["text"], "Fix the bulk accept");
    assert_eq!(worker[0].payload["entry"]["ts"], "2026-11-06T18:53:17.009Z");
    let last = worker.last().unwrap().seq;

    // Only rows Bob writes later are emitted, across a daemon restart.
    projector.refresh_all().await.unwrap();
    assert!(h.events(last).is_empty());
    message(
        "r",
        json!({"role": "tool", "content": "src", "toolUsage": {"signature":
            {"id": "c1", "name": "execute_command", "isError": false}}}),
    );
    h.projector()
        .with_bob_db(db.clone())
        .refresh_all()
        .await
        .unwrap();
    let new = h.events(last);
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].payload["entry"]["role"], "tool_result");
    assert_eq!(new[0].payload["entry"]["tool_call_id"], "c1");

    // At a turn's end Bob may delete the task's messages and write them all
    // again, as new rows; each keeps the time Bob added it. Nothing repeats.
    let last = new.last().unwrap().seq;
    let rows: Vec<(String, String)> = con
        .prepare("SELECT id, data FROM messages ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    con.execute("DELETE FROM messages", []).unwrap();
    for (id, data) in &rows {
        con.execute(
            "INSERT INTO messages VALUES (?1, 't', 'user', ?2, 1793991299999)",
            rusqlite::params![id, data],
        )
        .unwrap();
    }
    h.projector()
        .with_bob_db(db.clone())
        .refresh_all()
        .await
        .unwrap();
    assert!(h.events(last).is_empty(), "{:?}", h.events(last));
    message(
        "z",
        json!({"role": "assistant", "content": "Done.", "_meta": {"timestamp": 1793991300000_i64}}),
    );
    h.projector().with_bob_db(db).refresh_all().await.unwrap();
    let new = h.events(last);
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].payload["entry"]["text"], "Done.");
}

#[tokio::test]
async fn a_refused_sign_in_marks_the_worker_unhealthy_until_it_works_again() {
    use quarkd::engine::StubWrite;
    let h = harness();
    let workspace = h.dir.path().join("workspace");
    let worktree = h.dir.path().join("worktrees/fix-42");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": workspace})),
    )
    .await;
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![EngineTask {
            id: "fix-42".into(),
            title: "Fix #42".into(),
            kind: Some(TaskKind::Ship),
            state: TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            worktree: Some(worktree.clone()),
            worktree_at: None,
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
            session_ended: false,
            terminal: None,
        }],
    });
    let log = h
        .dir
        .path()
        .join(format!("claude/projects/{}/w.jsonl", slug(&worktree)));
    let health = |h: &Harness| -> Vec<Option<String>> {
        h.engine
            .writes()
            .into_iter()
            .filter_map(|w| match w {
                StubWrite::Health { task_id, unhealthy } if task_id == "fix-42" => Some(unhealthy),
                _ => None,
            })
            .collect()
    };

    append(&log, &[claude_user("Fix #42"), claude_reply("On it.")]);
    let projector = h.projector();
    projector.refresh_all().await.unwrap();
    assert!(health(&h).is_empty(), "a working agent is left alone");

    append(
        &log,
        &[
            json!({"type": "assistant", "timestamp": "2026-11-01T09:00:00Z", "isApiErrorMessage": true,
                 "error": "authentication_failed",
                 "message": {"role": "assistant", "content": [{"type": "text",
                   "text": "API Error: 401 OAuth token has expired."}]}}),
        ],
    );
    projector.refresh_all().await.unwrap();
    let got = health(&h);
    assert_eq!(got.len(), 1);
    let reason = got[0].clone().unwrap();
    assert!(reason.contains("OAuth token has expired"), "{reason}");
    assert!(reason.contains("Sign the account in"), "{reason}");

    // A steer typed at it is not the agent working again.
    append(&log, &[claude_user("are you there?")]);
    projector.refresh_all().await.unwrap();
    assert_eq!(health(&h).len(), 1);

    append(&log, &[claude_reply("Back at it.")]);
    projector.refresh_all().await.unwrap();
    assert_eq!(health(&h), vec![Some(reason), None]);
}

/// OpenCode's database with the tables Quark reads, as 2.6.7 creates them.
struct OpenCode {
    db: std::path::PathBuf,
    con: rusqlite::Connection,
}

impl OpenCode {
    fn new(db: std::path::PathBuf) -> Self {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE session_v2 (id text PRIMARY KEY, directory text NOT NULL);
             CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL,
                type text NOT NULL, seq integer NOT NULL, time_created integer NOT NULL,
                data text NOT NULL);
             CREATE TABLE session_part (message_id text NOT NULL, session_id text NOT NULL,
                ordinal integer NOT NULL, time_created integer NOT NULL, data text NOT NULL,
                PRIMARY KEY (message_id, ordinal));",
        )
        .unwrap();
        Self { db, con }
    }

    fn message(&self, session: &str, seq: i64, kind: &str, data: Value) {
        let id = format!("{session}-{seq}");
        self.con
            .execute(
                "INSERT OR REPLACE INTO session_message VALUES (?1, ?2, ?3, ?4, 1798260464231, ?5)",
                rusqlite::params![id, session, kind, seq, data.to_string()],
            )
            .unwrap();
    }

    fn part(&self, session: &str, seq: i64, ordinal: i64, data: Value) {
        let id = format!("{session}-{seq}");
        self.con
            .execute(
                "INSERT OR REPLACE INTO session_part VALUES (?1, ?2, ?3, 1798260464265, ?4)",
                rusqlite::params![id, session, ordinal, data.to_string()],
            )
            .unwrap();
    }

    /// A prompt and a whole reply to it.
    fn turn(&self, session: &str, seq: i64, prompt: &str, reply: &str) {
        self.message(session, seq, "user", json!({ "text": prompt }));
        let done = json!({"time": {"completed": 1}});
        self.message(session, seq + 1, "assistant", done);
        self.part(session, seq + 1, 0, json!({"type": "text", "text": reply}));
    }
}

impl Harness {
    /// A Project whose engine reports `tasks`: id, harness and the
    /// session its worker was launched with, all in one worktree.
    fn workers(&self, tasks: &[(&str, &str, Option<&str>)]) {
        self.workers_in(TaskState::Running, tasks);
    }

    fn workers_in(&self, state: TaskState, tasks: &[(&str, &str, Option<&str>)]) {
        let worktree = self.dir.path().join("worktrees/slot-1");
        std::fs::create_dir_all(&worktree).unwrap();
        self.workers_in_slot(state, tasks, Some(worktree), false);
    }

    /// Workers whose generation has exited and whose worktree has gone
    /// back, as a completed task's does.
    fn workers_released(&self, tasks: &[(&str, &str, Option<&str>)]) {
        self.workers_in_slot(TaskState::Running, tasks, None, true);
    }

    fn workers_in_slot(
        &self,
        state: TaskState,
        tasks: &[(&str, &str, Option<&str>)],
        worktree: Option<PathBuf>,
        ended: bool,
    ) {
        let task = |&(id, harness, session): &(&str, &str, Option<&str>)| EngineTask {
            id: id.into(),
            title: id.into(),
            kind: Some(TaskKind::Ship),
            state,
            state_note: None,
            state_source: None,
            harness: Some(harness.into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            worktree: worktree.clone(),
            worktree_at: None,
            agent_session: session.map(Into::into),
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
            session_ended: ended,
            terminal: None,
        };
        self.engine.set_snapshot(FleetSnapshot {
            tasks: tasks.iter().map(task).collect(),
        });
    }

    async fn project(&self) -> String {
        let workspace = self.dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let body = json!({"name": "Quark", "workspace_path": workspace});
        let (_, project) = call(&self.app, "POST", "/v1/projects", Some(body)).await;
        project["id"].as_str().unwrap().to_string()
    }

    /// What the API lists of a worker's transcript, and whether it says the
    /// transcript can be read.
    async fn shown(&self, project: &str, engine_id: &str) -> (Vec<String>, String) {
        let id = self.store.task_id_for_engine(project, engine_id);
        let uri = format!("/v1/tasks/{}/transcript", id.unwrap().unwrap());
        let (_, items) = call(&self.app, "GET", &uri, None).await;
        let (code, status) = call(&self.app, "GET", &format!("{uri}/status"), None).await;
        assert_eq!(code, StatusCode::OK);
        let line = |e: &Value| {
            let text = e["tool"]["title"].as_str().or(e["text"].as_str());
            format!("{}: {}", e["role"].as_str().unwrap(), text.unwrap())
        };
        (
            items.as_array().unwrap().iter().map(line).collect(),
            status["availability"].as_str().unwrap().to_string(),
        )
    }
}

fn said(lines: &[&str], availability: &str) -> (Vec<String>, String) {
    (
        lines.iter().map(|l| l.to_string()).collect(),
        availability.to_string(),
    )
}

#[tokio::test]
async fn an_opencode_workers_conversation_is_the_one_it_was_launched_with() {
    let h = harness();
    let project = h.project().await;
    let o = OpenCode::new(h.dir.path().join("opencode.db"));
    // The person's own session and two workers', in the same folder.
    o.turn("ses_mine", 1, "my own question", "a private answer");
    o.turn("ses_b1", 1, "Task B", "B it is.");
    o.message("ses_a1", 1, "user", json!({"text": "Task A"}));
    let written = json!({"time": {"streamed": 1}});
    o.message("ses_a1", 2, "assistant", written);
    let text = |text: &str| json!({"type": "text", "text": text});
    o.part("ses_a1", 2, 0, text("Looking."));
    let shell = |state: Value| json!({"type": "tool", "id": "c1", "name": "shell", "state": state});
    let input = json!({"command": "cargo test"});
    let running = shell(json!({"status": "running", "input": input}));
    o.part("ses_a1", 2, 1, running);
    h.workers(&[
        ("a", "opencode", Some("ses_a1")),
        ("b", "opencode", Some("ses_b1")),
    ]);
    // A projector for each read, as across daemon restarts.
    let refresh = async || {
        let p = h.projector().with_opencode_db(o.db.clone());
        p.refresh_all().await.unwrap();
    };
    refresh().await;
    let first = [
        "user: Task A",
        "assistant: Looking.",
        "tool_call: Run cargo test",
    ];
    assert_eq!(h.shown(&project, "a").await, said(&first, "available"));
    let b = said(&["user: Task B", "assistant: B it is."], "available");
    assert_eq!(h.shown(&project, "b").await, b);

    // The tool ends in place, and nothing shows twice.
    let last = h.events(0).last().unwrap().seq;
    refresh().await;
    assert!(h.events(last).is_empty(), "{:?}", h.events(last));
    let content = json!([{"type": "text", "text": "2 passed"}]);
    let ended = shell(json!({"status": "completed", "input": input, "content": content}));
    o.part("ses_a1", 2, 1, ended);
    refresh().await;
    let new = h.events(last);
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(new[0].event_type, EventType::WorkerTranscript);
    assert_eq!(new[0].payload["entry"]["role"], "tool_result");

    // A relaunch has a session of its own; what the first one said last is
    // read before it.
    o.part("ses_a1", 2, 2, text("Stopped he"));
    o.turn("ses_a2", 1, "Task A again", "Back on it.");
    h.workers(&[
        ("a", "opencode", Some("ses_a2")),
        ("b", "opencode", Some("ses_b1")),
    ]);
    for _ in 0..3 {
        refresh().await;
    }
    let (shown, _) = h.shown(&project, "a").await;
    assert_eq!(
        shown[3..],
        [
            "tool_result: 2 passed",
            "assistant: Stopped he",
            "user: Task A again",
            "assistant: Back on it."
        ]
    );
    assert_eq!(h.shown(&project, "b").await, b);

    // Its next launch gave no id: no session is read, not even on in the one
    // before, and the notice stays.
    o.turn("ses_a2", 3, "Typed there later", "Not shown.");
    h.workers(&[("a", "opencode", None), ("b", "opencode", Some("ses_b1"))]);
    for _ in 0..3 {
        refresh().await;
        assert_eq!(
            h.shown(&project, "a").await,
            (shown.clone(), "unreadable".to_string())
        );
    }

    // With an id again, reading goes on.
    o.turn("ses_a3", 1, "Task A once more", "On it.");
    h.workers(&[
        ("a", "opencode", Some("ses_a3")),
        ("b", "opencode", Some("ses_b1")),
    ]);
    for _ in 0..3 {
        refresh().await;
    }
    let (now, availability) = h.shown(&project, "a").await;
    assert_eq!(now[..shown.len()], shown);
    assert_eq!(now.last().unwrap(), "assistant: On it.");
    assert_eq!(availability, "available");
}

#[tokio::test]
async fn an_exited_workers_half_written_reply_is_drained_without_its_worktree() {
    let h = harness();
    let project = h.project().await;
    let o = OpenCode::new(h.dir.path().join("opencode.db"));
    o.message("ses_1", 1, "user", json!({"text": "Fix it"}));
    // It crashed mid-reply: no time.streamed or time.completed ever came.
    o.message("ses_1", 2, "assistant", json!({"time": {"created": 1}}));
    o.part(
        "ses_1",
        2,
        0,
        json!({"type": "text", "text": "Half a reply."}),
    );
    h.workers(&[("a", "opencode", Some("ses_1"))]);
    let p = h.projector().with_opencode_db(o.db.clone());
    p.refresh_all().await.unwrap();
    // While it might still be writing, the half reply is held back.
    assert_eq!(
        h.shown(&project, "a").await,
        said(&["user: Fix it"], "available")
    );
    // Its generation has exited and its worktree has gone back: the rest
    // of the named session is drained anyway.
    h.workers_released(&[("a", "opencode", Some("ses_1"))]);
    let p = h.projector().with_opencode_db(o.db.clone());
    p.refresh_all().await.unwrap();
    assert_eq!(
        h.shown(&project, "a").await,
        said(&["user: Fix it", "assistant: Half a reply."], "available")
    );
}

#[tokio::test]
async fn a_transcript_quark_cannot_read_says_so() {
    let h = harness();
    let project = h.project().await;
    let db = h.dir.path().join("opencode.db");
    // Not launched yet, so there is no conversation to miss.
    h.workers_in(TaskState::Queued, &[("before", "opencode", None)]);
    let p = h.projector().with_opencode_db(db.clone());
    p.refresh_all().await.unwrap();
    assert_eq!(h.shown(&project, "before").await, said(&[], "available"));

    h.workers(&[
        ("oc", "opencode", Some("ses_1")),
        ("before", "opencode", None),
        ("gem", "gemini", None),
        ("cc", "claude-code", None),
    ]);
    let refresh = async || {
        let p = h.projector().with_opencode_db(db.clone());
        p.refresh_all().await.unwrap();
    };
    let shown = async |id: &str| h.shown(&project, id).await;

    // No database yet.
    refresh().await;
    assert_eq!(shown("oc").await, said(&[], "unreadable"));
    assert_eq!(shown("gem").await, said(&[], "unsupported"));
    assert_eq!(shown("cc").await, said(&[], "available"));

    let o = OpenCode::new(db.clone());
    refresh().await;
    // Its session is not there yet, which is no problem.
    assert_eq!(shown("oc").await, said(&[], "available"));
    // Launched by a Quark that did not name the conversation.
    assert_eq!(shown("before").await, said(&[], "unreadable"));

    o.turn("ses_1", 1, "Fix it", "Fixed.");
    refresh().await;
    let read = ["user: Fix it", "assistant: Fixed."];
    assert_eq!(shown("oc").await, said(&read, "available"));

    // Locked, then in a form Quark does not know: what was read is kept, and
    // reading goes on where it stopped.
    o.con
        .execute_batch("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE")
        .unwrap();
    refresh().await;
    assert_eq!(shown("oc").await, said(&read, "unreadable"));
    o.con
        .execute_batch("COMMIT; ALTER TABLE session_part RENAME TO session_piece")
        .unwrap();
    refresh().await;
    assert_eq!(shown("oc").await, said(&read, "unreadable"));
    o.con
        .execute_batch("ALTER TABLE session_piece RENAME TO session_part")
        .unwrap();
    o.turn("ses_1", 3, "Thanks", "Any time.");
    refresh().await;
    let all = [
        "user: Fix it",
        "assistant: Fixed.",
        "user: Thanks",
        "assistant: Any time.",
    ];
    assert_eq!(shown("oc").await, said(&all, "available"));
}
