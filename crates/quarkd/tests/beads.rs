//! Beads as the Project's issues and memory: setting up the Project's
//! database, the New issue side chat (the coordinator drafts, the user
//! accepts, the beads appear with their links), accepting a learning
//! into the Project's Beads memories, and decisions as `decision` beads
//! with gates, answered on either side.
//!
//! The journey drives the real `bd` (and `dolt`, which server mode runs).
//! Where they are not installed it checks only what needs neither and says
//! so; set `QUARK_BD` to use a `bd` that is not on `PATH`.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::{MemoryChange, MemoryEvidence, MemorySource, TaskKind, TaskState};
use quarkd::api::{self, AppState};
use quarkd::beads::Beads;
use quarkd::chat::RecordingInput;
use quarkd::engine::{EngineTask, FleetSnapshot, Hold, StatusEntry, StubEngine, StubWrite};
use quarkd::harness::HarnessRegistry;
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::store::{NewProposal, Store};
use serde_json::{json, Value};
use tower::ServiceExt;

struct Harness {
    home: tempfile::TempDir,
    app: Router,
    state: AppState,
    store: Arc<Store>,
    engine: Arc<StubEngine>,
    chat: Arc<RecordingInput>,
    projector: Projector,
}

impl Drop for Harness {
    /// Server mode leaves a Dolt sql-server running for the database.
    fn drop(&mut self) {
        common::stop_dolt_for_home(self.home.path(), &bd());
    }
}

fn bd() -> String {
    std::env::var("QUARK_BD").unwrap_or_else(|_| "bd".into())
}

/// Whether `bd` and `dolt` both run here.
fn installed() -> bool {
    let runs = |bin: &str| {
        std::process::Command::new(bin)
            .arg("version")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    runs(&bd()) && runs("dolt")
}

fn harness() -> Harness {
    harness_with(true)
}

/// With `auto_setup` off, a new Project has no database until `:setup`.
fn harness_with(auto_setup: bool) -> Harness {
    common::sweep_dead_test_homes();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(StubEngine::new());
    let chat = Arc::new(RecordingInput::new());
    let home = common::test_home();
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(home.path()),
    ));
    let state = AppState {
        store: store.clone(),
        engine: engine.clone(),
        harnesses: harnesses.clone(),
        accounts: Arc::new(
            quarkd::accounts::Accounts::new(
                store.clone(),
                harnesses,
                Arc::new(quarkd::accounts::StubQuota::new()),
                &["CLAUDE_CONFIG_DIR"],
            )
            .with_secrets(Arc::new(quarkd::secrets::MemorySecrets::new())),
        ),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(home.path()).with_user_memory(Some(home.path().join("shared"))),
        chat: chat.clone(),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
        beads: Arc::new({
            let b = Beads::new(Some(bd().into()), "http://127.0.0.1:7380".into());
            if auto_setup {
                b.with_auto_setup()
            } else {
                b
            }
        }),
    };
    Harness {
        home,
        app: api::router(state.clone()).layer(axum::Extension(Arc::new(
            quarkd::runtime::DaemonRuntime::default(),
        ))),
        state,
        projector: Projector::new(store.clone(), engine.clone())
            .with_session_roots(Default::default()),
        store,
        engine,
        chat,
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

async fn ready_project(h: &Harness) -> String {
    let (status, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Quark",
            "repos": [{"url": "https://github.com/quark-systems/quark.git"}],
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

/// Waits for the database the Project got when it was created.
async fn set_up(h: &Harness, pid: &str) -> Value {
    for _ in 0..600 {
        let (_, s) = call(&h.app, "GET", &format!("/v1/projects/{pid}/beads"), None).await;
        match s["state"].as_str() {
            Some("ready") => return s,
            Some("setting_up") => tokio::time::sleep(Duration::from_millis(100)).await,
            _ => panic!("setup did not finish: {s}"),
        }
    }
    panic!("Beads still setting up");
}

#[tokio::test]
async fn drafts_need_a_project_and_a_database() {
    let h = harness_with(false);
    let (status, _) = call(&h.app, "GET", "/v1/projects/nope/beads", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let pid = ready_project(&h).await;

    let (_, s) = call(&h.app, "GET", &format!("/v1/projects/{pid}/beads"), None).await;
    let expected = if installed() {
        "missing"
    } else {
        "unavailable"
    };
    assert_eq!(s["state"], expected, "{s}");
    let (status, e) = call(&h.app, "GET", &format!("/v1/projects/{pid}/issues"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{e}");
    assert_eq!(e["error"]["code"], "no_beads");

    // A draft does not need the database until it is accepted.
    let uri = format!("/v1/projects/{pid}/issue-drafts");
    let (status, _) = call(&h.app, "POST", &uri, Some(json!({"text": "  "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, d) = call(
        &h.app,
        "POST",
        &uri,
        Some(json!({"text": "PRs that go red"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    let did = d["id"].as_str().unwrap();
    let (status, bad) = call(
        &h.app,
        "PUT",
        &format!("/v1/issue-drafts/{did}"),
        Some(json!({"issues": [{"key": "1", "title": ""}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    let (status, e) = call(
        &h.app,
        "POST",
        &format!("/v1/issue-drafts/{did}:accept"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{e}");
    let (status, gone) = call(
        &h.app,
        "POST",
        &format!("/v1/issue-drafts/{did}:discard"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(gone["state"], "discarded");
    let (_, open) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(open, json!([]));

    // Without a coordinator the draft stops waiting and says why.
    h.chat.set_outcome(Err("no session".into()));
    let (_, d) = call(&h.app, "POST", &uri, Some(json!({"text": "again"}))).await;
    assert_eq!(d["waiting"], false);
    assert_eq!(d["messages"][1]["role"], "coordinator");
    assert!(d["messages"][1]["text"]
        .as_str()
        .unwrap()
        .contains("no session"));
}

#[tokio::test]
async fn the_coordinator_drafts_and_accepting_creates_the_beads() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not both installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    let s = set_up(&h, &pid).await;
    assert_eq!(s["prefix"], "quark");
    let dir = h.home.path().join("beads").join(&pid).join(".beads");
    assert_eq!(s["dir"], dir.parent().unwrap().display().to_string());
    // The coordinator, and through it every worker, finds the database
    // through BEADS_DIR rather than a `.beads` in some repo.
    let env = h
        .engine
        .writes()
        .into_iter()
        .find_map(|w| match w {
            StubWrite::StartCoordinator { account_env, .. } => Some(account_env),
            _ => None,
        })
        .unwrap();
    assert!(
        env.contains(&("BEADS_DIR".into(), dir.display().to_string())),
        "{env:?}"
    );

    // Nothing syncs with a tracker until a rule says so.
    assert_eq!(s["sync_rules"], json!([]));
    let sync = format!("/v1/projects/{pid}/beads:sync");
    let (status, e) = call(&h.app, "POST", &sync, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{e}");
    let rules = format!("/v1/projects/{pid}/beads/sync-rules");
    let (status, e) = call(
        &h.app,
        "PUT",
        &rules,
        Some(json!({"rules": [{"repository": "not a repo", "direction": "both"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{e}");
    let (status, r) = call(
        &h.app,
        "PUT",
        &rules,
        Some(json!({"rules": [
            {"repository": "quark-systems/quark", "direction": "both"},
            {"repository": "quark-systems/web", "direction": "pull", "enabled": false}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["sync_rules"][0]["label"], "repo:quark");
    assert_eq!(r["sync_rules"][0]["tracker"], "github");
    assert_eq!(r["sync_rules"][1]["enabled"], false);
    let (_, again) = call(&h.app, "GET", &format!("/v1/projects/{pid}/beads"), None).await;
    assert_eq!(again["sync_rules"], r["sync_rules"]);
    let (status, off) = call(&h.app, "PUT", &rules, Some(json!({"rules": []}))).await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["sync_rules"], json!([]));

    let uri = format!("/v1/projects/{pid}/issue-drafts");
    let (status, d) = call(
        &h.app,
        "POST",
        &uri,
        Some(json!({"text": "When a PR goes red after I looked, I don't find out."})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["waiting"], true);
    let did = d["id"].as_str().unwrap().to_string();
    let (_, asked) = h.chat.sent().last().cloned().unwrap();
    assert!(asked.contains("When a PR goes red"), "{asked}");
    assert!(
        asked.contains(&format!("/v1/issue-drafts/{did}")),
        "{asked}"
    );

    // The coordinator answers as the ask tells it to.
    let drafts = json!({
        "reply": "Two pieces of work, the second after the first.",
        "issues": [
            {"key": "1", "title": "A PR that goes red asks for attention again", "issue_type": "bug",
             "priority": 1, "labels": ["attention"], "description": "Set the flag again."},
            {"key": "2", "title": "Push a phone notification when a PR goes red", "issue_type": "feature",
             "blocked_by": ["1"]}
        ]
    });
    let (status, d) = call(
        &h.app,
        "PUT",
        &format!("/v1/issue-drafts/{did}"),
        Some(drafts),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["waiting"], false);
    assert_eq!(d["issues"][1]["priority"], 2, "defaults fill in");

    let (_, d) = call(
        &h.app,
        "POST",
        &format!("/v1/issue-drafts/{did}/messages"),
        Some(json!({"text": "Make the first one P0"})),
    )
    .await;
    assert_eq!(d["waiting"], true);
    let (_, asked) = h.chat.sent().last().cloned().unwrap();
    assert!(asked.contains("Make the first one P0") && asked.contains("A PR that goes red"));

    // Accepting with an edit creates both, linked.
    let mut edited = d["issues"].clone();
    edited[0]["priority"] = json!(0);
    let (status, done) = call(
        &h.app,
        "POST",
        &format!("/v1/issue-drafts/{did}:accept"),
        Some(json!({"issues": edited, "start_worker": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["state"], "accepted");
    let first = done["created"]["1"].as_str().unwrap().to_string();
    let second = done["created"]["2"].as_str().unwrap().to_string();
    assert!(first.starts_with("quark-"), "{first}");
    let (_, asked) = h.chat.sent().last().cloned().unwrap();
    assert_eq!(
        asked,
        format!("Start a worker on {first}: A PR that goes red asks for attention again")
    );
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/issue-drafts/{did}:accept"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "accepted once");

    let (_, ready) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/issues?filter=ready"),
        None,
    )
    .await;
    let ready: Vec<&str> = ready
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ready, [first.as_str()]);
    let (_, blocked) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/issues?filter=blocked"),
        None,
    )
    .await;
    assert_eq!(blocked[0]["id"], second);
    assert_eq!(blocked[0]["blocked_by"], json!([first]));

    let (status, one) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/issues/{first}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["priority"], 0);
    assert_eq!(one["labels"], json!(["attention"]));
    assert_eq!(one["blocks_issues"][0]["id"], second);
    let (status, _) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/issues/quark-nope"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The journal reports changes from anyone, here an agent closing one.
    let changes = |h: &Harness| {
        h.store
            .events_after(0, 10_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type.as_str() == "beads.changed")
            .count()
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = changes(&h);
    let dir = h.home.path().join("beads").join(&pid);
    let out = std::process::Command::new(bd())
        .args(["close", &first])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for _ in 0..100 {
        if changes(&h) > before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(changes(&h) > before, "no beads.changed for the close");
    let (_, ready) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/issues?filter=ready"),
        None,
    )
    .await;
    assert_eq!(
        ready[0]["id"], second,
        "closing the blocker readies the next"
    );
}

/// The last message the coordinator was sent, which goes out in the
/// background.
async fn told(h: &Harness) -> String {
    for _ in 0..100 {
        if let Some((_, text)) = h.chat.sent().last() {
            return text.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the coordinator was told nothing");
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
            warnings: Vec::new(),
            session_ended: false,
            terminal: None,
        }],
    }
}

fn learned(text: &str) -> StatusEntry {
    StatusEntry {
        kind: "learned".into(),
        decision_key: None,
        note: text.into(),
        raw: format!("learned: {text}"),
    }
}

#[tokio::test]
async fn an_accepted_learning_becomes_a_beads_memory_or_user_memory() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not both installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    set_up(&h, &pid).await;
    h.engine.set_snapshot(task(TaskState::Running));
    h.engine.push_status(
        "fix-42",
        learned("tmux misses pane exits; run-shell true reaps them"),
    );
    h.engine
        .push_status("fix-42", learned("Run the app's e2e suite serially on CI"));
    h.projector.refresh_all().await.unwrap();
    h.engine.set_snapshot(task(TaskState::Done));
    h.projector.refresh_all().await.unwrap();
    h.projector.refresh_all().await.unwrap();
    let uri = format!("/v1/projects/{pid}/memory/proposals");
    // A worker's learning waits in triage for the coordinator to vet it;
    // the user can accept it from there.
    let (_, list) = call(&h.app, "GET", &format!("{uri}?state=triage"), None).await;
    assert_eq!(list.as_array().map(Vec::len), Some(2), "{list}");
    let (a, b) = (
        list[0]["id"].as_str().unwrap(),
        list[1]["id"].as_str().unwrap(),
    );

    let (status, accepted) = call(&h.app, "POST", &format!("{uri}/{a}:accept"), None).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let key = "tmux-misses-pane-exits-run-shell";
    assert_eq!(accepted["entry"]["beads_key"], key);
    assert_eq!(accepted["entry"]["path"], format!("beads:{key}"));
    let told = told(&h).await;
    assert!(told.contains(&format!("Beads as `{key}`")), "{told}");

    let (_, mems) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/beads/memories"),
        None,
    )
    .await;
    assert_eq!(mems[0]["key"], key);
    assert_eq!(
        mems[0]["value"],
        "tmux misses pane exits; run-shell true reaps them"
    );
    assert_eq!(mems[0]["evidence"]["task_title"], "Fix #42");

    // "All my projects" goes to user-level memory, not Beads.
    let (status, shared) = call(
        &h.app,
        "POST",
        &format!("{uri}/{b}:accept"),
        Some(json!({"scope": "user"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shared}");
    assert!(shared["entry"]["beads_key"].is_null());
    let (_, user) = call(&h.app, "GET", "/v1/memory", None).await;
    assert_eq!(user[0]["text"], "Run the app's e2e suite serially on CI");
    let (_, mems) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/beads/memories"),
        None,
    )
    .await;
    assert_eq!(mems.as_array().unwrap().len(), 1);

    // A newer fact takes its place: accepting it archives the old one.
    let newer = h
        .store
        .propose_memory(
            &pid,
            NewProposal {
                task_event_id: None,
                task_id: None,
                text: "tmux 3.6 reports pane exits itself".into(),
                evidence: MemoryEvidence::default(),
                source: MemorySource::Coordinator,
                change: MemoryChange::Add,
                target: None,
                reason: None,
                replaces: vec![key.into()],
            },
        )
        .unwrap()
        .unwrap();
    let (status, accepted) =
        call(&h.app, "POST", &format!("{uri}/{}:accept", newer.id), None).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let new_key = "tmux-3-6-reports-pane-exits";
    assert_eq!(accepted["entry"]["beads_key"], new_key);
    let list = format!("/v1/projects/{pid}/beads/memories");
    let archive = format!("/v1/projects/{pid}/memory/archive");
    let (_, mems) = call(&h.app, "GET", &list, None).await;
    assert_eq!(mems.as_array().unwrap().len(), 1, "{mems}");
    assert_eq!(mems[0]["key"], new_key);
    assert_eq!(mems[0]["details"]["replaced"], json!([key]));
    let (_, old) = call(&h.app, "GET", &archive, None).await;
    assert_eq!(old[0]["key"], key);
    assert_eq!(old[0]["reason"], "superseded");
    assert_eq!(old[0]["superseded_by"], new_key);

    let one = format!("{list}/{new_key}");
    let (status, set) = call(
        &h.app,
        "PATCH",
        &one,
        Some(json!({"kind": "gotcha", "topic": "tmux"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["details"]["kind"], "gotcha");
    assert_eq!(set["details"]["topic"], "tmux");
    let (status, _) = call(&h.app, "PATCH", &format!("{list}/none"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(&h.app, "POST", &format!("{archive}/{key}/restore"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, mems) = call(&h.app, "GET", &list, None).await;
    assert_eq!(mems.as_array().unwrap().len(), 2, "{mems}");

    let forget = format!("/v1/projects/{pid}/beads/memories/{key}");
    let (status, _) = call(&h.app, "DELETE", &forget, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, old) = call(&h.app, "GET", &archive, None).await;
    assert_eq!(old[0]["reason"], "forgotten");
    let (status, _) = call(&h.app, "DELETE", &forget, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A curator's judge that gives one answer.
struct Judge(std::sync::Mutex<Vec<String>>, String);

#[async_trait::async_trait]
impl quarkd::side_chats::Asker for Judge {
    async fn ask(
        &self,
        req: quarkd::side_chats::AskRequest,
    ) -> Result<quarkd::side_chats::AskReply, String> {
        self.0.lock().unwrap().push(req.prompt);
        Ok(quarkd::side_chats::AskReply {
            text: self.1.clone(),
            session: None,
        })
    }
}

/// Runs the curator and waits for what it proposes.
async fn curate(app: &Router, pid: &str) -> Value {
    let uri = format!("/v1/projects/{pid}/memory/curator");
    let (status, s) = call(app, "POST", &format!("{uri}/run"), None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{s}");
    for _ in 0..200 {
        let (_, s) = call(app, "GET", &uri, None).await;
        if s["running"] == false {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the curator did not finish");
}

#[tokio::test]
async fn the_curator_proposes_and_only_the_user_changes_memory() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not both installed");
        return;
    }
    let mut h = harness();
    let answer = json!({
        "items": [
            {"action": "merge", "keys": ["port-b"], "keep": "port-a",
             "text": "The API listens on 4111 and the console on 4112.", "why": "One port each."},
            {"action": "expire", "keys": ["pool"], "why": "The pool was resized."},
            {"action": "graduate", "keys": ["gates"], "why": "AGENTS.md, for everyone"},
        ],
        "charter": {"text": "Run the gates before a pull request.", "why": "There is none yet."},
        "topics": {"port-a": "ports", "gates": "ci"}
    });
    let judge = Arc::new(Judge(Default::default(), answer.to_string()));
    h.state.side_chats = Some(Arc::new(quarkd::side_chats::SideChats::new(
        h.store.clone(),
        h.home.path().into(),
        judge.clone(),
    )));
    h.app = api::router(h.state.clone()).layer(axum::Extension(Arc::new(
        quarkd::runtime::DaemonRuntime::default(),
    )));
    let pid = ready_project(&h).await;
    set_up(&h, &pid).await;
    for (k, v) in [
        ("port-a", "The API listens on port 4111."),
        ("port-b", "The console listens on port 4112."),
        ("pool", "As of October the pool has eight slots."),
        ("gates", "Run the gates before a pull request."),
    ] {
        h.state
            .beads
            .put_memory(&h.store, h.home.path(), &pid, k, v)
            .await
            .unwrap();
    }
    let list = format!("/v1/projects/{pid}/beads/memories");
    let s = curate(&h.app, &pid).await;
    assert!(judge.0.lock().unwrap()[0].contains("[port-b]"));
    let items = s["items"].as_array().unwrap().clone();
    let actions: Vec<_> = items
        .iter()
        .map(|i| i["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["merge", "expire", "graduate", "charter"], "{s}");
    // Looking changed no memory, only filled in topics.
    let (_, mems) = call(&h.app, "GET", &list, None).await;
    assert_eq!(mems.as_array().unwrap().len(), 4);
    assert_eq!(mems[0]["details"]["topic"], "ci", "{mems}");
    let map = format!("/v1/projects/{pid}/memory/map");
    let (_, map) = call(&h.app, "GET", &map, None).await;
    assert_eq!(map["points"].as_array().unwrap().len(), 4, "{map}");
    assert_eq!(map["topics"][0]["topic"], "ci");

    let decide = format!("/v1/projects/{pid}/memory/curator/decide");
    let id = |i: usize| items[i]["id"].clone();
    let (status, s) = call(
        &h.app,
        "POST",
        &decide,
        Some(json!({"accept": [id(0), id(2), id(3)], "decline": [id(1)]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["charter"]["text"], "Run the gates before a pull request.");
    let (_, mems) = call(&h.app, "GET", &list, None).await;
    let keys: Vec<_> = mems
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["key"].as_str().unwrap())
        .collect();
    // Declined stays, and one bound for the docs stays until they say it.
    assert_eq!(keys, ["gates", "pool", "port-a"]);
    assert_eq!(
        mems[2]["value"],
        "The API listens on 4111 and the console on 4112."
    );
    let (_, old) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/memory/archive"),
        None,
    )
    .await;
    assert_eq!(old[0]["key"], "port-b");
    assert_eq!(old[0]["reason"], "merged");
    assert_eq!(old[0]["superseded_by"], "port-a");
    assert!(told(&h).await.contains("moved_to"));
    let (status, _) = call(&h.app, "POST", &decide, Some(json!({"accept": [id(0)]}))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // The next run does not ask what was declined, nor name what is gone.
    let s = curate(&h.app, &pid).await;
    let open: Vec<_> = s["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["state"] == "proposed")
        .map(|i| i["action"].as_str().unwrap())
        .collect();
    assert_eq!(open, ["graduate"], "{s}");

    // One corrected since the curator read it is not decided on its old text.
    let stale = s["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["state"] == "proposed")
        .unwrap()["id"]
        .clone();
    let fixed = "Run the gates before every push.";
    h.state
        .beads
        .put_memory(&h.store, h.home.path(), &pid, "gates", fixed)
        .await
        .unwrap();
    let (status, e) = call(&h.app, "POST", &decide, Some(json!({"accept": [stale]}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{e}");
    assert_eq!(e["error"]["code"], "memory_changed", "{e}");

    // A new memory never takes the key, and so the text, of an archived one.
    let key = h
        .state
        .beads
        .remember(&h.store, h.home.path(), &pid, "Port B")
        .await
        .unwrap();
    assert_eq!(key, "port-b-2");
}

#[tokio::test]
async fn a_proposed_charter_is_edited_or_revised_before_it_is_accepted() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not both installed");
        return;
    }
    let mut h = harness();
    // It answers a run and a revision alike.
    let answer = json!({
        "charter": {"text": "Run the gates.", "why": "There is none yet."},
        "text": "Run the gates before every push."
    });
    let judge = Arc::new(Judge(Default::default(), answer.to_string()));
    h.state.side_chats = Some(Arc::new(quarkd::side_chats::SideChats::new(
        h.store.clone(),
        h.home.path().into(),
        judge.clone(),
    )));
    h.app = api::router(h.state.clone()).layer(axum::Extension(Arc::new(
        quarkd::runtime::DaemonRuntime::default(),
    )));
    let pid = ready_project(&h).await;
    set_up(&h, &pid).await;
    h.state
        .beads
        .put_memory(&h.store, h.home.path(), &pid, "gates", "Gates run in CI.")
        .await
        .unwrap();
    let s = curate(&h.app, &pid).await;
    let id = s["items"][0]["id"].as_str().unwrap().to_string();
    let curator = format!("/v1/projects/{pid}/memory/curator");
    let item = format!("{curator}/proposals/{id}");

    let edit = |text: String| call(&h.app, "PATCH", &item, Some(json!({ "text": text })));
    assert_eq!(edit(" ".into()).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(edit("x".repeat(8193)).await.0, StatusCode::BAD_REQUEST);
    let (status, s) = edit("Run the gates twice.".into()).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["items"][0]["text"], "Run the gates twice.");
    assert!(s["items"][0]["edited_by"].is_string());
    assert_eq!(s["charter"], Value::Null, "nothing is in force yet: {s}");

    let revise = format!("{item}/revise");
    let note = |n: &str| Some(json!({ "note": n }));
    let (status, _) = call(&h.app, "POST", &revise, note(" ")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut done = Value::Null;
    // The second time the agent answers with what is already there.
    for _ in 0..2 {
        let (status, s) = call(&h.app, "POST", &revise, note("Say when.")).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{s}");
        for _ in 0..200 {
            done = call(&h.app, "GET", &curator, None).await.1["items"][0].clone();
            if done["revising"] == false {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(done["text"], "Run the gates before every push.", "{done}");
    }
    assert_eq!(done["revise_error"], "The agent changed nothing.");
    let asked = judge.0.lock().unwrap()[1].clone();
    assert!(asked.contains("Run the gates twice."), "{asked}");
    assert!(asked.contains("Say when."), "{asked}");

    let decide = format!("{curator}/decide");
    let (status, s) = call(&h.app, "POST", &decide, Some(json!({"accept": [id]}))).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["charter"]["text"], "Run the gates before every push.");
    assert_eq!(edit("Too late.".into()).await.0, StatusCode::CONFLICT);
}

/// `bd --json` in the Project's database.
fn bd_json(h: &Harness, pid: &str, args: &[&str]) -> Value {
    let out = std::process::Command::new(bd())
        .args(args)
        .arg("--json")
        .current_dir(quarkd::beads::dir_of(h.home.path(), pid))
        .env("BD_NON_INTERACTIVE", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bd {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn bead(h: &Harness, pid: &str, id: &str) -> Value {
    let v = bd_json(h, pid, &["show", id]);
    v.as_array().map_or(v.clone(), |a| a[0].clone())
}

fn hold(id: &str, question: &str) -> Hold {
    Hold {
        id: id.into(),
        task_id: None,
        question: question.into(),
        answer: None,
        answered_by: None,
        brief: serde_json::from_value(json!({
            "context": "The new log page is ready.",
            "options": [{"label": "Behind a flag", "consequence": "Nobody sees it yet"}, "Ship it"],
            "recommended": "Behind a flag"
        }))
        .unwrap(),
    }
}

async fn decision(h: &Harness, id: &str) -> Value {
    let (status, d) = call(&h.app, "GET", &format!("/v1/decisions/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{d}");
    d
}

#[tokio::test]
async fn decisions_are_beads_with_gates_and_either_side_answers() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not both installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    // Before the database exists there is nothing to mirror into.
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    set_up(&h, &pid).await;

    h.engine.set_holds(vec![
        hold("flag", "Ship the log page behind a flag?"),
        hold("copy", "Which wording for the empty state?"),
    ]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    let id_of = |q: &str| {
        open.as_array()
            .unwrap()
            .iter()
            .find(|d| d["question"] == q)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (flag, copy) = (
        id_of("Ship the log page behind a flag?"),
        id_of("Which wording for the empty state?"),
    );

    // Each open decision becomes a decision bead blocked by a human gate.
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let flag_bead = decision(&h, &flag).await["bead_id"]
        .as_str()
        .unwrap()
        .to_string();
    let copy_bead = decision(&h, &copy).await["bead_id"]
        .as_str()
        .unwrap()
        .to_string();
    let b = bead(&h, &pid, &flag_bead);
    assert_eq!(b["issue_type"], "decision");
    assert_eq!(b["status"], "open");
    assert_eq!(b["external_ref"], format!("quark:{flag}"));
    assert!(
        b["description"]
            .as_str()
            .unwrap()
            .contains("**Behind a flag** (recommended)"),
        "{b}"
    );
    let gate = b["metadata"]["gate"].as_str().unwrap().to_string();
    assert_eq!(bead(&h, &pid, &gate)["status"], "open");
    // A second pass changes nothing.
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let decisions = bd_json(
        &h,
        &pid,
        &["list", "--all", "--type", "decision", "--limit", "0"],
    );
    assert_eq!(decisions.as_array().unwrap().len(), 2);

    // Answered in Quark: the gate resolves and the bead closes with the
    // answer; the rule it made becomes a memory agents see.
    let (status, d) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{flag}:answer"),
        Some(json!({"answer": "Behind a flag", "answered_by": "matt", "make_rule": "New pages ship behind a flag"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    let rule = d["made_rule_id"].as_str().unwrap().to_string();
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let b = bead(&h, &pid, &flag_bead);
    assert_eq!(b["status"], "closed");
    assert_eq!(b["close_reason"], "Behind a flag");
    assert!(
        b["labels"]
            .as_array()
            .unwrap()
            .contains(&json!("standing-rule")),
        "{b}"
    );
    assert_eq!(bead(&h, &pid, &gate)["status"], "closed");
    let key = format!("quark-rule-{rule}");
    let memories = bd_json(&h, &pid, &["memories"]);
    assert!(
        memories[&key]
            .as_str()
            .unwrap()
            .ends_with("New pages ship behind a flag"),
        "{memories}"
    );

    // Answered in Beads by resolving the gate: Quark records the answer,
    // the asker gets it, and the bead closes.
    let gate = bead(&h, &pid, &copy_bead)["metadata"]["gate"]
        .as_str()
        .unwrap()
        .to_string();
    let out = std::process::Command::new(bd())
        .args(["gate", "resolve", &gate, "--reason", "Nothing here yet"])
        .current_dir(quarkd::beads::dir_of(h.home.path(), &pid))
        .env("BD_NON_INTERACTIVE", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let d = decision(&h, &copy).await;
    assert_eq!(d["state"], "answered");
    assert_eq!(d["answer"], "Nothing here yet");
    assert_eq!(d["answered_via"], "beads");
    assert!(h.engine.writes().iter().any(|w| matches!(w,
        StubWrite::Answer { hold_id, answer, .. } if hold_id == "copy" && answer == "Nothing here yet")));
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let b = bead(&h, &pid, &copy_bead);
    assert_eq!(b["status"], "closed");
    assert_eq!(b["close_reason"], "Nothing here yet");

    // What the asker did is noted once.
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{flag}:act"),
        Some(json!({"outcome": "Merged #101"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let notes = bead(&h, &pid, &flag_bead)["notes"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        notes.matches("What happened: Merged #101").count(),
        1,
        "{notes}"
    );

    // Changing the rule rewrites its memory; revoking forgets it.
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/rules/{rule}:change"),
        Some(json!({"text": "New pages ship behind a flag for a week"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let memories = bd_json(&h, &pid, &["memories"]);
    assert!(
        memories[&key].as_str().unwrap().ends_with("for a week"),
        "{memories}"
    );
    let (status, _) = call(&h.app, "POST", &format!("/v1/rules/{rule}:revoke"), None).await;
    assert_eq!(status, StatusCode::OK);
    api::reconcile_decision_beads(&h.state, &pid).await.unwrap();
    let memories = bd_json(&h, &pid, &["memories"]);
    assert!(memories.get(&key).is_none(), "{memories}");
}

/// A done task's issue with an open child is left alone, with no close for
/// Beads to refuse, and closes once the child has.
#[tokio::test]
async fn a_done_tasks_issue_waits_for_its_open_children() {
    use std::os::unix::fs::PermissionsExt;
    if !installed() {
        eprintln!("skipped: bd and dolt are not both installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    set_up(&h, &pid).await;
    let issues = format!("/v1/projects/{pid}/issues");
    let (_, parent) = call(&h.app, "POST", &issues, Some(json!({"title": "Login"}))).await;
    let parent = parent["id"].as_str().unwrap().to_string();
    let (status, child) = call(
        &h.app,
        "POST",
        &issues,
        Some(json!({"title": "Follow-up", "parent": parent})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{child}");
    let child = child["id"].as_str().unwrap().to_string();
    h.store.link_task_issue(&pid, "fix-42", &parent).unwrap();
    h.engine.set_snapshot(task(TaskState::Done));
    h.projector.refresh_all().await.unwrap();

    // The loop runs a `bd` that notes each call.
    let log = h.home.path().join("bd-calls");
    let noting = h.home.path().join("noting-bd");
    std::fs::write(
        &noting,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            bd()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&noting, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = h.state.clone();
    state.beads = Arc::new(Beads::new(Some(noting), String::new()));
    let calls = |verb: &str| {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.split(' ').any(|w| w == verb))
            .count()
    };

    let pass = api::spawn_task_issues(state.clone());
    // Its status, then its children.
    for _ in 0..200 {
        if calls("list") >= 2 || calls("close") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    pass.abort();
    assert!(calls("list") >= 2, "the pass did not look for children");
    assert_eq!(calls("close"), 0, "a close Beads would refuse");
    assert_eq!(h.store.open_task_issues(&pid).unwrap().len(), 1);

    let (status, closed) = call(
        &h.app,
        "PATCH",
        &format!("{issues}/{child}"),
        Some(json!({"close": "Done"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    let pass = api::spawn_task_issues(state);
    for _ in 0..200 {
        if h.store.open_task_issues(&pid).unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    pass.abort();
    let (_, now) = call(&h.app, "GET", &format!("{issues}/{parent}"), None).await;
    assert_eq!(now["status"], "closed", "{now}");
}

/// Filing and changing issues through `/v1`: create with a blocker and a
/// parent, edit fields, comment, link and unlink, close with a reason.
#[tokio::test]
async fn issues_are_filed_and_changed_through_the_provider() {
    if !installed() {
        eprintln!("bd or dolt is not installed; skipping the issue writes");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    set_up(&h, &pid).await;
    let issues = format!("/v1/projects/{pid}/issues");

    let (status, bad) = call(&h.app, "POST", &issues, Some(json!({"title": " "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");

    let (status, epic) = call(
        &h.app,
        "POST",
        &issues,
        Some(json!({"title": "Login rework", "issue_type": "epic"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{epic}");
    let epic = epic["id"].as_str().unwrap().to_string();
    let (_, first) = call(&h.app, "POST", &issues, Some(json!({"title": "Schema"}))).await;
    let first = first["id"].as_str().unwrap().to_string();
    let (status, second) = call(
        &h.app,
        "POST",
        &issues,
        Some(json!({
            "title": "Login form",
            "description": "-starts with a dash",
            "issue_type": "bug",
            "priority": 1,
            "labels": ["ui"],
            "blocked_by": [first],
            "parent": epic
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    let id = second["id"].as_str().unwrap().to_string();
    assert_eq!(second["issue_type"], "bug");
    assert_eq!(second["priority"], 1);
    assert_eq!(second["labels"], json!(["ui"]));
    assert_eq!(second["description"], "-starts with a dash");
    assert_eq!(second["blocked"], true);
    assert_eq!(second["blocked_by_issues"][0]["id"], first.as_str());
    assert!(
        second["related_issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == epic.as_str()),
        "{second}"
    );

    let one = format!("{issues}/{id}");
    let (status, bad) = call(&h.app, "PATCH", &one, Some(json!({"status": "closed"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    let (status, changed) = call(
        &h.app,
        "PATCH",
        &one,
        Some(json!({
            "title": "Login form v2",
            "priority": 0,
            "add_labels": ["web"],
            "remove_labels": ["ui"],
            "status": "in_progress",
            "comment": "Seen on Safari"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["title"], "Login form v2");
    assert_eq!(changed["priority"], 0);
    assert_eq!(changed["labels"], json!(["web"]));
    assert_eq!(changed["status"], "in_progress");
    assert_eq!(changed["comments"][0]["text"], "Seen on Safari");

    let (status, unlinked) = call(&h.app, "DELETE", &format!("{one}/links/{first}"), None).await;
    assert_eq!(status, StatusCode::OK, "{unlinked}");
    assert_eq!(unlinked["blocked"], false);
    let (status, linked) = call(
        &h.app,
        "POST",
        &format!("{one}/links"),
        Some(json!({"kind": "blocked_by", "to": first})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["blocked"], true);

    let (status, closed) = call(
        &h.app,
        "PATCH",
        &format!("{issues}/{first}"),
        Some(json!({"close": "Landed in #12"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["status"], "closed");
    // Its blocker closed, so it no longer waits.
    let (_, now) = call(&h.app, "GET", &one, None).await;
    assert_eq!(now["blocked"], false, "{now}");
    let (_, ready) = call(&h.app, "GET", &format!("{issues}?filter=ready"), None).await;
    assert!(
        ready
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == epic.as_str()),
        "{ready}"
    );
    let (status, _) = call(&h.app, "GET", &format!("{issues}/nope-1"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Closing settles the work even while an open issue still blocks it.
    let (_, blocker) = call(&h.app, "POST", &issues, Some(json!({"title": "Later"}))).await;
    let blocker = blocker["id"].as_str().unwrap().to_string();
    call(
        &h.app,
        "POST",
        &format!("{one}/links"),
        Some(json!({"kind": "blocked_by", "to": blocker})),
    )
    .await;
    let (status, done) = call(
        &h.app,
        "PATCH",
        &one,
        Some(json!({"close": "Landed in #13"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "closed");
}

type Shared = Arc<std::sync::Mutex<Vec<Value>>>;

/// A tiny GitHub: one repository whose issues start empty. Returns its
/// URL, its issues and the comments and dependencies posted to them.
async fn github() -> (String, Shared, Shared) {
    use axum::routing::get;
    let issues: Shared = Default::default();
    let posted: Shared = Default::default();
    let (list, add, got, patched) = (
        issues.clone(),
        issues.clone(),
        issues.clone(),
        issues.clone(),
    );
    let posts = posted.clone();
    let app = Router::new()
        .route(
            "/repos/acme/app",
            get(|| async {
                axum::Json(json!({"has_issues": true, "permissions": {"push": true}}))
            }),
        )
        .route(
            "/repos/acme/app/issues",
            get(
                move |q: axum::extract::Query<std::collections::HashMap<String, String>>| {
                    let list = list.clone();
                    async move {
                        let all = list.lock().unwrap().clone();
                        let state = q.get("state").cloned().unwrap_or_default();
                        let page = q.get("page").cloned().unwrap_or_default();
                        let out: Vec<Value> = if page == "1" {
                            all.into_iter()
                                .filter(|i| state == "all" || i["state"] == state.as_str())
                                .collect()
                        } else {
                            vec![]
                        };
                        axum::Json(json!(out))
                    }
                },
            )
            .post(move |axum::Json(b): axum::Json<Value>| {
                let add = add.clone();
                async move {
                    let mut all = add.lock().unwrap();
                    let n = all.len() as u64 + 1;
                    let v = json!({
                        "id": 1000 + n, "number": n, "title": b["title"], "body": b["body"],
                        "state": "open", "assignees": [],
                        "labels": b["labels"].as_array().map(|l| l.iter().map(|n| json!({"name": n})).collect::<Vec<_>>()).unwrap_or_default(),
                        "created_at": "2026-12-11T00:00:00Z", "updated_at": "2026-12-11T00:00:00Z",
                        "html_url": format!("https://github.com/acme/app/issues/{n}")
                    });
                    all.push(v.clone());
                    (StatusCode::CREATED, axum::Json(v))
                }
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}",
            get(move |axum::extract::Path(n): axum::extract::Path<usize>| {
                let issues = got.clone();
                async move {
                    issues
                        .lock()
                        .unwrap()
                        .get(n - 1)
                        .cloned()
                        .map(axum::Json)
                        .ok_or(StatusCode::NOT_FOUND)
                }
            })
            .patch(
                move |axum::extract::Path(n): axum::extract::Path<usize>,
                      axum::Json(b): axum::Json<Value>| {
                    let issues = patched.clone();
                    async move {
                        let mut all = issues.lock().unwrap();
                        let i = all.get_mut(n - 1).ok_or(StatusCode::NOT_FOUND)?;
                        if let Some(s) = b.get("state") {
                            i["state"] = s.clone();
                        }
                        if let Some(l) = b["labels"].as_array() {
                            i["labels"] =
                                json!(l.iter().map(|n| json!({"name": n})).collect::<Vec<_>>());
                        }
                        Ok::<_, StatusCode>(axum::Json(i.clone()))
                    }
                },
            ),
        )
        .route(
            "/repos/acme/app/labels",
            get(|| async {
                axum::Json(json!([
                    {"name": "bug"}, {"name": "enhancement"}, {"name": "mvp"},
                    {"name": "type::feature"}, {"name": "priority::high"},
                    {"name": "status::in_progress"}, {"name": "task"}
                ]))
            }),
        )
        .route(
            "/repos/acme/app/labels/{name}",
            axum::routing::delete({
                let posts = posted.clone();
                move |axum::extract::Path(name): axum::extract::Path<String>| {
                    let posts = posts.clone();
                    async move {
                        posts.lock().unwrap().push(json!({"deleted": name}));
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/{*rest}",
            get(|| async { axum::Json(json!([])) }).post(
                move |axum::extract::Path((n, rest)): axum::extract::Path<(usize, String)>,
                      axum::Json(b): axum::Json<Value>| {
                    let posts = posts.clone();
                    async move {
                        posts
                            .lock()
                            .unwrap()
                            .push(json!({"n": n, "to": rest, "body": b}));
                        (StatusCode::CREATED, axum::Json(json!({})))
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), issues, posted)
}

/// A Project moves its issues to GitHub Issues: the tracker is checked,
/// issues are then read and filed there, and moving away while it holds
/// open issues is refused.
#[tokio::test]
async fn a_project_tracks_its_issues_in_github() {
    let (api, gh, posted) = github().await;
    // SAFETY: the only test in this binary that reads these.
    unsafe {
        std::env::set_var("QUARK_GITHUB_API", &api);
        std::env::set_var("GITHUB_TOKEN", "tok");
    }
    let h = harness_with(false);
    let pid = ready_project(&h).await;
    let uri = format!("/v1/projects/{pid}/issue-tracking");
    let (status, t) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(t, json!({"provider": "builtin"}));

    let (status, e) = call(
        &h.app,
        "PUT",
        &uri,
        Some(json!({"provider": "github", "github": {"repository": "app"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{e}");
    let (status, e) = call(
        &h.app,
        "PUT",
        &uri,
        Some(json!({"provider": "github", "github": {"repository": "acme/missing"}})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{e}");

    // No Beads database here, so nothing has to move.
    let (status, t) = call(
        &h.app,
        "PUT",
        &uri,
        Some(json!({"provider": "github", "github": {"repository": "acme/app.git"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(t["github"]["repository"], "acme/app");
    assert_eq!(t["health"]["ok"], true);
    let (_, checked) = call(&h.app, "POST", &format!("{uri}:check"), None).await;
    assert_eq!(checked["health"]["ok"], true, "{checked}");

    let issues = format!("/v1/projects/{pid}/issues");
    let (status, list) = call(&h.app, "GET", &issues, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!([]));
    let (status, made) = call(
        &h.app,
        "POST",
        &issues,
        Some(json!({"title": "Login breaks"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["id"], "app#1");
    assert_eq!(made["external_ref"], "https://github.com/acme/app/issues/1");

    // Decisions recorded in the tracker: an open decision that blocks
    // app#1 gets a record there, and app#1 is held back until it's answered.
    let (status, t) = call(
        &h.app,
        "PUT",
        &uri,
        Some(json!({"provider": "github", "github": {"repository": "acme/app"}, "decisions": "record"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(t["decisions"], "record");
    let mut ship = hold("ship", "Ship the log page behind a flag?");
    ship.brief.blocks = vec!["app#1".into(), "https://github.com/acme/app/pull/9".into()];
    h.engine.set_holds(vec![ship]);
    h.projector.refresh_all().await.unwrap();
    let (_, open) = call(&h.app, "GET", "/v1/decisions?state=open", None).await;
    let ship = open[0]["id"].as_str().unwrap().to_string();
    api::reconcile_decision_records(&h.state, &pid)
        .await
        .unwrap();
    api::reconcile_decision_records(&h.state, &pid)
        .await
        .unwrap();
    {
        let all = gh.lock().unwrap();
        assert_eq!(all.len(), 2, "one record, made once");
        assert!(all[1]["title"].as_str().unwrap().starts_with("Decision D-"));
        assert!(all[1]["body"]
            .as_str()
            .unwrap()
            .contains("Answer it in Quark"));
    }
    assert!(posted
        .lock()
        .unwrap()
        .iter()
        .any(|p| p["n"] == 1 && p["to"] == "dependencies/blocked_by"));
    let (_, list) = call(&h.app, "GET", &issues, None).await;
    let by_id = |id: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by_id("app#2")["issue_type"], "decision");
    assert_eq!(by_id("app#1")["ready"], false);
    let (status, d) = call(
        &h.app,
        "POST",
        &format!("/v1/decisions/{ship}:answer"),
        Some(json!({"answer": "Behind a flag", "answered_by": "matt"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    api::reconcile_decision_records(&h.state, &pid)
        .await
        .unwrap();
    assert_eq!(gh.lock().unwrap()[1]["state"], "closed");
    assert!(posted
        .lock()
        .unwrap()
        .iter()
        .any(|p| p["n"] == 2 && p["to"] == "comments"));

    // Labels the old per-repo sync wrote read as Quark's, and relabeling
    // turns them into GitHub's own and single names.
    gh.lock().unwrap().push(json!({
        "id": 1003, "number": 3, "title": "Search", "body": "", "state": "closed",
        "labels": [{"name": "type::feature"}, {"name": "priority::high"}, {"name": "mvp"}],
        "assignees": [], "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z",
        "closed_at": "2026-12-11T00:00:00Z",
        "html_url": "https://github.com/acme/app/issues/3"
    }));
    let relabel = format!("{uri}:relabel");
    let (status, r) = call(&h.app, "POST", &relabel, Some(json!({"dry_run": true}))).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let fix = r["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "app#3")
        .unwrap()
        .clone();
    assert_eq!(fix["to"], json!(["enhancement", "P1", "mvp"]));
    assert_eq!(
        r["labels_removed"],
        json!([
            "type::feature",
            "priority::high",
            "status::in_progress",
            "task"
        ])
    );
    assert_eq!(gh.lock().unwrap()[2]["labels"][0]["name"], "type::feature");
    let (status, r) = call(&h.app, "POST", &relabel, Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(
        gh.lock().unwrap()[2]["labels"],
        json!([{"name": "enhancement"}, {"name": "P1"}, {"name": "mvp"}])
    );
    assert!(posted
        .lock()
        .unwrap()
        .iter()
        .any(|p| p["deleted"] == "status::in_progress"));
    let (status, r) = call(&h.app, "POST", &relabel, Some(json!({"dry_run": true}))).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert!(
        r["issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["id"] != "app#3"),
        "{r}"
    );

    let (status, e) = call(&h.app, "PUT", &uri, Some(json!({"provider": "builtin"}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{e}");
    assert_eq!(e["error"]["code"], "issues_to_move");

    if !installed() {
        eprintln!("skipping the migrations: bd or dolt is not installed");
        return;
    }
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{pid}/beads:setup"),
        None,
    )
    .await;
    assert!(status.is_success(), "{status}");
    set_up(&h, &pid).await;
    let migrate = format!("{uri}:migrate");

    // GitHub → built in: a dry run first, then the move.
    let back = json!({"to": {"provider": "builtin"}, "close_source": true});
    let mut dry = back.clone();
    dry["dry_run"] = json!(true);
    let (status, r) = call(&h.app, "POST", &migrate, Some(dry)).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["moved"][0]["from"], "app#1");
    assert_eq!(r["moved"][0]["to"], Value::Null);
    assert_eq!(r["switched"], false);
    let (status, r) = call(&h.app, "POST", &migrate, Some(back)).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["switched"], true);
    let bead_id = r["moved"][0]["to"].as_str().unwrap().to_string();
    assert_eq!(
        bead(&h, &pid, &bead_id)["external_ref"],
        "https://github.com/acme/app/issues/1"
    );
    assert_eq!(gh.lock().unwrap()[0]["state"], "closed");
    let (_, t) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(t["provider"], "builtin");

    // Built in → GitHub: the bead from app#1 reopens it; two new beads are
    // created there, still waiting for each other.
    let (_, a) = call(&h.app, "POST", &issues, Some(json!({"title": "Schema"}))).await;
    let a = a["id"].as_str().unwrap().to_string();
    let (_, b) = call(
        &h.app,
        "POST",
        &issues,
        Some(json!({"title": "Screen", "blocked_by": [a]})),
    )
    .await;
    let b = b["id"].as_str().unwrap().to_string();
    // An epic with open children: the move closes the children first, as
    // Beads won't close a parent whose children are open.
    let (_, epic) = call(
        &h.app,
        "POST",
        &issues,
        Some(json!({"title": "Log page", "issue_type": "epic"})),
    )
    .await;
    let epic = epic["id"].as_str().unwrap().to_string();
    let mut children = Vec::new();
    for t in ["Rows", "Filters", "Export"] {
        let (status, c) = call(
            &h.app,
            "POST",
            &issues,
            Some(json!({"title": t, "parent": epic})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{c}");
        children.push(c["id"].as_str().unwrap().to_string());
    }
    let (status, e) = call(
        &h.app,
        "PATCH",
        &format!("{issues}/{a}"),
        Some(json!({"status": "in_progress"})),
    )
    .await;
    assert!(status.is_success(), "{e}");
    let to_github = json!({"to": {"provider": "github", "github": {"repository": "acme/app"}}});
    let (status, r) = call(&h.app, "POST", &migrate, Some(to_github.clone())).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let moved: std::collections::HashMap<String, (Value, Value)> = r["moved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["from"].as_str().unwrap().to_string(),
                (m["to"].clone(), m["linked"].clone()),
            )
        })
        .collect();
    assert_eq!(moved[&bead_id], (json!("app#1"), json!(true)));
    assert_eq!(moved.len(), 7, "{r}");
    assert_eq!(r["links"], 4, "one waits-for, three parents");
    let a_gh = moved[&a]
        .0
        .as_str()
        .unwrap()
        .trim_start_matches("app#")
        .parse::<usize>()
        .unwrap();
    let b_gh = moved[&b]
        .0
        .as_str()
        .unwrap()
        .trim_start_matches("app#")
        .parse::<usize>()
        .unwrap();
    {
        let all = gh.lock().unwrap();
        assert_eq!(all[0]["state"], "open");
        assert!(all[a_gh - 1]["body"]
            .as_str()
            .unwrap()
            .contains(&format!("Moved from {a}.")));
        assert_eq!(all[a_gh - 1]["labels"], json!([{"name": "in progress"}]));
    }
    assert!(posted
        .lock()
        .unwrap()
        .iter()
        .any(|p| p["n"] == b_gh && p["to"] == "dependencies/blocked_by"));
    for id in [&bead_id, &a, &b, &epic].into_iter().chain(&children) {
        assert_eq!(bead(&h, &pid, id)["status"], "closed", "{id}");
    }
    assert_eq!(
        bead(&h, &pid, &a)["external_ref"],
        format!("https://github.com/acme/app/issues/{a_gh}")
    );
    let (status, e) = call(&h.app, "POST", &migrate, Some(to_github)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{e}");
}

/// A tiny Jira Cloud: project QRK with no issues.
async fn jira() -> String {
    use axum::routing::get;
    let have = json!({"havePermission": true});
    let perms = json!({"permissions": {
        "CREATE_ISSUES": have, "EDIT_ISSUES": have, "TRANSITION_ISSUES": have,
        "LINK_ISSUES": have, "ADD_COMMENTS": have
    }});
    let app = Router::new()
        .route(
            "/rest/api/3/myself",
            get(|| async { axum::Json(json!({"accountId": "a1"})) }),
        )
        .route(
            "/rest/api/3/project/QRK",
            get(|| async { axum::Json(json!({"key": "QRK", "name": "Quark"})) }),
        )
        .route(
            "/rest/api/3/mypermissions",
            get(move || {
                let perms = perms.clone();
                async move { axum::Json(perms) }
            }),
        )
        .route(
            "/rest/api/3/search/jql",
            get(|| async { axum::Json(json!({"issues": [], "isLast": true})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A Project keeps its issues in a Jira project: the site, key and account
/// are checked, and a status mapping can change later without a move.
#[tokio::test]
async fn a_project_tracks_its_issues_in_jira() {
    let site = jira().await;
    // SAFETY: the only test in this binary that reads it.
    unsafe { std::env::set_var("JIRA_API_TOKEN", "tok") };
    let h = harness_with(false);
    let pid = ready_project(&h).await;
    let uri = format!("/v1/projects/{pid}/issue-tracking");
    let to = |key: &str, statuses: Value| json!({"provider": "jira", "jira": {"site": format!("{site}/"), "project": key, "email": "m@acme.io", "statuses": statuses}});
    let (status, e) = call(&h.app, "PUT", &uri, Some(to("NOPE", json!({})))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{e}");
    let (status, t) = call(&h.app, "PUT", &uri, Some(to("qrk", json!({})))).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(t["jira"]["project"], "QRK");
    assert_eq!(t["jira"]["site"], site);
    assert_eq!(t["health"]["ok"], true, "{t}");
    let (status, list) = call(&h.app, "GET", &format!("/v1/projects/{pid}/issues"), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!([]));
    let (status, t) = call(
        &h.app,
        "PUT",
        &uri,
        Some(to("QRK", json!({"in_progress": "In Review"}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(t["jira"]["statuses"]["in_progress"], "In Review");
}

/// A tiny Linear: team ENG with no issues.
async fn linear() -> String {
    use axum::routing::post;
    let app = Router::new().route(
        "/graphql",
        post(|axum::Json(b): axum::Json<Value>| async move {
            let q = b["query"].as_str().unwrap_or_default();
            let data = if q.contains("viewer") {
                json!({"viewer": {"name": "Matt"}})
            } else if q.contains("teams(") {
                let found = b["variables"]["key"] == "ENG";
                json!({"teams": {"nodes": if found { json!([{"id": "t1", "name": "Engineering", "key": "ENG"}]) } else { json!([]) }}})
            } else {
                json!({"issues": {"nodes": [], "pageInfo": {"hasNextPage": false}}})
            };
            axum::Json(json!({ "data": data }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/graphql")
}

/// A Project keeps its issues in a Linear team.
#[tokio::test]
async fn a_project_tracks_its_issues_in_linear() {
    let api = linear().await;
    // SAFETY: the only test in this binary that reads these.
    unsafe {
        std::env::set_var("QUARK_LINEAR_API", &api);
        std::env::set_var("LINEAR_API_KEY", "lin_api_x");
    }
    let h = harness_with(false);
    let pid = ready_project(&h).await;
    let uri = format!("/v1/projects/{pid}/issue-tracking");
    let to = |team: &str| json!({"provider": "linear", "linear": {"team": team}});
    let (status, e) = call(&h.app, "PUT", &uri, Some(to("OPS"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{e}");
    let (status, t) = call(&h.app, "PUT", &uri, Some(to("eng"))).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(t["linear"]["team"], "ENG");
    assert_eq!(
        t["health"]["message"],
        "Quark can read and write the issues in Engineering (ENG) as Matt."
    );
    let (status, list) = call(&h.app, "GET", &format!("/v1/projects/{pid}/issues"), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!([]));

    // Linear calls the Project's webhook, signed with its hook secret.
    let event = br#"{"action":"update","type":"Issue"}"#;
    let post = |sig: Option<String>| {
        let mut req = Request::builder()
            .method("POST")
            .uri(format!("/v1/hooks/issues/{pid}"))
            .header("content-type", "application/json");
        if let Some(sig) = sig {
            req = req.header("linear-signature", sig);
        }
        h.app
            .clone()
            .oneshot(req.body(Body::from(&event[..])).unwrap())
    };
    let sign = |secret: &str| {
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(event);
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    // No hook made yet: nothing is here.
    let res = post(Some(sign("guess"))).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let (status, hook) = call(&h.app, "POST", &format!("{uri}:hook"), None).await;
    assert_eq!(status, StatusCode::OK, "{hook}");
    assert_eq!(hook["path"], format!("/v1/hooks/issues/{pid}"));
    assert!(hook["how"].as_str().unwrap().contains("ENG team"), "{hook}");
    let secret = hook["secret"].as_str().unwrap();
    assert_eq!(secret.len(), 64);
    assert_eq!(post(None).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(
        post(Some(sign("guess"))).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let tracker_changes = || {
        h.store
            .events_after(0, 10_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type.as_str() == "beads.changed" && e.payload["op"] == "tracker")
            .count()
    };
    let before = tracker_changes();
    assert_eq!(
        post(Some(sign(secret))).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(tracker_changes(), before + 1, "the hook announces a change");
}
