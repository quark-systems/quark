//! Secret changes record who made them in the private audit table —
//! never in the event log, and never with a token or a value.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use quarkd::accounts::Accounts;
use quarkd::api::{self, AppState};
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::person::{Person, Proof};
use quarkd::secrets::MemorySecrets;
use quarkd::store::Store;
use serde_json::{json, Value};

fn setup(dir: &Path) -> (Arc<Store>, axum::Router) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        HostEnv {
            path: Some(bin.into_os_string()),
            home: Some(dir.join("home")),
            vars: HashMap::new(),
            ..Default::default()
        },
    ));
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(quarkd::engine::StubEngine::new());
    let secrets = Arc::new(MemorySecrets::new());
    let accounts = Arc::new(
        Accounts::new(
            store.clone(),
            harnesses.clone(),
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )
        .with_secrets(secrets.clone()),
    );
    let app = api::router(AppState {
        store: store.clone(),
        engine,
        harnesses,
        accounts,
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: quarkd::provision::Layout::new(dir.join("quark-home")),
        chat: Arc::new(quarkd::chat::RecordingInput::new()),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    });
    (store, app)
}

fn cloud_person() -> Person {
    Person::from_claims(
        &serde_json::from_value(serde_json::json!({
            "iss": "https://cp.example/", "sub": "usr_ada", "aud": "dp", "iat": 0,
            "nbf": 0, "exp": 1, "jti": "j", "kind": "user", "org": "org_1",
            "role": "admin", "name": "Ada Lovelace",
        }))
        .unwrap(),
    )
    .unwrap()
}

fn oidc_person() -> Person {
    Person::from_oidc(
        "https://id.example".into(),
        "sub_oidc_1".into(),
        Some("Grace Hopper".into()),
        Some("grace@example.com".into()),
    )
    .unwrap()
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> axum::http::StatusCode {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(match body {
            Some(b) => axum::body::Body::from(b.to_string()),
            None => axum::body::Body::empty(),
        })
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    for marker in ["FAKE-VALUE-9f3", "FAKE-TOKEN-7d2", "sk-audit-test"] {
        assert!(!text.contains(marker), "{method} {uri}: {text}");
    }
    status
}

fn project_secret_body(value: &str) -> Value {
    json!({
        "name": "Hugging Face", "env": "HF_TOKEN", "hosts": [], "header": "",
        "prefix": "", "mode": "value", "value": value,
    })
}

#[tokio::test]
async fn cloud_person_is_recorded_for_project_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Audit".into(),
            ..Default::default()
        })
        .unwrap();
    let app = app.layer(axum::Extension(cloud_person()));
    let status = call(
        &app,
        "POST",
        &format!("/v1/projects/{}/secrets", project.id),
        Some(project_secret_body("FAKE-VALUE-9f3")),
    )
    .await;
    assert_eq!(status, 200);
    let rows = store.secret_audit_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "project_secret");
    assert_eq!(rows[0].action, "created");
    assert_eq!(rows[0].project_id.as_deref(), Some(project.id.as_str()));
    assert!(rows[0].person_known);
    assert_eq!(rows[0].issuer.as_deref(), Some("https://cp.example"));
    assert_eq!(rows[0].subject.as_deref(), Some("usr_ada"));
    assert_eq!(rows[0].name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(rows[0].proof.as_deref(), Some("quark_cloud"));
    // No value, no token in the record.
    assert!(!format!("{rows:?}").contains("FAKE-VALUE-9f3"));
}

#[tokio::test]
async fn oidc_person_is_recorded_for_credentials_and_classifier_key() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Audit".into(),
            ..Default::default()
        })
        .unwrap();
    let app = app.layer(axum::Extension(oidc_person()));
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/v1/projects/{}/github-token", project.id),
            Some(json!({"token": "FAKE-TOKEN-7d2"})),
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}/github-token", project.id),
            None,
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/v1/classifier-key",
            Some(json!({"service": "quark/classifier", "provider": "system1", "value": "sk-audit-test"})),
        )
        .await,
        200
    );
    let rows = store.secret_audit_rows().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .map(|r| (r.kind.as_str(), r.action.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("project_credential", "created"),
            ("project_credential", "deleted"),
            ("classifier_key", "created"),
        ]
    );
    for row in &rows {
        assert!(row.person_known);
        assert_eq!(row.proof.as_deref(), Some("oidc"));
        assert_eq!(row.subject.as_deref(), Some("sub_oidc_1"));
        assert_eq!(row.email.as_deref(), Some("grace@example.com"));
    }
    assert!(!format!("{rows:?}").contains("FAKE-TOKEN-7d2"));
    assert!(!format!("{rows:?}").contains("sk-audit-test"));
}

#[tokio::test]
async fn without_a_person_the_record_says_not_known_and_events_stay_clean() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Audit".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/secrets", project.id),
            Some(project_secret_body("FAKE-VALUE-9f3")),
        )
        .await,
        200
    );
    let rows = store.secret_audit_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].person_known);
    assert_eq!(rows[0].issuer, None);
    assert_eq!(rows[0].subject, None);
    assert_eq!(rows[0].name, None);
    assert_eq!(rows[0].email, None);
    // The event log gained nothing about the person or the value.
    for event in store.events_after(0, 100).unwrap() {
        let text = serde_json::to_string(&event.payload).unwrap();
        assert!(!text.contains("FAKE-VALUE-9f3"), "{text}");
        assert!(!text.contains("usr_ada"), "{text}");
    }
    // An OIDC person does not become a Project owner.
    assert!(store.project_owner(&project.id).unwrap().is_none());
}

#[tokio::test]
async fn audit_rows_survive_project_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Audit".into(),
            ..Default::default()
        })
        .unwrap();
    let app = app.layer(axum::Extension(cloud_person()));
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/secrets", project.id),
            Some(project_secret_body("FAKE-VALUE-9f3")),
        )
        .await,
        200
    );
    store.delete_project(&project.id).unwrap();
    assert_eq!(store.secret_audit_rows().unwrap().len(), 1);
    assert_eq!(Proof::QuarkCloud.as_str(), "quark_cloud");
}
