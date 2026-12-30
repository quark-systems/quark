//! The Project dashboard's Overview tab reads the native event log: live
//! status, and a digest after a given `seq`.

use std::sync::Arc;

use quark_core::event::kinds;
use quark_core::{EventLog, NewEvent, ProjectId, TaskEvent, TaskId};
use quark_eventlog::SqliteEventLog;
use quark_systems::{CreateProject, TaskKind, TaskState};
use quarkd::engine::{EngineTask, FleetSnapshot};
use quarkd::store::Store;
use serde_json::Value;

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

#[tokio::test]
async fn overview_reports_live_status_and_what_changed_since() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();

    let store = Arc::new(Store::open_in_memory().unwrap());
    let project = store
        .create_project(CreateProject {
            name: "Quark".into(),
            workspace_path: Some(workspace.path().to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        quarkd::harness::HostEnv::default(),
    ));
    let log = SqliteEventLog::open(home.path().join(quark_eventlog::FILE_NAME)).unwrap();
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
        layout: quarkd::provision::Layout::new(home.path()),
        chat: Arc::new(quarkd::chat::RecordingInput::new()),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: log.clone(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    });
    // t1 is a task the daemon knows, so the Overview names and links it.
    store
        .apply_snapshot(
            &project.id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "t1".into(),
                    title: "Event stream".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::Running,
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
            },
        )
        .unwrap();
    let add = |task: &str, ev: TaskEvent| {
        let e = NewEvent::typed(
            quarkd::host(),
            ProjectId::new(project.id.clone()),
            Some(TaskId::from(task)),
            kinds::TASK,
            &ev,
        )
        .unwrap();
        let log = log.clone();
        async move { log.append(e).await.unwrap() }
    };
    add(
        "t1",
        TaskEvent::Started {
            generation: "g1".into(),
        },
    )
    .await;

    let uri = format!("/v1/projects/{}/overview", project.id);
    let (status, first) = get(&app, &uri).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["head"], 1);
    assert_eq!(first["live"]["counts"]["working"], 1);
    assert_eq!(first["live"]["tasks"][0]["engine_task"], "t1");
    assert_eq!(first["live"]["tasks"][0]["title"], "Event stream");
    assert!(first["live"]["tasks"][0]["task_id"].is_string());
    assert!(first["digest"].is_null());

    add(
        "t1",
        TaskEvent::DecisionNeeded {
            key: "api".into(),
            question: "REST or gRPC?".into(),
        },
    )
    .await;
    add(
        "t2",
        TaskEvent::InReview {
            pull_request: Some("https://github.com/o/r/pull/3".into()),
        },
    )
    .await;

    let (_, now) = get(&app, &format!("{uri}?since=1")).await;
    assert_eq!(now["head"], 3);
    let counts = &now["live"]["counts"];
    assert_eq!(
        (counts["needs_decision"].as_u64(), counts["done"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(now["live"]["tasks"][0]["open_decisions"][0], "api");
    let digest = &now["digest"];
    assert_eq!(digest["events"], 2);
    assert_eq!(digest["decisions_opened"], 1);
    assert_eq!(digest["pull_requests"], 1);
    assert_eq!(digest["highlights"][0]["kind"], "done");
    assert_eq!(
        digest["highlights"][0]["url"],
        "https://github.com/o/r/pull/3"
    );

    let (status, _) = get(&app, "/v1/projects/nope/overview").await;
    assert_eq!(status, 404);
}
