//! The library (artifacts slice A1): files the user adds and the lines a
//! worker writes land in the Project repo's `library/` as versions, and
//! the API lists and serves them.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::{EventType, TaskKind, TaskState};
use quarkd::api::{self, AppState};
use quarkd::chat::RecordingInput;
use quarkd::engine::{EngineSpawn, EngineTask, FleetSnapshot, StatusEntry, StubEngine, StubWrite};
use quarkd::harness::HarnessRegistry;
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::store::Store;
use quarkd::worker_files::WorkerFiles;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    home: tempfile::TempDir,
    app: Router,
    store: Arc<Store>,
    engine: Arc<StubEngine>,
    projector: Projector,
}

fn harness() -> Harness {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(StubEngine::new());
    let chat = Arc::new(RecordingInput::new());
    let home = tempfile::tempdir().unwrap();
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(home.path()),
    ));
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
        // User-level memory goes where the daemon is told, never `~/.quark`.
        layout: Layout::new(home.path()).with_user_memory(Some(home.path().join("shared"))),
        chat,
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    });
    Harness {
        home,
        app,
        projector: Projector::new(store.clone(), engine.clone())
            .with_session_roots(Default::default()),
        store,
        engine,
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

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end()
        .to_string()
}

async fn ready_project(h: &Harness) -> String {
    let repo = h.home.path().join("fixture");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Quark Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "Initial commit",
        ],
    );
    let (status, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Quark",
            "repos": [{"url": repo}],
            "agent_config": {"harness": "claude-code"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        let (_, p) = call(&h.app, "GET", &format!("/v1/projects/{id}"), None).await;
        if p["status"] == "ready" {
            return id;
        }
        assert_ne!(p["status"], "failed", "{p}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("Project {id} still provisioning");
}

fn task(state: TaskState) -> FleetSnapshot {
    FleetSnapshot {
        tasks: vec![EngineTask {
            id: "fix-42".into(),
            title: "Fix #42".into(),
            kind: Some(TaskKind::Ship),
            state,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: Some("https://github.com/quark-systems/quark/pull/42".into()),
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
    }
}

fn line(raw: &str) -> StatusEntry {
    let (head, note) = raw.split_once(':').unwrap();
    StatusEntry {
        kind: head.split('[').next().unwrap().trim().into(),
        decision_key: None,
        note: note.trim().into(),
        raw: raw.into(),
    }
}

/// A raw request: the body as bytes, the answer's headers and bytes.
async fn raw(
    app: &Router,
    method: &str,
    uri: &str,
    body: &[u8],
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/octet-stream")
        .body(Body::from(body.to_vec()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

fn json_of(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

fn artifact_events(store: &Store) -> Vec<EventType> {
    store
        .events_after(0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type.as_str().starts_with("artifact."))
        .map(|e| e.event_type)
        .collect()
}

#[tokio::test]
async fn the_user_adds_versions_and_reads_them_back() {
    let h = harness();
    let pid = ready_project(&h).await;
    let bare = h.home.path().join("projects").join(format!("{pid}.git"));
    let base = format!("/v1/projects/{pid}/artifacts");

    let (status, _, body) = raw(
        &h.app,
        "POST",
        &format!("{base}?name=plan.md&summary=How%20we%20migrate"),
        b"# Migration plan\n\nStep one.\n",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let made = json_of(&body);
    let a = &made["artifact"];
    assert_eq!(a["slug"], "plan");
    assert_eq!(a["title"], "Migration plan");
    assert_eq!(a["kind"], "doc");
    assert_eq!(a["created_by"], "user");
    assert_eq!(a["current_version"], 1);
    assert_eq!(a["summary"], "How we migrate");
    let id = a["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("art_"));
    assert_eq!(
        git(&bare, &["show", "main:library/plan/plan.md"]),
        "# Migration plan\n\nStep one."
    );
    let meta = git(&bare, &["show", "main:library/plan/artifact.yaml"]);
    assert!(meta.contains(&format!("id: \"{id}\"")), "{meta}");

    // A new version on the current one; a stale base is refused.
    let (status, _, body) = raw(
        &h.app,
        "POST",
        &format!("{base}/plan/versions?base=1&note=Added%20rollback"),
        b"# Migration plan\n\nStep one.\n\nRollback.\n",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(json_of(&body)["version"]["n"], 2);
    let (status, _, body) = raw(
        &h.app,
        "POST",
        &format!("{base}/plan/versions?base=1"),
        b"x",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(json_of(&body)["error"]["code"], "stale_version");

    let (status, versions) = call(&h.app, "GET", &format!("{base}/{id}/versions"), None).await;
    assert_eq!(status, StatusCode::OK);
    let versions = versions.as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["n"], 2);
    assert_eq!(versions[0]["note"], "Added rollback");
    assert_eq!(versions[0]["created_by"], "user");

    let (status, headers, body) = raw(
        &h.app,
        "GET",
        &format!("{base}/plan/versions/1/content"),
        b"",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"# Migration plan\n\nStep one.\n");
    assert_eq!(headers["content-type"], "text/markdown; charset=utf-8");
    let (status, _, _) = raw(
        &h.app,
        "GET",
        &format!("{base}/plan/versions/9/content"),
        b"",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Download reads the original page bytes from the content route, where they stay inert.
    let page = b"<!doctype html><meta charset=\"utf-8\">\n<h1>Dashboard</h1>\n";
    let (status, _, _) = raw(
        &h.app,
        "POST",
        &format!("{base}?name=dash.html&title=Dashboard"),
        page,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, headers, body) = raw(
        &h.app,
        "GET",
        &format!("{base}/dashboard/versions/1/content"),
        b"",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, page);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; sandbox"
    );

    // Rename and pin; the list puts the pinned one first.
    let (status, renamed) = call(
        &h.app,
        "PATCH",
        &format!("{base}/plan"),
        Some(json!({"title": "Migration plan v2", "pinned": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["title"], "Migration plan v2");
    assert_eq!(renamed["pinned"], true);
    assert!(git(&bare, &["show", "main:library/plan/artifact.yaml"]).contains("Migration plan v2"));
    let (_, list) = call(&h.app, "GET", &base, None).await;
    let slugs: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["slug"].clone())
        .collect();
    assert_eq!(slugs, [json!("plan"), json!("dashboard")]);
    let (_, list) = call(&h.app, "GET", &format!("{base}?kind=page"), None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, list) = call(&h.app, "GET", &format!("{base}?q=migration"), None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    // Archive: off the list, on the archived one.
    call(
        &h.app,
        "PATCH",
        &format!("{base}/dashboard"),
        Some(json!({"archived": true})),
    )
    .await;
    let (_, list) = call(&h.app, "GET", &base, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, list) = call(&h.app, "GET", &format!("{base}?archived=true"), None).await;
    assert_eq!(list[0]["slug"], "dashboard");

    assert_eq!(
        artifact_events(&h.store),
        [
            EventType::ArtifactPublished,
            EventType::ArtifactUpdated,
            EventType::ArtifactPublished,
            EventType::ArtifactUpdated,
            EventType::ArtifactUpdated,
            EventType::ArtifactUpdated,
        ]
    );

    // Bad input.
    let (status, _, _) = raw(&h.app, "POST", &format!("{base}?name=x.md"), b"").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = raw(
        &h.app,
        "POST",
        &format!("{base}?name=x.md&slug=Bad%20Slug"),
        b"x",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&h.app, "GET", "/v1/projects/prj_nope/artifacts", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_workers_status_line_publishes_from_its_worktree() {
    let h = harness();
    let pid = ready_project(&h).await;
    let tree = h.home.path().join("tree");
    std::fs::create_dir_all(tree.join("docs")).unwrap();
    std::fs::write(tree.join("docs/review.md"), "# Review\n\nLooks good.\n").unwrap();
    std::fs::write(h.home.path().join("outside.md"), "secret").unwrap();

    let mut snapshot = task(TaskState::Running);
    snapshot.tasks[0].worktree = Some(tree.clone());
    h.engine.set_snapshot(snapshot);
    for raw in [
        "artifact [path=docs/review.md]: Review of the change",
        "artifact [path=../outside.md]: Not mine",
        "artifact: no path",
    ] {
        h.engine.push_status("fix-42", line(raw));
    }
    h.projector.refresh_all().await.unwrap();
    h.projector.refresh_all().await.unwrap();
    let (_, list) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/artifacts"),
        None,
    )
    .await;
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["title"], "Review of the change");
    assert_eq!(list[0]["slug"], "review-of-the-change");
    assert!(list[0]["created_by"]
        .as_str()
        .unwrap()
        .starts_with("task:tsk_"));
    assert_eq!(
        list[0]["task_id"],
        list[0]["created_by"].as_str().unwrap()[5..]
    );
    let (_, list) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/artifacts?by=worker"),
        None,
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    // Each line is handled once.
    assert_eq!(artifact_events(&h.store), [EventType::ArtifactPublished]);
}

/// A worker host: this machine, where `/there` is `root`, which quarkd's own
/// disk does not have.
struct There {
    local: quark_runtime::LocalRuntime,
    root: std::path::PathBuf,
}

#[async_trait::async_trait]
impl quark_core::host::Runtime for There {
    fn kind(&self) -> quark_core::host::RuntimeKind {
        self.local.kind()
    }

    fn host(&self) -> &quark_core::HostId {
        self.local.host()
    }

    async fn health(&self) -> quark_core::Result<quark_core::host::Health> {
        self.local.health().await
    }
}

#[async_trait::async_trait]
impl quark_runtime::Exec for There {
    async fn run(&self, cmd: &quark_runtime::Cmd) -> quark_core::Result<quark_runtime::Output> {
        let mut cmd = cmd.clone();
        for arg in &mut cmd.argv {
            if arg == "/there" {
                *arg = self.root.to_string_lossy().into_owned();
            }
        }
        self.local.run(&cmd).await
    }
}

#[tokio::test]
async fn a_worker_on_a_worker_host_publishes_and_hears_of_failures() {
    use quark_core::{ProjectId, TaskId};
    use quark_worker::{ArtifactRequest, ArtifactSink, ArtifactSource};
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut h = harness();
    let pid = ready_project(&h).await;
    let root = h.home.path().join("on-the-host");
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    std::fs::write(root.join("tmp/plan.md"), "# Plan\n").unwrap();
    std::fs::write(root.join("tmp/estimate.md"), "# Estimate\n").unwrap();
    let up = Arc::new(AtomicBool::new(false));
    let files = WorkerFiles::default()
        .with_kept(h.home.path().join("kept"))
        .with_hosts({
            let (up, there) = (
                up.clone(),
                Arc::new(There {
                    local: quark_runtime::LocalRuntime::new("m1".into()),
                    root: root.clone(),
                }),
            );
            Arc::new(move |host| {
                (host.as_str() == "m1" && up.load(Ordering::Relaxed))
                    .then(|| there.clone() as Arc<dyn quark_runtime::Exec>)
            })
        });
    h.projector = Projector::new(h.store.clone(), h.engine.clone())
        .with_session_roots(Default::default())
        .with_worker_files(files.clone());
    let mut snapshot = task(TaskState::Running);
    snapshot.tasks[0].worktree = Some("/there".into());
    snapshot.tasks[0].host = Some("m1".into());
    h.engine.set_snapshot(snapshot.clone());
    // The host is recorded with the worker's agent.
    h.engine.set_spawn(
        "fix-42",
        EngineSpawn {
            generation: "g1".into(),
            harness: "kiro".into(),
            model: None,
            effort: None,
            spawned_at: None,
            project: None,
        },
    );
    h.engine
        .push_status("fix-42", line("artifact [path=tmp/plan.md]: The plan"));
    let titles = || {
        let mut t: Vec<String> = h
            .store
            .list_artifacts(&pid, &Default::default())
            .unwrap()
            .into_iter()
            .map(|a| a.title)
            .collect();
        t.sort();
        t
    };

    // While its host is out of reach the line waits.
    h.projector.refresh_all().await.unwrap();
    assert!(titles().is_empty());
    assert_eq!(h.store.pending_artifacts(&pid).unwrap().len(), 1);
    up.store(true, Ordering::Relaxed);
    h.projector.refresh_all().await.unwrap();
    assert_eq!(titles(), ["The plan"]);

    // The MCP tool reads the file there too, and says what is wrong.
    let sink = quarkd::artifacts::WorkerArtifacts {
        store: h.store.clone(),
        files: files.clone(),
    };
    let (project, id) = (ProjectId::from(pid.as_str()), TaskId::from("fix-42"));
    let req = |path: &str| ArtifactRequest {
        source: ArtifactSource::Path(path.into()),
        ..Default::default()
    };
    let said = sink.publish(&project, &id, req("tmp/estimate.md")).await;
    assert!(said.unwrap().contains("\"Estimate\""));
    let err = sink.publish(&project, &id, req("nope.md")).await;
    assert!(err.unwrap_err().to_string().contains("no such file"));
    assert_eq!(titles(), ["Estimate", "The plan"]);

    // It lists and reads the library, naming its own work as its own.
    let list = sink.list(&project, &id, None, None).await.unwrap();
    assert!(
        list.contains("- estimate [doc v1] \"Estimate\" by you"),
        "{list}"
    );
    let read = sink.read(&project, &id, "estimate", None).await.unwrap();
    assert!(read.ends_with("# Estimate\n"), "{read}");
    assert!(sink.read(&project, &id, "nope", None).await.is_err());

    // A line that cannot be published is told to the worker, once, and is
    // in the task's activity log.
    h.engine
        .push_status("fix-42", line("artifact [path=../cache.md]: Cache"));
    h.projector.refresh_all().await.unwrap();
    h.projector.refresh_all().await.unwrap();
    let told: Vec<String> = h
        .engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::Message { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("artifact [path=../cache.md]: Cache"));
    let task_id = h.store.list_tasks(&pid).unwrap()[0].id.clone();
    let log = h.store.list_task_events(&task_id, 0, 100).unwrap();
    let refused: Vec<_> = log
        .iter()
        .filter(|e| e.kind == "artifact-refused")
        .collect();
    assert_eq!(refused.len(), 1);
    assert!(refused[0].note.contains("\"Cache\" was not published"));

    // The worktree is gone before the line is published: the copy kept when
    // the line was read is.
    std::fs::write(root.join("tmp/last.md"), "# Last\n").unwrap();
    let there = std::path::Path::new("/there");
    let host = quark_core::HostId::from("m1");
    sink.keep(&project, &id, Some(&host), there, "tmp/last.md")
        .await
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    h.engine
        .push_status("fix-42", line("artifact [path=tmp/last.md]: Last"));
    snapshot.tasks[0].state = TaskState::Done;
    snapshot.tasks[0].worktree = None;
    h.engine.set_snapshot(snapshot);
    h.projector.refresh_all().await.unwrap();
    assert_eq!(titles(), ["Estimate", "Last", "The plan"]);
}

#[tokio::test]
async fn the_user_comments_sends_and_resolves() {
    let h = harness();
    let pid = ready_project(&h).await;
    let base = format!("/v1/projects/{pid}/artifacts");
    let (status, _, _) = raw(
        &h.app,
        "POST",
        &format!("{base}?name=plan.md&title=Plan"),
        b"# Plan\n\nThree steps.\n",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let comments = format!("{base}/plan/comments");
    let (status, c) = call(
        &h.app,
        "POST",
        &comments,
        Some(json!({"body": "Make it two", "anchor": {"quote": "Three steps.", "prefix": "\n\n"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{c}");
    assert_eq!(
        (c["version"].as_i64(), c["state"].as_str()),
        (Some(1), Some("open"))
    );
    let id = c["id"].as_str().unwrap().to_string();

    let (status, sent) = call(
        &h.app,
        "POST",
        &format!("{comments}/{id}:send"),
        Some(json!({"to": "coordinator"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["state"], "sent");
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("{comments}/{id}:send"),
        Some(json!({"to": "someone"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, done) = call(
        &h.app,
        "POST",
        &format!("{comments}/{id}:resolve"),
        Some(json!({"note": "Fine as is"})),
    )
    .await;
    assert_eq!(
        (done["state"].as_str(), done["resolved_by"].as_str()),
        (Some("resolved"), Some("user"))
    );
    let (_, again) = call(&h.app, "POST", &format!("{comments}/{id}:reopen"), None).await;
    assert_eq!(again["state"], "sent");

    let (_, list) = call(&h.app, "GET", &comments, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    // Empty bodies, unknown versions and unknown comments are refused.
    let (status, _) = call(&h.app, "POST", &comments, Some(json!({"body": " "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &h.app,
        "POST",
        &comments,
        Some(json!({"body": "x", "version": 9})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("{comments}/cmt_nope:resolve"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The All projects library finds it by its words.
    let (_, all) = call(&h.app, "GET", "/v1/artifacts?q=plan", None).await;
    assert_eq!(all.as_array().unwrap().len(), 1);
    assert_eq!(all[0]["project_id"], pid.as_str());
    let (_, none) = call(&h.app, "GET", "/v1/artifacts?q=nothing-like-it", None).await;
    assert!(none.as_array().unwrap().is_empty());
    let (_, sandbox) = call(&h.app, "GET", "/v1/artifacts/sandbox", None).await;
    assert!(sandbox.get("origin").is_some(), "{sandbox}");
}
