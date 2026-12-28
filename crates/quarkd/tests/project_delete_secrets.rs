//! Deleting a Project through the route removes its secrets at
//! Quark Cloud. This file has its own binary because Quark Cloud is
//! set once per process (`project_secrets::set_cloud`): one shared
//! fake serves every test here, and tests that need no Cloud stay in
//! `secret_audit.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use quarkd::api::{self, AppState};
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::store::{ProjectSecretRow, Store};
use serde_json::{json, Value};

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The shared fake Quark Cloud. `fail` holds secret ids it refuses;
/// `files_at_remove` records, for each removal, whether the marker
/// file a test placed in the Project's workspace still existed at
/// that moment.
struct FakeCloud {
    removed: Mutex<Vec<(String, String)>>,
    fail: Mutex<std::collections::HashSet<String>>,
    markers: Mutex<HashMap<String, PathBuf>>,
    files_at_remove: Mutex<Vec<(String, String, bool)>>,
}

impl FakeCloud {
    fn new() -> Self {
        Self {
            removed: Mutex::new(Vec::new()),
            fail: Mutex::new(std::collections::HashSet::new()),
            markers: Mutex::new(HashMap::new()),
            files_at_remove: Mutex::new(Vec::new()),
        }
    }
    fn reset(&self) {
        self.removed.lock().unwrap().clear();
        self.fail.lock().unwrap().clear();
        self.markers.lock().unwrap().clear();
        self.files_at_remove.lock().unwrap().clear();
    }
    fn removed_for(&self, project: &str) -> Vec<String> {
        self.removed
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == project)
            .map(|(_, id)| id.clone())
            .collect()
    }
}

static CLOUD: OnceLock<Arc<FakeCloud>> = OnceLock::new();

fn cloud() -> Arc<FakeCloud> {
    let fake = CLOUD.get_or_init(|| {
        let fake = Arc::new(FakeCloud::new());
        quarkd::project_secrets::set_cloud(fake.clone() as Arc<dyn quarkd::project_secrets::Cloud>);
        fake
    });
    fake.clone()
}

#[async_trait::async_trait]
impl quarkd::project_secrets::Cloud for FakeCloud {
    async fn rules(&self) -> anyhow::Result<Option<quarkd::project_secrets::CloudRules>> {
        Ok(None)
    }
    async fn put(
        &self,
        _project: &str,
        _id: &str,
        _body: serde_json::Value,
    ) -> Result<(), quarkd::project_secrets::Refused> {
        Ok(())
    }
    async fn remove(&self, project: &str, id: &str) -> anyhow::Result<()> {
        // Removing one already gone is success, as at Quark Cloud
        // and at the gateway: only `fail` refuses.
        let present = self
            .markers
            .lock()
            .unwrap()
            .get(project)
            .is_some_and(|path| path.exists());
        self.files_at_remove
            .lock()
            .unwrap()
            .push((project.to_string(), id.to_string(), present));
        if self.fail.lock().unwrap().contains(id) {
            anyhow::bail!("fake edge unreachable");
        }
        self.removed
            .lock()
            .unwrap()
            .push((project.to_string(), id.to_string()));
        Ok(())
    }
}

fn setup(dir: &Path) -> (Arc<Store>, Arc<quarkd::engine::StubEngine>, axum::Router) {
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
    let engine: Arc<quarkd::engine::StubEngine> = Arc::new(quarkd::engine::StubEngine::new());
    let secrets = Arc::new(quarkd::secrets::MemorySecrets::new());
    let accounts = Arc::new(
        quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses.clone(),
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )
        .with_secrets(secrets),
    );
    let state = AppState {
        store: store.clone(),
        engine: engine.clone(),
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
    (store, engine, api::router(state))
}

async fn call_body(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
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
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
    )
}

fn row(id: &str, project: &str, env: &str, mode: &str) -> ProjectSecretRow {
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

/// A marker file in the Project's workspace, so a test can prove the
/// files were still there when the fake Cloud was asked.
fn mark_files(dir: &Path, cloud: &FakeCloud, project: &str) -> PathBuf {
    let marker = dir
        .join("quark-home")
        .join("workspaces")
        .join(project)
        .join("marker");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, "FAKE").unwrap();
    cloud
        .markers
        .lock()
        .unwrap()
        .insert(project.to_string(), marker.clone());
    marker
}

fn audit_actions(store: &Store) -> Vec<(String, String, String)> {
    store
        .audit_log_rows_for_tests()
        .unwrap()
        .into_iter()
        .filter(|r| r.kind == "project_secret")
        .map(|r| (r.action, r.result, r.target_id))
        .collect()
}

#[tokio::test]
async fn deleting_a_project_removes_every_secret_at_the_cloud() {
    let _guard = TEST_LOCK.lock().await;
    let cloud = cloud();
    cloud.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "DeleteMe".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store
        .put_project_secret(&row("sec_value001", &project.id, "GROQ_KEY", "value"))
        .unwrap();
    let marker = mark_files(dir.path(), &cloud, &project.id);
    let (status, _body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "DeleteMe"})),
    )
    .await;
    assert_eq!(status, 204);
    // Both modes went to the Cloud (rows come back ordered by env),
    // the Project and its files are gone, and only `deleted` was
    // recorded.
    assert_eq!(
        cloud.removed_for(&project.id),
        vec!["sec_value001".to_string(), "sec_edge001".to_string()]
    );
    let asked = cloud.files_at_remove.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert!(
        asked.iter().all(|(_, _, present)| *present),
        "files were already gone when the Cloud was asked: {asked:?}"
    );
    assert!(!marker.exists());
    assert!(store.get_project(&project.id).is_err());
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
    assert_eq!(
        audit_actions(&store),
        vec![
            ("secret.delete".into(), "done".into(), "sec_value001".into()),
            ("secret.delete".into(), "done".into(), "sec_edge001".into()),
        ]
    );
}

#[tokio::test]
async fn a_refused_removal_keeps_the_project_and_a_second_delete_finishes_it() {
    let _guard = TEST_LOCK.lock().await;
    let cloud = cloud();
    cloud.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "RetryMe".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store
        .put_project_secret(&row("sec_edge002", &project.id, "GROQ_KEY", "edge"))
        .unwrap();
    let marker = mark_files(dir.path(), &cloud, &project.id);
    // Rows come back ordered by env: GROQ_KEY (sec_edge002) first,
    // then HF_TOKEN (sec_edge001). Refuse the second one.
    cloud.fail.lock().unwrap().insert("sec_edge001".into());
    let (status, body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "RetryMe"})),
    )
    .await;
    assert_eq!(status, 502, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("archived"));
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("delete it again"));
    // The Project is still there, archived, with its files and the
    // remaining row; only the failed secret is recorded as `secret.delete` with result `failed`.
    let kept = store.get_project(&project.id).unwrap();
    assert!(kept.archived_at.is_some());
    assert!(marker.exists());
    assert_eq!(store.project_secrets(&project.id).unwrap().len(), 1);
    assert_eq!(
        audit_actions(&store),
        vec![
            ("secret.delete".into(), "done".into(), "sec_edge002".into()),
            (
                "secret.delete".into(),
                "failed".into(),
                "sec_edge001".into()
            ),
        ]
    );
    // The second delete through the same route succeeds and asks
    // only for the rest.
    cloud.fail.lock().unwrap().remove("sec_edge001");
    let (status, _body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "RetryMe"})),
    )
    .await;
    assert_eq!(status, 204);
    assert_eq!(
        cloud.removed_for(&project.id),
        vec!["sec_edge002".to_string(), "sec_edge001".to_string()]
    );
    assert!(!marker.exists());
    assert!(store.get_project(&project.id).is_err());
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
    assert_eq!(
        audit_actions(&store),
        vec![
            ("secret.delete".into(), "done".into(), "sec_edge002".into()),
            (
                "secret.delete".into(),
                "failed".into(),
                "sec_edge001".into()
            ),
            ("secret.delete".into(), "done".into(), "sec_edge001".into()),
        ]
    );
}

#[tokio::test]
async fn unlanded_work_refuses_before_any_secret_is_removed() {
    let _guard = TEST_LOCK.lock().await;
    let cloud = cloud();
    cloud.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, engine, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Unlanded".into(),
            workspace_path: Some(
                dir.path()
                    .join("attached-workspace")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    engine.set_snapshot(quarkd::engine::FleetSnapshot {
        tasks: vec![quarkd::engine::EngineTask {
            id: "b".into(),
            title: "Task b".into(),
            kind: None,
            state: quark_systems::TaskState::Running,
            state_note: None,
            state_source: None,
            harness: None,
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            worktree: Some("/pool/b".into()),
            worktree_at: None,
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            parked_at: None,
            steer_working_since: None,
            warnings: Vec::new(),
            session_ended: false,
            terminal: None,
        }],
    });
    engine.set_unlanded("b", true);
    let (status, body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "Unlanded"})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "unlanded_work");
    // The secret was never asked about, its row is intact, and the
    // Project is archived but still there.
    assert!(cloud.removed_for(&project.id).is_empty());
    assert_eq!(store.project_secrets(&project.id).unwrap().len(), 1);
    let kept = store.get_project(&project.id).unwrap();
    assert!(kept.archived_at.is_some());
    assert!(audit_actions(&store).is_empty());
}
