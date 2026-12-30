//! The activity timeline folds the store's events into moments.

use std::sync::Arc;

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
async fn activity_lists_a_project_run_newest_first() {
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
    store
        .coordinator_says(&project.id, "Started a worker on the event stream.")
        .unwrap();

    let uri = format!("/v1/projects/{}/activity", project.id);
    let (status, page) = get(&app, &uri).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{page}");
    let entries = page["entries"].as_array().unwrap();
    let kinds: Vec<&str> = entries
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["reply", "task_started"], "{page}");
    assert_eq!(entries[1]["text"], "Started Event stream");
    assert_eq!(entries[1]["refs"][0]["kind"], "task");
    assert_eq!(entries[0]["actor"]["kind"], "coordinator");
    let head = page["head"].as_i64().unwrap();
    assert!(head >= entries[0]["seq"].as_i64().unwrap());

    // Catching up from the head returns nothing new.
    let (_, newer) = get(&app, &format!("{uri}?after={head}")).await;
    assert_eq!(newer["entries"].as_array().unwrap().len(), 0);
    // Paging back from the newest entry returns the older one.
    let (_, older) = get(&app, &format!("{uri}?before={}&limit=1", entries[0]["seq"])).await;
    assert_eq!(older["entries"][0]["kind"], "task_started");
    assert_eq!(older["more"], false);

    let (status, all) = get(&app, "/v1/activity?limit=1").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(all["entries"][0]["kind"], "reply");
    assert_eq!(all["more"], true);

    let (status, _) = get(&app, "/v1/projects/nope/activity").await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
}
