//! The Project dashboard's Metrics tab, read from the event log.

use std::sync::Arc;

use quark_core::event::kinds;
use quark_core::{EventLog, HostId, NewEvent, ProjectId, TaskId};
use quark_eventlog::SqliteEventLog;
use quark_systems::CreateProject;
use quarkd::engine::EngineTask;
use quarkd::store::Store;
use serde_json::{json, Value};
use time::OffsetDateTime;

async fn get(app: &axum::Router, uri: &str) -> (axum::http::StatusCode, Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri(uri)
        .body(axum::body::Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn append(
    log: &SqliteEventLog,
    ago_s: i64,
    project: &str,
    task: &str,
    kind: &str,
    payload: Value,
) {
    let mut e = NewEvent::new(
        HostId::from("local"),
        ProjectId::from(project),
        Some(TaskId::from(task)),
        kind,
        payload,
    );
    e.ts = OffsetDateTime::now_utc() - time::Duration::seconds(ago_s);
    log.append(e).await.unwrap();
}

async fn spawn(log: &SqliteEventLog, ago_s: i64, project: &str, task: &str) {
    let payload = json!({"type": "launched", "generation": "g1", "session": "s",
        "backend": "tmux", "cause": "spawn", "dir": "/tmp", "harness": "claude",
        "model": null, "effort": null});
    append(log, ago_s, project, task, "supervisor.launched", payload).await;
}

async fn task(log: &SqliteEventLog, project: &str, task: &str, payload: Value) {
    append(log, 0, project, task, kinds::TASK, payload).await;
}

#[tokio::test]
async fn metrics_count_the_projects_own_events() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        quarkd::harness::HostEnv::default(),
    ));
    let events = SqliteEventLog::open(dir.path().join("events.db")).unwrap();
    let app = quarkd::api::router(quarkd::api::AppState {
        store: store.clone(),
        engine: Arc::new(quarkd::engine::StubEngine::new()),
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: quarkd::provision::Layout::new(dir.path()),
        chat: Arc::new(quarkd::chat::RecordingInput::new()),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: events.clone(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    });
    let project = store
        .create_project(CreateProject {
            name: "Quark".into(),
            ..Default::default()
        })
        .unwrap();
    let p = project.id.as_str();

    spawn(&events, 3600, p, "a").await;
    task(
        &events,
        p,
        "a",
        json!({"type": "started", "generation": "g1"}),
    )
    .await;
    task(&events, p, "a", json!({"type": "completed"})).await;
    spawn(&events, 600, p, "b").await;
    let ask = json!({"type": "decision_needed", "key": "k", "question": "q"});
    task(&events, p, "b", ask).await;
    task(
        &events,
        p,
        "b",
        json!({"type": "decision_answered", "key": "k"}),
    )
    .await;
    task(&events, p, "b", json!({"type": "failed", "reason": "x"})).await;
    // Another Project's work is not counted.
    task(&events, "other", "a", json!({"type": "completed"})).await;

    let (code, m) = get(&app, &format!("/v1/projects/{p}/metrics")).await;
    assert_eq!(code, 200, "{m}");
    assert_eq!(m["days"], 7);
    assert_eq!(m["throughput"]["done"], 1);
    assert_eq!(m["throughput"]["failed"], 1);
    assert_eq!(m["throughput"]["per_day"].as_array().unwrap().len(), 7);
    assert_eq!(m["gates"]["pass_rate"], 0.5);
    assert_eq!(m["gates"]["first_time_green"], 1);
    assert_eq!(m["interventions"]["decisions"], 1);
    assert_eq!(m["lead_time"]["tasks"], 1);
    let lead = m["lead_time"]["median_s"].as_u64().unwrap();
    assert!((3600..3700).contains(&lead), "{lead}");
    assert!(m["log_started_at"].is_string());
    assert_eq!(m["accounts"], json!([]));
    assert_eq!(m["unavailable"].as_array().unwrap().len(), 2);

    // What each worker cost, under the ids the app knows its tasks by.
    let snapshot = quarkd::engine::FleetSnapshot {
        tasks: vec![EngineTask {
            id: "a".into(),
            title: "Event stream".into(),
            kind: None,
            state: quark_systems::TaskState::Done,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            terminal: None,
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
        }],
    };
    store.apply_snapshot(p, &snapshot).unwrap();
    let turn = |id: &str| {
        json!({"agent": "worker", "harness": "claude", "id": id, "models": [{"model": "claude-sonnet-5-5",
            "input": 1_000_000, "output": 100_000, "cache_read": 0, "cache_write": 0, "calls": 3}]})
    };
    append(&events, 60, p, "a", quarkd::usage::KIND, turn("t1")).await;
    append(&events, 30, p, "a", quarkd::usage::KIND, turn("t2")).await;
    append(&events, 30, p, "gone", quarkd::usage::KIND, turn("t3")).await;
    let id = &store.list_tasks(p).unwrap()[0].id;
    let (_, m) = get(&app, &format!("/v1/projects/{p}/metrics")).await;
    let by_task = m["spend"]["by_task"].as_array().unwrap();
    assert_eq!(by_task.len(), 1, "{by_task:?}");
    assert_eq!(by_task[0]["task_id"], *id);
    assert_eq!(by_task[0]["title"], "Event stream");
    assert_eq!(by_task[0]["spend"]["turns"], 2);
    let (code, c) = get(&app, &format!("/v1/tasks/{id}/cost")).await;
    assert_eq!(code, 200, "{c}");
    assert_eq!(c["steps"].as_array().unwrap().len(), 2);
    assert_eq!(c["steps"][0]["trigger"], "brief");
    assert_eq!(c["steps"][0]["models"][0]["output"]["usd"], 1.0);
    let (code, _) = get(&app, "/v1/tasks/nope/cost").await;
    assert_eq!(code, 404);
    // This engine keeps no queue.
    let (code, e) = get(&app, "/v1/dispatch/queue").await;
    assert_eq!(
        (code.as_u16(), &e["error"]["code"]),
        (501, &json!("unsupported"))
    );

    let (_, m) = get(&app, &format!("/v1/projects/{p}/metrics?days=30")).await;
    assert_eq!(m["throughput"]["per_day"].as_array().unwrap().len(), 30);

    let (code, _) = get(&app, "/v1/projects/nope/metrics").await;
    assert_eq!(code, 404);
}
