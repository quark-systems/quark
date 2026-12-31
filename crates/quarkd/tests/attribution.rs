//! Who started a Project or task, and who is accountable, through
//! the routes (quark-oh2, part 1).

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::TaskState;
use quarkd::api::{self, AppState};
use quarkd::chat::RecordingInput;
use quarkd::engine::{EngineTask, FleetSnapshot, StubEngine};
use quarkd::harness::HarnessRegistry;
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Setup {
    _home: tempfile::TempDir,
    app: Router,
    store: Arc<Store>,
    engine: Arc<StubEngine>,
    projector: Projector,
}

fn setup() -> Setup {
    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(StubEngine::new());
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(home.path()),
    ));
    Setup {
        app: api::router(AppState {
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
            chat: Arc::new(RecordingInput::new()),
            forge: Arc::new(quarkd::forge::StubForge::new()),
            events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
            triggers: None,
            compaction: Default::default(),
            beads: Default::default(),
            coordinator: None,
            side_chats: None,
            pushes: false,
        }),
        _home: home,
        store: store.clone(),
        engine: engine.clone(),
        projector: Projector::new(store.clone(), engine.clone())
            .with_session_roots(Default::default()),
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
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn workspace() -> String {
    let dir = std::env::temp_dir().join(format!("quark-attrib-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().into_owned()
}

async fn create_project(s: &Setup) -> Value {
    let (status, body) = call(
        &s.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "P", "workspace_path": workspace()})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body
}

fn assert_no_email(value: &Value) {
    let text = serde_json::to_string(value).unwrap();
    assert!(!text.contains("@"), "email in API response: {text}");
}

#[tokio::test]
async fn a_project_on_a_quark_without_sign_in_names_the_declared_person() {
    let s = setup();
    s.store.set_local_calls_are_declared("inst_1", true);
    let p = create_project(&s).await;
    assert_eq!(p["started_by"]["kind"], "person");
    assert_eq!(p["started_by"]["person"]["proof"], "declared");
    assert_eq!(p["accountable"]["source"], "declared");
    assert!(p["started_by"]["person"]["id"]
        .as_str()
        .unwrap()
        .starts_with("per_"));
    assert_eq!(p["started_by"]["person"]["name"], Value::Null);
    assert!(!serde_json::to_string(&p)
        .unwrap()
        .contains("urn:quark:instance"));
    assert_no_email(&p);
    // The stored person survives a lost instance id file.
    s.store.set_local_calls_are_declared("inst_2", true);
    let (_, got) = call(
        &s.app,
        "GET",
        &format!("/v1/projects/{}", p["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(
        got["started_by"]["person"]["id"],
        p["started_by"]["person"]["id"]
    );
}

#[tokio::test]
async fn a_local_call_on_a_signed_in_quark_is_unknown_and_the_owner_is_accountable() {
    let s = setup();
    s.store.set_local_calls_are_declared("inst_1", false);
    let p = create_project(&s).await;
    assert_eq!(p["started_by"]["kind"], "unknown");
    assert_eq!(p["accountable"]["source"], "not_known");
    assert_no_email(&p);
    // The owner fallback is the new Project's own owner, recorded
    // at creation from the caller; a later change of owner on an
    // existing Project does not rewrite its snapshot.
    let owner =
        quarkd::store::ProjectOwner::without_github("https://cp.example", "usr_owner", "Owner");
    s.store
        .set_project_owner(p["id"].as_str().unwrap(), &owner)
        .unwrap();
    let (_, got) = call(
        &s.app,
        "GET",
        &format!("/v1/projects/{}", p["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(got["accountable"]["source"], "not_known");
}

#[tokio::test]
async fn a_signed_in_person_starting_a_project_is_asked() {
    use quark_auth::{Issuer, Jwks, KeyPair, Person, Role};
    use quarkd::remote_core::{self, Auth, CoreInfo};
    use std::time::Duration;
    use time::OffsetDateTime;

    const CP: &str = "https://cp.test";
    const DP: &str = "dp_1";
    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    store.set_local_calls_are_declared("inst_1", false);
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(home.path()),
    ));
    let state = AppState {
        store: store.clone(),
        engine: Arc::new(StubEngine::new()),
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(home.path()),
        chat: Arc::new(RecordingInput::new()),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    };
    let app = api::core_router(state, Arc::new(Default::default()), &[]);
    let key = KeyPair::generate().unwrap();
    let auth = Arc::new(Auth::with_keys(CP, DP, Jwks::of(&[&key])));
    let info = CoreInfo {
        data_plane: DP.into(),
        org: "org_1".into(),
        control_plane: CP.into(),
        epoch: 7,
        version: "test".into(),
    };
    let app = remote_core::public_router(app, auth, info);
    let token = Issuer::new(CP, key)
        .user(
            &Person {
                sub: "usr_ada",
                org: "org_1",
                role: Role::Admin,
                name: Some("Ada Lovelace"),
                github: None::<(&str, &str)>,
            },
            DP,
            Duration::from_secs(600),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/v1/projects")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(
            json!({"name": "P", "workspace_path": workspace()}).to_string(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["started_by"]["kind"], "person");
    assert!(body["started_by"]["person"]["id"]
        .as_str()
        .unwrap()
        .starts_with("per_"));
    assert_eq!(body["started_by"]["person"]["proof"], "quark_cloud");
    assert_eq!(body["accountable"]["source"], "asked");
    assert_eq!(body["accountable"]["person"]["name"], "Ada Lovelace");
    assert_no_email(&body);
}

#[tokio::test]
async fn an_oidc_person_creating_a_project_is_asked() {
    let s = setup();
    s.store.set_local_calls_are_declared("inst_1", false);
    let person = quarkd::person::Person::from_oidc(
        "https://id.example".into(),
        "sub_oidc_1".into(),
        Some("Grace Hopper".into()),
        Some("grace@example.com".into()),
    )
    .unwrap();
    let app = s.app.layer(axum::Extension(person));
    let (status, body) = call(
        &app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Oidc", "workspace_path": workspace()})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["started_by"]["kind"], "person");
    assert_eq!(body["started_by"]["person"]["proof"], "oidc");
    assert_eq!(body["accountable"]["source"], "asked");
    assert_eq!(body["accountable"]["person"]["name"], "Grace Hopper");
    assert!(body["started_by"]["person"]["id"]
        .as_str()
        .unwrap()
        .starts_with("per_"));
    assert_no_email(&body);
    assert!(!serde_json::to_string(&body).unwrap().contains("sub_oidc_1"));
}

#[tokio::test]
async fn an_import_by_an_oidc_person_records_that_person() {
    // The import handler takes the Person from the request, not
    // only Quark Cloud Claims: export from one Quark, import into
    // another as an OIDC person, and the new Project names them.
    let src = setup();
    let src_p = create_project(&src).await;
    let src_id = src_p["id"].as_str().unwrap().to_string();
    let req = Request::builder()
        .method("GET")
        .uri(format!("/v1/projects/{src_id}/export"))
        .body(Body::empty())
        .unwrap();
    let res = src.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bundle = res.into_body().collect().await.unwrap().to_bytes().to_vec();

    let dst = setup();
    dst.store.set_local_calls_are_declared("inst_1", false);
    let person = quarkd::person::Person::from_oidc(
        "https://id.example".into(),
        "sub_importer".into(),
        Some("Importer".into()),
        None,
    )
    .unwrap();
    let app = dst.app.clone().layer(axum::Extension(person));
    let req = Request::builder()
        .method("POST")
        .uri("/v1/imports/project")
        .header("content-type", "application/gzip")
        .body(Body::from(bundle))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "import status");
    let body: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let imported_id = body["targets"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, got) = call(
        &dst.app,
        "GET",
        &format!("/v1/projects/{imported_id}"),
        None,
    )
    .await;
    assert_eq!(got["started_by"]["kind"], "person");
    assert_eq!(got["started_by"]["person"]["proof"], "oidc");
    assert_eq!(got["accountable"]["source"], "asked");
    assert_eq!(got["accountable"]["person"]["name"], "Importer");
}

#[tokio::test]
async fn coordinator_tasks_keep_their_own_accountable_person_across_an_owner_change() {
    let s = setup();
    s.store.set_local_calls_are_declared("inst_1", false);
    let p = create_project(&s).await;
    let pid = p["id"].as_str().unwrap().to_string();
    let first =
        quarkd::store::ProjectOwner::without_github("https://cp.example", "usr_first", "First");
    s.store.set_project_owner(&pid, &first).unwrap();

    let engine_task = |id: &str| EngineTask {
        id: id.into(),
        title: format!("Task {id}"),
        kind: None,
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
        session_ended: false,
        host: None,
        unhealthy: None,
        unanswered_since: None,
        steer_working_since: None,
        parked_at: None,
        process_only: quark_systems::ProcessOnly::unknown(),
        started_at: None,
        no_sign_of_life_since: None,
        warnings: Vec::new(),
    };
    // The coordinator starts a task: the Store records it as the
    // coordinator's, accountable to the current owner.
    s.store
        .record_task_start(
            &pid,
            "eng_1",
            quarkd::store::attribution::StarterInput::Coordinator,
            &quarkd::store::attribution::accountable_for(
                None,
                s.store.project_owner(&pid).unwrap().as_ref(),
                None,
            ),
            None,
        )
        .unwrap();
    s.engine.set_snapshot(FleetSnapshot {
        tasks: vec![engine_task("eng_1")],
    });
    s.projector.refresh_all().await.unwrap();
    let (_, tasks) = call(&s.app, "GET", &format!("/v1/projects/{pid}/tasks"), None).await;
    assert_eq!(tasks[0]["started_by"]["kind"], "coordinator");
    assert!(tasks[0]["accountable"]["person"]["id"]
        .as_str()
        .unwrap()
        .starts_with("per_"));
    assert_no_email(&tasks);

    // Owner changes; the next task gets the new owner, the first
    // keeps its own.
    let second =
        quarkd::store::ProjectOwner::without_github("https://cp.example", "usr_second", "Second");
    s.store.set_project_owner(&pid, &second).unwrap();
    s.store
        .record_task_start(
            &pid,
            "eng_2",
            quarkd::store::attribution::StarterInput::Coordinator,
            &quarkd::store::attribution::accountable_for(
                None,
                s.store.project_owner(&pid).unwrap().as_ref(),
                None,
            ),
            None,
        )
        .unwrap();
    s.engine.set_snapshot(FleetSnapshot {
        tasks: vec![engine_task("eng_1"), engine_task("eng_2")],
    });
    s.projector.refresh_all().await.unwrap();
    let (_, tasks) = call(&s.app, "GET", &format!("/v1/projects/{pid}/tasks"), None).await;
    let tasks = tasks.as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    let by_title: std::collections::HashMap<String, Value> = tasks
        .iter()
        .map(|t| (t["title"].as_str().unwrap().to_string(), t.clone()))
        .collect();
    assert_ne!(
        by_title["Task eng_1"]["accountable"]["person"]["id"],
        by_title["Task eng_2"]["accountable"]["person"]["id"]
    );
}

#[tokio::test]
async fn a_coordinator_task_for_an_oidc_created_project_names_its_owner() {
    let s = setup();
    s.store.set_local_calls_are_declared("inst_1", false);
    let person = quarkd::person::Person::from_oidc(
        "https://id.example".into(),
        "ada@example.com".into(),
        Some("Ada".into()),
        None,
    )
    .unwrap();
    let app = s.app.clone().layer(axum::Extension(person));
    let (_, p) = call(
        &app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "P", "workspace_path": workspace()})),
    )
    .await;
    let pid = p["id"].as_str().unwrap().to_string();
    let owner = s.store.project_owner(&pid).unwrap().unwrap();
    assert_eq!((owner.proof.as_str(), owner.runs_work), ("oidc", false));
    // The coordinator starts a task: the current owner is
    // accountable, with source owner.
    let engine_task = |id: &str| EngineTask {
        id: id.into(),
        title: format!("Task {id}"),
        kind: None,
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
        session_ended: false,
        host: None,
        unhealthy: None,
        unanswered_since: None,
        steer_working_since: None,
        parked_at: None,
        process_only: quark_systems::ProcessOnly::unknown(),
        started_at: None,
        no_sign_of_life_since: None,
        warnings: Vec::new(),
    };
    s.store
        .record_task_start(
            &pid,
            "eng_1",
            quarkd::store::attribution::StarterInput::Coordinator,
            &quarkd::store::attribution::accountable_for(
                None,
                s.store.project_owner(&pid).unwrap().as_ref(),
                None,
            ),
            None,
        )
        .unwrap();
    s.engine.set_snapshot(FleetSnapshot {
        tasks: vec![engine_task("eng_1")],
    });
    s.projector.refresh_all().await.unwrap();
    let (_, tasks) = call(&s.app, "GET", &format!("/v1/projects/{pid}/tasks"), None).await;
    assert_eq!(tasks[0]["started_by"]["kind"], "coordinator");
    assert_eq!(tasks[0]["accountable"]["source"], "owner");
    assert_eq!(tasks[0]["accountable"]["person"]["name"], "Ada");
    assert!(tasks[0]["accountable"]["person"]["id"]
        .as_str()
        .unwrap()
        .starts_with("per_"));
    // No subject and no issuer in the task's API answer.
    let text = serde_json::to_string(&tasks).unwrap();
    assert!(!text.contains("ada@example.com"), "{text}");
    assert!(!text.contains("https://id.example"), "{text}");
}

fn cloud_claims(sub: &str) -> quark_auth::Claims {
    serde_json::from_value(json!({
        "iss": "https://cp.example", "sub": sub, "aud": "dp", "iat": 0, "nbf": 0, "exp": 1,
        "jti": "j", "kind": "user", "org": "org_1", "role": "admin",
        "name": "Cloud Person", "github": format!("42:{sub}"),
    }))
    .unwrap()
}

async fn export_bundle(app: &Router, id: &str) -> Vec<u8> {
    let req = Request::builder()
        .method("GET")
        .uri(format!("/v1/projects/{id}/export"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.into_body().collect().await.unwrap().to_bytes().to_vec()
}

async fn import_bundle(app: &Router, bundle: Vec<u8>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/v1/imports/project")
        .header("content-type", "application/gzip")
        .body(Body::from(bundle))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn an_oidc_person_may_import_into_a_project_another_oidc_person_created() {
    // An accountable-only owner changes no permission: importing
    // into a Project the first person created is not refused, as
    // before accountable-only owners existed.
    let src = setup();
    let person_a = quarkd::person::Person::from_oidc(
        "https://id.example".into(),
        "ada@example.com".into(),
        Some("Ada".into()),
        None,
    )
    .unwrap();
    let app_a = src.app.clone().layer(axum::Extension(person_a));
    let (_, p) = call(
        &app_a,
        "POST",
        "/v1/projects",
        Some(json!({"name": "P", "workspace_path": workspace()})),
    )
    .await;
    let bundle = export_bundle(&app_a, p["id"].as_str().unwrap()).await;
    let dst = setup();
    let app_dst_a = dst.app.clone().layer(axum::Extension(
        quarkd::person::Person::from_oidc(
            "https://id.example".into(),
            "ada@example.com".into(),
            Some("Ada".into()),
            None,
        )
        .unwrap(),
    ));
    let (status, body) = import_bundle(&app_dst_a, bundle.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The Project now exists here, owned by Ada. Bo importing into
    // it is not refused.
    let person_b = quarkd::person::Person::from_oidc(
        "https://id.example".into(),
        "bo@example.com".into(),
        Some("Bo".into()),
        None,
    )
    .unwrap();
    let app_b = dst.app.clone().layer(axum::Extension(person_b));
    let (status, body) = import_bundle(&app_b, bundle).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_second_quark_cloud_person_may_not_import_into_the_firsts_project() {
    let src = setup();
    let app_a = src
        .app
        .clone()
        .layer(axum::Extension(cloud_claims("usr_a")));
    let (_, p) = call(
        &app_a,
        "POST",
        "/v1/projects",
        Some(json!({"name": "P", "workspace_path": workspace()})),
    )
    .await;
    let bundle = export_bundle(&app_a, p["id"].as_str().unwrap()).await;
    let dst = setup();
    let app_dst_a = dst
        .app
        .clone()
        .layer(axum::Extension(cloud_claims("usr_a")));
    let (status, body) = import_bundle(&app_dst_a, bundle.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The Project now exists here, owned by usr_a. usr_b importing
    // into it is refused.
    let app_b = dst
        .app
        .clone()
        .layer(axum::Extension(cloud_claims("usr_b")));
    let (status, body) = import_bundle(&app_b, bundle).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "project_exists");
}

#[tokio::test]
async fn an_exported_project_contains_no_attribution() {
    let s = setup();
    s.store.set_local_calls_are_declared("inst_1", true);
    let p = create_project(&s).await;
    let pid = p["id"].as_str().unwrap().to_string();
    let project = s.store.get_project(&pid).unwrap();
    let bundle = quarkd::project_export::bundle_project(&project);
    let text = serde_json::to_string(&bundle).unwrap();
    assert!(!text.contains("started_by"), "{text}");
    assert!(!text.contains("accountable"), "{text}");
    assert!(!text.contains("declared"), "{text}");
    assert!(!text.contains("urn:quark:instance"), "{text}");
}
