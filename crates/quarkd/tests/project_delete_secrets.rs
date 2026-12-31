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
    attempt_times: Mutex<Vec<tokio::time::Instant>>,
    notified: tokio::sync::Notify,
}

impl FakeCloud {
    fn new() -> Self {
        Self {
            removed: Mutex::new(Vec::new()),
            fail: Mutex::new(std::collections::HashSet::new()),
            markers: Mutex::new(HashMap::new()),
            files_at_remove: Mutex::new(Vec::new()),
            attempt_times: Mutex::new(Vec::new()),
            notified: tokio::sync::Notify::new(),
        }
    }
    fn reset(&self) {
        self.removed.lock().unwrap().clear();
        self.fail.lock().unwrap().clear();
        self.markers.lock().unwrap().clear();
        self.files_at_remove.lock().unwrap().clear();
        self.attempt_times.lock().unwrap().clear();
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
        self.attempt_times
            .lock()
            .unwrap()
            .push(tokio::time::Instant::now());
        self.notified.notify_one();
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

fn setup(
    dir: &Path,
) -> (
    Arc<Store>,
    Arc<quarkd::engine::StubEngine>,
    quarkd::api::AppState,
    axum::Router,
) {
    setup_with_secrets(dir, Arc::new(quarkd::secrets::MemorySecrets::new()))
}

fn setup_with_secrets(
    dir: &Path,
    secrets: Arc<dyn quarkd::secrets::SecretStore>,
) -> (
    Arc<Store>,
    Arc<quarkd::engine::StubEngine>,
    quarkd::api::AppState,
    axum::Router,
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
    (store, engine, state.clone(), api::router(state))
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
    let (store, _engine, _state, app) = setup(dir.path());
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
    let (store, _engine, _state, app) = setup(dir.path());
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
    let (store, engine, _state, app) = setup(dir.path());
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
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
    assert!(
        store
            .audit_log_rows_for_tests()
            .unwrap()
            .iter()
            .all(|r| r.action != "project.delete"),
        "unlanded work is refused, not a deletion"
    );
}

#[tokio::test]
async fn a_delete_that_stops_part_way_records_failed_then_done_with_the_owner() {
    let _guard = TEST_LOCK.lock().await;
    let cloud = cloud();
    cloud.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, _state, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "FailThenDone".into(),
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
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    cloud.fail.lock().unwrap().insert("sec_edge001".into());
    let (status, _body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "FailThenDone"})),
    )
    .await;
    assert_eq!(status, 502);
    // The Project is still there, and the deletion is recorded as
    // failed, with the owner it had.
    assert!(store.get_project(&project.id).is_ok());
    let deletes: Vec<_> = store
        .audit_log_rows_for_tests()
        .unwrap()
        .into_iter()
        .filter(|r| r.action == "project.delete")
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].result, "failed");
    assert_eq!(deletes[0].kind, "project");
    assert_eq!(deletes[0].target_id, project.id);
    assert_eq!(deletes[0].project_id.as_deref(), Some(project.id.as_str()));
    assert_eq!(deletes[0].accountable_source, "owner");
    assert_eq!(deletes[0].accountable_subject.as_deref(), Some("usr_owner"));
    assert_eq!(deletes[0].before_subject.as_deref(), Some("usr_owner"));
    assert_eq!(deletes[0].after_subject, None);
    // Finishing the delete records `done`, again with the owner.
    cloud.fail.lock().unwrap().remove("sec_edge001");
    let (status, _body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "FailThenDone"})),
    )
    .await;
    assert_eq!(status, 204);
    assert!(store.get_project(&project.id).is_err());
    let deletes: Vec<_> = store
        .audit_log_rows_for_tests()
        .unwrap()
        .into_iter()
        .filter(|r| r.action == "project.delete")
        .collect();
    assert_eq!(deletes.len(), 2);
    assert_eq!(deletes[1].result, "done");
    assert_eq!(deletes[1].before_subject.as_deref(), Some("usr_owner"));
    assert_eq!(deletes[1].accountable_source, "owner");
    // The Project's name appears in no audit column.
    for row in &deletes {
        assert!(!format!("{row:?}").contains("FailThenDone"));
    }
}

#[tokio::test]
async fn a_delete_that_stops_at_the_files_records_failed_then_done() {
    let _guard = TEST_LOCK.lock().await;
    let cloud = cloud();
    cloud.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, _state, app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "FilesFail".into(),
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
    // A read-only workspace under this test's own home: removing
    // its contents is refused, so the delete stops at the files.
    #[cfg(not(unix))]
    {
        println!("skipping: the read-only fixture needs Unix file permissions");
        return;
    }
    #[cfg(unix)]
    let workspace = {
        use std::os::unix::fs::PermissionsExt;
        let workspace = dir
            .path()
            .join("quark-home")
            .join("workspaces")
            .join(&project.id);
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("keep"), "x").unwrap();
        std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Mode 0500 stops nothing for root: probe whether the
        // permissions actually hold here before relying on them.
        if std::fs::write(workspace.join("probe"), "x").is_ok() {
            let _ = std::fs::remove_file(workspace.join("probe"));
            std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o755)).unwrap();
            println!(
                "skipping: permissions do not hold here (a mode-0500 directory \
                 is still writable, e.g. when running as root)"
            );
            return;
        }
        workspace
    };
    #[cfg(unix)]
    let _writable = WritableGuard(workspace.clone());
    let (status, _body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "FilesFail"})),
    )
    .await;
    assert_eq!(status, 500);
    assert!(store.get_project(&project.id).is_ok());
    let deletes: Vec<_> = store
        .audit_log_rows_for_tests()
        .unwrap()
        .into_iter()
        .filter(|r| r.action == "project.delete")
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].result, "failed");
    assert_eq!(deletes[0].before_subject.as_deref(), Some("usr_owner"));
    assert_eq!(deletes[0].accountable_source, "owner");
    // Writable again: the delete finishes and records `done`.
    #[cfg(unix)]
    drop(_writable);
    let (status, _body) = call_body(
        &app,
        "DELETE",
        &format!("/v1/projects/{}", project.id),
        Some(json!({"confirm_name": "FilesFail"})),
    )
    .await;
    assert_eq!(status, 204);
    assert!(store.get_project(&project.id).is_err());
    let deletes: Vec<_> = store
        .audit_log_rows_for_tests()
        .unwrap()
        .into_iter()
        .filter(|r| r.action == "project.delete")
        .collect();
    assert_eq!(deletes.len(), 2);
    assert_eq!(deletes[1].result, "done");
    assert_eq!(deletes[1].before_subject.as_deref(), Some("usr_owner"));
}

/// Restores write permission to a directory on drop, so a failed
/// assertion in the files-stop test cannot leave a read-only
/// folder behind for the temporary directory to fail cleaning up.
#[cfg(unix)]
struct WritableGuard(PathBuf);

#[cfg(unix)]
impl Drop for WritableGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

fn sweep(state: quarkd::api::AppState) -> quarkd::orphan_secrets::OrphanSecrets {
    quarkd::orphan_secrets::OrphanSecrets::new(
        state,
        cloud() as Arc<dyn quarkd::project_secrets::Cloud>,
    )
}

/// Deletes a Project the way the code before 872 did: the Project
/// row goes, only value-mode secret rows go, Quark Cloud is never
/// asked. The edge row (and its Cloud entry) is left behind.
fn delete_the_old_way(store: &Store, project_id: &str) {
    let secrets = store.project_secrets(project_id).unwrap();
    store.delete_project(project_id).unwrap();
    for x in secrets.iter().filter(|x| x.mode == "value") {
        store.delete_project_secret(project_id, &x.id).unwrap();
    }
}

#[tokio::test]
async fn sweep_removes_a_leftover_from_the_old_deletion() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Leftover".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store
        .put_project_secret(&row("sec_value001", &project.id, "GROQ_KEY", "value"))
        .unwrap();
    delete_the_old_way(&store, &project.id);
    assert_eq!(store.project_secrets(&project.id).unwrap().len(), 1);
    let mut sweep = sweep(state);
    let pass = sweep.pass().await;
    assert_eq!(pass.removed, 1);
    assert_eq!(
        fake.removed_for(&project.id),
        vec!["sec_edge001".to_string()]
    );
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
    assert_eq!(
        audit_actions(&store),
        vec![("secret.delete".into(), "done".into(), "sec_edge001".into())]
    );
    let rows = store.audit_log_rows_for_tests().unwrap();
    let entry = rows.iter().find(|r| r.kind == "project_secret").unwrap();
    assert_eq!(entry.actor_kind, "unknown");
    assert!(!entry.actor_known);
}

#[tokio::test]
async fn sweep_keeps_the_row_when_the_edge_cannot_be_reached_then_succeeds() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "EdgeDown".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store
        .put_project_secret(&row("sec_edge002", &project.id, "GROQ_KEY", "edge"))
        .unwrap();
    delete_the_old_way(&store, &project.id);
    fake.fail.lock().unwrap().insert("sec_edge001".into());
    let mut sweep = sweep(state);
    let pass = sweep.pass().await;
    assert!(pass.edge_failed);
    assert_eq!(pass.removed, 0);
    // First row in env order fails, so the pass stops: both rows stay.
    assert_eq!(store.project_secrets(&project.id).unwrap().len(), 2);
    assert_eq!(
        audit_actions(&store),
        vec![(
            "secret.delete".into(),
            "failed".into(),
            "sec_edge001".into()
        )]
    );
    // A second pass tries the fresh secret first and removes it,
    // then records no second `failed` for the same secret.
    let pass = sweep.pass().await;
    assert!(pass.edge_failed);
    assert_eq!(pass.removed, 1);
    assert_eq!(audit_actions(&store).len(), 2);
    fake.fail.lock().unwrap().remove("sec_edge001");
    let pass = sweep.pass().await;
    assert_eq!(pass.removed, 1);
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
    assert_eq!(
        audit_actions(&store),
        vec![
            (
                "secret.delete".into(),
                "failed".into(),
                "sec_edge001".into()
            ),
            ("secret.delete".into(), "done".into(), "sec_edge002".into()),
            ("secret.delete".into(), "done".into(), "sec_edge001".into()),
        ]
    );
}

#[tokio::test]
async fn sweep_leaves_existing_archived_and_provisioning_projects_alone() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let live = store
        .create_project(quark_systems::CreateProject {
            name: "Live".into(),
            ..Default::default()
        })
        .unwrap();
    let archived = store
        .create_project(quark_systems::CreateProject {
            name: "Archived".into(),
            ..Default::default()
        })
        .unwrap();
    store.set_project_archived(&archived.id, true).unwrap();
    let provisioning = store
        .create_project(quark_systems::CreateProject {
            name: "Provisioning".into(),
            repos: vec![quark_systems::RepoSource {
                url: "/tmp/nonexistent".into(),
                name: None,
            }],
            ..Default::default()
        })
        .unwrap();
    for (p, id, env) in [
        (&live, "sec_live001", "HF_TOKEN"),
        (&archived, "sec_arch001", "HF_TOKEN"),
        (&provisioning, "sec_prov001", "HF_TOKEN"),
    ] {
        store
            .put_project_secret(&row(id, &p.id, env, "edge"))
            .unwrap();
    }
    let mut sweep = sweep(state);
    let pass = sweep.pass().await;
    assert_eq!(pass, quarkd::orphan_secrets::Pass::default());
    assert!(fake.removed.lock().unwrap().is_empty());
    assert_eq!(store.orphan_project_secrets().unwrap().len(), 0);
    assert!(audit_actions(&store).is_empty());
}

#[test]
fn a_row_delete_keeps_a_secret_when_the_project_is_back() {
    let store = Store::open_in_memory().unwrap();
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Back".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    // Project exists: the conditional delete takes nothing.
    assert!(!store
        .delete_project_secret_if_no_project(&project.id, "sec_edge001")
        .unwrap());
    assert_eq!(store.project_secrets(&project.id).unwrap().len(), 1);
    // Project gone: the same statement deletes the row.
    store.delete_project(&project.id).unwrap();
    assert!(store
        .delete_project_secret_if_no_project(&project.id, "sec_edge001")
        .unwrap());
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
}

#[tokio::test]
async fn spawn_does_nothing_without_a_cloud() {
    let dir = tempfile::tempdir().unwrap();
    let (_store, _engine, state, _app) = setup(dir.path());
    // No Cloud: no task is spawned, so nothing can be removed.
    assert!(quarkd::orphan_secrets::spawn(state, None).is_none());
}

#[tokio::test]
async fn sweep_removes_what_it_can_and_stops_at_the_first_edge_failure() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Halfway".into(),
            ..Default::default()
        })
        .unwrap();
    // Id order: sec_edge001 first, sec_edge002 second. Refuse the
    // second: the first is already gone.
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store
        .put_project_secret(&row("sec_edge002", &project.id, "GROQ_KEY", "edge"))
        .unwrap();
    delete_the_old_way(&store, &project.id);
    fake.fail.lock().unwrap().insert("sec_edge002".into());
    let mut sweep = sweep(state);
    let pass = sweep.pass().await;
    assert_eq!(pass.removed, 1);
    assert!(pass.edge_failed);
    assert_eq!(
        fake.removed_for(&project.id),
        vec!["sec_edge001".to_string()]
    );
    let left = store.project_secrets(&project.id).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "sec_edge002");
    assert_eq!(
        audit_actions(&store),
        vec![
            ("secret.delete".into(), "done".into(), "sec_edge001".into()),
            (
                "secret.delete".into(),
                "failed".into(),
                "sec_edge002".into()
            ),
        ]
    );
}

/// A secret store whose first delete fails, then behaves normally.
struct FailOnceSecrets {
    inner: quarkd::secrets::MemorySecrets,
    failed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl quark_supervisor::Secrets for FailOnceSecrets {
    async fn get(&self, service: &str) -> Result<String, String> {
        self.inner.get(service).await
    }
    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        self.inner.lookup(service).await
    }
}

#[async_trait::async_trait]
impl quarkd::secrets::SecretStore for FailOnceSecrets {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        self.inner.set(service, secret).await
    }
    async fn delete(&self, service: &str) -> Result<(), String> {
        if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err("fake local store failure".into());
        }
        self.inner.delete(service).await
    }
}

#[tokio::test]
async fn sweep_keeps_a_value_row_when_the_local_value_cannot_go() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup_with_secrets(
        dir.path(),
        Arc::new(FailOnceSecrets {
            inner: quarkd::secrets::MemorySecrets::new(),
            failed: std::sync::atomic::AtomicBool::new(false),
        }),
    );
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "LocalDown".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_value001", &project.id, "GROQ_KEY", "value"))
        .unwrap();
    // The old way already dropped this row; recreate the leftover by
    // deleting only the Project, as a failed local delete would.
    store.delete_project(&project.id).unwrap();
    let mut sweep = sweep(state);
    let pass = sweep.pass().await;
    assert!(pass.local_failed);
    assert_eq!(pass.removed, 0);
    // Edge (Cloud) was asked and is idempotent, but the row stays
    // until the local value can go.
    assert_eq!(
        fake.removed_for(&project.id),
        vec!["sec_value001".to_string()]
    );
    assert_eq!(store.project_secrets(&project.id).unwrap().len(), 1);
    assert_eq!(
        audit_actions(&store),
        vec![(
            "secret.delete".into(),
            "failed".into(),
            "sec_value001".into()
        )]
    );
    let pass = sweep.pass().await;
    assert_eq!(pass.removed, 1);
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
}

#[tokio::test]
async fn a_secret_that_always_fails_goes_last_so_others_still_go() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "StuckFirst".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store
        .put_project_secret(&row("sec_edge002", &project.id, "GROQ_KEY", "edge"))
        .unwrap();
    delete_the_old_way(&store, &project.id);
    fake.fail.lock().unwrap().insert("sec_edge001".into());
    let mut sweep = sweep(state);
    let pass = sweep.pass().await;
    assert!(pass.edge_failed);
    assert_eq!(store.project_secrets(&project.id).unwrap().len(), 2);
    // Next pass: the fresh secret goes first and is removed, even
    // though sec_edge001 still refuses.
    let pass = sweep.pass().await;
    assert_eq!(pass.removed, 1);
    assert!(pass.edge_failed);
    let left = store.project_secrets(&project.id).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "sec_edge001");
}

#[test]
fn project_exists_distinguishes_present_from_absent() {
    let store = Store::open_in_memory().unwrap();
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Exists".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(store.project_exists(&project.id).unwrap());
    assert!(!store.project_exists("prj_nope").unwrap());
}

/// Waits until the fake Cloud has been tried `want` times, blocking
/// on its notification so the paused clock moves by itself when
/// nothing runs, blocking work included.
async fn wait_attempts(fake: &FakeCloud, want: usize) {
    // Let the spawned sweep register its first sleep before blocking.
    tokio::task::yield_now().await;
    tokio::time::timeout(std::time::Duration::from_secs(100 * 60 * 60), async {
        while fake.attempt_times.lock().unwrap().len() < want {
            fake.notified.notified().await;
        }
    })
    .await
    .expect("the sweep did not try the secret in time");
}

#[tokio::test(start_paused = true)]
async fn run_ends_when_nothing_is_left() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (_store, _engine, state, _app) = setup(dir.path());
    let task = tokio::spawn(
        quarkd::orphan_secrets::OrphanSecrets::new(
            state,
            cloud() as Arc<dyn quarkd::project_secrets::Cloud>,
        )
        .run(),
    );
    // The paused clock moves by itself once nothing runs.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(300), task)
        .await
        .expect("the sweep did not end");
    assert!(fake.attempt_times.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn run_ends_after_everything_was_removed() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "RunDone".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store.delete_project(&project.id).unwrap();
    let task = tokio::spawn(
        quarkd::orphan_secrets::OrphanSecrets::new(
            state,
            cloud() as Arc<dyn quarkd::project_secrets::Cloud>,
        )
        .run(),
    );
    let _ = tokio::time::timeout(std::time::Duration::from_secs(300), task)
        .await
        .expect("the sweep did not end");
    assert!(store.project_secrets(&project.id).unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn run_waits_one_two_four_hours_capped_at_a_day() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "RunBackoff".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store.delete_project(&project.id).unwrap();
    fake.fail.lock().unwrap().insert("sec_edge001".into());
    let task = tokio::spawn(
        quarkd::orphan_secrets::OrphanSecrets::new(
            state,
            cloud() as Arc<dyn quarkd::project_secrets::Cloud>,
        )
        .run(),
    );
    wait_attempts(&fake, 8).await;
    // Distances between tries: 1, 2, 4, 8, 16, 24, 24 hours.
    let times = fake.attempt_times.lock().unwrap().clone();
    let hour = std::time::Duration::from_secs(60 * 60);
    let waits: Vec<std::time::Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
    assert_eq!(
        waits,
        vec![
            hour,
            hour * 2,
            hour * 4,
            hour * 8,
            hour * 16,
            hour * 24,
            hour * 24
        ]
    );
    assert!(!task.is_finished());
}

#[tokio::test]
async fn longest_ago_first_lets_the_second_secret_go() {
    let _guard = TEST_LOCK.lock().await;
    let fake = cloud();
    fake.reset();
    let dir = tempfile::tempdir().unwrap();
    let (store, _engine, state, _app) = setup(dir.path());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Rotate".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .put_project_secret(&row("sec_edge001", &project.id, "HF_TOKEN", "edge"))
        .unwrap();
    store
        .put_project_secret(&row("sec_edge002", &project.id, "GROQ_KEY", "edge"))
        .unwrap();
    delete_the_old_way(&store, &project.id);
    // Both refused: A goes first in pass 1, B first in pass 2.
    fake.fail
        .lock()
        .unwrap()
        .extend(["sec_edge001".into(), "sec_edge002".into()]);
    let mut sweep = sweep(state);
    assert!(sweep.pass().await.edge_failed);
    assert!(sweep.pass().await.edge_failed);
    // Only A is refused now. A was tried longest ago, so it goes
    // first and blocks pass 3; B goes first in pass 4 and is gone.
    fake.fail.lock().unwrap().remove("sec_edge002");
    assert!(sweep.pass().await.edge_failed);
    let pass = sweep.pass().await;
    assert_eq!(pass.removed, 1);
    let left = store.project_secrets(&project.id).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "sec_edge001");
}
