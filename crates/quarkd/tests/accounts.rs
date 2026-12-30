//! Accounts and pools per harness, with per-account quota (ADR-11).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::{AgentConfig, EventType, TaskKind, TaskState};
use quarkd::accounts::{Accounts, Holder, StubQuota};
use quarkd::api::{self, AppState};
use quarkd::engine::{EngineTask, FleetSnapshot, StubEngine, StubWrite, TaskControl};
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::secrets::{MemorySecrets, SecretStore};
use quarkd::store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Setup {
    dir: tempfile::TempDir,
    app: Router,
    store: Arc<Store>,
    engine: Arc<StubEngine>,
    quota: Arc<StubQuota>,
    secrets: Arc<MemorySecrets>,
    accounts: Arc<Accounts>,
    projector: Projector,
}

impl Setup {
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// A config directory for another Claude account, logged in.
    fn claude_dir(&self, name: &str) -> String {
        let d = self.dir.path().join("accounts").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".credentials.json"), "{}").unwrap();
        d.to_string_lossy().into_owned()
    }
}

fn exe(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Claude Code installed and logged in on a fake machine; the engine
/// carries `forwarded` account variables.
fn setup_with(forwarded: &'static [&'static str]) -> Setup {
    let quota = Arc::new(StubQuota::new());
    let (dir, app, store, engine, accounts, secrets, projector) = build(forwarded, quota.clone());
    Setup {
        projector,
        dir,
        app,
        store,
        engine,
        quota,
        secrets,
        accounts,
    }
}

/// A setup whose quota reader is held by the test, so reads can be
/// held and released in a chosen order.
struct Gated {
    dir: tempfile::TempDir,
    store: Arc<Store>,
    accounts: Arc<Accounts>,
    gate: Arc<GateQuota>,
}

fn setup_gated(forwarded: &'static [&'static str]) -> Gated {
    let gate = Arc::new(GateQuota::new());
    let (dir, _app, store, _engine, accounts, _secrets, _projector) =
        build(forwarded, gate.clone());
    Gated {
        dir,
        store,
        accounts,
        gate,
    }
}

#[allow(clippy::type_complexity)]
fn build(
    forwarded: &'static [&'static str],
    quota: Arc<dyn quarkd::accounts::QuotaReader>,
) -> (
    tempfile::TempDir,
    Router,
    Arc<Store>,
    Arc<StubEngine>,
    Arc<Accounts>,
    Arc<MemorySecrets>,
    Projector,
) {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let home = dir.path().join("home");
    exe(&bin.join("claude"), "echo '2.1.200 (Claude Code)'");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude/.credentials.json"), "{}").unwrap();
    let env = HostEnv {
        path: Some(bin.into_os_string()),
        home: Some(home.clone()),
        vars: HashMap::new(),
        ..Default::default()
    };
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(StubEngine::new());
    let harnesses = Arc::new(HarnessRegistry::new(quarkd::harness::builtin(), env));
    let secrets = Arc::new(MemorySecrets::new());
    let accounts = Arc::new(
        Accounts::new(store.clone(), harnesses.clone(), quota, forwarded)
            .with_secrets(secrets.clone()),
    );
    let app = api::router(AppState {
        store: store.clone(),
        engine: engine.clone(),
        harnesses,
        accounts: accounts.clone(),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(dir.path().join("quark-home")),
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
    let projector =
        Projector::new(store.clone(), engine.clone()).with_session_roots(Default::default());
    (dir, app, store, engine, accounts, secrets, projector)
}

fn setup() -> Setup {
    setup_with(&["CLAUDE_CONFIG_DIR"])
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

async fn add(s: &Setup, body: Value) -> Value {
    let (status, account) = call(&s.app, "POST", "/v1/accounts", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{account}");
    account
}

/// A schema-5 report with one window.
fn reading(provider: &str, remaining: f64) -> Result<String, String> {
    Ok(json!({
        "schemaVersion": 5,
        "providers": [{
            "provider": provider,
            "plan": "max",
            "windows": [{"id": "five_hour", "label": "session", "kind": "session",
                         "resetsAt": "2026-10-03T02:00:00.000Z", "percentRemaining": remaining}],
            "state": {"status": "fresh", "stale": false}
        }]
    })
    .to_string())
}

/// A quota reader the test holds and releases per read: the first
/// `count` reads of a held key wait until released, then answer with a
/// reading that rises with how many reads of that key have started
/// (20, then 80). Later reads answer at once.
#[derive(Default)]
struct GateQuota {
    /// How many of the first reads of each key wait.
    held: std::sync::Mutex<std::collections::HashMap<String, usize>>,
    /// How many of those have been released.
    released: std::sync::Mutex<std::collections::HashMap<String, usize>>,
    notify: tokio::sync::Notify,
    calls: std::sync::Mutex<std::collections::HashMap<String, usize>>,
}

impl GateQuota {
    fn new() -> Self {
        Self::default()
    }

    fn hold(&self, key: &str, count: usize) {
        self.held.lock().unwrap().insert(key.into(), count);
    }

    /// Releases the first `upto` reads of `key`.
    async fn release_upto(&self, key: &str, upto: usize) {
        let mut released = self.released.lock().unwrap();
        *released.entry(key.into()).or_default() = (*released.get(key).unwrap_or(&0)).max(upto);
        self.notify.notify_waiters();
    }

    /// Waits until at least `n` reads of `key` have started.
    async fn wait_started(&self, key: &str, n: usize) {
        loop {
            if self
                .calls
                .lock()
                .unwrap()
                .get(key)
                .is_some_and(|started| *started >= n)
            {
                return;
            }
            self.notify.notified().await;
        }
    }
}

#[async_trait::async_trait]
impl quarkd::accounts::QuotaReader for GateQuota {
    async fn read(
        &self,
        _provider: &str,
        _env_var: &str,
        _config_dir: &Path,
        _default: bool,
    ) -> Result<String, String> {
        Err("no reading".into())
    }

    async fn read_key(&self, provider: &str, key: &str) -> Result<String, String> {
        let n = {
            let mut calls = self.calls.lock().unwrap();
            let n = calls.entry(key.into()).or_default();
            *n += 1;
            *n
        };
        self.notify.notify_waiters();
        if n <= self.held.lock().unwrap().get(key).copied().unwrap_or(0) {
            while self.released.lock().unwrap().get(key).copied().unwrap_or(0) < n {
                self.notify.notified().await;
            }
        }
        Ok(json!({
            "schemaVersion": 5,
            "providers": [{
                "provider": provider,
                "state": {"status": "fresh"},
                "quotaSemantics": {"status": "known", "effectiveAvailability": [
                    {"scope": "all_models", "status": "known",
                     "effectivePercentRemaining": if n == 1 { 20.0 } else { 80.0 }}]},
                "bob": {"allowanceCoins": 3000, "periodEnd": "2026-11-01T00:00:00Z"}
            }]
        })
        .to_string())
    }
}

#[tokio::test]
async fn quota_reads_store_in_start_order_not_finish_order() {
    let s = setup_gated(&[
        "CLAUDE_CONFIG_DIR",
        "QUARK_SECRET_BOB_API_KEY",
        "BOBSHELL_API_KEY",
        "BOB_TEAM_ID",
    ]);
    exe(&s.dir.path().join("bin/bob"), "echo 2.0.8");
    // Created directly, so no detached refresh starts a read of its
    // own: the only reads are the ones this test starts.
    let create_bob = |key: &'static str| {
        let accounts = s.accounts.clone();
        async move {
            accounts
                .create(
                    serde_json::from_value(json!({
                        "harness": "bob", "api_key": key, "team_id": "team-7",
                        "pools": ["bob"]
                    }))
                    .unwrap(),
                )
                .await
                .unwrap()
                .id
        }
    };
    let refresh = |id: String| {
        let accounts = s.accounts.clone();
        tokio::spawn(async move { accounts.refresh_quota(Some(&id)).await })
    };
    let stored = |id: &str| {
        let accounts = s.accounts.clone();
        let id = id.to_string();
        async move { accounts.get(&id).await.unwrap().quota.remaining_percent }
    };

    // A slow first read of an account does not hold up a second read of
    // the same account, and when the older read ends last its reading
    // does not replace the newer one.
    const KEY: &str = "bob_ak_one1";
    let id = create_bob(KEY).await;
    s.gate.hold(KEY, 1);
    let older = refresh(id.clone());
    s.gate.wait_started(KEY, 1).await;
    let newer = refresh(id.clone());
    newer.await.unwrap().unwrap();
    assert_eq!(stored(&id).await, Some(80.0));
    assert!(
        !older.is_finished(),
        "the older read must still be held while the newer one finished"
    );
    s.gate.release_upto(KEY, 1).await;
    older.await.unwrap().unwrap();
    assert_eq!(
        stored(&id).await,
        Some(80.0),
        "the older read must not replace the newer one"
    );

    // Both reads overlap: the older, released first, is stored (20),
    // and then the newer, released second, replaces it (80).
    const KEY2: &str = "bob_ak_two2";
    let id2 = create_bob(KEY2).await;
    s.gate.hold(KEY2, 2);
    let older = refresh(id2.clone());
    s.gate.wait_started(KEY2, 1).await;
    let newer = refresh(id2.clone());
    s.gate.wait_started(KEY2, 2).await;
    s.gate.release_upto(KEY2, 1).await;
    older.await.unwrap().unwrap();
    assert_eq!(stored(&id2).await, Some(20.0));
    s.gate.release_upto(KEY2, 2).await;
    newer.await.unwrap().unwrap();
    assert_eq!(stored(&id2).await, Some(80.0));

    // Removing an account while its read runs is not an error, and the
    // read stores nothing for the account that is gone.
    const KEY3: &str = "bob_ak_thr3";
    let id3 = create_bob(KEY3).await;
    s.gate.hold(KEY3, 1);
    let in_flight = refresh(id3.clone());
    s.gate.wait_started(KEY3, 1).await;
    s.accounts.delete(&id3).await.unwrap();
    s.gate.release_upto(KEY3, 1).await;
    in_flight.await.unwrap().unwrap();
    assert_eq!(s.store.account_quota(&id3).unwrap(), None);
}

fn quota_events(store: &Store) -> Vec<Value> {
    store
        .events_after(0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == EventType::AccountQuotaChanged)
        .map(|e| e.payload)
        .collect()
}

#[tokio::test]
async fn lists_adds_updates_and_removes_accounts() {
    let s = setup();

    // The installed harness's default account is there from the start.
    let (status, list) = call(&s.app, "GET", "/v1/accounts", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let default = &list[0];
    assert_eq!(default["id"], "default-claude-code");
    assert_eq!(default["harness"], "claude-code");
    assert_eq!(default["default"], true);
    assert_eq!(
        default["config_dir"],
        s.home().join(".claude").to_str().unwrap()
    );
    assert_eq!(default["health"]["state"], "configured");
    assert_eq!(default["quota"]["state"], "pending");

    let work = s.claude_dir("claude-work");
    let added = add(
        &s,
        json!({"harness": "claude-code", "config_dir": format!("{work}/"), "pools": ["max", "max"]}),
    )
    .await;
    let id = added["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("acc_"), "{id}");
    assert_eq!(added["label"], "claude-work");
    assert_eq!(added["config_dir"], work.as_str());
    assert_eq!(added["pools"], json!(["max"]));
    assert_eq!(added["health"]["state"], "configured");
    assert_eq!(added["launchable"], true);
    assert_eq!(added["active_tasks"], 0);

    // A directory without a login is not known to be logged in.
    let fresh = s.dir.path().join("accounts/fresh");
    let fresh = add(
        &s,
        json!({"harness": "claude-code", "label": "Fresh", "config_dir": fresh}),
    )
    .await;
    assert_eq!(fresh["health"]["state"], "unknown");

    let (_, list) = call(&s.app, "GET", "/v1/accounts?harness=claude-code", None).await;
    let ids: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "default-claude-code",
            id.as_str(),
            fresh["id"].as_str().unwrap()
        ]
    );
    let (_, none) = call(&s.app, "GET", "/v1/accounts?harness=codex", None).await;
    assert_eq!(none, json!([]));

    for (body, want) in [
        (
            json!({"harness": "claude-code", "config_dir": work}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"harness": "claude-code", "config_dir": s.home().join(".claude")}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"harness": "claude-code", "config_dir": "relative/dir"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"harness": "gemini", "config_dir": "/tmp/gemini"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"harness": "nope", "config_dir": "/tmp/x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"harness": "claude-code", "config_dir": "/tmp/y", "pools": ["Not A Pool"]}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, err) = call(&s.app, "POST", "/v1/accounts", Some(body.clone())).await;
        assert_eq!(status, want, "{body}: {err}");
        assert!(err["error"]["code"].is_string(), "{err}");
    }

    let (status, patched) = call(
        &s.app,
        "PATCH",
        &format!("/v1/accounts/{id}"),
        Some(json!({"label": "Work", "pools": ["max", "batch"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["label"], "Work");
    assert_eq!(patched["pools"], json!(["batch", "max"]));

    // A default account can join pools but keeps its label and stays.
    let (status, d) = call(
        &s.app,
        "PATCH",
        "/v1/accounts/default-claude-code",
        Some(json!({"pools": ["max"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["pools"], json!(["max"]));
    let (status, _) = call(
        &s.app,
        "PATCH",
        "/v1/accounts/default-claude-code",
        Some(json!({"label": "Mine"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&s.app, "DELETE", "/v1/accounts/default-claude-code", None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = call(&s.app, "DELETE", &format!("/v1/accounts/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&s.app, "GET", &format!("/v1/accounts/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&s.app, "DELETE", &format!("/v1/accounts/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_keychain_grant_reads_the_account_again() {
    let s = setup();
    let work = s.claude_dir("claude-work");
    let added = add(&s, json!({"harness": "claude-code", "config_dir": work})).await;
    let id = added["id"].as_str().unwrap().to_string();
    s.quota.set(&work, reading("claude", 70.0));

    let path = format!("/v1/accounts/{id}/keychain-grant");
    let (status, account) = call(&s.app, "POST", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{account}");
    assert_eq!(account["quota"]["remaining_percent"], 70.0);
    assert!(s
        .quota
        .calls()
        .iter()
        .any(|(_, v, d, def)| v == "CLAUDE_CONFIG_DIR" && d.as_path() == Path::new(&work) && !def));

    let (status, _) = call(&s.app, "POST", "/v1/accounts/acc_nope/keychain-grant", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn quota_is_read_once_per_account_and_changes_stream() {
    let s = setup();
    let work = s.claude_dir("claude-work");
    let default_dir = s.home().join(".claude");
    s.quota.set(&default_dir, reading("claude", 40.0));
    s.quota.set(&work, reading("claude", 90.0));
    let added = add(&s, json!({"harness": "claude-code", "config_dir": work})).await;
    let id = added["id"].as_str().unwrap().to_string();

    // Adding an account reads its quota in the background.
    for _ in 0..200 {
        if !quota_events(&s.store).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let events = quota_events(&s.store);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["account_id"], id.as_str());
    assert_eq!(events[0]["quota"]["remaining_percent"], 90.0);

    let (status, list) = call(&s.app, "GET", "/v1/accounts?refresh=true", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["quota"]["state"], "known");
    assert_eq!(list[0]["quota"]["remaining_percent"], 40.0);
    assert_eq!(list[0]["quota"]["plan"], "max");
    assert_eq!(list[0]["quota"]["windows"][0]["label"], "session");
    assert!(list[0]["quota"]["checked_at"].is_string());
    assert_eq!(list[1]["quota"]["remaining_percent"], 90.0);

    // One read per account, pointed at its own directory; the default
    // account's leaves the variable alone.
    let calls = s.quota.calls();
    let reads: Vec<_> = calls
        .iter()
        .map(|(p, v, d, def)| (p.as_str(), v.as_str(), d.clone(), *def))
        .collect();
    assert_eq!(
        reads,
        [
            ("claude", "CLAUDE_CONFIG_DIR", PathBuf::from(&work), false),
            ("claude", "CLAUDE_CONFIG_DIR", default_dir.clone(), true),
            ("claude", "CLAUDE_CONFIG_DIR", PathBuf::from(&work), false),
        ]
    );
    // The default account's first reading and nothing for the unchanged one.
    assert_eq!(quota_events(&s.store).len(), 2);

    // An unchanged reading emits nothing; a change does.
    s.accounts.refresh_quota(None).await.unwrap();
    assert_eq!(quota_events(&s.store).len(), 2);
    s.quota.set(&work, reading("claude", 0.0));
    s.quota.set(
        &default_dir,
        Err("the claude quota read timed out after 60s".into()),
    );
    s.accounts.refresh_quota(None).await.unwrap();
    let events = quota_events(&s.store);
    assert_eq!(events.len(), 4);
    // Accounts are read side by side, so either reading can land first.
    let of = |account: &str| {
        let mut new = events[2..].iter();
        new.find(|e| e["account_id"] == account).unwrap()
    };
    let default = of("default-claude-code");
    // A read that did not finish keeps the last reading, saying why.
    assert_eq!(default["quota"]["state"], "known");
    assert_eq!(default["quota"]["remaining_percent"], 40.0);
    assert_eq!(
        default["quota"]["detail"],
        "Showing the last reading; the latest read failed: the claude quota read timed out after 60s"
    );
    assert_eq!(of(&id)["quota"]["remaining_percent"], 0.0);
}

fn agent(pool: Option<&str>) -> AgentConfig {
    AgentConfig {
        harness: "claude-code".into(),
        model: None,
        effort: None,
        pool: pool.map(Into::into),
    }
}

fn engine_task(id: &str, harness: &str, state: TaskState) -> EngineTask {
    EngineTask {
        id: id.into(),
        title: id.into(),
        kind: Some(TaskKind::Ship),
        state,
        state_note: None,
        state_source: None,
        harness: Some(harness.into()),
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
    }
}

async fn project(s: &Setup, name: &str) -> String {
    let ws = s.dir.path().join("ws").join(name);
    std::fs::create_dir_all(&ws).unwrap();
    let (status, p) = call(
        &s.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": name, "workspace_path": ws})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{p}");
    p["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn pools_are_balanced_across_tasks_and_sticky_within_one() {
    let s = setup();
    let a = s.claude_dir("a");
    let b = s.claude_dir("b");
    let acc_a = add(
        &s,
        json!({"harness": "claude-code", "config_dir": a, "pools": ["max"]}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let acc_b = add(
        &s,
        json!({"harness": "claude-code", "config_dir": b, "pools": ["max"]}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    // More quota left breaks a tie in running tasks.
    s.quota.set(&a, reading("claude", 20.0));
    s.quota.set(&b, reading("claude", 70.0));
    s.accounts.refresh_quota(None).await.unwrap();

    let p1 = project(&s, "one").await;
    let p2 = project(&s, "two").await;
    let p3 = project(&s, "three").await;
    let lease = |p: &str| {
        let p = p.to_string();
        let accounts = s.accounts.clone();
        async move {
            accounts
                .lease(&Holder::Coordinator(p), &agent(Some("max")))
                .await
                .unwrap()
                .unwrap()
        }
    };
    let l1 = lease(&p1).await;
    assert_eq!(l1.account_id, acc_b);
    assert_eq!(l1.env, [("CLAUDE_CONFIG_DIR".to_string(), b.clone())]);
    // Balanced: the other account is now the least busy.
    let l2 = lease(&p2).await;
    assert_eq!(l2.account_id, acc_a);
    // Sticky: the same holder keeps its account.
    assert_eq!(lease(&p1).await.account_id, acc_b);
    // A tie again goes to the account with more quota.
    assert_eq!(lease(&p3).await.account_id, acc_b);

    // An account out of quota is skipped.
    s.quota.set(&b, reading("claude", 0.0));
    s.accounts.refresh_quota(None).await.unwrap();
    let p4 = project(&s, "four").await;
    assert_eq!(lease(&p4).await.account_id, acc_a);

    // Without a pool, the default account and the ambient environment.
    let p5 = project(&s, "five").await;
    let l5 = s
        .accounts
        .lease(&Holder::Coordinator(p5), &agent(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l5.account_id, "default-claude-code");
    assert!(l5.env.is_empty());

    // An empty or unknown pool is refused.
    let err = s
        .accounts
        .lease(&Holder::Coordinator(p1.clone()), &agent(Some("nope")))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("pool `nope`"), "{err}");

    let (_, list) = call(&s.app, "GET", "/v1/accounts", None).await;
    let busy: HashMap<_, _> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["id"].as_str().unwrap().to_string(),
                a["active_tasks"].clone(),
            )
        })
        .collect();
    assert_eq!(busy[&acc_a], 2);
    assert_eq!(busy[&acc_b], 2);
    assert_eq!(busy["default-claude-code"], 1);

    // An account in use cannot be removed.
    let (status, _) = call(&s.app, "DELETE", &format!("/v1/accounts/{acc_a}"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn tasks_record_their_account_and_relaunch_under_it() {
    let s = setup();
    let work = s.claude_dir("work");
    let acc = add(
        &s,
        json!({"harness": "claude-code", "config_dir": work, "pools": ["max"]}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid = project(&s, "quark").await;
    // The coordinator runs under the added account.
    s.accounts
        .lease(&Holder::Coordinator(pid.clone()), &agent(Some("max")))
        .await
        .unwrap();

    // Workers it starts inherit it; a worker of another harness runs under
    // that harness's default account.
    s.engine.set_snapshot(FleetSnapshot {
        tasks: vec![
            engine_task("fix-login", "claude", TaskState::Running),
            engine_task("port-ui", "codex", TaskState::Running),
            engine_task("try-gemini", "gemini", TaskState::Running),
        ],
    });
    s.projector.refresh_all().await.unwrap();
    let (_, tasks) = call(&s.app, "GET", &format!("/v1/projects/{pid}/tasks"), None).await;
    let account_of = |engine: &str| {
        tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["title"] == engine)
            .unwrap()["account_id"]
            .clone()
    };
    assert_eq!(account_of("fix-login"), acc.as_str());
    assert_eq!(account_of("port-ui"), "default-codex");
    assert_eq!(account_of("try-gemini"), Value::Null);
    let tid = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "fix-login")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // A relaunch keeps the task's account and passes it to the engine.
    let (status, _) = call(&s.app, "POST", &format!("/v1/tasks/{tid}:relaunch"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let StubWrite::Control {
        action: TaskControl::Relaunch { account_env, .. },
        ..
    } = s.engine.writes().last().unwrap().clone()
    else {
        panic!("expected a relaunch");
    };
    assert_eq!(
        account_env,
        [("CLAUDE_CONFIG_DIR".to_string(), work.clone())]
    );

    // On another harness without a pool: that harness's default account.
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("/v1/tasks/{tid}:relaunch"),
        Some(json!({"harness": "codex"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, task) = call(&s.app, "GET", &format!("/v1/tasks/{tid}"), None).await;
    assert_eq!(task["account_id"], "default-codex");
    let StubWrite::Control {
        action: TaskControl::Relaunch { account_env, .. },
        ..
    } = s.engine.writes().last().unwrap().clone()
    else {
        panic!("expected a relaunch");
    };
    assert!(account_env.is_empty());
}

#[tokio::test]
async fn harnesses_the_engine_cannot_switch_use_only_their_default() {
    // The engine carries only Claude's variable, like firstmate today.
    let s = setup_with(&["CLAUDE_CONFIG_DIR"]);
    let codex = s.dir.path().join("accounts/codex-work");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(codex.join("auth.json"), "{}").unwrap();
    let added = add(
        &s,
        json!({"harness": "codex", "config_dir": codex, "pools": ["codex-pool"]}),
    )
    .await;
    assert_eq!(added["launchable"], false);
    assert_eq!(added["health"]["state"], "configured");
    let pid = project(&s, "quark").await;
    let err = s
        .accounts
        .lease(
            &Holder::Coordinator(pid),
            &AgentConfig {
                harness: "codex".into(),
                model: None,
                effort: None,
                pool: Some("codex-pool".into()),
            },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no account in pool"), "{err}");

    // A harness with no accounts at all cannot name a pool.
    let (status, v) = call(
        &s.app,
        "POST",
        "/v1/harnesses:validate",
        Some(json!({"config": {"harness": "gemini", "pool": "max"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["errors"][0]["code"], "pool_unsupported");
}

#[tokio::test]
async fn a_project_coordinator_starts_under_its_pool() {
    let s = setup();
    let work = s.claude_dir("work");
    add(
        &s,
        json!({"harness": "claude-code", "config_dir": work, "pools": ["max"]}),
    )
    .await;

    // A pool with no accounts of the harness is refused up front.
    let (status, err) = call(
        &s.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Quark",
            "repos": [{"url": "https://github.com/quark-systems/quark.git"}],
            "agent_config": {"harness": "claude-code", "pool": "batch"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    let (status, p) = call(
        &s.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Quark",
            "repos": [{"url": "https://github.com/quark-systems/quark.git"}],
            "agent_config": {"harness": "claude-code", "pool": "max"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{p}");
    let id = p["id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        let (_, p) = call(&s.app, "GET", &format!("/v1/projects/{id}"), None).await;
        if p["status"] != "provisioning" {
            assert_eq!(p["status"], "ready", "{p}");
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let start = s
        .engine
        .writes()
        .into_iter()
        .find_map(|w| match w {
            StubWrite::StartCoordinator { account_env, .. } => Some(account_env),
            _ => None,
        })
        .expect("coordinator started");
    // The pool's only account, carried to the engine's spawn beside the
    // Project's Beads database.
    assert_eq!(start[0], ("CLAUDE_CONFIG_DIR".to_string(), work.clone()));
    assert_eq!(start[1].0, "BEADS_DIR");
    let (_, list) = call(&s.app, "GET", "/v1/accounts", None).await;
    assert_eq!(list[1]["active_tasks"], 1, "{list}");
}

#[tokio::test]
async fn single_account_harnesses_list_their_default_login_with_quota() {
    let s = setup();
    let bin = s.dir.path().join("bin");
    exe(&bin.join("bob"), "echo 2.0.8");
    exe(&bin.join("kiro-cli"), "echo 'kiro-cli 2.1.0'");
    let bob_dir = s.home().join(".bob");
    std::fs::create_dir_all(bob_dir.join("settings")).unwrap();
    std::fs::write(bob_dir.join("settings/auth-secrets.json"), "{}").unwrap();
    // quarkd's own readings, as `quark_dispatch::local` prints them.
    s.quota.set(
        s.home().join(".kiro"),
        Ok(json!({
            "schemaVersion": 5,
            "providers": [{
                "provider": "kiro",
                "state": {"status": "fresh"},
                "quotaSemantics": {"status": "known", "effectiveAvailability": [
                    {"scope": "all_models", "status": "known", "effectivePercentRemaining": 62.5}]},
                "kiro": {"plan": "KIRO PRO", "resetsAt": "2026-11-01T00:00:00Z"}
            }]
        })
        .to_string()),
    );
    s.quota.set(
        &bob_dir,
        Ok(json!({
            "schemaVersion": 5,
            "providers": [{
                "provider": "bob",
                "state": {"status": "unknown"},
                "quotaSemantics": {"status": "unknown", "effectiveAvailability": []},
                "bob": {"reason": "no anchor recorded", "allowanceCoins": 1500}
            }]
        })
        .to_string()),
    );

    let (_, list) = call(&s.app, "GET", "/v1/accounts?refresh=true", None).await;
    let by_id = |id: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id)
            .unwrap_or_else(|| panic!("no {id} in {list}"))
            .clone()
    };
    let bob = by_id("default-bob");
    assert_eq!(bob["default"], true);
    assert_eq!(bob["launchable"], true);
    assert_eq!(bob["config_dir"], bob_dir.to_str().unwrap());
    assert_eq!(bob["health"]["state"], "configured");
    assert_eq!(bob["quota"]["state"], "unavailable");
    assert_eq!(bob["quota"]["detail"], "no anchor recorded");
    assert_eq!(bob["quota"]["plan"], "1500 Bobcoins a month");
    let kiro = by_id("default-kiro");
    assert_eq!(kiro["config_dir"], s.home().join(".kiro").to_str().unwrap());
    assert_eq!(kiro["quota"]["state"], "known");
    assert_eq!(kiro["quota"]["remaining_percent"], 62.5);
    assert_eq!(kiro["quota"]["plan"], "KIRO PRO");
    assert_eq!(
        kiro["quota"]["windows"][0]["resets_at"],
        "2026-11-01T00:00:00Z"
    );

    let reads: Vec<_> = s
        .quota
        .calls()
        .into_iter()
        .filter(|(p, ..)| p == "bob" || p == "kiro")
        .collect();
    assert_eq!(
        reads,
        [
            ("bob".into(), "".into(), bob_dir.clone(), true),
            ("kiro".into(), "".into(), s.home().join(".kiro"), true),
        ]
    );

    // Only the default login: no more accounts, and no pool to pick from.
    let (status, err) = call(
        &s.app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "bob", "config_dir": s.dir.path().join("bob2")})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    let pool = s.accounts.pool_accounts("bob", None).await.unwrap();
    assert_eq!(pool.len(), 1);
    assert!(pool[0].default && pool[0].ready && pool[0].env.is_empty());
}

#[tokio::test]
async fn bob_takes_more_accounts_as_api_keys_kept_out_of_the_database() {
    let s = setup_with(&[
        "CLAUDE_CONFIG_DIR",
        "QUARK_SECRET_BOB_API_KEY",
        "BOBSHELL_API_KEY",
        "BOB_TEAM_ID",
    ]);
    exe(&s.dir.path().join("bin/bob"), "echo 2.0.8");
    const KEY: &str = "bob_ak_secret1234";
    s.quota.set(
        format!("key:{KEY}"),
        Ok(json!({
            "schemaVersion": 5,
            "providers": [{
                "provider": "bob",
                "state": {"status": "fresh"},
                "quotaSemantics": {"status": "known", "effectiveAvailability": [
                    {"scope": "all_models", "status": "known", "effectivePercentRemaining": 80}]},
                "bob": {"allowanceCoins": 3000, "periodEnd": "2026-11-01T00:00:00Z"}
            }]
        })
        .to_string()),
    );

    // A directory is not a Bob account, and a key is not a Claude one.
    let (status, _) = call(
        &s.app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "bob", "config_dir": s.dir.path().join("b")})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &s.app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "gemini", "api_key": KEY})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let added = add(
        &s,
        json!({"harness": "bob", "api_key": KEY, "team_id": "team-7", "pools": ["bob"]}),
    )
    .await;
    let id = added["id"].as_str().unwrap().to_string();
    assert!(!added.to_string().contains(KEY), "{added}");
    assert_eq!(added["api_key"], true);
    assert_eq!(added["team_id"], "team-7");
    assert_eq!(added["config_dir"], Value::Null);
    assert_eq!(added["label"], "API key …1234");
    assert_eq!(added["launchable"], true);
    assert_eq!(added["health"]["state"], "configured");
    let service = format!("quark/accounts/{id}");
    assert_eq!(s.secrets.services(), std::slice::from_ref(&service));
    let rows = s.store.account_rows().unwrap();
    assert!(rows.iter().all(|r| !r.config_dir.contains(KEY)), "{rows:?}");

    // Its quota is read with its own key.
    s.accounts.refresh_quota(Some(&id)).await.unwrap();
    let account = s.accounts.get(&id).await.unwrap();
    assert_eq!(account.quota.remaining_percent, Some(80.0));
    assert_eq!(account.quota.plan.as_deref(), Some("3000 Bobcoins a month"));

    // A pool runs under it with a reference to the key, never the key.
    let pid = project(&s, "quark").await;
    let lease = s
        .accounts
        .lease(
            &Holder::Coordinator(pid.clone()),
            &AgentConfig {
                harness: "bob".into(),
                model: None,
                effort: None,
                pool: Some("bob".into()),
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.account_id, id);
    assert_eq!(
        lease.env,
        [
            (
                "QUARK_SECRET_BOB_API_KEY".to_string(),
                format!("keychain:{service}")
            ),
            ("BOBSHELL_API_KEY".to_string(), String::new()),
            ("BOB_TEAM_ID".to_string(), "team-7".to_string()),
        ]
    );

    // Removing it, once nothing runs under it, removes its key too.
    s.store.set_coordinator_account(&pid, None).unwrap();
    let (status, _) = call(&s.app, "DELETE", &format!("/v1/accounts/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(s.secrets.services().is_empty());
}

#[tokio::test]
async fn a_default_account_signs_in_with_a_kept_key() {
    let s = setup_with(&["CLAUDE_CONFIG_DIR", "QUARK_SECRET_KIRO_API_KEY"]);
    exe(&s.dir.path().join("bin/kiro-cli"), "echo 1.20.0");
    exe(&s.dir.path().join("bin/gemini"), "echo 0.40.0");
    const KEY: &str = "ksk_secret9876";
    let kiro = |pct: f64| {
        Ok(json!({
            "schemaVersion": 5,
            "providers": [{
                "provider": "kiro",
                "state": {"status": "fresh"},
                "quotaSemantics": {"status": "known", "effectiveAvailability": [
                    {"scope": "all_models", "status": "known", "effectivePercentRemaining": pct}]},
                "kiro": {"usedCredits": 10, "planCredits": 1000}
            }]
        })
        .to_string())
    };
    s.quota.set(format!("key:{KEY}"), kiro(70.0));

    // Without one, the login is whatever quarkd's environment has.
    let before = s.accounts.get("default-kiro").await.unwrap();
    assert!(!before.api_key);
    assert_eq!(before.health.state, quark_systems::AuthState::Unknown);
    assert!(s
        .accounts
        .pool_accounts("kiro", None)
        .await
        .unwrap()
        .iter()
        .all(|a| a.env.is_empty()));

    // Only a default account of a key harness takes one.
    let (status, _) = call(
        &s.app,
        "PUT",
        "/v1/accounts/default-gemini/key",
        Some(json!({"api_key": KEY})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, account) = call(
        &s.app,
        "PUT",
        "/v1/accounts/default-kiro/key",
        Some(json!({"api_key": KEY})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{account}");
    assert!(!account.to_string().contains(KEY), "{account}");
    assert_eq!(account["api_key"], true);
    assert_eq!(account["default"], true);
    assert_eq!(account["launchable"], true);
    assert_eq!(account["health"]["state"], "configured");
    assert_eq!(
        s.secrets.services(),
        ["quark/accounts/default-kiro".to_string()]
    );

    // Its quota is read with the key, and its launches carry a reference.
    s.accounts
        .refresh_quota(Some("default-kiro"))
        .await
        .unwrap();
    let account = s.accounts.get("default-kiro").await.unwrap();
    assert_eq!(account.quota.remaining_percent, Some(70.0));
    let pool = s.accounts.pool_accounts("kiro", None).await.unwrap();
    assert_eq!(
        pool[0].env.iter().collect::<Vec<_>>(),
        [(
            &"QUARK_SECRET_KIRO_API_KEY".to_string(),
            &"keychain:quark/accounts/default-kiro".to_string()
        )]
    );

    // A read that does not finish keeps the last reading, noting why.
    s.quota.set(
        format!("key:{KEY}"),
        Err("kiro-cli did not answer within 75s".into()),
    );
    s.accounts
        .refresh_quota(Some("default-kiro"))
        .await
        .unwrap();
    let kept = s.accounts.get("default-kiro").await.unwrap();
    assert_eq!(kept.quota.state, quark_systems::QuotaState::Known);
    assert_eq!(kept.quota.remaining_percent, Some(70.0));
    assert!(
        kept.quota
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("did not answer")),
        "kept quota: {:?}",
        kept.quota
    );

    // Forgetting it goes back to the environment's login.
    let (status, account) = call(&s.app, "DELETE", "/v1/accounts/default-kiro/key", None).await;
    assert_eq!(status, StatusCode::OK, "{account}");
    assert_eq!(account["api_key"], false);
    assert!(s.secrets.services().is_empty());
}

#[tokio::test]
async fn a_coordinator_shell_gets_every_kept_key() {
    let s = setup_with(&[
        "CLAUDE_CONFIG_DIR",
        "QUARK_SECRET_KIRO_API_KEY",
        "QUARK_SECRET_BOB_API_KEY",
        "BOBSHELL_API_KEY",
        "BOB_TEAM_ID",
    ]);
    exe(&s.dir.path().join("bin/kiro-cli"), "echo 1.20.0");
    exe(&s.dir.path().join("bin/bob"), "echo 2.0.8");

    // Nothing kept: the coordinator's own account's environment only.
    let own = vec![("CLAUDE_CONFIG_DIR".to_string(), "/c".to_string())];
    assert_eq!(s.accounts.coordinator_env(own.clone()).await.unwrap(), own);

    let (status, _) = call(
        &s.app,
        "PUT",
        "/v1/accounts/default-kiro/key",
        Some(json!({"api_key": "ksk_kiro1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bob = add(
        &s,
        json!({"harness": "bob", "api_key": "bob_ak_bob1", "team_id": "team-7"}),
    )
    .await;

    // Each kept key is read into the variable its CLI signs in with, and
    // the CLI's other sign-in variables are cleared: Bob refuses to start
    // when an inherited BOBSHELL_API_KEY differs from BOB_API_KEY.
    let mut env = s.accounts.coordinator_env(own.clone()).await.unwrap();
    env.sort();
    assert_eq!(
        env,
        [
            ("BOBSHELL_API_KEY".to_string(), String::new()),
            ("BOB_API_KEY".to_string(), "bob_ak_bob1".to_string()),
            ("BOB_TEAM_ID".to_string(), "team-7".to_string()),
            ("CLAUDE_CONFIG_DIR".to_string(), "/c".to_string()),
            ("KIRO_API_KEY".to_string(), "ksk_kiro1".to_string()),
        ]
    );

    // A coordinator running on a key account keeps its own account's key.
    let own = vec![(
        "QUARK_SECRET_BOB_API_KEY".to_string(),
        format!("keychain:quark/accounts/{}", bob["id"].as_str().unwrap()),
    )];
    let env = s.accounts.coordinator_env(own).await.unwrap();
    assert!(env.contains(&("BOB_API_KEY".to_string(), "bob_ak_bob1".to_string())));
    assert_eq!(
        env.iter()
            .filter(|(k, _)| k.contains("BOB_API_KEY"))
            .count(),
        1
    );
    assert!(
        !env.iter().any(|(k, _)| k == "BOB_TEAM_ID"),
        "the lease names its own team"
    );

    // A key that cannot be read is left out.
    s.secrets
        .delete("quark/accounts/default-kiro")
        .await
        .unwrap();
    let env = s.accounts.coordinator_env(Vec::new()).await.unwrap();
    assert!(env.iter().all(|(k, _)| !k.contains("KIRO")), "{env:?}");
}

#[tokio::test]
async fn a_disabled_account_drains_and_takes_no_new_work() {
    let s = setup();
    let a = s.claude_dir("a");
    let b = s.claude_dir("b");
    let acc_a = add(
        &s,
        json!({"harness": "claude-code", "config_dir": a, "pools": ["max"]}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let acc_b = add(
        &s,
        json!({"harness": "claude-code", "config_dir": b, "pools": ["max", "solo"]}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let p1 = project(&s, "one").await;
    let l1 = s
        .accounts
        .lease(&Holder::Coordinator(p1.clone()), &agent(Some("solo")))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l1.account_id, acc_b);

    // The coordinator runs under it, so disabling leaves it draining.
    let (status, plan) = call(
        &s.app,
        "POST",
        &format!("/v1/accounts/{acc_b}/plan"),
        Some(json!({"action": "remove"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["running"][0]["project_id"], json!(p1));
    assert_eq!(plan["running"][0]["title"], "Coordinator");
    let (status, out) = call(
        &s.app,
        "POST",
        &format!("/v1/accounts/{acc_b}/remove"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["removed"], false);
    assert_eq!(out["account"]["availability"], "draining");
    assert_eq!(out["account"]["removing"], true);

    // Not even its own holder starts under it again; the pool's other
    // account takes the work, and a pool with no enabled account refuses.
    let again = s
        .accounts
        .lease(&Holder::Coordinator(p1.clone()), &agent(Some("max")))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.account_id, acc_a);
    let p2 = project(&s, "two").await;
    let err = s
        .accounts
        .lease(&Holder::Coordinator(p2), &agent(Some("solo")))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disabled"), "{err}");

    // Its work moved off, so the removal finishes.
    assert_eq!(
        s.accounts.finish_removals().await.unwrap(),
        std::slice::from_ref(&acc_b)
    );
    let (status, _) = call(&s.app, "GET", &format!("/v1/accounts/{acc_b}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A disabled default account stops pool-less starts too.
    let (status, _) = call(
        &s.app,
        "POST",
        "/v1/accounts/default-claude-code/disable",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let p3 = project(&s, "three").await;
    let err = s
        .accounts
        .lease(&Holder::Coordinator(p3), &agent(None))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disabled"), "{err}");
    let (status, _) = call(
        &s.app,
        "POST",
        "/v1/accounts/default-claude-code/remove",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// Adding, disabling, enabling and removing an account each tell clients
/// (the menu bar) to read the accounts again.
#[tokio::test]
async fn account_changes_are_announced() {
    let s = setup();
    let dir = s.claude_dir("work");
    let account = add(&s, json!({"harness": "claude-code", "config_dir": dir})).await;
    let id = account["id"].as_str().unwrap().to_string();
    for path in ["disable", "enable", "remove"] {
        let (status, body) = call(
            &s.app,
            "POST",
            &format!("/v1/accounts/{id}/{path}"),
            Some(json!({"dispositions": {}})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
    let changes: Vec<(String, String)> = s
        .store
        .events_after(0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == EventType::AccountChanged)
        .map(|e| {
            (
                e.payload["account_id"].as_str().unwrap().to_string(),
                e.payload["change"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let want: Vec<(String, String)> = ["created", "disabled", "enabled", "removed"]
        .into_iter()
        .map(|c| (id.clone(), c.to_string()))
        .collect();
    assert_eq!(changes, want);
}

#[tokio::test]
async fn accounts_keep_their_own_token_for_worker_hosts() {
    let s = setup();
    const TOKEN: &str = "sk-ant-oat01-secret4321";
    let dir = s.claude_dir("work");
    let added = add(
        &s,
        json!({"harness": "claude-code", "label": "Work", "config_dir": dir}),
    )
    .await;
    let id = added["id"].as_str().unwrap().to_string();
    assert!(added.get("host_token").is_none(), "{added}");

    // Claude Code takes one, named on its harness.
    let (_, harnesses) = call(&s.app, "GET", "/v1/harnesses", None).await;
    let claude = harnesses
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == "claude-code")
        .unwrap();
    assert_eq!(claude["host_token_env"], "CLAUDE_CODE_OAUTH_TOKEN");

    let (status, account) = call(
        &s.app,
        "PUT",
        &format!("/v1/accounts/{id}/host-token"),
        Some(json!({"token": TOKEN})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{account}");
    assert!(!account.to_string().contains(TOKEN), "{account}");
    assert_eq!(account["host_token"]["hint"], "4321");
    assert_eq!(
        s.secrets.services(),
        [format!("quark/accounts/{id}/host-token")]
    );
    // Only the other account's launches carry it, and only for hosts.
    let pool = s.accounts.pool_accounts("claude-code", None).await.unwrap();
    let mine = pool.iter().find(|a| a.id == id).unwrap();
    assert_eq!(
        mine.env.get("QUARK_HOST_SECRET_CLAUDE_CODE_OAUTH_TOKEN"),
        Some(&format!("keychain:quark/accounts/{id}/host-token"))
    );
    assert_eq!(mine.env.get("CLAUDE_CONFIG_DIR"), Some(&dir));
    let default = pool.iter().find(|a| a.id == "default-claude-code").unwrap();
    assert!(default.env.is_empty());

    // Removing the account forgets its token.
    let (status, _) = call(&s.app, "DELETE", &format!("/v1/accounts/{id}"), None).await;
    assert!(status.is_success(), "{status}");
    assert!(s.secrets.services().is_empty());
}

#[tokio::test]
async fn projects_keep_their_own_github_token() {
    let s = setup();
    let a = project(&s, "alpha").await;
    let b = project(&s, "beta").await;
    let (status, creds) = call(
        &s.app,
        "GET",
        &format!("/v1/projects/{a}/credentials"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{creds}");
    assert_eq!(creds["github_token"], Value::Null);

    let (status, creds) = call(
        &s.app,
        "PUT",
        &format!("/v1/projects/{a}/github-token"),
        Some(json!({"token": "github_pat_aaaa1111"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{creds}");
    assert_eq!(creds["github_token"]["hint"], "1111");
    assert!(!creds.to_string().contains("github_pat"));
    let (_, other) = call(
        &s.app,
        "GET",
        &format!("/v1/projects/{b}/credentials"),
        None,
    )
    .await;
    assert_eq!(other["github_token"], Value::Null);
    assert_eq!(
        s.accounts.credentials().github_token(&a).await.as_deref(),
        Some("github_pat_aaaa1111")
    );
    assert_eq!(s.accounts.credentials().github_token(&b).await, None);

    let (status, _) = call(
        &s.app,
        "PUT",
        &format!("/v1/projects/{a}/github-token"),
        Some(json!({"token": "two words"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &s.app,
        "PUT",
        "/v1/projects/prj_missing/github-token",
        Some(json!({"token": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, creds) = call(
        &s.app,
        "DELETE",
        &format!("/v1/projects/{a}/github-token"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{creds}");
    assert_eq!(creds["github_token"], Value::Null);
    assert!(s.secrets.services().is_empty());
}

#[tokio::test]
async fn a_token_account_signs_in_with_its_token_here_and_on_worker_hosts() {
    let s = setup_with(&["CLAUDE_CONFIG_DIR", "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN"]);
    const TOKEN: &str = "sk-ant-oat01-cloud9876";
    let added = add(
        &s,
        json!({"harness": "claude-code", "label": "Team", "token": TOKEN}),
    )
    .await;
    let id = added["id"].as_str().unwrap().to_string();
    assert!(!added.to_string().contains(TOKEN), "{added}");
    assert_eq!(added["token"], true);
    assert!(added["config_dir"].is_null(), "{added}");
    assert_eq!(added["host_token"]["hint"], "9876");
    assert_eq!(added["health"]["state"], "configured");
    assert_eq!(added["launchable"], true);
    let service = format!("quark/accounts/{id}/host-token");
    assert_eq!(s.secrets.services(), std::slice::from_ref(&service));

    // Its quota is read with its token, as Claude's usage API takes it.
    s.quota.set(format!("key:{TOKEN}"), reading("claude", 35.0));
    s.accounts.refresh_quota(Some(&id)).await.unwrap();
    let read = s.accounts.get(&id).await.unwrap();
    assert_eq!(
        read.quota.state,
        quark_systems::QuotaState::Known,
        "{:?}",
        read.quota
    );
    assert_eq!(read.quota.remaining_percent, Some(35.0));

    // Its launches carry the token for this machine and for worker hosts, and no directory.
    let pool = s.accounts.pool_accounts("claude-code", None).await.unwrap();
    let mine = pool.iter().find(|a| a.id == id).unwrap();
    let reference = format!("keychain:{service}");
    assert_eq!(
        mine.env.get("QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN"),
        Some(&reference)
    );
    assert_eq!(
        mine.env.get("QUARK_HOST_SECRET_CLAUDE_CODE_OAUTH_TOKEN"),
        Some(&reference)
    );
    assert!(!mine.env.contains_key("CLAUDE_CONFIG_DIR"));

    // A coordinator on it gets the token itself.
    let env = s
        .accounts
        .coordinator_env(mine.env.clone().into_iter().collect())
        .await
        .unwrap();
    assert!(env.contains(&("CLAUDE_CODE_OAUTH_TOKEN".to_string(), TOKEN.to_string())));
    assert!(env.iter().all(|(k, _)| !k.starts_with("QUARK_")), "{env:?}");

    // With no pool named, a coordinator signs in with it, not the default
    // login, while that isn't signed in (as on a cloud core); then the default.
    std::fs::remove_file(s.home().join(".claude/.credentials.json")).unwrap();
    let pid = project(&s, "cloud").await;
    let lease = s
        .accounts
        .lease(&Holder::Coordinator(pid.clone()), &agent(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.account_id, id);
    s.store.set_coordinator_account(&pid, None).unwrap();
    std::fs::write(s.home().join(".claude/.credentials.json"), "{}").unwrap();
    let pid = project(&s, "local").await;
    let lease = s
        .accounts
        .lease(&Holder::Coordinator(pid), &agent(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.account_id, "default-claude-code");

    // A token and a directory are one or the other; a harness without tokens takes none.
    let (status, _) = call(
        &s.app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "claude-code", "token": TOKEN, "config_dir": s.claude_dir("x")})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(&s.app, "DELETE", &format!("/v1/accounts/{id}"), None).await;
    assert!(status.is_success(), "{status}");
    assert!(s.secrets.services().is_empty());
}

#[tokio::test]
async fn a_core_lists_no_harness_login_as_an_account() {
    let s = setup_with(&["CLAUDE_CONFIG_DIR", "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN"]);
    let core = Accounts::new(
        s.store.clone(),
        Arc::new(HarnessRegistry::new(
            quarkd::harness::builtin(),
            HostEnv::default(),
        )),
        s.quota.clone(),
        &["CLAUDE_CONFIG_DIR", "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN"],
    )
    .with_secrets(s.secrets.clone())
    .on_core();
    add(
        &s,
        json!({"harness": "claude-code", "label": "Team", "token": "sk-ant-oat01-core1234"}),
    )
    .await;
    let listed = core.list().await.unwrap();
    assert!(listed.iter().all(|a| !a.default), "{listed:?}");
    assert!(
        listed.iter().any(|a| a.token && a.label == "Team"),
        "{listed:?}"
    );
}

/// A Quark Cluster's core keeps one placeholder key account per agent its
/// org provides, for an installed harness that takes keys, and takes it away
/// when the org stops providing it. A person's own accounts are untouched.
#[tokio::test]
async fn org_agents_become_placeholder_key_accounts() {
    let s = setup_with(&[
        "CLAUDE_CONFIG_DIR",
        "QUARK_SECRET_BOB_API_KEY",
        "BOBSHELL_API_KEY",
        "BOB_TEAM_ID",
    ]);
    exe(&s.dir.path().join("bin/bob"), "echo 2.1.0");
    let mine = add(&s, json!({"harness": "bob", "api_key": "bob_ak_mine5678"})).await;
    let kinds = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let org = |s: &Setup| {
        let accounts = s.accounts.clone();
        async move {
            accounts
                .list()
                .await
                .unwrap()
                .into_iter()
                .filter(quarkd::org_agents::provided)
                .collect::<Vec<_>>()
        }
    };

    // Bob is installed, Kiro isn't, and Claude Code doesn't take keys yet.
    let changes = quarkd::org_agents::reconcile(&s.accounts, &kinds(&["bob", "kiro", "anthropic"]))
        .await
        .unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    let ours = org(&s).await;
    assert_eq!(ours.len(), 1);
    assert_eq!(ours[0].harness, "bob");
    assert!(ours[0].api_key);
    assert!(ours[0].label.ends_with(" · your org"), "{ours:?}");
    let service = format!("quark/accounts/{}", ours[0].id);
    assert!(s.secrets.services().contains(&service));

    // No one is signed in to Bob here, so a Bob coordinator with no pool runs
    // under the org's agent, with its placeholder key.
    let p = project(&s, "org").await;
    let lease = s
        .accounts
        .lease(
            &Holder::Coordinator(p),
            &AgentConfig {
                harness: "bob".into(),
                ..agent(None)
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.account_id, ours[0].id);
    assert!(
        lease
            .env
            .iter()
            .any(|(k, v)| k == "QUARK_SECRET_BOB_API_KEY" && v.contains(&service)),
        "{:?}",
        lease.env
    );

    // Asking again changes nothing.
    let changes = quarkd::org_agents::reconcile(&s.accounts, &kinds(&["bob"]))
        .await
        .unwrap();
    assert!(changes.is_empty(), "{changes:?}");

    // The org stops providing Bob: the coordinator keeps its account until
    // its work ends, and asking again neither adds another nor removes it twice.
    let changes = quarkd::org_agents::reconcile(&s.accounts, &[])
        .await
        .unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(changes[0].contains("once idle"), "{changes:?}");
    let ours = org(&s).await;
    assert!(ours.len() == 1 && ours[0].removing, "{ours:?}");
    let changes = quarkd::org_agents::reconcile(&s.accounts, &[])
        .await
        .unwrap();
    assert!(changes.is_empty(), "{changes:?}");
    assert!(s.accounts.get(mine["id"].as_str().unwrap()).await.is_ok());
}

#[tokio::test]
async fn an_account_the_orgs_agent_policies_dont_allow_is_refused() {
    let s = setup();
    // Only this test names pi, so the policy (kept for the whole process,
    // as a Cluster's core keeps Quark Cloud's answer) touches no other test.
    quarkd::agent_policies::set(vec![quarkd::agent_policies::AgentPolicy {
        harness: "pi".into(),
        allowed: false,
        subscription: false,
        api_key: false,
    }]);
    let (status, v) = call(&s.app, "GET", "/v1/agent-policies", None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["policies"][0]["harness"], "pi");
    let (status, err) = call(
        &s.app,
        "POST",
        "/v1/accounts",
        Some(json!({"harness": "pi", "config_dir": "/tmp/pi"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], "not_allowed_by_org");
}

#[tokio::test]
async fn a_persons_own_account_runs_only_their_projects_work() {
    let s = setup();
    s.store.set_own_issuer("https://cp.example");
    let ada = add(
        &s,
        json!({"harness": "claude-code", "config_dir": "/tmp/ada-claude"}),
    )
    .await;
    let shared = add(
        &s,
        json!({"harness": "claude-code", "config_dir": "/tmp/shared-claude"}),
    )
    .await;
    let (ada_id, shared_id) = (
        ada["id"].as_str().unwrap().to_string(),
        shared["id"].as_str().unwrap().to_string(),
    );
    let owned = s
        .accounts
        .set_owner(
            &ada_id,
            quark_systems::AccountOwner {
                user_id: "usr_ada".into(),
                name: "ada".into(),
                issuer: String::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(owned.owner.as_ref().unwrap().name, "ada");
    let project = |name: &str| {
        s.store
            .create_project(quark_systems::CreateProject {
                name: name.into(),
                ..Default::default()
            })
            .unwrap()
            .id
    };
    let (adas, bens, nobodys) = (project("ada's"), project("ben's"), project("nobody's"));
    s.store
        .set_project_owner(
            &adas,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_ada",
                None,
                "1",
                "ada",
            ),
        )
        .unwrap();
    s.store
        .set_project_owner(
            &bens,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_ben",
                None,
                "2",
                "ben",
            ),
        )
        .unwrap();
    let ids =
        |pool: Vec<quark_dispatch::PoolAccount>| pool.into_iter().map(|a| a.id).collect::<Vec<_>>();
    let in_adas = ids(s
        .accounts
        .pool_accounts("claude-code", Some(&adas))
        .await
        .unwrap());
    assert!(
        in_adas.contains(&ada_id) && in_adas.contains(&shared_id),
        "{in_adas:?}"
    );
    for other in [&bens, &nobodys] {
        let pool = ids(s
            .accounts
            .pool_accounts("claude-code", Some(other))
            .await
            .unwrap());
        assert!(
            !pool.contains(&ada_id) && pool.contains(&shared_id),
            "pool ids: {pool:?}"
        );
    }
}

/// Expected values below are what the old code (1d021af5, `user_id`
/// alone, no `runs_work`) gives for the same setups: the owner's own
/// sign-in runs the coordinator and workers, commits carry the owner,
/// and a shared sign-in serves everyone else. These rows are written
/// as the pre-change version writes them (empty issuer, `runs_work`
/// true, proof `quark_cloud` as the migration sets it), then the
/// start step (`fill_empty_issuers`) runs.
#[tokio::test]
async fn pre_upgrade_rows_behave_like_the_old_code() {
    // Case 1: a personal computer, no owner.
    {
        let s = setup();
        let p = project(&s, "personal").await;
        let lease = s
            .accounts
            .lease(&Holder::Coordinator(p.clone()), &agent(None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, "default-claude-code");
        // Relaunch: sticky, still the default.
        let lease = s
            .accounts
            .lease(&Holder::Coordinator(p.clone()), &agent(None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, "default-claude-code");
        assert!(quarkd::credentials::git_env(&s.store, &p).is_empty());
    }
    // Case 2: a self-hosted Quark with shared sign-ins (no owner on
    // the account, no owner on the Project).
    {
        let s = setup();
        let dir = s.claude_dir("shared");
        let shared = add(
            &s,
            json!({"harness": "claude-code", "config_dir": dir, "pools": ["team"]}),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let p = project(&s, "shared").await;
        let pool = s
            .accounts
            .pool_accounts("claude-code", Some(&p))
            .await
            .unwrap();
        assert!(pool.iter().any(|a| a.id == shared));
        let lease = s
            .accounts
            .lease(&Holder::Coordinator(p.clone()), &agent(Some("team")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, shared);
    }
    // Case 3: a Quark Cloud Project with an owner who has a sign-in
    // of their own beside a shared one. This case fails on bdbc5181:
    // the migrated row has an empty proof, so no sign-in matched.
    {
        let s = setup();
        let dir = s.claude_dir("ada");
        let ada = add(
            &s,
            json!({"harness": "claude-code", "config_dir": dir, "pools": ["team"]}),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        s.accounts
            .set_owner(
                &ada,
                quark_systems::AccountOwner {
                    user_id: "usr_ada".into(),
                    name: "ada".into(),
                    issuer: String::new(),
                },
            )
            .await
            .unwrap();
        let shared_dir = s.claude_dir("shared");
        let shared = add(
            &s,
            json!({"harness": "claude-code", "config_dir": shared_dir, "pools": ["team"]}),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_string();
        s.quota.set(&dir, reading("claude", 80.0));
        s.accounts.refresh_quota(None).await.unwrap();
        let p = project(&s, "cloud").await;
        // As the old migration leaves the row: empty issuer, empty proof.
        let mut owner = quarkd::store::ProjectOwner::from_github(
            "https://cp.example",
            "usr_ada",
            Some("Ada"),
            "1",
            "ada",
        );
        owner.issuer = String::new();
        // As the old migration leaves the row: no proof either.
        owner.proof = String::new();
        s.store.set_project_owner(&p, &owner).unwrap();
        s.store.fill_empty_issuers("https://cp.example");
        // Coordinator: the owner's own sign-in.
        let lease = s
            .accounts
            .lease(&Holder::Coordinator(p.clone()), &agent(None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, ada);
        // Relaunch: sticky.
        let lease = s
            .accounts
            .lease(&Holder::Coordinator(p.clone()), &agent(None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, ada);
        // Worker: the owner's account is marked as theirs.
        let pool = s
            .accounts
            .pool_accounts("claude-code", Some(&p))
            .await
            .unwrap();
        let own = pool.iter().find(|a| a.id == ada).unwrap();
        assert!(own.own, "worker must see the owner's sign-in as theirs");
        assert!(pool.iter().any(|a| a.id == shared));
        // Commits carry the owner.
        assert!(quarkd::credentials::git_env(&s.store, &p)
            .contains(&("GIT_AUTHOR_NAME".into(), "Ada".into())));
        // Rate limit: a worker moves from the owner's sign-in to the
        // shared one in the same pool.
        s.store
            .apply_snapshot(
                &p,
                &FleetSnapshot {
                    tasks: vec![engine_task("eng-1", "claude-code", TaskState::Running)],
                },
            )
            .unwrap();
        let task = s.store.list_tasks(&p).unwrap().remove(0);
        let next = s
            .accounts
            .next_account(
                &task.id,
                "claude-code",
                Some("team"),
                std::slice::from_ref(&ada),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.account_id, shared);
    }
    // Case 4: a Quark Cloud Project without an owner: the owner's
    // sign-in of someone else does not run it.
    {
        let s = setup();
        let dir = s.claude_dir("ada");
        let ada = add(&s, json!({"harness": "claude-code", "config_dir": dir})).await["id"]
            .as_str()
            .unwrap()
            .to_string();
        s.accounts
            .set_owner(
                &ada,
                quark_systems::AccountOwner {
                    user_id: "usr_ada".into(),
                    name: "ada".into(),
                    issuer: String::new(),
                },
            )
            .await
            .unwrap();
        let p = project(&s, "no-owner").await;
        let lease = s
            .accounts
            .lease(&Holder::Coordinator(p.clone()), &agent(None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, "default-claude-code");
        let pool = s
            .accounts
            .pool_accounts("claude-code", Some(&p))
            .await
            .unwrap();
        assert!(!pool.iter().any(|a| a.id == ada));
    }
}

#[tokio::test]
async fn rollback_owner_rows_are_repaired_at_start() {
    // An older quarkd after a rollback writes a row without the new
    // columns: empty proof, runs_work 0. The start step repairs it to
    // a Quark Cloud owner who runs the work, with the own issuer.
    let s = setup();
    let dir = s.claude_dir("ada");
    let ada = add(&s, json!({"harness": "claude-code", "config_dir": dir})).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    s.accounts
        .set_owner(
            &ada,
            quark_systems::AccountOwner {
                user_id: "usr_ada".into(),
                name: "ada".into(),
                issuer: String::new(),
            },
        )
        .await
        .unwrap();
    let p = project(&s, "rollback").await;
    let mut owner = quarkd::store::ProjectOwner::from_github(
        "https://cp.example",
        "usr_ada",
        Some("Ada"),
        "1",
        "ada",
    );
    owner.issuer = String::new();
    owner.proof = String::new();
    owner.runs_work = false;
    s.store.set_project_owner(&p, &owner).unwrap();
    // Before the repair the row already reads as a legacy Quark
    // Cloud owner who runs the work, whatever its stale columns say.
    assert_eq!(
        s.store
            .work_owner(Some(&p), None)
            .unwrap()
            .map(|w| w.subject),
        Some("usr_ada".to_string())
    );
    s.store.fill_empty_issuers("https://cp.example");
    let stored = s.store.project_owner(&p).unwrap().unwrap();
    assert_eq!(stored.issuer, "https://cp.example");
    assert_eq!(stored.proof, "quark_cloud");
    assert!(stored.runs_work);
    s.quota.set(&dir, reading("claude", 80.0));
    s.accounts.refresh_quota(None).await.unwrap();
    let lease = s
        .accounts
        .lease(&Holder::Coordinator(p.clone()), &agent(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.account_id, ada);
}

#[tokio::test]
async fn an_oidc_sign_in_with_a_cloud_id_is_not_the_cloud_owner() {
    // The account is an OIDC person's (issuer https://id.example), whose
    // subject happens to equal the Quark Cloud owner's id. It must get
    // none of the Project owner's sign-ins.
    let s = setup();
    let dir = s.claude_dir("ada");
    let ada = add(&s, json!({"harness": "claude-code", "config_dir": dir})).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    s.accounts
        .set_owner(
            &ada,
            quark_systems::AccountOwner {
                user_id: "usr_ada".into(),
                name: "ada".into(),
                issuer: "https://id.example".into(),
            },
        )
        .await
        .unwrap();
    s.quota.set(&dir, reading("claude", 80.0));
    s.accounts.refresh_quota(None).await.unwrap();
    let adas = project(&s, "adas").await;
    s.store
        .set_project_owner(
            &adas,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_ada",
                None,
                "1",
                "ada",
            ),
        )
        .unwrap();
    let pool = s
        .accounts
        .pool_accounts("claude-code", Some(&adas))
        .await
        .unwrap();
    assert!(
        !pool.iter().any(|a| a.id == ada),
        "OIDC sign-in with the same subject must not run the owner's work (pool ids: {:?})",
        pool.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
    );
    let lease = s
        .accounts
        .lease(&Holder::Coordinator(adas), &agent(None))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(lease.account_id, ada);
}

#[tokio::test]
async fn a_projects_owner_signs_its_agents_in_as_themselves() {
    let s = setup();
    s.store.set_own_issuer("https://cp.example");
    let dir = s.claude_dir("ada");
    let ada = add(&s, json!({"harness": "claude-code", "config_dir": dir})).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    s.accounts
        .set_owner(
            &ada,
            quark_systems::AccountOwner {
                user_id: "usr_ada".into(),
                name: "ada".into(),
                issuer: String::new(),
            },
        )
        .await
        .unwrap();
    s.quota.set(&dir, reading("claude", 80.0));
    s.accounts.refresh_quota(None).await.unwrap();
    let (adas, nobodys) = (project(&s, "adas").await, project(&s, "nobodys").await);
    s.store
        .set_project_owner(
            &adas,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_ada",
                None,
                "1",
                "ada",
            ),
        )
        .unwrap();
    let lease = |p: &str| {
        let (p, accounts) = (p.to_string(), s.accounts.clone());
        async move {
            accounts
                .lease(&Holder::Coordinator(p), &agent(None))
                .await
                .unwrap()
                .unwrap()
                .account_id
        }
    };
    // With no pool, the owner's own sign-in goes before the default login.
    assert_eq!(lease(&adas).await, ada);
    assert_eq!(lease(&nobodys).await, "default-claude-code");
    // Workers choose the same way: the owner's account is marked as theirs.
    let pool = s
        .accounts
        .pool_accounts("claude-code", Some(&adas))
        .await
        .unwrap();
    assert!(
        pool.iter().any(|a| a.id == ada && a.own),
        "pool ids: {:?}",
        pool.iter().map(|a| a.id.clone()).collect::<Vec<_>>()
    );
}

/// A project runtime keeps one placeholder account per sign-in its owner
/// keeps on Quark Cloud, owned by them: a token account for Claude Code, key
/// accounts for Bob and Kiro. They go when the owner stops keeping them or
/// no longer owns the runtime. Other accounts are untouched.
#[tokio::test]
async fn the_owners_sign_ins_become_their_placeholder_accounts() {
    use quarkd::person_agents::{reconcile, OwnerAgents, OwnerRef};
    let s = setup_with(&[
        "CLAUDE_CONFIG_DIR",
        "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN",
        "QUARK_SECRET_BOB_API_KEY",
        "BOBSHELL_API_KEY",
        "BOB_TEAM_ID",
    ]);
    exe(&s.dir.path().join("bin/bob"), "echo 2.1.0");
    exe(&s.dir.path().join("bin/claude"), "echo 2.0.0");
    let mine = add(&s, json!({"harness": "bob", "api_key": "bob_ak_mine5678"})).await;
    let kept = |s: &Setup| {
        let accounts = s.accounts.clone();
        async move {
            let mut v: Vec<_> = accounts
                .list()
                .await
                .unwrap()
                .into_iter()
                .filter(|a| quarkd::person_agents::kept(a) && !a.removing)
                .collect();
            v.sort_by(|a, b| a.harness.cmp(&b.harness));
            v
        }
    };
    let of = |id: &str, kinds: &[&str]| OwnerAgents {
        owner: Some(OwnerRef {
            id: id.into(),
            name: format!("{id} name"),
        }),
        agents: kinds.iter().map(|k| k.to_string()).collect(),
        trackers: Vec::new(),
        cloud_accounts: Vec::new(),
        claude_api_key: false,
        kiro_sso: None,
        codex_chatgpt: None,
    };

    // Kiro isn't installed here.
    let changes = reconcile(&s.accounts, &of("usr_1", &["bob", "claude", "kiro"]), &[])
        .await
        .unwrap();
    assert_eq!(changes.len(), 2, "{changes:?}");
    let ours = kept(&s).await;
    assert_eq!(ours.len(), 2, "{ours:?}");
    assert!(ours[0].harness == "bob" && ours[0].api_key, "{ours:?}");
    assert!(
        ours[1].harness == "claude-code" && ours[1].token,
        "{ours:?}"
    );
    assert!(ours.iter().all(|a| a
        .owner
        .as_ref()
        .is_some_and(|o| o.user_id == "usr_1" && o.name == "usr_1 name")));
    // Each is named by its agent and whose it is, so a quota or health
    // message says which sign-in it means, and can't be renamed.
    assert!(
        ours.iter()
            .all(|a| a.label.ends_with(" · usr_1 name") && !a.label.starts_with(" ·")),
        "{ours:?}"
    );
    assert_ne!(ours[0].label, ours[1].label);
    let renamed = s
        .accounts
        .update(
            &ours[0].id,
            quark_systems::UpdateAccount {
                label: Some("mine".into()),
                pools: None,
            },
        )
        .await;
    assert!(renamed.is_err(), "{renamed:?}");

    // Asking again changes nothing.
    let changes = reconcile(&s.accounts, &of("usr_1", &["bob", "claude"]), &[])
        .await
        .unwrap();
    assert!(changes.is_empty(), "{changes:?}");

    // They stop keeping Bob; then the org stops allowing Claude subscriptions.
    reconcile(&s.accounts, &of("usr_1", &["claude"]), &[])
        .await
        .unwrap();
    assert_eq!(kept(&s).await.len(), 1);
    let no_subscriptions = vec![quarkd::agent_policies::AgentPolicy {
        harness: "claude-code".into(),
        allowed: true,
        subscription: false,
        api_key: true,
    }];
    reconcile(&s.accounts, &of("usr_1", &["claude"]), &no_subscriptions)
        .await
        .unwrap();
    assert!(kept(&s).await.is_empty());

    // Another owner, or none: nothing of usr_1's stays.
    reconcile(&s.accounts, &of("usr_1", &["claude"]), &[])
        .await
        .unwrap();
    reconcile(&s.accounts, &of("usr_2", &["claude"]), &[])
        .await
        .unwrap();
    let ours = kept(&s).await;
    assert!(
        ours.len() == 1 && ours[0].owner.as_ref().unwrap().user_id == "usr_2",
        "{ours:?}"
    );
    reconcile(&s.accounts, &OwnerAgents::default(), &[])
        .await
        .unwrap();
    assert!(kept(&s).await.is_empty());
    assert!(s.accounts.get(mine["id"].as_str().unwrap()).await.is_ok());
}

/// A sign-in the owner kept in the runtime itself moves to their account on
/// Quark Cloud: handed over once, after which the account keeps only the
/// placeholder the edge swaps, with its id and pools as they were. One of a
/// kind they already keep there is switched without being sent; anyone
/// else's, and one Quark Cloud won't take, stay.
#[tokio::test]
async fn the_owners_runtime_kept_sign_ins_move_to_their_account() {
    use quarkd::person_agents::{
        move_kept, reconcile, MoveTo, Moved, OwnerAgents, OwnerRef, PLACEHOLDER,
    };
    struct Cloud {
        answer: Moved,
        got: std::sync::Mutex<Vec<(String, String)>>,
    }
    #[async_trait::async_trait]
    impl MoveTo for Cloud {
        async fn move_owner_agent(&self, kind: &str, key: &str) -> anyhow::Result<Moved> {
            self.got.lock().unwrap().push((kind.into(), key.into()));
            Ok(self.answer)
        }
    }
    let cloud = |answer| Cloud {
        answer,
        got: Default::default(),
    };
    let s = setup_with(&[
        "CLAUDE_CONFIG_DIR",
        "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN",
        "QUARK_SECRET_BOB_API_KEY",
        "BOBSHELL_API_KEY",
        "BOB_TEAM_ID",
    ]);
    exe(&s.dir.path().join("bin/bob"), "echo 2.1.0");
    exe(&s.dir.path().join("bin/claude"), "echo 2.0.0");
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let claude = id(&add(
        &s,
        json!({"harness": "claude-code", "label": "Mine", "token": "sk-ant-oat01-runtimeAAAA", "pools": ["team"]}),
    )
    .await);
    let bob = id(&add(&s, json!({"harness": "bob", "api_key": "bob_ak_mine5678"})).await);
    let someone_elses = id(&add(&s, json!({"harness": "bob", "api_key": "bob_ak_other999"})).await);
    for (account, user) in [
        (&claude, "usr_1"),
        (&bob, "usr_1"),
        (&someone_elses, "usr_2"),
    ] {
        s.accounts
            .set_owner(
                account,
                quark_systems::AccountOwner {
                    user_id: user.into(),
                    name: user.into(),
                    issuer: String::new(),
                },
            )
            .await
            .unwrap();
    }
    let of = |kinds: &[&str]| OwnerAgents {
        owner: Some(OwnerRef {
            id: "usr_1".into(),
            name: "Dana".into(),
        }),
        agents: kinds.iter().map(|k| k.to_string()).collect(),
        trackers: Vec::new(),
        cloud_accounts: Vec::new(),
        claude_api_key: false,
        kiro_sso: None,
        codex_chatgpt: None,
    };

    let token_of = |id: &str| {
        let (secrets, service) = (
            s.secrets.clone(),
            quarkd::credentials::service("account", id, "host-token"),
        );
        async move { quark_supervisor::Secrets::get(secrets.as_ref(), &service).await }
    };

    // Quark Cloud won't take it (an older one, or the org doesn't allow it):
    // everything stays as it is.
    let no = cloud(Moved::Refused);
    let (agents, changes) = move_kept(&s.accounts, of(&[]), &no).await.unwrap();
    assert!(
        agents.agents.is_empty() && changes.is_empty(),
        "{changes:?}"
    );
    assert_eq!(s.accounts.get(&claude).await.unwrap().label, "Mine");
    assert_eq!(token_of(&claude).await.unwrap(), "sk-ant-oat01-runtimeAAAA");

    // The owner already keeps Bob with their account: only Claude is sent.
    let yes = cloud(Moved::Kept);
    let (agents, changes) = move_kept(&s.accounts, of(&["bob"]), &yes).await.unwrap();
    assert_eq!(
        *yes.got.lock().unwrap(),
        vec![("claude".to_string(), "sk-ant-oat01-runtimeAAAA".to_string())]
    );
    assert_eq!(agents.agents, vec!["bob", "claude"]);
    assert_eq!(changes.len(), 3, "{changes:?}");
    // Both are the account's sign-ins now, under the ids they had: the real
    // token and key are gone from the runtime.
    for id in [&claude, &bob] {
        let a = s.accounts.get(id).await.unwrap();
        assert!(quarkd::person_agents::kept(&a) && !a.removing, "{a:?}");
    }
    assert_eq!(s.accounts.get(&claude).await.unwrap().pools, vec!["team"]);
    assert!(token_of(&claude).await.unwrap().starts_with(PLACEHOLDER));
    let key =
        quark_supervisor::Secrets::get(s.secrets.as_ref(), &quarkd::accounts::key_service(&bob))
            .await
            .unwrap();
    assert!(key.starts_with(PLACEHOLDER), "{key}");
    assert!(!quarkd::person_agents::kept(
        &s.accounts.get(&someone_elses).await.unwrap()
    ));
    // Keeping the owner's sign-ins then has nothing to add.
    let changes = reconcile(&s.accounts, &agents, &[]).await.unwrap();
    assert!(changes.is_empty(), "{changes:?}");

    // Nothing is sent twice.
    let again = cloud(Moved::Kept);
    let (_, changes) = move_kept(&s.accounts, of(&["bob", "claude"]), &again)
        .await
        .unwrap();
    assert!(again.got.lock().unwrap().is_empty() && changes.is_empty());

    // A second key of theirs for an agent the account already signs in to
    // goes, its pools passed on.
    let second = id(&add(
        &s,
        json!({"harness": "bob", "api_key": "bob_ak_second22", "pools": ["extra"]}),
    )
    .await);
    s.accounts
        .set_owner(
            &second,
            quark_systems::AccountOwner {
                user_id: "usr_1".into(),
                name: "usr_1".into(),
                issuer: String::new(),
            },
        )
        .await
        .unwrap();
    move_kept(&s.accounts, of(&["bob", "claude"]), &again)
        .await
        .unwrap();
    assert!(again.got.lock().unwrap().is_empty());
    assert!(s.accounts.get(&second).await.is_err());
    assert_eq!(s.accounts.get(&bob).await.unwrap().pools, vec!["extra"]);
}

/// A Project chooses one of the org's cloud accounts its owner may use; one
/// the owner may no longer use shows as unavailable.
#[tokio::test]
async fn a_project_chooses_a_cloud_account_its_owner_may_use() {
    let s = setup();
    let pid = s
        .store
        .create_project(quark_systems::CreateProject {
            name: "clouds".into(),
            ..Default::default()
        })
        .unwrap()
        .id;
    let uri = format!("/v1/projects/{pid}/cloud-account");
    let dev = quarkd::person_agents::OwnerCloudAccount {
        id: "aws_dev".into(),
        name: "Acme dev".into(),
        account: "404040404040".into(),
        provider: "aws".into(),
        default_region: Some("us-west-2".into()),
        pass_roles: vec![],
    };
    quarkd::person_agents::set_cloud_accounts(vec![dev]);
    let (st, v) = call(&s.app, "GET", &uri, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["account"], Value::Null);
    assert_eq!(v["accounts"][0]["name"], "Acme dev");
    let (st, v) = call(&s.app, "PUT", &uri, Some(json!({"account": "aws_prod"}))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let (st, v) = call(&s.app, "PUT", &uri, Some(json!({"account": "aws_dev"}))).await;
    assert_eq!((st, &v["account"]), (StatusCode::OK, &json!("aws_dev")));
    assert_eq!(v["unavailable"], false);
    assert_eq!(v["region"], Value::Null, "the account's default");
    assert_eq!(v["accounts"][0]["default_region"], "us-west-2");
    let (st, v) = call(
        &s.app,
        "PUT",
        &uri,
        Some(json!({"account": "aws_dev", "region": "eu-west-1"})),
    )
    .await;
    assert_eq!((st, &v["region"]), (StatusCode::OK, &json!("eu-west-1")));
    let (st, v) = call(
        &s.app,
        "PUT",
        &uri,
        Some(json!({"account": "aws_dev", "region": "eu-west-1; id"})),
    )
    .await;
    assert_eq!(
        (st, &v["error"]["code"]),
        (StatusCode::BAD_REQUEST, &json!("bad_region")),
        "{v}"
    );
    quarkd::person_agents::set_cloud_accounts(Vec::new());
    let (_, v) = call(&s.app, "GET", &uri, None).await;
    assert_eq!(v["unavailable"], true, "{v}");
    let (st, v) = call(&s.app, "PUT", &uri, Some(json!({"account": null}))).await;
    assert_eq!((st, &v["account"]), (StatusCode::OK, &Value::Null));
    let (st, _) = call(&s.app, "GET", "/v1/projects/nope/cloud-account", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// Codex signed in with the owner's ChatGPT plan: an account directory of
/// its own with a placeholder login the edge's token replaces, which a
/// launch carries for a worker host to write. A key in its place swaps the
/// account, one sign-in per agent.
#[tokio::test]
async fn the_owners_chatgpt_sign_in_is_a_placeholder_login_for_codex() {
    use quarkd::person_agents::{reconcile, CodexChatGpt, OwnerAgents, OwnerRef, CODEX_LOGIN_ENV};
    let s = setup_with(&["CODEX_HOME", "QUARK_SECRET_OPENAI_API_KEY", CODEX_LOGIN_ENV]);
    exe(&s.dir.path().join("bin/codex"), "echo codex-cli 0.179.0");
    let home = s.dir.path().join("quark-home");
    let env = HostEnv {
        path: Some(s.dir.path().join("bin").into_os_string()),
        home: Some(s.dir.path().join("home")),
        vars: HashMap::new(),
        ..Default::default()
    };
    let harnesses = Arc::new(HarnessRegistry::new(quarkd::harness::builtin(), env));
    let accounts = Arc::new(
        Accounts::new(
            s.store.clone(),
            harnesses,
            Arc::new(StubQuota::new()),
            &["CODEX_HOME", "QUARK_SECRET_OPENAI_API_KEY", CODEX_LOGIN_ENV],
        )
        .with_secrets(Arc::new(MemorySecrets::new()))
        .with_home(&home),
    );
    let of = |chatgpt: bool| OwnerAgents {
        owner: Some(OwnerRef {
            id: "usr_1".into(),
            name: "Dana".into(),
        }),
        agents: vec!["codex".into()],
        trackers: Vec::new(),
        cloud_accounts: Vec::new(),
        claude_api_key: false,
        kiro_sso: None,
        codex_chatgpt: chatgpt.then(|| CodexChatGpt {
            account_id: "acc-1".into(),
            plan: Some("pro".into()),
        }),
    };
    let kept = || {
        let accounts = accounts.clone();
        async move {
            accounts
                .list()
                .await
                .unwrap()
                .into_iter()
                .filter(|a| quarkd::person_agents::kept(a) && !a.removing)
                .collect::<Vec<_>>()
        }
    };

    reconcile(&accounts, &of(true), &[]).await.unwrap();
    let ours = kept().await;
    assert_eq!(ours.len(), 1, "{ours:?}");
    let dir = home.join("person-agents/codex-chatgpt-usr_1");
    assert_eq!(ours[0].config_dir.as_deref(), Some(dir.to_str().unwrap()));
    assert!(!ours[0].api_key && !ours[0].token);
    assert_eq!(ours[0].label, "Codex · Dana");
    let login: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("auth.json")).unwrap()).unwrap();
    assert_eq!(login["tokens"]["account_id"], "acc-1");
    assert!(login["tokens"]["refresh_token"]
        .as_str()
        .unwrap()
        .contains("placeholder"));
    // Codex reads the account and plan from the token's claims.
    use base64::Engine as _;
    let claims = login["tokens"]["access_token"]
        .as_str()
        .unwrap()
        .split('.')
        .nth(1)
        .unwrap()
        .to_string();
    let claims: serde_json::Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(claims)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        claims["https://api.openai.com/auth"]["chatgpt_plan_type"],
        "pro"
    );

    // A launch with it carries the login for a worker host.
    let env = accounts.env_for(&ours[0].id).await.unwrap();
    let carried = env
        .iter()
        .find(|(k, _)| k == CODEX_LOGIN_ENV)
        .map(|(_, v)| v.clone())
        .unwrap();
    let carried: serde_json::Value = serde_json::from_slice(
        &base64::engine::general_purpose::STANDARD
            .decode(carried)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(carried["tokens"], login["tokens"]);
    assert!(
        env.iter()
            .any(|(k, v)| k == "CODEX_HOME" && v == dir.to_str().unwrap()),
        "{env:?}"
    );

    // Again: nothing new.
    reconcile(&accounts, &of(true), &[]).await.unwrap();
    assert_eq!(kept().await.len(), 1);

    // An API key in its place.
    reconcile(&accounts, &of(false), &[]).await.unwrap();
    let ours = kept().await;
    assert_eq!(ours.len(), 1, "{ours:?}");
    assert!(ours[0].api_key && ours[0].harness == "codex", "{ours:?}");

    // An org that allows Codex only with keys gets no ChatGPT login.
    let keys_only = vec![quarkd::agent_policies::AgentPolicy {
        harness: "codex".into(),
        allowed: true,
        subscription: false,
        api_key: true,
    }];
    reconcile(&accounts, &of(true), &keys_only).await.unwrap();
    assert!(kept().await.is_empty(), "{:?}", kept().await);
}

/// Claude with the owner's Anthropic API key: a key account whose
/// placeholder a launch sets in ANTHROPIC_API_KEY, for the edge to replace
/// in x-api-key. A token in its place swaps the account, one sign-in per
/// agent.
#[tokio::test]
async fn the_owners_anthropic_key_is_a_key_account_for_claude() {
    use quarkd::person_agents::{reconcile, OwnerAgents, OwnerRef};
    const VARS: &[&str] = &[
        "CLAUDE_CONFIG_DIR",
        "QUARK_SECRET_ANTHROPIC_API_KEY",
        "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN",
    ];
    let s = setup_with(VARS);
    exe(
        &s.dir.path().join("bin/claude"),
        "echo 2.1.345 (Claude Code)",
    );
    let env = HostEnv {
        path: Some(s.dir.path().join("bin").into_os_string()),
        home: Some(s.dir.path().join("home")),
        vars: HashMap::new(),
        ..Default::default()
    };
    let harnesses = Arc::new(HarnessRegistry::new(quarkd::harness::builtin(), env));
    let accounts = Arc::new(
        Accounts::new(s.store.clone(), harnesses, Arc::new(StubQuota::new()), VARS)
            .with_secrets(Arc::new(MemorySecrets::new()))
            .with_home(&s.dir.path().join("quark-home")),
    );
    let of = |key: bool| OwnerAgents {
        owner: Some(OwnerRef {
            id: "usr_1".into(),
            name: "Dana".into(),
        }),
        agents: vec!["claude".into()],
        claude_api_key: key,
        ..OwnerAgents::default()
    };
    let kept = || {
        let accounts = accounts.clone();
        async move {
            accounts
                .list()
                .await
                .unwrap()
                .into_iter()
                .filter(|a| quarkd::person_agents::kept(a) && !a.removing)
                .collect::<Vec<_>>()
        }
    };

    reconcile(&accounts, &of(true), &[]).await.unwrap();
    let ours = kept().await;
    assert_eq!(ours.len(), 1, "{ours:?}");
    assert!(
        ours[0].api_key && !ours[0].token && ours[0].harness == "claude-code",
        "{ours:?}"
    );
    let env = accounts.env_for(&ours[0].id).await.unwrap();
    assert!(
        env.iter()
            .any(|(k, _)| k == "QUARK_SECRET_ANTHROPIC_API_KEY"),
        "{env:?}"
    );

    // A token in its place.
    reconcile(&accounts, &of(false), &[]).await.unwrap();
    let ours = kept().await;
    assert_eq!(ours.len(), 1, "{ours:?}");
    assert!(ours[0].token && !ours[0].api_key, "{ours:?}");

    // An org that allows Claude only with subscriptions gets no key account.
    let subs_only = vec![quarkd::agent_policies::AgentPolicy {
        harness: "claude-code".into(),
        allowed: true,
        subscription: true,
        api_key: false,
    }];
    reconcile(&accounts, &of(true), &subs_only).await.unwrap();
    assert!(kept().await.is_empty(), "{:?}", kept().await);
}

#[tokio::test]
async fn the_owners_builder_id_is_a_placeholder_login_for_kiro() {
    use base64::Engine as _;
    use quarkd::person_agents::{reconcile, KiroSso, OwnerAgents, OwnerRef, KIRO_LOGIN_ENV};
    const VARS: &[&str] = &["QUARK_SECRET_KIRO_API_KEY", "QUARK_KIRO_SSO_LOGIN"];
    let s = setup_with(VARS);
    exe(&s.dir.path().join("bin/kiro-cli"), "echo kiro-cli 3.13.0");
    let env = HostEnv {
        path: Some(s.dir.path().join("bin").into_os_string()),
        home: Some(s.dir.path().join("home")),
        vars: HashMap::new(),
        ..Default::default()
    };
    let harnesses = Arc::new(HarnessRegistry::new(quarkd::harness::builtin(), env));
    let accounts = Arc::new(
        Accounts::new(s.store.clone(), harnesses, Arc::new(StubQuota::new()), VARS)
            .with_secrets(Arc::new(MemorySecrets::new()))
            .with_home(&s.dir.path().join("quark-home")),
    );
    let of = |sso: bool| OwnerAgents {
        owner: Some(OwnerRef {
            id: "usr_1".into(),
            name: "Dana".into(),
        }),
        agents: vec!["kiro".into()],
        kiro_sso: sso.then(|| KiroSso {
            start_url: "https://view.awsapps.com/start".into(),
            region: "us-east-1".into(),
        }),
        ..OwnerAgents::default()
    };
    let kept = || {
        let accounts = accounts.clone();
        async move {
            accounts
                .list()
                .await
                .unwrap()
                .into_iter()
                .filter(|a| quarkd::person_agents::kept(a) && !a.removing)
                .collect::<Vec<_>>()
        }
    };

    reconcile(&accounts, &of(true), &[]).await.unwrap();
    let ours = kept().await;
    assert_eq!(ours.len(), 1, "{ours:?}");
    assert!(
        !ours[0].api_key && !ours[0].token && ours[0].harness == "kiro" && ours[0].launchable,
        "{ours:?}"
    );
    let env = accounts.env_for(&ours[0].id).await.unwrap();
    let login = env
        .iter()
        .find(|(k, _)| k == KIRO_LOGIN_ENV)
        .map(|(_, v)| v)
        .expect("the login goes along");
    let login: serde_json::Value = serde_json::from_slice(
        &base64::engine::general_purpose::STANDARD
            .decode(login)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        login["token"]["start_url"],
        "https://view.awsapps.com/start"
    );
    assert!(login["token"]["access_token"]
        .as_str()
        .unwrap()
        .starts_with("quark-placeholder"));

    // A key in its place.
    reconcile(&accounts, &of(false), &[]).await.unwrap();
    let ours = kept().await;
    assert_eq!(ours.len(), 1, "{ours:?}");
    assert!(ours[0].api_key, "{ours:?}");

    // An org that allows Kiro only with keys gets no Builder ID login.
    let keys_only = vec![quarkd::agent_policies::AgentPolicy {
        harness: "kiro".into(),
        allowed: true,
        subscription: false,
        api_key: true,
    }];
    reconcile(&accounts, &of(true), &keys_only).await.unwrap();
    assert!(kept().await.is_empty(), "{:?}", kept().await);
}

/// Off a Quark Cluster, a Project's custom secrets are its own and kept in
/// the Keychain: two Projects can give the same variable different values.
#[tokio::test]
async fn projects_keep_their_own_custom_secrets() {
    let s = setup();
    let a = project(&s, "alpha").await;
    let b = project(&s, "beta").await;
    let (status, v) = call(&s.app, "GET", &format!("/v1/projects/{a}/secrets"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["where"], "local");
    assert_eq!(v["secrets"], json!([]));
    assert_eq!(v["rules"]["value_mode"], true);

    let hf = |value: &str| {
        json!({"name": "Hugging Face", "env": "HF_TOKEN", "hosts": ["huggingface.co"],
            "header": "Authorization", "prefix": "Bearer ", "mode": "value", "value": value})
    };
    let (status, sa) = call(
        &s.app,
        "POST",
        &format!("/v1/projects/{a}/secrets"),
        Some(hf("hf_alpha1111")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sa}");
    assert_eq!(
        (sa["hint"].as_str(), sa["mode"].as_str()),
        (Some("1111"), Some("value"))
    );
    assert!(!sa.to_string().contains("hf_alpha"));
    let (status, sb) = call(
        &s.app,
        "POST",
        &format!("/v1/projects/{b}/secrets"),
        Some(hf("hf_beta2222")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sb}");
    let (ida, idb) = (sa["id"].as_str().unwrap(), sb["id"].as_str().unwrap());
    let mut services = s.secrets.services();
    services.sort();
    let mut want = vec![
        format!("quark/projects/{a}/secrets/{ida}"),
        format!("quark/projects/{b}/secrets/{idb}"),
    ];
    want.sort();
    assert_eq!(services, want);

    // Once per variable; no edge here; Quark's own variables are taken.
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("/v1/projects/{a}/secrets"),
        Some(hf("hf_again")),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let mut edge = hf("hf_x");
    edge["mode"] = json!("edge");
    edge["env"] = json!("HF_TOKEN_2");
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("/v1/projects/{a}/secrets"),
        Some(edge),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let mut gh = hf("ghp_x");
    gh["env"] = json!("GH_TOKEN");
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("/v1/projects/{a}/secrets"),
        Some(gh),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // A change without a value keeps it.
    let mut renamed = hf("");
    renamed["name"] = json!("HF");
    renamed.as_object_mut().unwrap().remove("value");
    let (status, v) = call(
        &s.app,
        "PUT",
        &format!("/v1/projects/{a}/secrets/{ida}"),
        Some(renamed),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        (v["name"].as_str(), v["hint"].as_str()),
        (Some("HF"), Some("1111"))
    );
    let (_, v) = call(&s.app, "GET", &format!("/v1/projects/{a}/secrets"), None).await;
    assert_eq!(v["secrets"].as_array().unwrap().len(), 1);

    // Removing forgets the value; the other Project keeps its own.
    let (status, _) = call(
        &s.app,
        "DELETE",
        &format!("/v1/projects/{a}/secrets/{ida}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        s.secrets.services(),
        vec![format!("quark/projects/{b}/secrets/{idb}")]
    );
    let (status, _) = call(
        &s.app,
        "DELETE",
        &format!("/v1/projects/{a}/secrets/{ida}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
