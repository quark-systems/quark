mod common;

use std::sync::Arc;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use quark_systems::{
    DispatchCandidate, DispatchChoice, DispatchRule, DispatchStatus, Event, EventType, TaskKind,
    TaskState,
};
use quarkd::api::{self, ApiDoc, AppState};
use quarkd::chat::RecordingInput;
use quarkd::engine::{
    EngineBrief, EngineResolution, EngineSpawn, EngineTask, FleetSnapshot, Hold, StubEngine,
    StubWrite, TaskControl,
};
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::store::Store;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

struct Harness {
    _home: tempfile::TempDir,
    app: Router,
    addr: std::net::SocketAddr,
    engine: Arc<StubEngine>,
    projector: Projector,
    forge: Arc<quarkd::forge::StubForge>,
    store: Arc<Store>,
    events: quark_eventlog::SqliteEventLog,
}

async fn harness() -> Harness {
    harness_on(true).await
}

/// [`harness`], on a host with Claude Code set up when `agent`, else none.
async fn harness_on(agent: bool) -> Harness {
    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    harness_with_store(store, agent, home).await
}

/// A harness whose store is a file, so a test can insert stored rows
/// directly with SQL (for example, a type this build does not know).
async fn file_harness() -> Harness {
    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&home.path().join("quark.db")).unwrap());
    harness_with_store(store, true, home).await
}

async fn harness_with_store(store: Arc<Store>, agent: bool, home: tempfile::TempDir) -> Harness {
    let engine = Arc::new(StubEngine::new());
    let chat = Arc::new(RecordingInput::new());
    let forge = Arc::new(quarkd::forge::StubForge::new());
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        if agent {
            common::agent_host(home.path())
        } else {
            HostEnv::default()
        },
    ));
    let events = quark_eventlog::SqliteEventLog::open(":memory:").unwrap();
    let app = api::router(AppState {
        store: store.clone(),
        engine: engine.clone(),
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(home.path()),
        chat,
        forge: forge.clone(),
        events: events.clone(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: true,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = app.clone();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    Harness {
        _home: home,
        app,
        addr,
        projector: Projector::new(store.clone(), engine.clone())
            .with_session_roots(Default::default()),
        engine,
        forge,
        store,
        events,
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

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(addr: std::net::SocketAddr, query: &str) -> Ws {
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/events{query}"))
        .await
        .unwrap();
    ws
}

async fn next_event(ws: &mut Ws) -> Event {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("event within 5s")
            .unwrap()
            .unwrap();
        if let Message::Text(t) = msg {
            return serde_json::from_str(&t).unwrap();
        }
    }
}

async fn assert_quiet(ws: &mut Ws) {
    let r = tokio::time::timeout(Duration::from_millis(200), ws.next()).await;
    assert!(r.is_err(), "expected no event, got {r:?}");
}

fn task(state: TaskState) -> EngineTask {
    EngineTask {
        id: "fix-login".into(),
        title: "Fix login redirect".into(),
        kind: Some(TaskKind::Ship),
        state,
        state_note: None,
        state_source: None,
        harness: Some("claude".into()),
        pull_request_url: None,
        pull_request_urls: Vec::new(),
        worktree: None,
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
    }
}

#[tokio::test]
async fn projects_tasks_decisions_and_event_replay() {
    let h = harness().await;

    let (status, health) = call(&h.app, "GET", "/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["engine"], "stub");
    assert_eq!(health["last_seq"], 0);

    // A live-only subscriber (no cursor) sees events from now on.
    let mut live = connect(h.addr, "").await;

    let (status, project) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let pid = project["id"].as_str().unwrap().to_string();

    let e = next_event(&mut live).await;
    assert_eq!((e.seq, e.event_type), (1, EventType::ProjectUpdated));
    assert_eq!(e.project_id.as_deref(), Some(pid.as_str()));

    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![task(TaskState::Running)],
    });
    h.projector.refresh_all().await.unwrap();
    let e = next_event(&mut live).await;
    assert_eq!((e.seq, e.event_type), (2, EventType::TaskCreated));
    let tid = e.payload["id"].as_str().unwrap().to_string();

    // A reconnecting client replays everything after its cursor.
    let mut replay = connect(h.addr, "?cursor=1").await;
    assert_eq!(next_event(&mut replay).await.seq, 2);
    assert_quiet(&mut replay).await;

    // One ahead of this quarkd, as after a restore from an earlier copy,
    // gets what happens from now on.
    let mut ahead = connect(h.addr, "?cursor=90").await;

    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![task(TaskState::NeedsDecision)],
    });
    h.engine.set_holds(vec![Hold {
        id: "hold-1".into(),
        task_id: Some("fix-login".into()),
        question: "Ship behind a flag?".into(),
        answer: None,
        answered_by: None,
        brief: Default::default(),
    }]);
    h.projector.refresh_all().await.unwrap();
    // Nothing changed upstream: a second refresh emits nothing.
    h.projector.refresh_all().await.unwrap();

    for ws in [&mut live, &mut replay, &mut ahead] {
        let e = next_event(ws).await;
        assert_eq!((e.seq, e.event_type), (3, EventType::TaskStateChanged));
        assert_eq!(e.payload["previous_state"], "running");
        let e = next_event(ws).await;
        assert_eq!((e.seq, e.event_type), (4, EventType::DecisionOpened));
        assert_eq!(e.payload["task_id"], tid.as_str());
        assert_quiet(ws).await;
    }

    let mut full = connect(h.addr, "?cursor=0").await;
    for seq in 1..=4 {
        assert_eq!(next_event(&mut full).await.seq, seq);
    }

    let (status, tasks) = call(&h.app, "GET", &format!("/v1/projects/{pid}/tasks"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    assert_eq!(tasks[0]["state"], "needs_decision");

    let (status, t) = call(&h.app, "GET", &format!("/v1/tasks/{tid}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(t["title"], "Fix login redirect");

    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    assert_eq!(open.as_array().unwrap().len(), 1);
    let (_, answered) = call(&h.app, "GET", "/v1/decisions?state=answered", None).await;
    assert!(answered.as_array().unwrap().is_empty());

    // The status summary reaches the worker through its decision.
    let (status, summary) = call(&h.app, "GET", "/v1/status", None).await;
    assert_eq!(status, StatusCode::OK);
    let attention = summary["attention"].as_array().unwrap();
    assert_eq!(attention.len(), 1);
    assert_eq!(attention[0]["kind"], "decision");
    assert_eq!(attention[0]["title"], "Ship behind a flag?");
    assert_eq!(attention[0]["project_name"], "Quark");
    assert_eq!(summary["counts"]["needs_you"], 1);
    let p = &summary["projects"][0];
    assert_eq!(
        (p["id"].as_str(), p["attention"].as_u64()),
        (Some(pid.as_str()), Some(1))
    );
    assert_eq!(p["open_decisions"], 1);
    assert_eq!(p["workers"][0]["id"], tid.as_str());
    assert_eq!(p["workers"][0]["tone"], "needs_you");

    let (status, patched) = call(
        &h.app,
        "PATCH",
        &format!("/v1/projects/{pid}"),
        Some(json!({"goal": "Ship the MVP"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(patched["goal"], "Ship the MVP");
    assert_eq!(patched["name"], "Quark");
}

#[tokio::test]
async fn a_project_needs_an_agent_set_up() {
    let h = harness_on(false).await;
    let (status, body) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "no_agent");
    let (_, list) = call(&h.app, "GET", "/v1/projects", None).await;
    assert_eq!(list, json!([]));
}

/// A Project with `workspace_path` and one projected task; returns the task id.
async fn project_with_task(h: &Harness, workspace_path: Option<&str>) -> String {
    let (status, _) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": workspace_path})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![task(TaskState::Running)],
    });
    if workspace_path.is_none() {
        return String::new();
    }
    h.projector.refresh_all().await.unwrap();
    let (_, tasks) = call(&h.app, "GET", "/v1/projects", None).await;
    let pid = tasks[0]["id"].as_str().unwrap();
    let (_, tasks) = call(&h.app, "GET", &format!("/v1/projects/{pid}/tasks"), None).await;
    tasks[0]["id"].as_str().unwrap().to_string()
}

fn spawn_now(generation: &str, harness: &str, model: Option<&str>) -> EngineSpawn {
    EngineSpawn {
        generation: generation.into(),
        harness: harness.into(),
        model: model.map(str::to_string),
        effort: Some("high".into()),
        spawned_at: Some(time::OffsetDateTime::now_utc().unix_timestamp()),
        project: Some("quark".into()),
    }
}

#[tokio::test]
async fn a_tasks_brief_outlives_its_worker() {
    let h = harness().await;
    h.engine.set_brief(
        "fix-login",
        EngineBrief {
            text: Some(
                "# Task\n## Captain's intent\nFix the redirect.\n\n## Firstmate spec\n- Add a test.\n"
                    .into(),
            ),
            launch: Some("You are a crewmate.\n".into()),
            written_at: Some(1_790_000_000),
            delivery: Some(quark_systems::TaskDelivery::Direct),
            merges_without_asking: Some(false),
        },
    );
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;

    let (status, b) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/brief"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(b["task_id"], tid.as_str());
    assert_eq!(b["brief"]["intent"], "Fix the redirect.");
    assert_eq!(b["brief"]["spec"], "- Add a test.");
    assert_eq!(b["brief"]["launch"], "You are a crewmate.\n");
    assert_eq!(b["delivery"], "direct");
    assert_eq!(b["merges_without_asking"], false);
    assert_eq!(b["dispatched_by"], "coordinator");
    assert_eq!(b["dispatched_at"], "2026-09-21T14:13:20Z");
    assert_eq!(b["issue"], Value::Null, "the Project has no issues");

    // Gone from the engine's fleet, the task still answers.
    h.engine.set_snapshot(FleetSnapshot { tasks: vec![] });
    h.projector.refresh_all().await.unwrap();
    let (status, again) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/brief"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, b);

    let (status, body) = call(&h.app, "GET", "/v1/tasks/tsk_nope/brief", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn a_task_without_a_brief_answers_with_it_absent() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    let (status, b) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/brief"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(b["brief"], Value::Null);
    assert_eq!(b["issue"], Value::Null);
    assert_eq!(b["delivery"], Value::Null);
}

#[tokio::test]
async fn each_spawn_records_why_this_agent() {
    let h = harness().await;
    let mut live = connect(h.addr, "").await;
    h.engine
        .set_spawn("fix-login", spawn_now("s1", "claude", Some("sonnet")));
    h.engine.set_resolution(
        "fix-login",
        Ok(EngineResolution {
            status: DispatchStatus::Clear,
            rule: Some(DispatchRule {
                id: "rule_1".into(),
                when: Some("A trivial mechanical edit.".into()),
            }),
            reason: None,
            notes: vec!["rule matched".into()],
            candidates: vec![
                DispatchCandidate {
                    harness: "claude".into(),
                    model: Some("sonnet".into()),
                    passed: true,
                    reason: "eligible".into(),
                    evidence: Some("provider=claude remaining=79%".into()),
                },
                DispatchCandidate {
                    harness: "codex".into(),
                    model: Some("gpt-5.6-luna".into()),
                    passed: false,
                    reason: "0% remaining at all_models".into(),
                    evidence: None,
                },
            ],
            profile: Some(DispatchChoice {
                harness: "claude".into(),
                model: Some("sonnet".into()),
                effort: Some("high".into()),
                account: None,
            }),
            fallback: None,
            selected: None,
            classifier_consulted: true,
            classifier_model: Some("jev-1.13.0".into()),
            confidence: Some(0.93),
            output: Some("dispatch-resolve:\n  status: clear".into()),
        }),
    );
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;

    let e = next_event(&mut live).await;
    assert_eq!(e.event_type, EventType::ProjectUpdated);
    assert_eq!(
        next_event(&mut live).await.event_type,
        EventType::TaskCreated
    );
    let e = next_event(&mut live).await;
    assert_eq!(e.event_type, EventType::DispatchRecorded);
    assert_eq!(e.payload["task_id"], tid.as_str());
    assert_eq!(e.payload["decided_by"], "classifier");
    assert_eq!(e.payload["rule"]["id"], "rule_1");
    assert_eq!(e.payload["classifier"]["provider"], "system1");
    assert_eq!(e.payload["classifier"]["confidence"], 0.93);
    assert_eq!(e.payload["chosen"]["harness"], "claude-code");
    assert_eq!(e.payload["chosen"]["effort"], "high");
    // The account the task runs under (quark#23) is the one recorded.
    let (_, task) = call(&h.app, "GET", &format!("/v1/tasks/{tid}"), None).await;
    assert!(task["account_id"].is_string());
    assert_eq!(e.payload["chosen"]["account"], task["account_id"]);
    assert_eq!(e.payload["candidates"][1]["passed"], false);
    assert_eq!(
        e.payload["candidates"][1]["reason"],
        "0% remaining at all_models"
    );
    // The model the worker was started with is on its task.
    let changed = next_event(&mut live).await;
    assert_eq!(changed.event_type, EventType::TaskStateChanged);
    assert_eq!(changed.payload["task"]["model"], "sonnet");

    // The same spawn is recorded once, and the resolution ran once.
    h.projector.refresh_all().await.unwrap();
    assert_quiet(&mut live).await;
    assert_eq!(h.engine.resolved(), ["fix-login"]);

    let (status, records) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/dispatch"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(records.as_array().unwrap().len(), 1);
    assert_eq!(records[0], e.payload);

    // A relaunch is a new spawn: recorded without running the resolution.
    h.engine
        .set_spawn("fix-login", spawn_now("s2", "codex", None));
    h.projector.refresh_all().await.unwrap();
    let e = next_event(&mut live).await;
    assert_eq!(e.event_type, EventType::DispatchRecorded);
    assert_eq!(e.payload["trigger"], "relaunch");
    assert_eq!(e.payload["decided_by"], "relaunch");
    assert_eq!(e.payload["resolution"]["status"], "not_consulted");
    assert_eq!(e.payload["classifier"]["provider"], "none");
    assert_eq!(h.engine.resolved(), ["fix-login"]);

    // Records outlive the task: gone from the engine, still served.
    h.engine.set_snapshot(FleetSnapshot { tasks: vec![] });
    h.projector.refresh_all().await.unwrap();
    let (_, records) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/dispatch"), None).await;
    assert_eq!(records.as_array().unwrap().len(), 2);
    assert_eq!(records[0]["trigger"], "spawn");
    assert_eq!(records[1]["chosen"]["harness"], "codex");

    let (status, body) = call(&h.app, "GET", "/v1/tasks/tsk_nope/dispatch", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn without_a_classifier_the_coordinator_picked() {
    let h = harness().await;
    h.engine
        .set_spawn("fix-login", spawn_now("s1", "claude", None));
    h.engine.set_resolution(
        "fix-login",
        Ok(EngineResolution {
            status: DispatchStatus::Off,
            rule: None,
            reason: None,
            notes: vec![],
            candidates: vec![],
            profile: None,
            fallback: None,
            selected: None,
            classifier_consulted: false,
            classifier_model: None,
            confidence: None,
            output: None,
        }),
    );
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    let (_, records) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/dispatch"), None).await;
    let r = &records[0];
    assert_eq!(r["decided_by"], "coordinator");
    assert_eq!(r["resolution"]["status"], "off");
    assert_eq!(r["classifier"]["provider"], "none");
    assert_eq!(r["classifier"]["model"], Value::Null);
    assert_eq!(r["classifier"]["confidence"], Value::Null);
    assert!(r["summary"]
        .as_str()
        .unwrap()
        .contains("coordinator picked claude"));

    // A worker older than the freshness window is recorded without resolving.
    let h = harness().await;
    let mut old = spawn_now("s1", "claude", None);
    old.spawned_at = Some(old.spawned_at.unwrap() - 3600);
    h.engine.set_spawn("fix-login", old);
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    let (_, records) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/dispatch"), None).await;
    assert_eq!(records[0]["resolution"]["status"], "not_consulted");
    assert!(h.engine.resolved().is_empty());

    // A failing resolution is recorded as an error, not retried.
    let h = harness().await;
    h.engine
        .set_spawn("fix-login", spawn_now("s1", "claude", None));
    h.engine
        .set_resolution("fix-login", Err("quota reading failed".into()));
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    h.projector.refresh_all().await.unwrap();
    let (_, records) = call(&h.app, "GET", &format!("/v1/tasks/{tid}/dispatch"), None).await;
    assert_eq!(records.as_array().unwrap().len(), 1);
    assert_eq!(records[0]["resolution"]["status"], "error");
    assert_eq!(h.engine.resolved().len(), 1);
}

#[tokio::test]
async fn interrupt_reaches_the_engine_task() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:interrupt"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::Control {
            task_id: "fix-login".into(),
            action: TaskControl::Interrupt
        }]
    );
}

#[tokio::test]
async fn wake_reaches_the_engine_task() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:wake"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let writes = h.engine.writes();
    assert_eq!(writes.len(), 1);
    let StubWrite::Control { action, .. } = &writes[0] else {
        panic!("expected a control write, got {writes:?}")
    };
    let TaskControl::Wake { start_id } = action else {
        panic!("expected a wake, got {action:?}")
    };
    assert!(start_id.is_some(), "a wake records a start under an id");
}

#[tokio::test]
async fn steer_cancel_and_relaunch_reach_the_engine_task() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;

    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/tasks/{tid}/messages"),
        Some(json!({"text": "also cover the empty-input case"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:cancel"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // No body: keep the harness, use the default note.
    let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:relaunch"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/tasks/{tid}:relaunch"),
        Some(json!({"harness": "codex", "note": "tests pass; open the PR"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let writes = h.engine.writes();
    assert_eq!(writes.len(), 4);
    // The engine sees its own task id, never the API id.
    assert_eq!(
        writes[0],
        StubWrite::Message {
            task_id: "fix-login".into(),
            text: "also cover the empty-input case".into()
        }
    );
    assert_eq!(
        writes[1],
        StubWrite::Control {
            task_id: "fix-login".into(),
            action: TaskControl::Cancel
        }
    );
    let StubWrite::Control {
        action: TaskControl::Relaunch { harness, note, .. },
        ..
    } = &writes[2]
    else {
        panic!("expected a relaunch, got {:?}", writes[2]);
    };
    assert_eq!(harness, &None);
    assert!(!note.trim().is_empty());
    let StubWrite::Control {
        action: TaskControl::Relaunch { harness, note, .. },
        ..
    } = &writes[3]
    else {
        panic!("expected a relaunch, got {:?}", writes[3]);
    };
    assert_eq!(harness.as_deref(), Some("codex"));
    assert_eq!(note, "tests pass; open the PR");
}

/// [`call`] with an `Idempotency-Key`; also whether the answer was a replay.
async fn call_keyed(app: &Router, uri: &str, key: &str, body: Value) -> (StatusCode, Value, bool) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let replayed = res.headers().contains_key("idempotent-replayed");
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        replayed,
    )
}

#[tokio::test]
async fn a_message_sent_again_with_its_key_reaches_the_worker_once() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    let uri = format!("/v1/tasks/{tid}/messages");
    let hi = json!({"text": "use the new API"});

    // Two at once, as when a phone gives up waiting and tries again.
    let (a, b) = tokio::join!(
        call_keyed(&h.app, &uri, "k1", hi.clone()),
        call_keyed(&h.app, &uri, "k1", hi.clone())
    );
    assert_eq!((a.0, b.0), (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT));
    assert!(a.2 != b.2, "one is the other's answer");
    assert_eq!(h.engine.writes().len(), 1);

    // Another message is another key, even with the same words.
    assert!(!call_keyed(&h.app, &uri, "k2", hi.clone()).await.2);
    assert_eq!(h.engine.writes().len(), 2);

    // A key names one message.
    let (status, e, _) = call_keyed(&h.app, &uri, "k1", json!({"text": "other"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(e["error"]["code"], "idempotency_key_reused");

    // A refused one is not kept, so it can be put right and sent again.
    let (status, _, _) = call_keyed(&h.app, &uri, "k3", json!({"text": " "})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, replayed) = call_keyed(&h.app, &uri, "k3", hi.clone()).await;
    assert_eq!((status, replayed), (StatusCode::NO_CONTENT, false));

    let (status, _, _) = call_keyed(&h.app, &uri, &"k".repeat(200), hi).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_answer_sent_again_with_its_key_is_not_a_conflict() {
    let h = harness().await;
    project_with_task(&h, Some("/tmp/quark-ws")).await;
    h.engine.set_holds(vec![Hold {
        id: "fix-login:flag".into(),
        task_id: Some("fix-login".into()),
        question: "Ship behind a flag?".into(),
        answer: None,
        answered_by: None,
        brief: Default::default(),
    }]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    let uri = format!("/v1/decisions/{}:answer", open[0]["id"].as_str().unwrap());
    let yes = json!({"answer": "Yes", "answered_by": "matt"});
    let first = call_keyed(&h.app, &uri, "k", yes.clone()).await;
    assert_eq!((first.0, first.2), (StatusCode::OK, false));
    let again = call_keyed(&h.app, &uri, "k", yes.clone()).await;
    assert_eq!(again, (StatusCode::OK, first.1, true));
    let (status, _) = call(&h.app, "POST", &uri, Some(yes)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn answering_a_decision_reaches_the_engine_and_records_who() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    h.engine.set_holds(vec![Hold {
        id: "fix-login:flag".into(),
        task_id: Some("fix-login".into()),
        question: "Ship behind a flag?".into(),
        answer: None,
        answered_by: None,
        brief: Default::default(),
    }]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    let did = open[0]["id"].as_str().unwrap().to_string();
    assert_eq!(open[0]["task_id"], tid.as_str());
    let mut live = connect(h.addr, &format!("?cursor={}", 0)).await;

    for (body, want) in [
        (
            json!({"answer": "  ", "answered_by": "matt"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"answer": "yes", "answered_by": "a\nb"}),
            StatusCode::BAD_REQUEST,
        ),
        (json!({"answered_by": "matt"}), StatusCode::BAD_REQUEST),
    ] {
        let (status, _) = call(
            &h.app,
            "POST",
            &format!("/v1/decisions/{did}:answer"),
            Some(body),
        )
        .await;
        assert_eq!(status, want);
    }
    let (status, _) = call(
        &h.app,
        "POST",
        "/v1/decisions/nope:answer",
        Some(json!({"answer": "yes", "answered_by": "matt"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(h.engine.writes().is_empty());

    let (status, d) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:answer"),
        Some(json!({"answer": "Yes, behind a flag", "answered_by": "matt"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(d["state"], "answered");
    assert_eq!(d["answer"], "Yes, behind a flag");
    assert_eq!(d["answered_by"], "matt");
    assert!(d["answered_at"].is_string());
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::Answer {
            hold_id: "fix-login:flag".into(),
            answer: "Yes, behind a flag".into(),
            answered_by: "matt".into(),
        }]
    );

    let answered = loop {
        let e = next_event(&mut live).await;
        if e.event_type == EventType::DecisionAnswered {
            break e;
        }
    };
    assert_eq!(answered.payload["id"], did.as_str());
    assert_eq!(answered.payload["answered_by"], "matt");

    // The engine dropped the hold; refreshing keeps the recorded answer.
    h.projector.refresh_all().await.unwrap();
    assert_quiet(&mut live).await;
    let (_, all) = call(&h.app, "GET", "/v1/decisions?state=answered", None).await;
    assert_eq!(all[0]["answered_by"], "matt");

    let (status, err) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:answer"),
        Some(json!({"answer": "no", "answered_by": "ana"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "already_answered");
    let (status, _) = call(&h.app, "POST", &format!("/v1/decisions/{did}"), None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    // Without answered_by, the daemon's own user answers.
    h.engine.set_holds(vec![Hold {
        id: "fix-login:copy".into(),
        task_id: Some("fix-login".into()),
        question: "Which wording?".into(),
        answer: None,
        answered_by: None,
        brief: Default::default(),
    }]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    let did = open[0]["id"].as_str().unwrap().to_string();
    let (status, d) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:answer"),
        Some(json!({"answer": "the short one", "answered_by": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!d["answered_by"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn answering_a_worker_question_records_the_task_not_the_hold_id() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    // The task's accountable person (Ada) differs from the
    // Project's owner (Bob).
    let store = h.store.clone();
    let (_, projects) = call(&h.app, "GET", "/v1/projects", None).await;
    let pid = projects[0]["id"].as_str().unwrap().to_string();
    let pid2 = pid.clone();
    tokio::task::spawn_blocking(move || {
        let ada = quarkd::person::Person::from_oidc(
            "https://id.example".into(),
            "usr_ada".into(),
            Some("Ada".into()),
            None,
        )
        .unwrap();
        let bob = quarkd::person::Person::from_oidc(
            "https://id.example".into(),
            "usr_bob".into(),
            Some("Bob".into()),
            None,
        )
        .unwrap();
        let owner =
            quarkd::store::ProjectOwner::without_github("https://id.example", "usr_bob", "Bob");
        store
            .set_project_owner_by(&pid2, &owner, Some(&bob))
            .unwrap();
        store
            .record_task_start(
                &pid2,
                "fix-login",
                quarkd::store::attribution::StarterInput::Coordinator,
                &quarkd::store::attribution::AccountableInput::Asked(&ada),
                None,
            )
            .unwrap();
    })
    .await
    .unwrap();
    h.engine.set_holds(vec![Hold {
        id: "fix-login:flag".into(),
        task_id: Some("fix-login".into()),
        question: "Ship behind a flag?".into(),
        answer: None,
        answered_by: None,
        brief: Default::default(),
    }]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    let did = open[0]["id"].as_str().unwrap().to_string();
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:answer"),
        Some(json!({"answer": "yes", "answered_by": "matt"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The recorded start names the task, and the task's own
    // accountable person, not the Project's owner.
    let (engine_id, accountable_name, accountable_source) =
        h.store.latest_recorded_start(&pid).unwrap().unwrap();
    assert_eq!(engine_id, "fix-login");
    assert_eq!(accountable_name.as_deref(), Some("Ada"));
    assert_eq!(accountable_source.as_deref(), Some("asked"));
    let _ = tid;
}

#[tokio::test]
async fn cancelling_withdraws_questions_and_old_answers_never_reach_a_worker() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    let ask = |key: &str| Hold {
        id: format!("fix-login:{key}"),
        task_id: Some("fix-login".into()),
        question: format!("{key}?"),
        answer: None,
        answered_by: None,
        brief: Default::default(),
    };
    h.engine.set_holds(vec![ask("flag"), ask("copy")]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    assert_eq!(open.as_array().unwrap().len(), 2);
    let did = open[0]["id"].as_str().unwrap().to_string();

    // Cancelling closes both, saying why, and sends nothing to the worker.
    let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:cancel"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    assert!(open.as_array().unwrap().is_empty());
    let (_, d) = call(&h.app, "GET", &format!("/v1/decisions/{did}"), None).await;
    assert_eq!(d["state"], "answered");
    assert_eq!(d["answer"], Value::Null);
    assert_eq!(d["answer_why"], "Withdrawn: the task was cancelled");
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::Answer { .. })));

    // A question the engine still listed when the task ended takes no
    // answer either: it closes, and the worker is never woken.
    let cancelled = task(TaskState::Cancelled);
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![task(TaskState::Running)],
    });
    h.engine.set_holds(vec![ask("late")]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    let late = open[0]["id"].as_str().unwrap().to_string();
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![cancelled],
    });
    h.projector.refresh_all().await.unwrap();
    let (_, t) = call(&h.app, "GET", &format!("/v1/tasks/{tid}"), None).await;
    assert_eq!(t["state"], "cancelled");
    let before = h.engine.writes().len();
    let (status, err) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{late}:answer"),
        Some(json!({"answer": "yes", "answered_by": "matt"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "task_ended");
    assert!(err["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("The task was cancelled"));
    assert_eq!(
        h.engine.writes().len(),
        before,
        "nothing reached the engine"
    );
    let (_, d) = call(&h.app, "GET", &format!("/v1/decisions/{late}"), None).await;
    assert_eq!(d["state"], "answered");
    assert_eq!(d["answer_why"], "Withdrawn: the task was cancelled");
}

#[tokio::test]
async fn decision_log_briefs_why_outcomes_and_rules() {
    let h = harness().await;
    project_with_task(&h, Some("/tmp/quark-ws")).await;
    h.engine.set_holds(vec![Hold {
        id: "switch-2".into(),
        task_id: None,
        question: "Switch slice 2 to native?".into(),
        brief: serde_json::from_value(json!({
            "context": "Shadow agreed for 7 days.",
            "options": [{"label": "Switch now", "consequence": "Merges #95"}, "Wait a week"],
            "recommended": "Switch now",
            "recommended_why": "No disagreements.",
            "asked_by": "coordinator",
            "blocks": ["https://github.com/quark-systems/quark/pull/95"]
        }))
        .unwrap(),
        ..Default::default()
    }]);
    h.projector.refresh_all().await.unwrap();
    let (_, projects) = call(&h.app, "GET", "/v1/projects", None).await;
    let pid = projects[0]["id"].as_str().unwrap().to_string();
    let (_, open) = call(
        &h.app,
        "GET",
        &format!("/v1/decisions?state=open&project_id={pid}"),
        None,
    )
    .await;
    let d = &open[0];
    let did = d["id"].as_str().unwrap().to_string();
    assert_eq!(d["number"], 1);
    assert_eq!(d["brief"]["options"][0]["consequence"], "Merges #95");
    assert_eq!(d["brief"]["options"][1]["label"], "Wait a week");
    assert_eq!(d["brief"]["recommended"], "Switch now");
    let (_, other) = call(&h.app, "GET", "/v1/decisions?project_id=nope", None).await;
    assert!(other.as_array().unwrap().is_empty());

    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:act"),
        Some(json!({"outcome": "Merged #95"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:answer"),
        Some(json!({"answer": "Switch now", "via": "fax"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, d) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:answer"),
        Some(json!({
            "answer": "Switch now",
            "answered_by": "matt",
            "why": "212 of 212 agreed.",
            "via": "phone",
            "make_rule": "Switch a slice when shadow agrees for 7 days."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(d["answer_why"], "212 of 212 agreed.");
    assert_eq!(d["answered_via"], "phone");
    let rule_id = d["made_rule_id"].as_str().unwrap().to_string();
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::Answer {
            hold_id: "switch-2".into(),
            answer: "Switch now\n\nWhy: 212 of 212 agreed.".into(),
            answered_by: "matt".into(),
        }]
    );

    let (status, d) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:act"),
        Some(json!({"outcome": "Merged #95"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(d["state"], "acted");
    let (status, got) = call(&h.app, "GET", &format!("/v1/decisions/{did}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["outcome"], "Merged #95");

    let (status, logged) = call(
        &h.app,
        "POST",
        &format!("/v1/rules/{rule_id}/decisions"),
        Some(json!({
            "question": "Switch slice 3?",
            "answer": "Switched",
            "decided_by": "coordinator",
            "outcome": "Merged #97"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(logged["number"], 2);
    assert_eq!(logged["rule_id"], rule_id.as_str());
    assert_eq!(logged["answered_via"], "rule");

    let (_, rules) = call(&h.app, "GET", &format!("/v1/rules?project_id={pid}"), None).await;
    assert_eq!(rules.as_array().unwrap().len(), 1);
    assert_eq!(rules[0]["applied"], 1);
    assert_eq!(rules[0]["kind"], "answer");

    let (status, r) = call(
        &h.app,
        "POST",
        &format!("/v1/rules/{rule_id}:change"),
        Some(json!({"text": "  Switch a slice once 7 days agree  ", "changed_by": "matt"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r["text"], "Switch a slice once 7 days agree");
    assert_eq!(r["changed_by"], "matt");
    assert!(r["changed_at"].is_string());
    assert_eq!(r["applied"], 1);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/rules/{rule_id}:change"),
        Some(json!({"text": " "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/rules/merge-approval:{pid}:change"),
        Some(json!({"text": "anything"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, r) = call(&h.app, "POST", &format!("/v1/rules/{rule_id}:revoke"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(r["revoked_at"].is_string());
    let (_, rules) = call(&h.app, "GET", "/v1/rules", None).await;
    assert!(rules.as_array().unwrap().is_empty());
    let (_, rules) = call(&h.app, "GET", "/v1/rules?include_revoked=true", None).await;
    assert_eq!(rules.as_array().unwrap().len(), 1);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/rules/{rule_id}/decisions"),
        Some(json!({"question": "q", "answer": "a", "decided_by": "coordinator"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/rules/{rule_id}:change"),
        Some(json!({"text": "too late"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn task_writes_report_errors() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;

    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/tasks/{tid}/messages"),
        Some(json!({"text": "  "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_request");

    let (status, _) = call(&h.app, "POST", "/v1/tasks/nope:cancel", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    h.engine.fail_writes(Some("endpoint is gone"));
    let (status, body) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:cancel"), None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["code"], "engine_failed");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("endpoint is gone"));
    assert!(h.engine.writes().is_empty());
}

#[tokio::test]
async fn errors_use_the_error_body() {
    let h = harness().await;
    let (status, body) = call(&h.app, "GET", "/v1/tasks/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");

    let (status, body) = call(&h.app, "POST", "/v1/projects", Some(json!({"name": "  "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_request");

    let (status, _) = call(&h.app, "GET", "/v1/projects/nope/tasks", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Telemetry is off until chosen; the choice is kept, and a daemon whose
/// telemetry never started (no key) has nothing in effect.
#[tokio::test]
async fn telemetry_level_is_off_until_chosen() {
    let h = harness().await;
    let (status, body) = call(&h.app, "GET", "/v1/telemetry", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["level"], "off");
    assert_eq!(body["effective"], "off");

    let (status, body) = call(
        &h.app,
        "PATCH",
        "/v1/telemetry",
        Some(json!({"level": "content"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["level"], "content");
    assert_eq!(body["effective"], "off");
    assert_eq!(body["limit"], "no_key");

    let (_, body) = call(&h.app, "GET", "/v1/telemetry", None).await;
    assert_eq!(body["level"], "content");

    let (status, body) = call(&h.app, "GET", "/v1/telemetry/recent", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
}

/// The committed OpenAPI document is the frozen contract. Regenerate it with
/// `cargo run -p quarkd -- openapi > api/openapi.json` after an API change.
#[tokio::test]
async fn committed_openapi_matches() {
    let committed = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../api/openapi.json"
    ))
    .unwrap();
    assert_eq!(
        committed,
        ApiDoc::json(),
        "api/openapi.json is stale; run `cargo run -p quarkd -- openapi > api/openapi.json`"
    );

    let h = harness().await;
    let (status, served) = call(&h.app, "GET", "/v1/openapi.json", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(served, serde_json::from_str::<Value>(&committed).unwrap());
}

fn node_claims() -> quark_auth::Claims {
    serde_json::from_value(serde_json::json!({
        "iss": "cp", "sub": "node_1", "aud": "dp", "iat": 0, "nbf": 0, "exp": 1,
        "jti": "j", "kind": "node", "org": "org_1", "role": "member",
    }))
    .unwrap()
}

async fn call_as(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    claims: Option<quark_auth::Claims>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    if let Some(c) = claims {
        req.extensions_mut().insert(c);
    }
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

#[tokio::test]
async fn a_token_without_a_person_sees_only_ownerless_accounts() {
    let h = harness().await;
    let dir = h
        ._home
        .path()
        .join("ada-config")
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(std::path::Path::new(&dir).join(".credentials.json"), "{}").unwrap();
    let (status, created) = call(
        &h.app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "claude-code", "config_dir": dir, "label": "ada"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    h.store
        .set_account_owner(
            &id,
            &quark_systems::AccountOwner {
                user_id: "usr_ada".into(),
                name: "ada".into(),
                issuer: "cp".into(),
            },
        )
        .unwrap();
    // No token: everything is visible, as on a personal computer.
    let (status, listed) = call_as(&h.app, "GET", "/v1/accounts", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(listed.as_array().unwrap().iter().any(|a| a["id"] == id));
    // A node token stands for no person: the owned account is not
    // listed, and get/change answer 404, as on main.
    let (status, listed) = call_as(&h.app, "GET", "/v1/accounts", None, Some(node_claims())).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !listed.as_array().unwrap().iter().any(|a| a["id"] == id),
        "node token must not see owned accounts"
    );
    let (status, _) = call_as(
        &h.app,
        "GET",
        &format!("/v1/accounts/{id}"),
        None,
        Some(node_claims()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_as(
        &h.app,
        "PATCH",
        &format!("/v1/accounts/{id}"),
        Some(json!({"label": "renamed"})),
        Some(node_claims()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_token_without_a_person_creates_nothing() {
    let h = harness().await;
    let dir = h
        ._home
        .path()
        .join("node-config")
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(std::path::Path::new(&dir).join(".credentials.json"), "{}").unwrap();
    let (status, body) = call_as(
        &h.app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "claude-code", "config_dir": dir, "label": "node"})),
        Some(node_claims()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "no_person");
    // Nothing was created: the account is not listed.
    let (_, listed) = call(&h.app, "GET", "/v1/accounts", None).await;
    assert!(
        !listed
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["config_dir"].as_str() == Some(dir.as_str())),
        "a refused account is not created"
    );
    // The same for a Project.
    let (status, body) = call_as(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "node-project"})),
        Some(node_claims()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "no_person");
    assert_eq!(h.store.list_projects().unwrap().len(), 0);
}

#[tokio::test]
async fn terminal_routes_without_tmux() {
    let h = harness().await;
    let (status, project) = call(&h.app, "POST", "/v1/projects", Some(json!({"name": "p"}))).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = project["id"].as_str().unwrap();

    let (status, list) = call(&h.app, "GET", &format!("/v1/projects/{id}/terminals"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));
    let (status, _) = call(&h.app, "GET", "/v1/projects/nope/terminals", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(&h.app, "GET", "/v1/terminals/tsk_x", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "unavailable");

    let (status, body) = call(
        &h.app,
        "POST",
        "/v1/terminals/tsk_x/input",
        Some(json!({"data_b64": "not base64!"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_request");
}

/// Polls the Project until it leaves `provisioning`.
async fn settled(h: &Harness, id: &str) -> Value {
    for _ in 0..200 {
        let (_, p) = call(&h.app, "GET", &format!("/v1/projects/{id}"), None).await;
        if p["status"] != "provisioning" {
            return p;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("Project {id} still provisioning");
}

fn git_show(repo: &str, spec: &str) -> String {
    let out = std::process::Command::new("git")
        .args(["-C", repo, "show", spec])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test]
async fn creating_a_project_provisions_workspace_repo_and_coordinator() {
    let h = harness().await;
    let mut ws = connect(h.addr, "").await;
    let (status, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Quark MVP",
            "goal": "Build the MVP",
            "repos": [
                {"url": "https://github.com/quark-systems/quark.git"},
                {"url": "git@github.com:quark-systems/firstmate.git", "name": "engine"}
            ],
            "agent_config": {"harness": "claude-code", "model": "claude-sonnet-5", "effort": "high"},
            "dispatch_preset": "light_trivial",
            "delivery": "direct"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["status"], "provisioning");
    assert_eq!(created["repos"][0]["name"], "quark");
    let id = created["id"].as_str().unwrap().to_string();

    let p = settled(&h, &id).await;
    assert_eq!(p["status"], "ready", "{p}");
    assert_eq!(p["status_detail"], Value::Null);
    let home = h._home.path();
    let workspace = home.join("workspaces").join(&id);
    assert_eq!(p["workspace_path"], workspace.to_str().unwrap());
    let repo = home.join("projects").join(format!("{id}.git"));
    assert_eq!(p["project_repo_path"], repo.to_str().unwrap());

    assert_eq!(
        h.engine.writes(),
        [
            StubWrite::AddSource {
                name: "quark".into(),
                url: "https://github.com/quark-systems/quark.git".into()
            },
            StubWrite::AddSource {
                name: "engine".into(),
                url: "git@github.com:quark-systems/firstmate.git".into()
            },
            StubWrite::SeedWorkspace {
                project_id: id.clone(),
                sources: vec!["quark".into(), "engine".into()]
            },
            StubWrite::StartCoordinator {
                project_id: id.clone(),
                harness: "claude-code".into(),
                account_env: vec![(
                    "BEADS_DIR".into(),
                    home.join("beads")
                        .join(&id)
                        .join(".beads")
                        .display()
                        .to_string(),
                )],
                resume: false,
            },
        ]
    );

    let repo = repo.to_str().unwrap();
    let project_yaml = git_show(repo, "main:project.yaml");
    assert!(
        project_yaml.contains(&format!("id: \"{id}\"")),
        "{project_yaml}"
    );
    assert!(project_yaml.contains("goal: \"Build the MVP\""));
    assert!(project_yaml.contains("policy: \"direct\""));
    assert!(git_show(repo, "main:dispatch.yaml").contains("trivial-edit"));
    assert!(git_show(repo, "main:instructions.md").starts_with("# Quark MVP\n"));
    git_show(repo, "main:memory/.gitkeep");
    assert!(workspace.join("project/instructions.md").is_file());

    // Every step is announced, ending with the ready Project.
    let mut details = Vec::new();
    loop {
        let e = next_event(&mut ws).await;
        assert_eq!(e.event_type, EventType::ProjectUpdated);
        details.push(
            e.payload["status_detail"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        );
        if e.payload["status"] == "ready" {
            break;
        }
    }
    assert_eq!(
        details,
        [
            "",
            "Cloning quark",
            "Cloning engine",
            "Seeding the Project workspace",
            "Writing the Project repo",
            "Starting the coordinator",
            ""
        ]
    );

    // The new workspace is now refreshed like any attached one.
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
            worktree: None,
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
    h.projector.refresh_all().await.unwrap();
    let (_, tasks) = call(&h.app, "GET", &format!("/v1/projects/{id}/tasks"), None).await;
    assert_eq!(tasks[0]["title"], "Fix #42");

    // The refresh handed the engine the Project repo's (empty) gate config.
    let gates = |h: &Harness| -> Vec<Value> {
        h.engine
            .writes()
            .into_iter()
            .filter_map(|w| match w {
                StubWrite::Gates { config, .. } => Some(serde_json::from_str(&config).unwrap()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        gates(&h),
        [json!({"schema": "quark.gates.v1", "repos": {}})]
    );

    // Declaring gates and adding holdout tests in the Project repo reaches
    // the engine on the next refresh, once.
    let checkout = workspace.join("project");
    let yaml = std::fs::read_to_string(checkout.join("project.yaml")).unwrap();
    let yaml = yaml.replacen(
        "      url: \"https://github.com/quark-systems/quark.git\"\n",
        "      url: \"https://github.com/quark-systems/quark.git\"\n      verification:\n        checks:\n          - { name: \"test\", run: \"cargo test\" }\n",
        1,
    );
    std::fs::write(checkout.join("project.yaml"), yaml).unwrap();
    std::fs::create_dir_all(checkout.join("holdout/quark/api")).unwrap();
    std::fs::write(checkout.join("holdout/quark/api/run"), "#!/bin/sh\n").unwrap();
    for args in [
        &["add", "-A"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-qm",
            "gates",
        ],
        &["push", "-q", "origin", "HEAD:main"],
    ] {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }
    h.projector.refresh_all().await.unwrap();
    h.projector.refresh_all().await.unwrap();
    let all = gates(&h);
    assert_eq!(all.len(), 2, "{all:?}");
    let quark = &all[1]["repos"]["quark"];
    assert_eq!(quark["checks"][0]["run"], "cargo test");
    assert_eq!(quark["holdout"]["path"], "holdout/quark");
    assert_eq!(quark["holdout"]["repo"], repo);
    assert!(all[1]["repos"].get("engine").is_none());
}

#[tokio::test]
async fn failed_provisioning_reports_the_step_and_can_be_retried() {
    let h = harness().await;
    h.engine.fail_writes(Some("could not resolve host"));
    let (_, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "P",
            "repos": [{"url": "https://example.com/r.git"}],
            "agent_config": {"harness": "codex"}
        })),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();
    let p = settled(&h, &id).await;
    assert_eq!(p["status"], "failed");
    assert_eq!(
        p["status_detail"],
        "Cloning r: engine command failed: could not resolve host"
    );
    assert_eq!(p["workspace_path"], Value::Null);

    h.engine.fail_writes(None);
    let (status, retried) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{id}:provision"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{retried}");
    assert_eq!(retried["status"], "provisioning");
    assert_eq!(settled(&h, &id).await["status"], "ready");

    // Only a failed Project is retried.
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{id}:provision"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "conflict");
    let (status, _) = call(&h.app, "POST", &format!("/v1/projects/{id}:explode"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn create_validates_provisioning_input() {
    let h = harness().await;
    for (body, needle) in [
        (
            json!({"name": "P", "repos": [{"url": "https://h/r.git"}]}),
            "agent_config is required",
        ),
        (
            json!({"name": "P", "repos": [{"url": "https://h/r.git"}, {"url": "https://g/r"}],
                   "agent_config": {"harness": "codex"}}),
            "used twice",
        ),
        (
            json!({"name": "P", "repos": [{"url": "https://h/r.git"}], "workspace_path": "/w",
                   "agent_config": {"harness": "codex"}}),
            "not both",
        ),
        (
            json!({"name": "P", "repos": [{"url": "https://h/r.git"}],
                   "agent_config": {"harness": "codex", "effort": "ultra"}}),
            "effort",
        ),
    ] {
        let (status, err) = call(&h.app, "POST", "/v1/projects", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            err["error"]["message"].as_str().unwrap().contains(needle),
            "{err}"
        );
    }
    assert!(h.engine.writes().is_empty());
}

#[tokio::test]
async fn cors_allows_only_the_desktop_app() {
    let h = harness().await;
    let preflight = |origin: &'static str| {
        Request::builder()
            .method("OPTIONS")
            .uri("/v1/projects")
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "content-type")
            .body(Body::empty())
            .unwrap()
    };
    for origin in api::APP_ORIGINS {
        let res = h.app.clone().oneshot(preflight(origin)).await.unwrap();
        assert_eq!(
            res.headers().get("access-control-allow-origin").unwrap(),
            origin,
            "{origin}"
        );
    }
    let res = h
        .app
        .clone()
        .oneshot(preflight("https://example.com"))
        .await
        .unwrap();
    assert!(res.headers().get("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn loopback_guard_blocks_evil_origin_ws_and_evil_host() {
    let h = harness().await;
    let guarded =
        quarkd::guard::apply_loopback_guard(h.app.clone(), vec!["http://127.0.0.1:24201".into()]);

    // DNS rebinding: non-loopback Host is refused with 403.
    let res = guarded
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/health")
                .header("host", "evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Loopback Host on any port (e.g. tunnel) with no Origin passes.
    let res = guarded
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/health")
                .header("host", "127.0.0.1:9999")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Extra allowed origin (--allow-origin / verify-quark) passes.
    let res = guarded
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/health")
                .header("host", "localhost:7380")
                .header("origin", "http://127.0.0.1:24201")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Cross-origin WebSocket upgrade to /v1/events?cursor=0 gets 403 (not 101).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, guarded).await.unwrap() });

    let bad_ws_req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v1/events?cursor=0"))
        .header("host", addr.to_string())
        .header("origin", "https://evil.example")
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .body(())
        .unwrap();
    let err = tokio_tungstenite::connect_async(bad_ws_req)
        .await
        .expect_err("evil Origin WebSocket must be rejected");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }
        other => panic!("expected HTTP 403, got {other:?}"),
    }

    // Allowed app Origin WebSocket upgrade succeeds with 101.
    let ok_ws_req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v1/events?cursor=0"))
        .header("host", addr.to_string())
        .header("origin", "http://localhost:1420")
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .body(())
        .unwrap();
    let (_ws, resp) = tokio_tungstenite::connect_async(ok_ws_req)
        .await
        .expect("allowed Origin WebSocket should connect");
    assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
}

#[tokio::test]
async fn lists_forge_repositories() {
    let h = harness().await;
    let (status, body) = call(&h.app, "GET", "/v1/forge/repositories", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["code"], "forge_unavailable");

    h.forge
        .set_repositories(vec![quark_systems::ForgeRepository {
            full_name: "quark-systems/quark".into(),
            private: true,
            archived: false,
            description: Some("Agent workspace".into()),
            pushed_at: None,
            ssh_url: "git@github.com:quark-systems/quark.git".into(),
            clone_url: "https://github.com/quark-systems/quark.git".into(),
        }]);
    let (status, body) = call(&h.app, "GET", "/v1/forge/repositories?refresh=true", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["full_name"], "quark-systems/quark");
    assert_eq!(body[0]["ssh_url"], "git@github.com:quark-systems/quark.git");
}

fn worker(id: &str, state: TaskState) -> EngineTask {
    EngineTask {
        id: id.into(),
        title: format!("Task {id}"),
        worktree: Some(format!("/pool/{id}").into()),
        ..task(state)
    }
}

#[tokio::test]
async fn archiving_stops_hides_and_unarchiving_brings_back() {
    let h = harness().await;
    let (_, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Old work",
            "repos": [{"url": "https://github.com/quark-systems/quark.git"}],
            "agent_config": {"harness": "claude-code"}
        })),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();
    settled(&h, &id).await;
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![
            worker("a", TaskState::Running),
            worker("b", TaskState::Done),
        ],
    });
    let before = h.engine.writes().len();

    let (status, p) = call(&h.app, "POST", &format!("/v1/projects/{id}:archive"), None).await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert!(p["archived_at"].is_string(), "{p}");
    // Only the open task is stopped; the done one has no worker.
    assert_eq!(
        h.engine.writes()[before..],
        [StubWrite::Control {
            task_id: "a".into(),
            action: TaskControl::Cancel
        }]
    );
    let (_, listed) = call(&h.app, "GET", "/v1/projects", None).await;
    assert_eq!(listed, json!([]));
    let (_, all) = call(&h.app, "GET", "/v1/projects?include_archived=true", None).await;
    assert_eq!(all[0]["id"], id.as_str());

    let (status, p) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{id}:unarchive"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert_eq!(p["archived_at"], Value::Null);
    let (_, listed) = call(&h.app, "GET", "/v1/projects", None).await;
    assert_eq!(listed[0]["id"], id.as_str());
}

#[tokio::test]
async fn deleting_needs_the_name_keeps_unlanded_work_then_removes_quarks_files() {
    let h = harness().await;
    let (_, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Throwaway",
            "repos": [{"url": "https://github.com/quark-systems/quark.git"}],
            "agent_config": {"harness": "claude-code"}
        })),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();
    settled(&h, &id).await;
    let home = h._home.path();
    let workspace = home.join("workspaces").join(&id);
    let repo = home.join("projects").join(format!("{id}.git"));
    let beads = home.join("beads").join(&id);
    std::fs::create_dir_all(&beads).unwrap();
    std::fs::write(beads.join("quark-beads.json"), "{}").unwrap();
    assert!(workspace.is_dir() && repo.is_dir());
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![
            worker("a", TaskState::Running),
            worker("b", TaskState::Done),
        ],
    });
    let uri = format!("/v1/projects/{id}");

    let (status, body) = call(
        &h.app,
        "DELETE",
        &uri,
        Some(json!({"confirm_name": "throwaway"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "confirm_mismatch");
    let (_, p) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(
        p["archived_at"],
        Value::Null,
        "a refused name changes nothing"
    );

    h.engine.set_unlanded("b", true);
    let (status, body) = call(
        &h.app,
        "DELETE",
        &uri,
        Some(json!({"confirm_name": "Throwaway"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "unlanded_work");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Task b (uncommitted changes)"),
        "{body}"
    );
    let (status, p) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(p["archived_at"].is_string(), "left archived: {p}");
    assert!(workspace.is_dir() && repo.is_dir() && beads.is_dir());

    h.engine.set_unlanded("b", false);
    let mut ws = connect(h.addr, "").await;
    let before = h.engine.writes().len();
    let (status, body) = call(
        &h.app,
        "DELETE",
        &uri,
        Some(json!({"confirm_name": "Throwaway"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        h.engine.writes()[before..],
        [
            StubWrite::Control {
                task_id: "a".into(),
                action: TaskControl::Cancel
            },
            StubWrite::ReleaseWorktree {
                task_id: "a".into()
            },
            StubWrite::ReleaseWorktree {
                task_id: "b".into()
            },
            StubWrite::ForgetCoordinator {
                project_id: id.clone()
            },
        ]
    );
    assert!(!workspace.exists() && !repo.exists() && !beads.exists());
    let (status, _) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, all) = call(&h.app, "GET", "/v1/projects?include_archived=true", None).await;
    assert_eq!(all, json!([]));
    loop {
        let e = next_event(&mut ws).await;
        if e.event_type == EventType::ProjectDeleted {
            assert_eq!(e.payload, json!({"id": id, "name": "Throwaway"}));
            break;
        }
    }
}

#[tokio::test]
async fn deleting_an_attached_project_leaves_its_workspace() {
    let h = harness().await;
    let mine = tempfile::tempdir().unwrap();
    std::fs::write(mine.path().join("notes.md"), "mine").unwrap();
    let (_, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Attached", "workspace_path": mine.path()})),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    let (status, body) = call(
        &h.app,
        "DELETE",
        &format!("/v1/projects/{id}"),
        Some(json!({"confirm_name": "Attached"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        std::fs::read_to_string(mine.path().join("notes.md")).unwrap(),
        "mine"
    );
}

#[tokio::test]
async fn clearing_finished_workers_hides_them_and_keeps_unlanded_work() {
    let h = harness().await;
    let (_, p) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    let pid = p["id"].as_str().unwrap().to_string();
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![
            worker("a", TaskState::Running),
            worker("b", TaskState::Failed),
            worker("c", TaskState::Failed),
            worker("d", TaskState::Done),
        ],
    });
    h.projector.refresh_all().await.unwrap();
    let list = format!("/v1/projects/{pid}/tasks");
    let (_, tasks) = call(&h.app, "GET", &list, None).await;
    let id = |title: &str| {
        tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["title"] == title)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (a, b, d) = (id("Task a"), id("Task b"), id("Task d"));

    // A working worker is refused, and nothing reaches the engine.
    let (status, body) = call(&h.app, "POST", &format!("/v1/tasks/{a}:clear"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(h.engine.writes().is_empty());

    // One finished worker: its session is stopped and its worktree given back.
    let mut ws = connect(h.addr, "").await;
    let (status, body) = call(&h.app, "POST", &format!("/v1/tasks/{d}:clear"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        h.engine.writes(),
        [
            StubWrite::Control {
                task_id: "d".into(),
                action: TaskControl::Cancel
            },
            StubWrite::ReleaseWorktree {
                task_id: "d".into()
            },
        ]
    );
    let e = next_event(&mut ws).await;
    assert_eq!(e.event_type, EventType::TaskStateChanged);
    assert!(
        e.payload["task"]["cleared_at"].is_string(),
        "{:?}",
        e.payload
    );
    // Clearing again asks for its worktree again, freeing one an earlier
    // clear could not, and the task stays cleared.
    let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{d}:clear"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        h.engine.writes()[2..],
        [
            StubWrite::Control {
                task_id: "d".into(),
                action: TaskControl::Cancel
            },
            StubWrite::ReleaseWorktree {
                task_id: "d".into()
            },
        ]
    );
    let (_, t) = call(&h.app, "GET", &format!("/v1/tasks/{d}"), None).await;
    assert!(t["cleared_at"].is_string());

    // Bulk: failed only; one worktree holds unlanded work and stays.
    h.engine.set_unlanded("c", true);
    let (status, out) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{pid}/tasks:clear"),
        Some(json!({"states": ["failed"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["cleared"], json!([b]));
    assert_eq!(out["kept"][0]["title"], "Task c");
    assert_eq!(out["kept"][0]["code"], "unlanded_work");
    assert_eq!(
        out["kept"][0]["reason"],
        "its worktree has uncommitted changes"
    );

    let (_, shown) = call(&h.app, "GET", &list, None).await;
    let titles: Vec<&str> = shown
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Task a", "Task c"]);
    let (_, all) = call(&h.app, "GET", &format!("{list}?include_cleared=true"), None).await;
    assert_eq!(all.as_array().unwrap().len(), 4);
    // The record and its history stay readable.
    let (status, t) = call(&h.app, "GET", &format!("/v1/tasks/{b}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(t["cleared_at"].is_string());

    // A single clear of the kept one says why.
    let c = id("Task c");
    let (status, body) = call(&h.app, "POST", &format!("/v1/tasks/{c}:clear"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "unlanded_work");

    // Asked to, it discards that work and clears it.
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/tasks/{c}:clear"),
        Some(json!({"discard": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(h.engine.writes().contains(&StubWrite::DiscardWorktree {
        task_id: "c".into()
    }));
    let (_, shown) = call(&h.app, "GET", &list, None).await;
    assert_eq!(shown.as_array().unwrap().len(), 1);

    // Only finished states can be asked for.
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{pid}/tasks:clear"),
        Some(json!({"states": ["running"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A cleared task the engine picks up again is shown again.
    h.engine.set_snapshot(FleetSnapshot {
        tasks: vec![
            worker("a", TaskState::Running),
            worker("b", TaskState::Running),
            worker("c", TaskState::Failed),
            worker("d", TaskState::Done),
        ],
    });
    h.projector.refresh_all().await.unwrap();
    let (_, shown) = call(&h.app, "GET", &list, None).await;
    assert_eq!(shown.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn diagnostics_reports_the_home() {
    let h = harness().await;
    let (status, body) = call(&h.app, "GET", "/v1/diagnostics?hours=1", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["findings"].is_array());
    assert!(body["sizes"]["quark_db_bytes"].is_u64());
}

async fn upload(app: &Router, uri: &str, bytes: Vec<u8>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "image/png")
        .body(Body::from(bytes))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn attachments_are_saved_where_agents_can_read_them() {
    let h = harness().await;
    let (_, project) = call(&h.app, "POST", "/v1/projects", Some(json!({"name": "p"}))).await;
    let pid = project["id"].as_str().unwrap();
    let uri = format!("/v1/projects/{pid}/attachments?name=..%2FScreen%20Shot.png");

    let (status, a) = upload(&h.app, &uri, vec![1, 2, 3]).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(a["name"], "Screen_Shot.png");
    assert_eq!(a["bytes"], 3);
    let path = std::path::PathBuf::from(a["path"].as_str().unwrap());
    assert!(path.starts_with(h._home.path().join("attachments").join(pid)));
    assert_eq!(std::fs::read(&path).unwrap(), vec![1, 2, 3]);

    // The same name again gets its own folder.
    let (_, b) = upload(&h.app, &uri, vec![4]).await;
    assert_ne!(a["path"], b["path"]);

    let (status, _) = upload(&h.app, &uri, vec![]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = upload(&h.app, "/v1/projects/nope/attachments", vec![1]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Bigger than the default 2 MB body limit, under ours.
    let (status, _) = upload(&h.app, &uri, vec![0; 3 * 1024 * 1024]).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = upload(&h.app, &uri, vec![0; 26 * 1024 * 1024]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

/// A permission hold `<task>:opencode-perm-<request_id>` projected as a
/// decision, rewritten by the coordinator with `rewrite_options` (Reject
/// first) when given. Returns the harness, project id and decision id.
async fn permission_decision(
    request_id: &str,
    rewrite_options: Option<&[&str]>,
) -> (Harness, String, String) {
    let h = harness().await;
    project_with_task(&h, Some("/tmp/quark-ws")).await;
    let (_, projects) = call(&h.app, "GET", "/v1/projects", None).await;
    let pid = projects[0]["id"].as_str().unwrap().to_string();
    let prompt = quark_supervisor::prompt::permission(request_id, true);
    let hold_id = format!("fix-login:opencode-perm-{request_id}");
    // Framed holds wait with the coordinator; an unrewritten one opens
    // directly, as a hold without a coordinator brief does.
    let brief = rewrite_options.map_or_else(Default::default, |_| {
        quarkd::engine::worker_brief("fix-login")
    });
    h.engine.set_holds(vec![Hold {
        id: hold_id.clone(),
        task_id: Some("fix-login".into()),
        question: prompt.question("read", &["*.env".to_string()]),
        answer: None,
        answered_by: None,
        brief,
    }]);
    h.projector.refresh_all().await.unwrap();
    let did = match rewrite_options {
        None => {
            h.store
                .list_decisions(None)
                .unwrap()
                .into_iter()
                .next()
                .unwrap()
                .id
        }
        Some(labels) => {
            let brief = quark_systems::DecisionBrief {
                options: labels
                    .iter()
                    .map(|l| quark_systems::DecisionOption {
                        label: (*l).into(),
                        consequence: None,
                    })
                    .collect(),
                asked_by: Some("coordinator".into()),
                ..Default::default()
            };
            h.store
                .ask_from_coordinator(&pid, "perm", "Read .env?", brief, Some(&hold_id))
                .unwrap()
                .id
        }
    };
    (h, pid, did)
}

fn engine_answers(h: &Harness) -> Vec<(String, String, String)> {
    h.engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::Answer {
                hold_id,
                answer,
                answered_by,
            } => Some((hold_id, answer, answered_by)),
            _ => None,
        })
        .collect()
}

async fn answer_permission(h: &Harness, did: &str, body: Value) -> (StatusCode, Value) {
    call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{did}:answer"),
        Some(body),
    )
    .await
}

async fn still_open(h: &Harness, did: &str) {
    let (_, d) = call(&h.app, "GET", &format!("/v1/decisions/{did}"), None).await;
    assert_eq!(d["state"], "open", "decision must stay open: {d}");
    assert!(h.engine.writes().is_empty(), "nothing reached the engine");
}

#[tokio::test]
async fn a_rewritten_permission_question_sends_reject_not_a_position() {
    let (h, _pid, did) = permission_decision("per_reject", Some(&["Reject", "Allow once"])).await;
    let (status, d) = answer_permission(
        &h,
        &did,
        json!({"answer": "1", "answered_by": "matt", "why": "reads a secret file"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(
        engine_answers(&h),
        vec![(
            "fix-login:opencode-perm-per_reject".to_string(),
            "reject".to_string(),
            "matt".to_string()
        )]
    );
    assert_eq!(d["answer"], "1");
    assert_eq!(d["answer_why"], "reads a secret file");
    let told = quark_core::EventLog::read(&h.events, quark_core::Seq::ZERO, 100)
        .await
        .unwrap();
    let told: Vec<_> = told
        .into_iter()
        .filter(|e| e.kind.0 == "coordinator.decided")
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].payload["decision"], did.as_str());
    assert!(told[0].payload["answer"].as_str().unwrap().contains("1"));
    assert!(told[0].payload["answer"]
        .as_str()
        .unwrap()
        .contains("reads a secret file"));
}

#[tokio::test]
async fn a_rewritten_permission_question_sends_allow_once() {
    let (h, _pid, did) = permission_decision("per_once", Some(&["Reject", "Allow once"])).await;
    let (status, _) =
        answer_permission(&h, &did, json!({"answer": "2", "answered_by": "matt"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(engine_answers(&h)[0].1, "once");
}

#[tokio::test]
async fn a_rewritten_permission_question_sends_always_for_the_user() {
    let (h, _pid, did) = permission_decision(
        "per_always",
        Some(&["Reject", "Allow always", "Allow once"]),
    )
    .await;
    let (status, _) = answer_permission(
        &h,
        &did,
        json!({"answer": "Allow always", "answered_by": "matt"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(engine_answers(&h)[0].1, "always");
}

#[tokio::test]
async fn a_rewritten_permission_question_refuses_always_with_a_rule() {
    let (h, _pid, did) =
        permission_decision("per_rule", Some(&["Reject", "Allow always", "Allow once"])).await;
    let (status, _) = answer_permission(
        &h,
        &did,
        json!({
            "answer": "Allow always",
            "answered_by": "matt",
            "make_rule": "always allow reading .env"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    still_open(&h, &did).await;
}

#[tokio::test]
async fn a_rewritten_permission_question_refuses_always_from_the_coordinator() {
    let (h, _pid, did) =
        permission_decision("per_coord", Some(&["Reject", "Allow always", "Allow once"])).await;
    let (status, _) = answer_permission(
        &h,
        &did,
        json!({"answer": "always", "answered_by": "coordinator"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    still_open(&h, &did).await;
}

#[tokio::test]
async fn a_rewritten_permission_question_refuses_a_sentence() {
    let (h, _pid, did) = permission_decision("per_sentence", Some(&["Reject", "Allow once"])).await;
    let (status, _) = answer_permission(
        &h,
        &did,
        json!({"answer": "They answered: Reject, because it looks risky", "answered_by": "matt"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    still_open(&h, &did).await;
}

#[tokio::test]
async fn an_unrewritten_permission_question_still_sends_the_decision_name() {
    let (h, _pid, did) = permission_decision("per_plain", None).await;
    let (status, _) = answer_permission(
        &h,
        &did,
        json!({"answer": "Allow always", "answered_by": "matt"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(engine_answers(&h)[0].1, "always");

    let (h, _pid, did) = permission_decision("per_plain_once", None).await;
    let (status, _) =
        answer_permission(&h, &did, json!({"answer": "1", "answered_by": "matt"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(engine_answers(&h)[0].1, "once");
}

#[tokio::test]
async fn an_unrewritten_permission_question_accepts_every_shown_form() {
    // The full `always` label, as the question shows it.
    let always_label =
        "Allow always — saves an approval for this project, so OpenCode does not ask again for these";
    for (i, (answer, want)) in [
        ("Allow once", "once"),
        (always_label, "always"),
        ("Reject", "reject"),
        ("1. Allow once", "once"),
        (&format!("2. {always_label}")[..], "always"),
        ("3. Reject", "reject"),
        ("Allow always", "always"),
        ("2", "always"),
        ("always", "always"),
        ("once", "once"),
        ("reject", "reject"),
    ]
    .into_iter()
    .enumerate()
    {
        let (h, _pid, did) = permission_decision(&format!("per_form_{i}"), None).await;
        let (status, _) =
            answer_permission(&h, &did, json!({"answer": answer, "answered_by": "matt"})).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(engine_answers(&h)[0].1, want, "{answer}");
    }
    // `always` from the coordinator and with a rule stay refused, as do
    // sentences and prefixes, even unrewritten.
    let (h, _pid, did) = permission_decision("per_form_coord", None).await;
    let (status, _) = answer_permission(
        &h,
        &did,
        json!({"answer": "always", "answered_by": "coordinator"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    still_open(&h, &did).await;
    let (h, _pid, did) = permission_decision("per_form_rule", None).await;
    let (status, _) = answer_permission(
        &h,
        &did,
        json!({"answer": "always", "answered_by": "matt", "make_rule": "always allow"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    still_open(&h, &did).await;
}

#[tokio::test]
async fn an_ordinary_question_of_a_task_named_opencode_perm_fix_reaches_the_user() {
    // The task id starts with the permission prefix, but the key
    // (`database`) is ordinary: the question must be framed and answered
    // as any other, not validated as a permission request.
    let h = harness().await;
    let (status, _) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, projects) = call(&h.app, "GET", "/v1/projects", None).await;
    let pid = projects[0]["id"].as_str().unwrap().to_string();
    let mut named = task(TaskState::Running);
    named.id = "opencode-perm-fix".into();
    h.engine.set_snapshot(FleetSnapshot { tasks: vec![named] });
    h.projector.refresh_all().await.unwrap();
    let hold_id = "opencode-perm-fix:database".to_string();
    h.engine.set_holds(vec![Hold {
        id: hold_id.clone(),
        task_id: Some("opencode-perm-fix".into()),
        question: "Which database?".into(),
        answer: None,
        answered_by: None,
        brief: quarkd::engine::worker_brief("opencode-perm-fix"),
    }]);
    h.projector.refresh_all().await.unwrap();
    let brief = quark_systems::DecisionBrief {
        options: ["SQLite", "Postgres"]
            .into_iter()
            .map(|l| quark_systems::DecisionOption {
                label: l.to_string(),
                consequence: None,
            })
            .collect(),
        asked_by: Some("coordinator".into()),
        ..Default::default()
    };
    let d = h
        .store
        .ask_from_coordinator(&pid, "database", "Which database?", brief, Some(&hold_id))
        .unwrap();
    let (status, answered) = answer_permission(
        &h,
        &d.id,
        json!({"answer": "SQLite", "answered_by": "matt"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    // Framed as an ordinary worker question, not as a permission choice.
    assert_eq!(
        engine_answers(&h),
        vec![(
            hold_id,
            "The user was asked: Which database?\nThey answered: SQLite".to_string(),
            "matt".to_string()
        )]
    );
}

#[tokio::test]
async fn a_phone_registers_for_notifications_and_can_be_forgotten() {
    let h = harness().await;
    let key = "A".repeat(43);
    let phone = json!({"push_token": "AB".repeat(32), "public_key": key, "name": "iPhone"});
    let (status, got) = call(&h.app, "POST", "/v1/devices", Some(phone.clone())).await;
    assert_eq!(
        (status, &got["notifications"]),
        (StatusCode::OK, &json!(true))
    );
    let id = got["id"].as_str().unwrap().to_string();
    let (_, again) = call(&h.app, "POST", "/v1/devices", Some(phone)).await;
    assert_eq!(again["id"], *id);

    let (_, list) = call(&h.app, "GET", "/v1/devices", None).await;
    assert_eq!(list["devices"][0]["name"], "iPhone");
    // What reaches the phone is a secret.
    assert!(!list.to_string().to_lowercase().contains("abab"));

    for wrong in [
        json!({"push_token": "not hex", "public_key": key}),
        json!({"push_token": "ab".repeat(32), "public_key": "short"}),
    ] {
        let (status, _) = call(&h.app, "POST", "/v1/devices", Some(wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    let uri = format!("/v1/devices/{id}");
    assert_eq!(
        call(&h.app, "DELETE", &uri, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&h.app, "DELETE", &uri, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn audit_log_is_read_and_set_through_the_router() {
    let h = harness().await;
    let person = quarkd::person::Person::from_oidc(
        "https://id.example".into(),
        "sub_ada".into(),
        Some("Ada".into()),
        Some("ada@example.com".into()),
    )
    .unwrap();
    let mut entry = quarkd::store::AuditEntry::new("secret.create", "project_secret", "sec_1")
        .by_person(person, None);
    entry.project_id = Some("proj_1".into());
    h.store.record_audit(&entry).unwrap();
    // Writing an audit entry publishes no event: it stays out of
    // /v1/events and the activity folded from events.
    assert!(h.store.events_after(0, 10).unwrap().is_empty());

    // Reading is a POST with a JSON body: an empty object gives
    // the newest page, and there is no GET route any more.
    let (status, body) = call(&h.app, "POST", "/v1/audit-log/search", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        call(&h.app, "GET", "/v1/audit-log", None).await.0,
        StatusCode::NOT_FOUND
    );
    // Unknown fields are refused.
    assert_eq!(
        call(
            &h.app,
            "POST",
            "/v1/audit-log/search",
            Some(json!({"surprise": 1}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(body["entries"][0]["action"], "secret.create");
    assert_eq!(body["entries"][0]["actor"]["subject"], "sub_ada");
    assert_eq!(body["entries"][0]["actor"]["proven"], true);
    assert_eq!(body["retention_days"], 365);
    assert!(body["pruned"].is_null());

    let (status, body) = call(
        &h.app,
        "PUT",
        "/v1/audit-log/settings",
        Some(json!({"retention_days": 90})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["retention_days"], 90);
    // The change itself is recorded, in order.
    let (status, body) = call(
        &h.app,
        "POST",
        "/v1/audit-log/search",
        Some(json!({"limit": 10})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entries"][0]["action"], "audit_log.change_retention");
    assert_eq!(body["entries"][0]["target_id"], "retention:365->90");
    assert_eq!(body["retention_days"], 90);
    // Out of range is a clear 400 and changes nothing.
    let (status, _) = call(
        &h.app,
        "PUT",
        "/v1/audit-log/settings",
        Some(json!({"retention_days": 5})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call(&h.app, "GET", "/v1/audit-log/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["retention_days"], 90);
    // Answers carry no-store.
    let req = Request::builder()
        .method("POST")
        .uri("/v1/audit-log/search")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

#[tokio::test]
async fn a_queued_task_cancels_but_steer_and_relaunch_are_conflicts() {
    let h = harness().await;
    let tid = project_with_task(&h, Some("/tmp/quark-ws")).await;
    h.engine.set_queued("fix-login", true);

    // Steering a queued task is a 409 naming what it waits on, and
    // records nothing.
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/tasks/{tid}/messages"),
        Some(json!({"text": "hurry"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("waiting in the queue"));
    assert_eq!(body["error"]["code"], "queued");
    assert!(h.engine.writes().is_empty());

    // Relaunch is refused before an account is leased for it.
    let (status, body) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:relaunch"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("waiting in the queue"));
    assert!(h.engine.writes().is_empty());

    // Interrupt and wake are refused the same way.
    for action in [":interrupt", ":wake"] {
        let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{tid}{action}"), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}");
    }
    assert!(h.engine.writes().is_empty());

    // Cancel takes it back.
    let (status, _) = call(&h.app, "POST", &format!("/v1/tasks/{tid}:cancel"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::Control {
            task_id: "fix-login".into(),
            action: TaskControl::Cancel
        }]
    );
}

#[tokio::test]
async fn agents_list_is_newest_first_paged_filtered_and_404s() {
    let h = harness().await;
    let (status, _) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, projects) = call(&h.app, "GET", "/v1/projects", None).await;
    let pid = projects[0]["id"].as_str().unwrap().to_owned();
    // One task row, so generations resolve against it.
    let store = h.store.clone();
    let pid2 = pid.clone();
    tokio::task::spawn_blocking(move || {
        store
            .record_task_start(
                &pid2,
                "fix-login",
                quarkd::store::attribution::StarterInput::Coordinator,
                &quarkd::store::attribution::AccountableInput::NotKnown,
                None,
            )
            .unwrap();
        store
            .apply_snapshot(
                &pid2,
                &FleetSnapshot {
                    tasks: vec![task(TaskState::Running)],
                },
            )
            .unwrap();
    })
    .await
    .unwrap();
    let store = h.store.clone();
    let pid3 = pid.clone();
    tokio::task::spawn_blocking(move || {
        let first = store
            .record_generation_start_by_person(
                &pid3,
                "fix-login",
                quark_systems::GenerationCause::Relaunch,
                None,
                true,
            )
            .unwrap();
        store
            .record_worker_generation(
                &pid3,
                "fix-login",
                "g1",
                quark_systems::GenerationCause::Relaunch,
                Some(&first),
                "2026-01-01T00:00:00Z",
                Some("claude"),
                None,
                false,
            )
            .unwrap();
        store
            .record_worker_generation(
                &pid3,
                "fix-login",
                "g2",
                quark_systems::GenerationCause::Spawn,
                None,
                "2026-01-01T00:00:01Z",
                Some("claude"),
                Some("opus-4"),
                false,
            )
            .unwrap();
    })
    .await
    .unwrap();
    let (status, body) = call(&h.app, "GET", &format!("/v1/projects/{pid}/agents"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gens = body.as_array().unwrap();
    assert_eq!(gens.len(), 2);
    assert_eq!(gens[0]["harness"], "claude");
    assert_eq!(gens[0]["model"], "opus-4");
    assert!(gens[1].get("model").is_none());
    assert_eq!(gens[0]["generation"], "g2");
    assert_eq!(gens[1]["generation"], "g1");
    assert_eq!(gens[0]["cause"], "spawn");
    assert_eq!(gens[1]["cause"], "relaunch");
    let (status, body) = call(
        &h.app,
        "GET",
        &format!(
            "/v1/projects/{pid}/agents?before={}",
            gens[0]["id"].as_str().unwrap()
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let page = body.as_array().unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["generation"], "g1");
    let (status, _) = call(&h.app, "GET", "/v1/projects/prj_nope/agents", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A task filter lists only that task's generations.
    let task_id = gens[0]["task_id"].as_str().unwrap();
    let (status, body) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/agents?task_id={task_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 2);
    // An unknown `before` is a 400, not a fresh first page.
    let (status, _) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/agents?before=gen_nope"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn events_stream_skips_unknown_types_and_catches_up_after_a_gap() {
    let h = file_harness().await;
    // Known, unknown, known, then an unknown at the end of the store.
    let insert = |ty: &str| -> i64 {
        let conn = rusqlite::Connection::open(h._home.path().join("quark.db")).unwrap();
        conn.execute(
            "INSERT INTO events (project_id, type, ts, payload) VALUES (NULL, ?1, '2026-01-01T00:00:00Z', '{}')",
            rusqlite::params![ty],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    let known1 = insert("notice.posted");
    insert("agent.generation_recorded");
    let known2 = insert("notice.posted");
    insert("agent.generation_recorded");

    // A client reconnecting from before the unknown rows gets every
    // known event once, and nothing else.
    let mut ws = connect(h.addr, "?cursor=0").await;
    assert_eq!(next_event(&mut ws).await.seq, known1);
    assert_eq!(next_event(&mut ws).await.seq, known2);
    assert_quiet(&mut ws).await;

    // A live event after the trailing unknown row is a gap for the
    // client (its position stops at known2): it must be caught up
    // from the store exactly once, not lost or repeated, and the
    // stream must then go quiet again.
    let (status, _) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Quark", "workspace_path": "/tmp/quark-ws"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let e = next_event(&mut ws).await;
    assert_eq!(e.event_type, EventType::ProjectUpdated);
    assert_eq!(e.seq, known2 + 2);
    assert_quiet(&mut ws).await;
}
