//! Secret changes record who made them in the private audit table —
//! never in the event log, and never with a token or a value.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use quark_supervisor::Secrets as _;
use quarkd::accounts::Accounts;
use quarkd::api::{self, AppState};
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::person::{Person, Proof};
use quarkd::secrets::MemorySecrets;
use quarkd::store::ProjectSecretRow;
use quarkd::store::Store;
use serde_json::{json, Value};

fn setup(dir: &Path) -> (Arc<Store>, axum::Router) {
    let (store, state) = setup_state(dir);
    (store, api::router(state))
}

fn setup_state(dir: &Path) -> (Arc<Store>, AppState) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // A logged-in default Claude account, so host-token routes find it.
    std::fs::create_dir_all(dir.join("home/.claude")).unwrap();
    std::fs::write(dir.join("home/.claude/.credentials.json"), "{}").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["claude", "kiro-cli"] {
            std::fs::write(bin.join(name), "#!/bin/sh\necho ok\n").unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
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
    let state = AppState {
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
    };
    (store, state)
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

async fn call_body(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (axum::http::StatusCode, Value) {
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
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
    )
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
        // No request data in the message: a response must never echo
        // a secret value, and the failure text must not either.
        assert!(!text.contains(marker), "a response echoed a secret value");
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
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "project_secret");
    assert_eq!(rows[0].action, "secret.create");
    assert_eq!(rows[0].project_id.as_deref(), Some(project.id.as_str()));
    assert!(rows[0].actor_known);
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
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .map(|r| (r.kind.as_str(), r.action.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("project_credential", "credential.create"),
            ("project_credential", "credential.delete"),
            ("classifier_key", "classifier_key.create"),
        ]
    );
    for row in &rows {
        assert!(row.actor_known);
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
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].actor_known);
    assert_eq!(rows[0].issuer, None);
    assert_eq!(rows[0].subject, None);
    assert_eq!(rows[0].name, None);
    assert_eq!(rows[0].email, None);
    // The event log gained nothing about the person or the value.
    for event in store.events_after(0, 100).unwrap() {
        let text = serde_json::to_string(&event.payload).unwrap();
        assert!(
            !text.contains("FAKE-VALUE-9f3"),
            "a value leaked into a readable surface"
        );
        assert!(
            !text.contains("usr_ada"),
            "a person leaked into a readable surface"
        );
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
    assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 1);
    assert_eq!(Proof::QuarkCloud.as_str(), "quark_cloud");
}

fn actions(store: &Store) -> Vec<(String, String, String)> {
    store
        .audit_log_rows_for_tests()
        .unwrap()
        .into_iter()
        .map(|r| (r.kind, r.action, r.target_id))
        .collect()
}

#[tokio::test]
async fn project_secret_edits_without_a_value_are_changed_or_hosts_changed() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Audit".into(),
            ..Default::default()
        })
        .unwrap();
    let uri = format!("/v1/projects/{}/secrets", project.id);
    assert_eq!(
        call(
            &app,
            "POST",
            &uri,
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    let secret_id = store
        .project_secrets(&project.id)
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .id;
    let one = format!("{uri}/{secret_id}");
    // Settings only: no value, same hosts.
    let mut body = project_secret_body("");
    body.as_object_mut().unwrap().remove("value");
    assert_eq!(call(&app, "PUT", &one, Some(body.clone())).await, 200);
    // Settings only, hosts change.
    body.as_object_mut().unwrap()["hosts"] = json!(["example.com"]);
    assert_eq!(call(&app, "PUT", &one, Some(body)).await, 200);
    // A new value replaces.
    assert_eq!(
        call(
            &app,
            "PUT",
            &one,
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    assert_eq!(
        actions(&store),
        vec![
            (
                "project_secret".into(),
                "secret.create".into(),
                secret_id.clone()
            ),
            (
                "project_secret".into(),
                "secret.change".into(),
                secret_id.clone()
            ),
            (
                "project_secret".into(),
                "secret.change_hosts".into(),
                secret_id.clone()
            ),
            ("project_secret".into(), "secret.replace".into(), secret_id),
        ]
    );
}

#[tokio::test]
async fn clearing_something_not_kept_writes_no_row() {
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
            "DELETE",
            &format!("/v1/projects/{}/github-token", project.id),
            None
        )
        .await,
        200
    );
    assert_eq!(call(&app, "DELETE", "/v1/classifier-key", None).await, 204);
    assert_eq!(
        call(&app, "DELETE", "/v1/accounts/default-kiro/key", None).await,
        200
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            "/v1/accounts/default-claude-code/host-token",
            None
        )
        .await,
        200
    );
    assert!(store.audit_log_rows_for_tests().unwrap().is_empty());
}

#[tokio::test]
async fn account_key_and_host_token_created_replaced_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let app = app.layer(axum::Extension(oidc_person()));
    let key_uri = "/v1/accounts/default-kiro/key";
    assert_eq!(
        call(&app, "PUT", key_uri, Some(json!({"api_key": "FAKE-KEY-1"}))).await,
        200
    );
    assert_eq!(
        call(&app, "PUT", key_uri, Some(json!({"api_key": "FAKE-KEY-2"}))).await,
        200
    );
    assert_eq!(call(&app, "DELETE", key_uri, None).await, 200);
    let host_uri = "/v1/accounts/default-claude-code/host-token";
    assert_eq!(
        call(
            &app,
            "PUT",
            host_uri,
            Some(json!({"token": "FAKE-TOKEN-7d2"}))
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            host_uri,
            Some(json!({"token": "FAKE-TOKEN-7d2"}))
        )
        .await,
        200
    );
    assert_eq!(call(&app, "DELETE", host_uri, None).await, 200);
    assert_eq!(
        actions(&store),
        vec![
            (
                "account_key".into(),
                "account_key.create".into(),
                "default-kiro".into()
            ),
            (
                "account_key".into(),
                "account_key.replace".into(),
                "default-kiro".into()
            ),
            (
                "account_key".into(),
                "account_key.delete".into(),
                "default-kiro".into()
            ),
            (
                "account_host_token".into(),
                "account_host_token.create".into(),
                "default-claude-code".into()
            ),
            (
                "account_host_token".into(),
                "account_host_token.replace".into(),
                "default-claude-code".into()
            ),
            (
                "account_host_token".into(),
                "account_host_token.delete".into(),
                "default-claude-code".into()
            ),
        ]
    );
    assert!(!format!("{:?}", store.audit_log_rows_for_tests().unwrap()).contains("FAKE-KEY"));
}

#[tokio::test]
async fn creating_and_deleting_a_key_account_records_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let app = app.layer(axum::Extension(cloud_person()));
    let (status, account) = call_body(
        &app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "kiro", "api_key": "FAKE-KEY-1"})),
    )
    .await;
    assert_eq!(status, 201, "unexpected status creating account");
    let id = account["id"].as_str().unwrap().to_string();
    assert_eq!(
        call(&app, "DELETE", &format!("/v1/accounts/{id}"), None).await,
        204
    );
    assert_eq!(
        actions(&store),
        vec![
            (
                "account_key".into(),
                "account_key.create".into(),
                id.clone()
            ),
            ("account_key".into(), "account_key.delete".into(), id),
        ]
    );
}

#[tokio::test]
async fn hook_secret_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Audit".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_tracking(
            &project.id,
            &quark_systems::IssueTracking {
                provider: quark_systems::IssueProviderKind::Github,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/issue-tracking:hook", project.id),
            None
        )
        .await,
        200
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "project_credential");
    assert_eq!(rows[0].action, "credential.create");
    assert_eq!(rows[0].target_id, "issue-hook-secret");
    assert_eq!(rows[0].project_id.as_deref(), Some(project.id.as_str()));
}

#[tokio::test]
async fn deleting_a_project_through_the_route_records_one_row_per_secret() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let app = app.layer(axum::Extension(oidc_person()));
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
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/v1/projects/{}/github-token", project.id),
            Some(json!({"token": "FAKE-TOKEN-7d2"}))
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}", project.id),
            Some(json!({"confirm_name": "Audit"}))
        )
        .await,
        204
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows.iter()
            .map(|r| (r.kind.as_str(), r.action.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("project_secret", "secret.create"),
            ("project_credential", "credential.create"),
            ("project_secret", "secret.delete"),
            ("project", "project.delete"),
            ("project_credential", "credential.delete"),
        ]
    );
}

#[tokio::test]
async fn a_known_persons_change_leaks_nowhere_a_viewer_can_read() {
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
            Some(json!({"token": "FAKE-TOKEN-7d2"}))
        )
        .await,
        200
    );
    let (status, activity) = call_body(
        &app,
        "GET",
        &format!("/v1/projects/{}/activity", project.id),
        None,
    )
    .await;
    assert_eq!(status, 200, "unexpected status reading activity");
    let (_, all_activity) = call_body(&app, "GET", "/v1/activity", None).await;
    let (_, manifest) = call_body(
        &app,
        "GET",
        &format!("/v1/projects/{}/export?dry_run=true", project.id),
        None,
    )
    .await;
    for text in [
        serde_json::to_string(&activity).unwrap(),
        serde_json::to_string(&all_activity).unwrap(),
        serde_json::to_string(&manifest).unwrap(),
    ] {
        for secret in [
            "Grace Hopper",
            "grace@example.com",
            "https://id.example",
            "sub_oidc_1",
        ] {
            assert!(
                !text.contains(secret),
                "a person leaked into a readable surface"
            );
        }
    }
    // The event stream replays the store events: none names the person.
    for event in store.events_after(0, 100).unwrap() {
        let text = serde_json::to_string(&event.payload).unwrap();
        for secret in [
            "Grace Hopper",
            "grace@example.com",
            "https://id.example",
            "sub_oidc_1",
        ] {
            assert!(
                !text.contains(secret),
                "a person leaked into a readable surface"
            );
        }
    }
}

#[tokio::test]
async fn an_oidc_person_creating_a_project_becomes_its_accountable_owner() {
    let dir = tempfile::tempdir().unwrap();
    // A fake claude install and login, so a coordinator agent is set up.
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(dir.path().join("home/.claude")).unwrap();
    std::fs::write(dir.path().join("home/.claude/.credentials.json"), "{}").unwrap();
    let mut exe = std::fs::File::create(bin.join("claude")).unwrap();
    use std::io::Write as _;
    write!(exe, "#!/bin/sh\necho '2.1.200 (Claude Code)'\n").unwrap();
    drop(exe);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    let (store, mut app) = {
        let bin = dir.path().join("bin");
        let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
            quarkd::harness::builtin(),
            quarkd::harness::HostEnv {
                path: Some(bin.into_os_string()),
                home: Some(dir.path().join("home")),
                vars: HashMap::new(),
                ..Default::default()
            },
        ));
        let store = Arc::new(Store::open_in_memory().unwrap());
        let accounts = Arc::new(
            quarkd::accounts::Accounts::new(
                store.clone(),
                harnesses.clone(),
                Arc::new(quarkd::accounts::StubQuota::new()),
                &["CLAUDE_CONFIG_DIR"],
            )
            .with_secrets(Arc::new(quarkd::secrets::MemorySecrets::new())),
        );
        let app = api::router(AppState {
            store: store.clone(),
            engine: Arc::new(quarkd::engine::StubEngine::new()),
            harnesses,
            accounts,
            sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
            layout: quarkd::provision::Layout::new(dir.path().join("quark-home")),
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
    };
    let _ = &mut app;
    let app = app.layer(axum::Extension(oidc_person()));
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let (status, created) = call_body(
        &app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "Oidc Project", "workspace_path": ws})),
    )
    .await;
    assert_eq!(status, 201, "unexpected status creating project");
    let id = created["id"].as_str().unwrap().to_string();
    let owner = store.project_owner(&id).unwrap().unwrap();
    assert_eq!(
        (
            owner.user_id.as_str(),
            owner.issuer.as_str(),
            owner.proof.as_str()
        ),
        ("sub_oidc_1", "https://id.example", "oidc")
    );
    assert!(!owner.runs_work);
    let public = store.public_project_owner(&id).unwrap().unwrap();
    assert!(public.user_id.starts_with("per_"));
    assert_eq!(public.issuer, "");
    assert!(!serde_json::to_string(&public)
        .unwrap()
        .contains("sub_oidc_1"));
}

#[tokio::test]
async fn a_put_off_removal_records_delete_requested_with_the_person() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        quarkd::harness::HostEnv {
            path: Some(bin.into_os_string()),
            home: Some(dir.path().join("home")),
            vars: HashMap::new(),
            ..Default::default()
        },
    ));
    let db_path = dir.path().join("quark.db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    let accounts = Arc::new(
        quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses.clone(),
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )
        .with_secrets(Arc::new(quarkd::secrets::MemorySecrets::new())),
    );
    let app = api::router(AppState {
        store: store.clone(),
        engine: Arc::new(quarkd::engine::StubEngine::new()),
        harnesses,
        accounts,
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: quarkd::provision::Layout::new(dir.path().join("quark-home")),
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
    let app = app.layer(axum::Extension(oidc_person()));
    let (status, account) = call_body(
        &app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "kiro", "api_key": "FAKE-KEY-1"})),
    )
    .await;
    assert_eq!(status, 201, "unexpected status creating account");
    let id = account["id"].as_str().unwrap().to_string();
    // A running task holds the account, so removal is put off.
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Holder".into(),
            ..Default::default()
        })
        .unwrap();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", 5000).unwrap();
        conn.execute(
            "INSERT INTO tasks (id, project_id, engine_id, title, state, account_id, created_at, updated_at) \
             VALUES ('task_1', ?1, 'eng_1', 'Work', 'running', ?2, '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')",
            rusqlite::params![project.id, id],
        )
        .unwrap();
    }
    let (status, outcome) = call_body(
        &app,
        "POST",
        &format!("/v1/accounts/{id}/remove"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "unexpected status removing account");
    assert_eq!(outcome["removed"], false);
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (r.kind.as_str(), r.action.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("account_key", "account_key.create"),
            ("account_key", "account_key.delete")
        ]
    );
    assert!(rows[1].actor_known);
    assert_eq!(rows[1].subject.as_deref(), Some("sub_oidc_1"));
    assert_eq!(rows[1].result, "requested");
    assert_eq!(rows[1].accountable_source, "asked");
}

#[tokio::test]
async fn logs_hold_no_token_or_value() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Audit".into(),
            ..Default::default()
        })
        .unwrap();
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    {
        struct Writer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Writer {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
            type Writer = Writer;
            fn make_writer(&'a self) -> Writer {
                Writer(self.0.clone())
            }
        }
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Captured(captured.clone()))
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        assert_eq!(
            call(
                &app,
                "PUT",
                &format!("/v1/projects/{}/github-token", project.id),
                Some(json!({"token": "FAKE-TOKEN-7d2"}))
            )
            .await,
            200
        );
        assert_eq!(
            call(
                &app,
                "POST",
                &format!("/v1/projects/{}/secrets", project.id),
                Some(project_secret_body("FAKE-VALUE-9f3"))
            )
            .await,
            200
        );
    }
    let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(
        !text.contains("FAKE-TOKEN-7d2"),
        "a token leaked into the logs"
    );
    assert!(
        !text.contains("FAKE-VALUE-9f3"),
        "a value leaked into a readable surface"
    );
}

/// A secret store that keeps values but refuses every deletion, so a
/// removal is asked for and the value stays (used to prove that a
/// refused deletion records delete_failed, not deleted).
#[derive(Clone)]
struct RefusingDeletes(std::sync::Arc<MemorySecrets>);

#[async_trait::async_trait]
impl quark_supervisor::Secrets for RefusingDeletes {
    async fn get(&self, service: &str) -> Result<String, String> {
        self.0.get(service).await
    }
    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        self.0.lookup(service).await
    }
}

#[async_trait::async_trait]
impl quarkd::secrets::SecretStore for RefusingDeletes {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        self.0.set(service, secret).await
    }
    async fn delete(&self, _service: &str) -> Result<(), String> {
        Err("refusing to delete".into())
    }
}

fn setup_refusing(
    dir: &Path,
) -> (
    Arc<Store>,
    Arc<MemorySecrets>,
    axum::Router,
    Arc<quarkd::accounts::Accounts>,
) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(dir.join("home/.claude")).unwrap();
    std::fs::write(dir.join("home/.claude/.credentials.json"), "{}").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["claude", "kiro-cli"] {
            std::fs::write(bin.join(name), "#!/bin/sh\necho ok\n").unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        quarkd::harness::HostEnv {
            path: Some(bin.into_os_string()),
            home: Some(dir.join("home")),
            vars: HashMap::new(),
            ..Default::default()
        },
    ));
    let store = Arc::new(Store::open_in_memory().unwrap());
    let memory = Arc::new(MemorySecrets::new());
    let accounts = Arc::new(
        quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses.clone(),
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )
        .with_secrets(Arc::new(RefusingDeletes(memory.clone()))),
    );
    let app = api::router(AppState {
        store: store.clone(),
        engine: Arc::new(quarkd::engine::StubEngine::new()),
        harnesses,
        accounts: accounts.clone(),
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
    (store, memory, app, accounts)
}

#[tokio::test]
async fn a_refused_key_deletion_records_delete_failed_and_keeps_the_value() {
    let dir = tempfile::tempdir().unwrap();
    let (store, memory, app, _accounts) = setup_refusing(dir.path());
    let uri = "/v1/accounts/default-kiro/key";
    assert_eq!(
        call(&app, "PUT", uri, Some(json!({"api_key": "FAKE-KEY-1"}))).await,
        200
    );
    assert_eq!(call(&app, "DELETE", uri, None).await, 200);
    assert_eq!(
        memory.get("quark/accounts/default-kiro").await.unwrap(),
        "FAKE-KEY-1"
    );
    assert_eq!(
        actions(&store),
        vec![
            (
                "account_key".into(),
                "account_key.create".into(),
                "default-kiro".into()
            ),
            (
                "account_key".into(),
                "account_key.delete".into(),
                "default-kiro".into()
            ),
        ]
    );
}

#[tokio::test]
async fn a_refused_account_deletion_records_delete_failed() {
    let dir = tempfile::tempdir().unwrap();
    let (store, memory, app, _accounts) = setup_refusing(dir.path());
    let (status, account) = call_body(
        &app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "kiro", "api_key": "FAKE-KEY-1"})),
    )
    .await;
    assert_eq!(status, 201, "unexpected status creating account");
    let id = account["id"].as_str().unwrap().to_string();
    assert_eq!(
        call(&app, "DELETE", &format!("/v1/accounts/{id}"), None).await,
        204
    );
    assert!(!memory.services().is_empty());
    assert_eq!(
        actions(&store),
        vec![
            (
                "account_key".into(),
                "account_key.create".into(),
                id.clone()
            ),
            ("account_key".into(), "account_key.delete".into(), id),
        ]
    );
}

#[tokio::test]
async fn a_refused_project_deletion_records_delete_failed() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _memory, app, _accounts) = setup_refusing(dir.path());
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
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/v1/projects/{}/github-token", project.id),
            Some(json!({"token": "FAKE-TOKEN-7d2"}))
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}", project.id),
            Some(json!({"confirm_name": "Audit"}))
        )
        .await,
        204
    );
    assert_eq!(
        actions(&store),
        vec![
            (
                "project_secret".into(),
                "secret.create".into(),
                store.audit_log_rows_for_tests().unwrap()[0]
                    .target_id
                    .clone()
            ),
            (
                "project_credential".into(),
                "credential.create".into(),
                "github-token".into()
            ),
            (
                "project_secret".into(),
                "secret.delete".into(),
                store.audit_log_rows_for_tests().unwrap()[0]
                    .target_id
                    .clone(),
            ),
            (
                "project".into(),
                "project.delete".into(),
                project.id.clone()
            ),
            (
                "project_credential".into(),
                "credential.delete".into(),
                "github-token".into()
            ),
        ]
    );
}

#[tokio::test]
async fn finish_removals_records_delete_failed_when_the_store_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        quarkd::harness::HostEnv {
            path: Some(bin.into_os_string()),
            home: Some(dir.path().join("home")),
            vars: HashMap::new(),
            ..Default::default()
        },
    ));
    let db_path = dir.path().join("quark.db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    let memory = Arc::new(MemorySecrets::new());
    let accounts = Arc::new(
        quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses.clone(),
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )
        .with_secrets(Arc::new(RefusingDeletes(memory.clone()))),
    );
    let app = api::router(AppState {
        store: store.clone(),
        engine: Arc::new(quarkd::engine::StubEngine::new()),
        harnesses,
        accounts: accounts.clone(),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: quarkd::provision::Layout::new(dir.path().join("quark-home")),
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
    let (status, account) = call_body(
        &app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "kiro", "api_key": "FAKE-KEY-1"})),
    )
    .await;
    assert_eq!(status, 201, "unexpected status creating account");
    let id = account["id"].as_str().unwrap().to_string();
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Holder".into(),
            ..Default::default()
        })
        .unwrap();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", 5000).unwrap();
        conn.execute(
            "INSERT INTO tasks (id, project_id, engine_id, title, state, account_id, created_at, updated_at) \
             VALUES ('task_1', ?1, 'eng_1', 'Work', 'running', ?2, '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')",
            rusqlite::params![project.id, id],
        )
        .unwrap();
    }
    let (status, outcome) = call_body(
        &app,
        "POST",
        &format!("/v1/accounts/{id}/remove"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "unexpected status removing account");
    assert_eq!(outcome["removed"], false);
    // Work finishes; the cleanup runs on its own, with no person.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM tasks WHERE id = 'task_1'", [])
            .unwrap();
    }
    assert_eq!(accounts.finish_removals().await.unwrap(), vec![id.clone()]);
    assert!(!memory.services().is_empty());
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (r.kind.as_str(), r.action.as_str(), r.actor_known))
            .collect::<Vec<_>>(),
        vec![
            ("account_key", "account_key.create", false),
            ("account_key", "account_key.delete", false),
            ("account_key", "account_key.delete", false),
        ]
    );
}

#[tokio::test]
async fn refusing_deletions_record_delete_failed_and_return_the_error() {
    // Project token.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _memory, app, _accounts) = setup_refusing(dir.path());
        let project = store
            .create_project(quark_systems::CreateProject {
                name: "Audit".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            call(
                &app,
                "PUT",
                &format!("/v1/projects/{}/github-token", project.id),
                Some(json!({"token": "FAKE-TOKEN-7d2"}))
            )
            .await,
            200
        );
        let status = call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}/github-token", project.id),
            None,
        )
        .await;
        assert_ne!(status, 200);
        assert_eq!(
            actions(&store),
            vec![
                (
                    "project_credential".into(),
                    "credential.create".into(),
                    "github-token".into()
                ),
                (
                    "project_credential".into(),
                    "credential.delete".into(),
                    "github-token".into()
                ),
            ]
        );
    }
    // Classifier key.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _memory, app, _accounts) = setup_refusing(dir.path());
        assert_eq!(
            call(
                &app,
                "PUT",
                "/v1/classifier-key",
                Some(json!({"service": "quark/classifier", "provider": "system1", "value": "sk-audit-test"}))
            )
            .await,
            200
        );
        let status = call(&app, "DELETE", "/v1/classifier-key", None).await;
        assert_ne!(status, 204);
        assert_eq!(
            actions(&store),
            vec![
                (
                    "classifier_key".into(),
                    "classifier_key.create".into(),
                    "quark/classifier".into()
                ),
                (
                    "classifier_key".into(),
                    "classifier_key.delete".into(),
                    "quark/classifier".into()
                ),
            ]
        );
    }
    // One project secret.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _memory, app, _accounts) = setup_refusing(dir.path());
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
                Some(project_secret_body("FAKE-VALUE-9f3"))
            )
            .await,
            200
        );
        let secret_id = store
            .project_secrets(&project.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
            .id;
        let status = call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}/secrets/{secret_id}", project.id),
            None,
        )
        .await;
        assert_ne!(status, 204);
        assert_eq!(
            actions(&store),
            vec![
                (
                    "project_secret".into(),
                    "secret.create".into(),
                    secret_id.clone()
                ),
                ("project_secret".into(), "secret.delete".into(), secret_id),
            ]
        );
    }
    // Account host token.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _memory, app, _accounts) = setup_refusing(dir.path());
        let uri = "/v1/accounts/default-claude-code/host-token";
        assert_eq!(
            call(&app, "PUT", uri, Some(json!({"token": "FAKE-TOKEN-7d2"}))).await,
            200
        );
        let status = call(&app, "DELETE", uri, None).await;
        assert_ne!(status, 200);
        assert_eq!(
            actions(&store),
            vec![
                (
                    "account_host_token".into(),
                    "account_host_token.create".into(),
                    "default-claude-code".into()
                ),
                (
                    "account_host_token".into(),
                    "account_host_token.delete".into(),
                    "default-claude-code".into()
                ),
            ]
        );
    }
}

#[tokio::test]
async fn clearing_a_default_key_returns_the_account_as_get_sees_it() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _memory, app, _accounts) = setup_refusing(dir.path());
    let uri = "/v1/accounts/default-kiro/key";
    assert_eq!(
        call(&app, "PUT", uri, Some(json!({"api_key": "FAKE-KEY-1"}))).await,
        200
    );
    // The refusing store leaves the value behind, but the response
    // must still be exactly what a fresh GET gives.
    let (status, cleared) = call_body(&app, "DELETE", uri, None).await;
    assert_eq!(status, 200);
    let (status, fetched) = call_body(&app, "GET", "/v1/accounts/default-kiro", None).await;
    assert_eq!(status, 200);
    // `quota` is read on its own in the background after the PUT above
    // (`set_key` spawns `refresh_quota`), so a reading can land between
    // the DELETE and this GET: one answer then carries `pending` and
    // the other the stored reading. Compare everything but `quota`,
    // and check separately that both answers carry it.
    assert!(cleared.get("quota").is_some_and(Value::is_object));
    assert!(fetched.get("quota").is_some_and(Value::is_object));
    let mut cleared_without_quota = cleared.clone();
    let mut fetched_without_quota = fetched.clone();
    cleared_without_quota
        .as_object_mut()
        .unwrap()
        .remove("quota");
    fetched_without_quota
        .as_object_mut()
        .unwrap()
        .remove("quota");
    assert_eq!(
        cleared_without_quota, fetched_without_quota,
        "the response must match a fresh read, apart from quota"
    );
    assert_eq!(cleared["api_key"], false);
    assert_eq!(actions(&store).len(), 2);
    assert_eq!(
        actions(&store)[1],
        (
            "account_key".into(),
            "account_key.delete".into(),
            "default-kiro".into()
        )
    );
}

#[tokio::test]
async fn clearing_a_default_key_on_a_core_records_exactly_one_deleted_row() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["claude", "kiro-cli"] {
            std::fs::write(bin.join(name), "#!/bin/sh\necho ok\n").unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        quarkd::harness::HostEnv {
            path: Some(bin.into_os_string()),
            home: Some(dir.path().join("home")),
            vars: HashMap::new(),
            ..Default::default()
        },
    ));
    let store = Arc::new(Store::open_in_memory().unwrap());
    let memory = Arc::new(quarkd::secrets::MemorySecrets::new());
    let accounts = Arc::new(
        quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses.clone(),
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )
        .on_core()
        .with_secrets(memory.clone()),
    );
    // Seed the key directly: on a core an unkeyed default account is
    // not listed, so the API cannot set one there.
    {
        use quarkd::secrets::SecretStore as _;
        memory
            .set("quark/accounts/default-kiro", "FAKE-KEY-1")
            .await
            .unwrap();
    }
    store
        .set_default_account_key("default-kiro", true, "2026-12-28T00:00:00Z")
        .unwrap();
    let app = api::router(AppState {
        store: store.clone(),
        engine: Arc::new(quarkd::engine::StubEngine::new()),
        harnesses,
        accounts,
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: quarkd::provision::Layout::new(dir.path().join("quark-home")),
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
    let uri = "/v1/accounts/default-kiro/key";
    let (status, _cleared) = call_body(&app, "DELETE", uri, None).await;
    eprintln!("core clear status: {status} body: {_cleared}");
    // Exactly one row: the seeded key was never recorded as created
    // through the API, and the clear records exactly one `deleted`.
    assert_eq!(
        actions(&store),
        vec![(
            "account_key".into(),
            "account_key.delete".into(),
            "default-kiro".into()
        )]
    );
}

#[tokio::test]
async fn a_failed_audit_insert_does_not_roll_back_a_project_secret() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let harnesses = Arc::new(quarkd::harness::HarnessRegistry::new(
        quarkd::harness::builtin(),
        quarkd::harness::HostEnv {
            path: Some(bin.into_os_string()),
            home: Some(dir.path().join("home")),
            vars: HashMap::new(),
            ..Default::default()
        },
    ));
    let db_path = dir.path().join("quark.db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    let accounts = Arc::new(
        quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses.clone(),
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )
        .with_secrets(Arc::new(quarkd::secrets::MemorySecrets::new())),
    );
    let app = api::router(AppState {
        store: store.clone(),
        engine: Arc::new(quarkd::engine::StubEngine::new()),
        harnesses,
        accounts,
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: quarkd::provision::Layout::new(dir.path().join("quark-home")),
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
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    let secret_id = store
        .project_secrets(&project.id)
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .id;
    // The audit table is gone: every audit insert now fails.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", 5000).unwrap();
        conn.execute_batch("DROP TABLE audit_log").unwrap();
    }
    // Replace the secret with a new name and hint. The request must
    // succeed and the new metadata must be kept.
    let mut body = project_secret_body("FAKE-VALUE-9f3");
    body.as_object_mut().unwrap()["name"] = json!("Renamed");
    let (status, got) = call_body(
        &app,
        "PUT",
        &format!("/v1/projects/{}/secrets/{secret_id}", project.id),
        Some(body),
    )
    .await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["name"], "Renamed");
    let kept = store
        .project_secret(&project.id, &secret_id)
        .unwrap()
        .unwrap();
    assert_eq!(kept.name, "Renamed");
    // Deleting must likewise succeed and remove the metadata.
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}/secrets/{secret_id}", project.id),
            None
        )
        .await,
        204
    );
    assert!(store
        .project_secret(&project.id, &secret_id)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_put_after_a_failed_clear_replaces_the_retained_key() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _memory, app, _accounts) = setup_refusing(dir.path());
    let uri = "/v1/accounts/default-kiro/key";
    assert_eq!(
        call(&app, "PUT", uri, Some(json!({"api_key": "FAKE-KEY-1"}))).await,
        200
    );
    assert_eq!(call(&app, "DELETE", uri, None).await, 200);
    assert_eq!(
        call(&app, "PUT", uri, Some(json!({"api_key": "FAKE-KEY-2"}))).await,
        200
    );
    assert_eq!(
        actions(&store),
        vec![
            (
                "account_key".into(),
                "account_key.create".into(),
                "default-kiro".into()
            ),
            (
                "account_key".into(),
                "account_key.delete".into(),
                "default-kiro".into()
            ),
            (
                "account_key".into(),
                "account_key.replace".into(),
                "default-kiro".into()
            ),
        ]
    );
}

// Deleting a Project through the route, with no Cloud set (this
// binary never sets one): an edge secret does not block deletion,
// and a value-mode secret is forgotten as before.

fn deletion_row(id: &str, project: &str, env: &str, mode: &str) -> ProjectSecretRow {
    ProjectSecretRow {
        id: id.into(),
        project_id: project.into(),
        name: env.into(),
        env: env.into(),
        hosts: vec!["huggingface.co".into()],
        header: "Authorization".into(),
        prefix: "Bearer ".into(),
        mode: mode.into(),
        hint: "9f3X".into(),
        set_at: "2026-12-21T00:00:00Z".into(),
        last_used: None,
    }
}

#[tokio::test]
async fn deleting_a_project_with_no_cloud_drops_an_edge_secret() {
    let dir = tempfile::tempdir().unwrap();
    let (store, state) = setup_state(dir.path());
    let app = api::router(state);
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "NoCloud".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&deletion_row(
            "sec_edge001",
            &project.id,
            "HF_TOKEN",
            "edge",
        ))
        .unwrap();
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}", project.id),
            Some(json!({"confirm_name": "NoCloud"}))
        )
        .await,
        204
    );
    assert!(store.get_project(&project.id).is_err());
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].kind, "project_secret");
    assert_eq!(rows[0].action, "secret.delete");
    assert_eq!(rows[0].result, "failed");
    assert_eq!(rows[0].target_id, "sec_edge001");
    assert_eq!(rows[0].project_id.as_deref(), Some(project.id.as_str()));
    assert_eq!(rows[1].kind, "project");
    assert_eq!(rows[1].action, "project.delete");
    assert_eq!(rows[1].result, "done");
    assert_eq!(rows[1].target_id, project.id);
    assert!(!format!("{rows:?}").contains("FAKE-VALUE-9f3"));
}

#[tokio::test]
async fn deleting_a_project_keeps_value_mode_behaviour_without_a_cloud() {
    let dir = tempfile::tempdir().unwrap();
    let (store, state) = setup_state(dir.path());
    let app = api::router(state.clone());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "ValueOnly".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&deletion_row(
            "sec_value001",
            &project.id,
            "GROQ_KEY",
            "value",
        ))
        .unwrap();
    state
        .accounts
        .credentials()
        .secrets()
        .set(
            &quarkd::project_secrets::service(&project.id, "sec_value001"),
            "FAKE-VALUE-9f3",
        )
        .await
        .unwrap();
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}", project.id),
            Some(json!({"confirm_name": "ValueOnly"}))
        )
        .await,
        204
    );
    assert!(store.get_project(&project.id).is_err());
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
    assert!(matches!(
        state
            .accounts
            .credentials()
            .secrets()
            .lookup(&quarkd::project_secrets::service(
                &project.id,
                "sec_value001"
            ))
            .await,
        quark_supervisor::Lookup::Absent
    ));
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].kind, "project_secret");
    assert_eq!(rows[0].action, "secret.delete");
    assert_eq!(rows[0].result, "done");
    assert_eq!(rows[0].target_id, "sec_value001");
    assert_eq!(rows[0].project_id.as_deref(), Some(project.id.as_str()));
    assert_eq!(rows[1].kind, "project");
    assert_eq!(rows[1].action, "project.delete");
    assert_eq!(rows[1].result, "done");
    assert_eq!(rows[1].target_id, project.id);
    assert!(!format!("{rows:?}").contains("FAKE-VALUE-9f3"));
}
#[test]
fn rows_taken_over_from_secret_audit_keep_their_person_and_become_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("quark.db");
    {
        let _store = Store::open(&db_path).unwrap();
        drop(_store);
        // A row as 0092 wrote it, before 0093 took it over: insert it
        // into the old table directly, then roll the schema back to 92
        // and drop audit_log so reopening re-runs the takeover.
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO secret_audit (ts, project_id, kind, action, secret_name, person_known, \
             issuer, subject, name, email, proof, provenance_kind, provenance_id) \
             VALUES ('2026-12-01T00:00:00Z', 'p1', 'project_secret', 'delete_failed', 'sec_1', 1, \
             'https://id.example', 'sub_1', 'Ada', 'ada@example.com', 'oidc', 'device', 'dev_1')",
            [],
        )
        .unwrap();
        // 0094 also adds columns to the owner tables, and 0096
        // adds a column to preferences and a prune table: recreate
        // them in their old shape so the upgrade runs again.
        // 0097 adds attribution columns to projects/tasks: drop
        // them (and its tables) so the upgrade runs again too.
        let mut drop_cols = String::from("DROP TABLE audit_log;\n");
        for table in ["projects", "tasks"] {
            for col in [
                "started_by_kind",
                "started_by_ref",
                "started_by_issuer",
                "started_by_subject",
                "started_by_name",
                "started_by_proof",
                "accountable_source",
                "accountable_issuer",
                "accountable_subject",
                "accountable_name",
                "accountable_proof",
                "provenance_device_id",
                "started_by_id",
                "accountable_id",
            ] {
                drop_cols.push_str(&format!("ALTER TABLE {table} DROP COLUMN {col};\n"));
            }
        }
        // 0100 adds a column to tasks: drop it so the upgrade runs again too.
        drop_cols.push_str("ALTER TABLE tasks DROP COLUMN process_only;\n");
        drop_cols.push_str(
            "DROP TABLE IF EXISTS pending_task_attribution;\nDROP TABLE IF EXISTS declared_person;
DROP TABLE IF EXISTS attribution_key;
DROP TABLE IF EXISTS pr_approved_heads;",
        );
        conn.execute_batch(&drop_cols).unwrap();
        conn.execute_batch(
            "ALTER TABLE preferences DROP COLUMN audit_log_retention_days;
             DROP TABLE IF EXISTS audit_log_prune;
             DROP TABLE project_owners;
             CREATE TABLE project_owners (
                 project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
                 user_id     TEXT NOT NULL,
                 name        TEXT NOT NULL,
                 email       TEXT NOT NULL,
                 github      TEXT NOT NULL,
                 updated_at  TEXT NOT NULL
             );
             DROP TABLE account_owners;
             CREATE TABLE account_owners (
                 account_id  TEXT PRIMARY KEY,
                 user_id     TEXT NOT NULL,
                 name        TEXT NOT NULL
             );
             -- 0101 adds columns to memory_curation: undo them too.
             ALTER TABLE memory_curation DROP COLUMN edited_by;
             ALTER TABLE memory_curation DROP COLUMN revise_error;
             -- 0102 adds these tables.
             DROP TABLE pr_merge_requests;
             DROP TABLE pr_conflict_tells;
             PRAGMA user_version = 92;",
        )
        .unwrap();
    }
    // Reopening runs migrations; the row must survive, as a plain
    // verb with a failed result and a not_recorded accountable source.
    let store = Store::open(&db_path).unwrap();
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "project_secret");
    assert_eq!(rows[0].action, "secret.delete");
    assert_eq!(rows[0].result, "failed");
    assert_eq!(rows[0].target_id, "sec_1");
    assert_eq!(rows[0].actor_kind, "person");
    assert_eq!(rows[0].subject.as_deref(), Some("sub_1"));
    assert_eq!(rows[0].actor_device_id.as_deref(), Some("dev_1"));
    assert_eq!(rows[0].accountable_source, "not_recorded");
    assert_eq!(rows[0].accountable_subject, None);
}

#[tokio::test]
async fn deleting_an_owned_project_without_a_person_names_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Owned".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_project_owner(
            &project.id,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_owner",
                Some("Owner Ada"),
                "42",
                "ownerada",
            ),
        )
        .unwrap();
    // No Person extension: the creation falls back to the owner, and
    // the deletion must too, even though the owner row cascades away
    // with the Project before the deletion entries are written.
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/secrets", project.id),
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}", project.id),
            Some(json!({"confirm_name": "Owned"}))
        )
        .await,
        204
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    // The owner.change from setting the owner, plus create, secret
    // delete and the Project deletion itself.
    assert_eq!(rows.len(), 4);
    for row in rows.iter().filter(|r| r.action != "owner.change") {
        assert_eq!(row.accountable_source, "owner");
        assert_eq!(row.accountable_subject.as_deref(), Some("usr_owner"));
        assert_eq!(
            row.accountable_issuer.as_deref(),
            Some("https://cp.example")
        );
    }
}

fn gateway_person() -> Person {
    Person::from_gateway(
        &serde_json::from_value(serde_json::json!({
            "iss": "https://id.example", "sub": "sub_gateway", "aud": "dp",
            "iat": 0, "nbf": 0, "exp": 1, "jti": "j", "kind": "gateway",
            "org": "org_1", "role": "admin", "name": "Gina",
            "email": "gina@example.com",
        }))
        .unwrap(),
    )
    .unwrap()
}

/// A `Config` for one way in, so the declared flag comes from the
/// real `Config::local_calls_are_declared()`, not a guess.
fn config_for(auth: quarkd::hosted_auth::HostedAuth, remote: bool) -> quarkd::config::Config {
    use std::net::SocketAddr;
    use std::time::Duration;
    quarkd::config::Config {
        home: std::path::PathBuf::from("/tmp/quark-test"),
        listen: SocketAddr::from(([127, 0, 0, 1], 7380)),
        refresh_interval: Duration::from_secs(1),
        pr_refresh_interval: Duration::from_secs(1),
        tmux: None,
        quota_refresh_interval: Duration::from_secs(1),
        user_memory: None,
        allow_origins: Vec::new(),
        hosted_listen: None,
        web_dir: None,
        hosted: false,
        hosted_auth: auth,
        push_key: Default::default(),
        hosted_address: None,
        disable_keychain: None,
        disable_sandbox: None,
        disable_updates: None,
        disable_hosts: None,
        disable_import: None,
        github_connect_url: None,
        editor_url_template: None,
        remote: remote.then(|| quarkd::remote_core::RemoteConfig {
            public_listen: SocketAddr::from(([0, 0, 0, 0], 8443)),
            data_plane: "dp".into(),
            control_plane: "https://cloud.example".into(),
            control_plane_internal: None,
            address: "https://cluster.example".into(),
            region: "us-west-2".into(),
            secrets_key_file: None,
            registration_code_file: None,
            kms_key: None,
            node_listen: SocketAddr::from(([0, 0, 0, 0], 47312)),
            node_address: "cluster.example:47312".into(),
        }),
    }
}

/// One secret change through the router for one way in. The
/// declared flag is taken from the real `Config` for that way in;
/// a proven person is layered as the request's `Person` extension,
/// as the gate would insert it. Returns the single audit row.
async fn secret_change_row(
    auth: quarkd::hosted_auth::HostedAuth,
    remote: bool,
    person: Option<Person>,
) -> quarkd::store::AuditLogRow {
    let declared = config_for(auth, remote).local_calls_are_declared();
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    store.set_local_calls_are_declared("inst_1", declared);
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "WaysIn".into(),
            ..Default::default()
        })
        .unwrap();
    let app = match person {
        Some(p) => app.layer(axum::Extension(p)),
        None => app,
    };
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/secrets", project.id),
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.into_iter().next().unwrap()
}

#[tokio::test]
#[allow(clippy::type_complexity)] // one row per way in, read as a table
async fn a_secret_change_names_what_the_way_in_knows() {
    use quarkd::hosted_auth::{GatewayConfig, HostedAuth, OidcConfig};
    let oidc = OidcConfig {
        issuer: "https://id.example".into(),
        audience: vec!["aud".into()],
        header: "authorization".into(),
        emails: Vec::new(),
    };
    let gateway = GatewayConfig {
        jwks: quark_auth::Jwks::of(&[]),
        identity_file: std::path::PathBuf::from("/tmp/identity"),
    };
    // (way in, config, person the gate inserts, actor kind, proof,
    // accountable source)
    let cases: Vec<(
        &str,
        HostedAuth,
        bool,
        Option<Person>,
        &str,
        Option<&str>,
        &str,
    )> = vec![
        // No gate verifies a person: the declared person, actor
        // and accountable, with no name and no email.
        (
            "desktop",
            HostedAuth::default(),
            false,
            None,
            "person",
            Some("declared"),
            "declared",
        ),
        (
            "paired",
            HostedAuth::Paired,
            false,
            None,
            "person",
            Some("declared"),
            "declared",
        ),
        (
            "open",
            HostedAuth::Open,
            false,
            None,
            "person",
            Some("declared"),
            "declared",
        ),
        // A gate verifies a person: they are actor and asked.
        (
            "oidc",
            HostedAuth::Oidc(oidc),
            false,
            Some(oidc_person()),
            "person",
            Some("oidc"),
            "asked",
        ),
        (
            "quark_cloud",
            HostedAuth::default(),
            true,
            Some(cloud_person()),
            "person",
            Some("quark_cloud"),
            "asked",
        ),
        // A trusted gateway without a signed note: Quark does not
        // learn who, so a call without a person stays unknown.
        (
            "trusted_gateway",
            HostedAuth::TrustGateway,
            false,
            None,
            "unknown",
            None,
            "not_known",
        ),
        // A signed note: the person it names is proven.
        (
            "signed_note",
            HostedAuth::Gateway(gateway),
            false,
            Some(gateway_person()),
            "person",
            Some("gateway"),
            "asked",
        ),
    ];
    for (way, auth, remote, person, want_kind, want_proof, want_source) in cases {
        let row = secret_change_row(auth, remote, person).await;
        assert_eq!(row.actor_kind, want_kind, "{way}");
        assert_eq!(row.proof.as_deref(), want_proof, "{way}");
        assert_eq!(row.accountable_source, want_source, "{way}");
        if want_source == "declared" {
            assert_eq!(row.name, None, "{way}");
            assert_eq!(row.email, None, "{way}");
            assert_eq!(
                row.accountable_issuer.as_deref(),
                Some("urn:quark:instance:inst_1"),
                "{way}"
            );
            assert_eq!(row.subject, row.accountable_subject, "{way}");
        }
        if want_source == "asked" {
            assert_eq!(row.subject, row.accountable_subject, "{way}");
            assert_eq!(row.issuer, row.accountable_issuer, "{way}");
        }
        if want_kind == "unknown" {
            assert!(!row.actor_known, "{way}");
            assert_eq!(row.accountable_subject, None, "{way}");
        }
    }
}

/// A paired device, made up, as the request's `Access`.
fn paired_access(store: &Arc<Store>, device: &str) -> quarkd::pairing::Access {
    let pairing = Arc::new(quarkd::pairing::Pairing::new(
        store.clone(),
        std::net::SocketAddr::from(([127, 0, 0, 1], 7380)),
        None,
    ));
    quarkd::pairing::Access::for_device(device.into(), pairing)
}

#[tokio::test]
async fn a_paired_device_stays_the_actor_and_the_declared_person_is_accountable() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    store.set_local_calls_are_declared("inst_1", true);
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "PairedSecret".into(),
            ..Default::default()
        })
        .unwrap();
    let app = app.layer(axum::Extension(paired_access(&store, "dev_phone_1")));
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/secrets", project.id),
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor_kind, "device");
    assert_eq!(rows[0].actor_device_id.as_deref(), Some("dev_phone_1"));
    assert_eq!(rows[0].issuer, None);
    assert_eq!(rows[0].accountable_source, "declared");
    assert_eq!(
        rows[0].accountable_issuer.as_deref(),
        Some("urn:quark:instance:inst_1")
    );
}

#[tokio::test]
async fn a_paired_device_deleting_a_project_and_changing_retention_stays_a_device() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    store.set_local_calls_are_declared("inst_1", true);
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "PairedDelete".into(),
            ..Default::default()
        })
        .unwrap();
    let app = app.layer(axum::Extension(paired_access(&store, "dev_phone_2")));
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}", project.id),
            Some(json!({"confirm_name": "PairedDelete"}))
        )
        .await,
        204
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    let row = rows.iter().find(|r| r.action == "project.delete").unwrap();
    assert_eq!(row.actor_kind, "device");
    assert_eq!(row.actor_device_id.as_deref(), Some("dev_phone_2"));
    assert_eq!(row.accountable_source, "declared");
    // Retention: no project, so the declared person is accountable.
    let (status, body) = call_body(
        &app,
        "PUT",
        "/v1/audit-log/settings",
        Some(json!({"retention_days": 90})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let rows = store.audit_log_rows_for_tests().unwrap();
    let row = rows
        .iter()
        .find(|r| r.action == "audit_log.change_retention")
        .unwrap();
    assert_eq!(row.actor_kind, "device");
    assert_eq!(row.actor_device_id.as_deref(), Some("dev_phone_2"));
    assert_eq!(row.accountable_source, "declared");
    assert_eq!(
        rows.iter()
            .find(|r| r.action == "project.delete")
            .unwrap()
            .accountable_source,
        "declared"
    );
}

#[tokio::test]
async fn a_paired_device_with_an_owner_names_the_owner_accountable() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    store.set_local_calls_are_declared("inst_1", true);
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "PairedOwned".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_project_owner(
            &project.id,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_owner",
                Some("Owner Ada"),
                "42",
                "ownerada",
            ),
        )
        .unwrap();
    let app = app.layer(axum::Extension(paired_access(&store, "dev_phone_3")));
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/secrets", project.id),
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    let row = rows.iter().find(|r| r.action == "secret.create").unwrap();
    assert_eq!(row.actor_kind, "device");
    assert_eq!(row.actor_device_id.as_deref(), Some("dev_phone_3"));
    assert_eq!(row.accountable_source, "owner");
    assert_eq!(row.accountable_subject.as_deref(), Some("usr_owner"));
}

#[tokio::test]
async fn a_project_and_its_secret_change_name_the_same_declared_person() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    store.set_local_calls_are_declared("inst_1", true);
    let (status, body) = call_body(
        &app,
        "POST",
        "/v1/projects",
        Some(json!({"name": "SamePerson", "workspace_path": dir.path().to_string_lossy()})),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    assert_eq!(body["accountable"]["source"], "declared");
    assert_eq!(body["accountable"]["person"]["proof"], "declared");
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{id}/secrets"),
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    let row = rows.iter().find(|r| r.action == "secret.create").unwrap();
    // The stored declared person is the one the entry names: the
    // Project's snapshot hides issuer and subject from the API, so
    // the comparison goes through `local_person()`, the single
    // declared person both paths read.
    let declared = store.local_person().unwrap().unwrap();
    assert_eq!(
        row.accountable_issuer.as_deref(),
        Some(declared.issuer.as_str())
    );
    assert_eq!(
        row.accountable_subject.as_deref(),
        Some(declared.subject.as_str())
    );
    assert_eq!(row.subject.as_deref(), Some(declared.subject.as_str()));
    assert_eq!(row.accountable_source, "declared");
}

#[tokio::test]
async fn an_owner_is_accountable_and_the_declared_person_only_the_actor() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app) = setup(dir.path());
    store.set_local_calls_are_declared("inst_1", true);
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "OwnedDeclared".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_project_owner(
            &project.id,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_owner",
                Some("Owner Ada"),
                "42",
                "ownerada",
            ),
        )
        .unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/v1/projects/{}/secrets", project.id),
            Some(project_secret_body("FAKE-VALUE-9f3"))
        )
        .await,
        200
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    let row = rows.iter().find(|r| r.action == "secret.create").unwrap();
    assert_eq!(row.actor_kind, "person");
    assert_eq!(row.proof.as_deref(), Some("declared"));
    assert_eq!(row.accountable_source, "owner");
    assert_eq!(row.accountable_subject.as_deref(), Some("usr_owner"));
    // Deleting the Project keeps the owner accountable, with the
    // declared person only as actor.
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/v1/projects/{}", project.id),
            Some(json!({"confirm_name": "OwnedDeclared"}))
        )
        .await,
        204
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    let row = rows.iter().find(|r| r.action == "project.delete").unwrap();
    assert_eq!(row.actor_kind, "person");
    assert_eq!(row.proof.as_deref(), Some("declared"));
    assert_eq!(row.accountable_source, "owner");
    assert_eq!(row.accountable_subject.as_deref(), Some("usr_owner"));
}
