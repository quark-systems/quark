//! Integration tests for hosted mode (Q2, Q3, Q5, Q7, Q9, Q10).

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use quark_core::{HostId, ProjectId};
use quark_systems::{Capabilities, CreateProject, TerminalRole};
use quark_triggers::trigger::{Action, Condition, Rule};
use quarkd::api::{self, AppState};
use quarkd::chat::RecordingInput;
use quarkd::engine::{Hold, StubEngine, WorkspaceRef};
use quarkd::harness::HarnessRegistry;
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::runtime::{ActivityTracker, DaemonRuntime};
use quarkd::store::Store;
use serde_json::{json, Value};
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tower::ServiceExt;

fn test_state(
    home: &std::path::Path,
    store: Arc<Store>,
    sessions: quarkd::sessions::Sessions,
    triggers: Option<Arc<quark_triggers::Engine>>,
) -> AppState {
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(home),
    ));
    AppState {
        store: store.clone(),
        engine: Arc::new(StubEngine::new()),
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store,
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        sessions,
        layout: Layout::new(home),
        chat: Arc::new(RecordingInput::new()),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    }
}

async fn json_body(res: axum::response::Response) -> Value {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[tokio::test]
async fn hosted_listener_serves_app_blocks_cross_origin_and_hides_internal_routes() {
    let home = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(web.path().join("assets")).unwrap();
    std::fs::write(
        web.path().join("index.html"),
        "<!doctype html><html><head><title>Quark</title></head><body><div id=\"root\"></div></body></html>",
    )
    .unwrap();
    std::fs::write(web.path().join("assets/app.js"), "console.log('ok');").unwrap();

    let store = Arc::new(Store::open_in_memory().unwrap());
    let state = test_state(
        home.path(),
        store,
        quarkd::sessions::Sessions::disabled("unused"),
        None,
    );
    let instance_id = quarkd::config::load_or_create_instance_id(home.path()).unwrap();
    let runtime = Arc::new(DaemonRuntime {
        memory: None,
        instance_id: instance_id.clone(),
        hosted: true,
        capabilities: Capabilities {
            keychain: false,
            sandbox: false,
            updates: false,
            hosts: false,
            import: false,
            editor_url_template: Some("/code/?folder={path}".into()),
            shells: true,
            local_paths: false,
            secrets: quark_systems::SecretsKind::None,
            secrets_off: Some(quark_systems::SecretsOff::Disabled),
            pairing: false,
        },
        github_connect_url: Some("/settings/github".into()),
        activity: Arc::new(ActivityTracker::new()),
        supervisor: None,
        shells: quarkd::shells::Shells::new(None),
        places: None,
        pressure_hold: None,
        pairing: None,
    });
    let api_router = api::router_with_runtime(state, runtime, &[]);
    let hosted = quarkd::guard::hosted_router(api_router, Some(web.path().to_path_buf()));

    // 1. `/` serves index.html with injected hosted meta tag.
    let res = hosted
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/")
                .header("host", "ws.quark.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let html =
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(
        html.contains(r#"<meta name="quark-hosted" content="1" />"#),
        "{html}"
    );

    // 2. Static asset loads cleanly.
    let res = hosted
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/assets/app.js")
                .header("host", "ws.quark.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // 3. `/v1/health` returns 200 with persisted instance_id, hosted=true, capabilities.
    let res = hosted
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/health")
                .header("host", "ws.quark.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let health = json_body(res).await;
    assert_eq!(health["instance_id"], instance_id);
    assert_eq!(health["hosted"], true);
    assert_eq!(health["capabilities"]["keychain"], false);
    assert_eq!(health["capabilities"]["sandbox"], false);

    // 4. `/v1/worker/*`, `/v1/coordinator/*`, and `/v1/internal/*` are 404 (not index.html!).
    for private_path in [
        "/v1/worker/report",
        "/v1/coordinator/mcp",
        "/v1/internal/activity",
    ] {
        let res = hosted
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(private_path)
                    .header("host", "ws.quark.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "path {private_path}");
    }

    // 5. Cross-origin POST is 403; same-origin POST passes.
    let res = hosted
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/projects")
                .header("host", "ws.quark.example")
                .header("origin", "https://evil.example")
                .header("content-type", "application/json")
                .body(Body::from(json!({"name": "bad"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let res = hosted
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/projects")
                .header("host", "ws.quark.example")
                .header("origin", "https://ws.quark.example")
                .header("content-type", "application/json")
                .body(Body::from(json!({"name": "good"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);

    // 6. Q9 & Q10: with no secret store, setting a key returns 501; sandbox returns origin: null.
    let res = hosted
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/artifacts/sandbox")
                .header("host", "ws.quark.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json_body(res).await["origin"], Value::Null);

    let res = hosted
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/v1/accounts/claude-code:default/key")
                .header("host", "ws.quark.example")
                .header("content-type", "application/json")
                .body(Body::from(json!({"api_key": "secret"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);

    // 7. Cross-origin WebSocket is 403; same-origin WebSocket connects (101).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, hosted).await.unwrap() });

    let bad_ws = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v1/events?cursor=0"))
        .header("host", addr.to_string())
        .header("origin", "https://evil.example")
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .body(())
        .unwrap();
    let err = tokio_tungstenite::connect_async(bad_ws).await.unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }
        other => panic!("expected 403, got {other:?}"),
    }

    let ok_ws = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v1/events?cursor=0"))
        .header("host", addr.to_string())
        .header("origin", format!("http://{addr}"))
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .body(())
        .unwrap();
    let (_ws, resp) = tokio_tungstenite::connect_async(ok_ws).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
}

#[test]
fn instance_id_is_persisted_per_home() {
    let dir1 = tempfile::tempdir().unwrap();
    let dir2 = tempfile::tempdir().unwrap();
    let a = quarkd::config::load_or_create_instance_id(dir1.path()).unwrap();
    let b = quarkd::config::load_or_create_instance_id(dir1.path()).unwrap();
    let c = quarkd::config::load_or_create_instance_id(dir2.path()).unwrap();
    assert_eq!(a, b);
    assert_ne!(a, c);
}

#[tokio::test]
async fn idle_probe_reports_busy_waiting_activity_and_next_due() {
    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let log = Arc::new(quark_eventlog::SqliteEventLog::open(":memory:").unwrap());
    let triggers = Arc::new(
        quark_triggers::Engine::open(
            log.clone(),
            HostId::from("local"),
            Arc::new(quark_triggers::NoEffects),
            Arc::new(quark_triggers::commands::Processes),
        )
        .await
        .unwrap(),
    );

    let engine = Arc::new(StubEngine::new());
    let mut state = test_state(
        home.path(),
        store.clone(),
        quarkd::sessions::Sessions::disabled("unused"),
        Some(triggers.clone()),
    );
    state.engine = engine.clone();
    let projector =
        Projector::new(store.clone(), engine.clone()).with_session_roots(Default::default());
    let activity_tracker = Arc::new(ActivityTracker::new());
    let runtime = Arc::new(DaemonRuntime {
        memory: None,
        instance_id: "inst-1".into(),
        hosted: true,
        capabilities: Capabilities::default(),
        github_connect_url: None,
        activity: activity_tracker.clone(),
        supervisor: None,
        shells: quarkd::shells::Shells::new(None),
        places: None,
        pressure_hold: None,
        pairing: None,
    });

    let now = OffsetDateTime::from_unix_timestamp(1_700_000_100).unwrap();

    // 1. Clean idle workspace.
    let idle = quarkd::internal::compute_activity(&state, &runtime, now)
        .await
        .unwrap();
    assert_eq!(idle.version, 1);
    assert!(!idle.busy);
    assert!(!idle.waiting);
    assert!(idle.last_activity.is_none());
    assert!(idle.next_due.is_none());

    // 2. Open decision sets waiting=true but keeps busy=false (sleep allowed).
    let p = store
        .create_project(CreateProject {
            name: "Demo".into(),
            workspace_path: Some(home.path().display().to_string()),
            ..Default::default()
        })
        .unwrap();
    engine.set_holds(vec![Hold {
        id: "hold-1".into(),
        task_id: None,
        question: "Ship it?".into(),
        answer: None,
        answered_by: None,
        brief: Default::default(),
    }]);
    projector
        .refresh(&WorkspaceRef {
            project_id: p.id.clone(),
            root: home.path().to_path_buf(),
        })
        .await;
    let waiting = quarkd::internal::compute_activity(&state, &runtime, now)
        .await
        .unwrap();
    assert!(!waiting.busy);
    assert!(waiting.waiting);

    // 3. In-flight setup/merge op marks busy=true until dropped.
    {
        let _op = activity_tracker.begin_op();
        let busy = quarkd::internal::compute_activity(&state, &runtime, now)
            .await
            .unwrap();
        assert!(busy.busy);
    }
    let after_op = quarkd::internal::compute_activity(&state, &runtime, now)
        .await
        .unwrap();
    assert!(!after_op.busy);

    // 4. User activity updates last_activity.
    activity_tracker.record_activity_at(now);
    let with_act = quarkd::internal::compute_activity(&state, &runtime, now)
        .await
        .unwrap();
    assert!(with_act.last_activity.is_some());

    // 5. Timed rules compute next_due: Every { secs: 3600 } and unfired At; Command ignored.
    let pid = ProjectId::from(p.id.as_str());
    triggers
        .define(
            &pid,
            Rule::new(
                "hourly",
                Condition::Every { secs: 3600 },
                Action::Inbox {
                    body: "ping".into(),
                },
            ),
            "test",
        )
        .await
        .unwrap();
    triggers
        .define(
            &pid,
            Rule::new(
                "poll",
                Condition::Command {
                    argv: vec!["true".into()],
                    interval_secs: 60,
                    stable: 1,
                    timeout_secs: 5,
                    expect: None,
                    error_budget: 3,
                    until: None,
                },
                Action::Inbox { body: "cmd".into() },
            ),
            "test",
        )
        .await
        .unwrap();
    let due_every = quarkd::internal::compute_activity(&state, &runtime, now)
        .await
        .unwrap();
    let expected_slot = ((now.unix_timestamp().div_euclid(3600)) + 1) * 3600;
    let expected_rfc = OffsetDateTime::from_unix_timestamp(expected_slot)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    assert_eq!(due_every.next_due.as_deref(), Some(expected_rfc.as_str()));

    let earlier_at = OffsetDateTime::from_unix_timestamp(now.unix_timestamp() + 300).unwrap();
    triggers
        .define(
            &pid,
            Rule::new(
                "once",
                Condition::At { at: earlier_at },
                Action::Inbox {
                    body: "once".into(),
                },
            ),
            "test",
        )
        .await
        .unwrap();
    let due_at = quarkd::internal::compute_activity(&state, &runtime, now)
        .await
        .unwrap();
    let expected_at_rfc = earlier_at
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    assert_eq!(due_at.next_due.as_deref(), Some(expected_at_rfc.as_str()));

    // 6. Loopback HTTP endpoint serves GET /v1/internal/activity.
    let internal = quarkd::internal::router(state, runtime.clone());
    let res = internal
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/activity")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(body["version"], 1);
    assert_eq!(body["waiting"], true);

    // 7. Failed store read returns 5xx (fail closed so platform does not suspend).
    let broken_home = tempfile::tempdir().unwrap();
    let broken_db = broken_home.path().join("quark.db");
    let broken_store = Arc::new(Store::open(&broken_db).unwrap());
    // Drop the projects table behind the store's back to force a SQLite read failure.
    let raw_conn = rusqlite::Connection::open(&broken_db).unwrap();
    raw_conn.execute("DROP TABLE projects", []).unwrap();
    drop(raw_conn);
    let broken_state = test_state(
        broken_home.path(),
        broken_store,
        quarkd::sessions::Sessions::disabled("unused"),
        None,
    );
    let broken_internal = quarkd::internal::router(broken_state, runtime);
    let res = broken_internal
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/activity")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        res.status().is_server_error(),
        "expected 5xx on failed read, got {}",
        res.status()
    );
}

#[tokio::test]
async fn project_shells_run_in_ptyd_and_stream_without_the_event_log() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let project = store
        .create_project(CreateProject {
            name: "Demo".into(),
            workspace_path: Some(home.path().display().to_string()),
            ..Default::default()
        })
        .unwrap();
    let other = store
        .create_project(CreateProject {
            name: "Other".into(),
            workspace_path: Some(home.path().display().to_string()),
            ..Default::default()
        })
        .unwrap();
    let backend = Arc::new(quark_core::fake::FakeSessions::new());
    let runtime = Arc::new(DaemonRuntime {
        memory: None,
        shells: quarkd::shells::Shells::new(Some(backend.clone())),
        ..DaemonRuntime::default()
    });
    let state = test_state(
        home.path(),
        store.clone(),
        quarkd::sessions::Sessions::disabled("no tmux"),
        None,
    );
    let app = api::router_with_runtime(state, runtime, &[]);
    let seq_before = store.last_seq().unwrap();

    // Open one in the Project's workspace.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/v1/projects/{}/shells", project.id))
                .header("content-type", "application/json")
                .body(Body::from(json!({"title": "Login"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let shell = json_body(res).await;
    let id = shell["id"].as_str().unwrap().to_string();
    assert_eq!(shell["role"], "shell");
    assert_eq!(shell["title"], "Login");
    assert_eq!(shell["project_id"], project.id.as_str());

    // Listed under its Project only.
    for (pid, n) in [(project.id.as_str(), 1), (other.id.as_str(), 0)] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/projects/{pid}/shells"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(json_body(res).await.as_array().unwrap().len(), n);
    }

    // Typed bytes come back on the stream, and nothing reaches the event log.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app.clone()).await.unwrap();
    });
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/v1/shells/{id}/stream"))
            .await
            .unwrap();
    let typed = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        b"QUARK_SHELL_OK",
    );
    ws.send(Message::Text(
        json!({"type": "input", "data_b64": typed})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(frame["type"], "snapshot");
    assert_eq!(frame["data_b64"], typed);
    assert_eq!(
        store.last_seq().unwrap(),
        seq_before,
        "shell output must not be recorded"
    );

    // Closing ends the stream.
    let client = reqwest::Client::new();
    let res = client
        .delete(format!("http://{addr}/v1/shells/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::NO_CONTENT);
    let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(frame["type"], "exited");
    server.abort();
    let _ = TerminalRole::Shell;
}

/// A fake OIDC issuer on loopback with one ES256 key, and a signer for it.
struct FakeIssuer {
    url: String,
    key: jsonwebtoken::EncodingKey,
}

async fn fake_issuer() -> FakeIssuer {
    use base64::Engine as _;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let public = pair.public_key().as_ref();
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let jwks = json!({"keys": [{
        "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": "k1",
        "x": b64.encode(&public[1..33]), "y": b64.encode(&public[33..65]),
    }]});
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let discovery = json!({"issuer": url, "jwks_uri": format!("{url}/jwks")});
    let app = axum::Router::new()
        .route(
            "/.well-known/openid-configuration",
            axum::routing::get(move || async move { axum::Json(discovery) }),
        )
        .route(
            "/jwks",
            axum::routing::get(move || async move { axum::Json(jwks) }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    FakeIssuer {
        url,
        key: jsonwebtoken::EncodingKey::from_ec_der(pkcs8.as_ref()),
    }
}

impl FakeIssuer {
    fn token(&self, claims: Value) -> String {
        let mut head = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
        head.kid = Some("k1".into());
        jsonwebtoken::encode(&head, &claims, &self.key).unwrap()
    }
}

#[tokio::test]
async fn hosted_listener_requires_a_valid_id_token_when_an_issuer_is_set() {
    use quarkd::hosted_auth::HostedAuth;
    let issuer = fake_issuer().await;
    let auth = HostedAuth::from_args(
        false,
        Some(issuer.url.clone()),
        vec!["quark-proxy".into()],
        None,
        vec!["dana@example.com".into()],
        vec![],
        None,
    )
    .unwrap();
    // The API echoes whether the token header got through.
    let app = auth.apply(
        axum::Router::new().route(
            "/v1/health",
            axum::routing::get(|h: axum::http::HeaderMap| async move {
                if h.contains_key("authorization") {
                    "leaked"
                } else {
                    "ok"
                }
            }),
        ),
        None,
        None,
    );
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let call = |token: Option<String>| {
        let app = app.clone();
        async move {
            let mut req = Request::get("/v1/health");
            if let Some(t) = token {
                req = req.header("authorization", format!("Bearer {t}"));
            }
            let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    let good = json!({"iss": issuer.url, "aud": "quark-proxy", "exp": now + 300,
        "email": "Dana@example.com", "email_verified": true});

    let (status, body) = call(None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("token_missing"), "{body}");

    assert_eq!(
        call(Some(issuer.token(good.clone()))).await,
        (StatusCode::OK, "ok".into())
    );

    for (field, value) in [
        ("aud", json!("someone-else")),
        ("iss", json!("https://other.example")),
        ("exp", json!(now - 600)),
        ("email", json!("eve@example.com")),
    ] {
        let mut claims = good.clone();
        claims[field] = value;
        let (status, body) = call(Some(issuer.token(claims))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{field}");
        assert!(body.contains("token_invalid"), "{field}: {body}");
    }
    let (status, _) = call(Some("not-a-jwt".into())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A minimal hosted router over `web`, so a test can rebuild the folder
/// under it and ask for the page again.
fn web_router(web: &std::path::Path) -> axum::Router {
    quarkd::guard::hosted_router(
        axum::Router::new().route("/v1/health", axum::routing::get(|| async { "ok" })),
        Some(web.to_path_buf()),
    )
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("host", "ws.quark.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body =
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    (status, headers, body)
}

fn write_build(web: &std::path::Path, hash: &str) {
    std::fs::create_dir_all(web.join("assets")).unwrap();
    std::fs::write(
        web.join("index.html"),
        format!(
            "<!doctype html><html><head><title>Quark</title>\
             <script type=\"module\" src=\"./assets/index-{hash}.js\"></script></head>\
             <body><div id=\"root\"></div></body></html>"
        ),
    )
    .unwrap();
    std::fs::write(web.join(format!("assets/index-{hash}.js")), "// app").unwrap();
}

#[tokio::test]
async fn hosted_page_follows_a_rebuild_without_a_restart() {
    let web = tempfile::tempdir().unwrap();
    write_build(web.path(), "AAAAAAAA");
    let app = web_router(web.path());

    let (status, headers, body) = get(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("/assets/index-AAAAAAAA.js"), "{body}");
    assert!(body.contains(r#"<meta name="quark-hosted" content="1" />"#));
    assert_eq!(headers["cache-control"], "no-store");

    // Rebuild in place: new page, new hashed file, old file gone.
    std::fs::remove_file(web.path().join("assets/index-AAAAAAAA.js")).unwrap();
    write_build(web.path(), "BBBBBBBB");

    let (status, _, body) = get(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("/assets/index-BBBBBBBB.js"), "{body}");
    assert!(!body.contains("AAAAAAAA"), "{body}");

    let (status, headers, _) = get(&app, "/assets/index-BBBBBBBB.js").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers["cache-control"],
        "public, max-age=31536000, immutable"
    );

    // The page's own reload path: a SPA route serves the same fresh page.
    let (status, _, body) = get(&app, "/some/route").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("BBBBBBBB"), "{body}");
}

#[tokio::test]
async fn hosted_page_is_temporary_while_the_folder_is_missing_or_half_filled() {
    let web = tempfile::tempdir().unwrap();
    write_build(web.path(), "AAAAAAAA");
    let app = web_router(web.path());
    assert_eq!(get(&app, "/").await.0, StatusCode::OK);

    // A build deletes the folder before it fills it.
    std::fs::remove_dir_all(web.path().join("assets")).unwrap();
    std::fs::remove_file(web.path().join("index.html")).unwrap();
    let (status, headers, body) = get(&app, "/").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(headers["retry-after"], "1");
    assert_eq!(headers["cache-control"], "no-store");
    assert!(body.contains("web_app_unavailable"), "{body}");
    assert!(!body.contains(web.path().to_str().unwrap()), "{body}");

    // Half filled: the new page is there, its file is not yet.
    std::fs::write(
        web.path().join("index.html"),
        "<!doctype html><html><head>\
         <script type=\"module\" src=\"./assets/index-CCCCCCCC.js\"></script></head></html>",
    )
    .unwrap();
    assert_eq!(get(&app, "/").await.0, StatusCode::SERVICE_UNAVAILABLE);

    // The build lands: the same router serves the new page, no restart.
    std::fs::create_dir_all(web.path().join("assets")).unwrap();
    std::fs::write(web.path().join("assets/index-CCCCCCCC.js"), "// app").unwrap();
    let (status, _, body) = get(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("CCCCCCCC"), "{body}");
}

#[tokio::test]
async fn hosted_files_keep_their_safeguards() {
    let web = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write_build(web.path(), "AAAAAAAA");
    std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        web.path().join("leak.txt"),
    )
    .unwrap();
    std::fs::write(web.path().join("plain.txt"), "plain").unwrap();
    let app = web_router(web.path());

    // Traversal and a symlink out of the folder are 404, naming no folders.
    for uri in ["/../secret.txt", "/%2e%2e/secret.txt", "/leak.txt"] {
        let (status, _, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert!(!body.contains("secret"), "{uri}: {body}");
        assert!(!body.contains(outside.path().to_str().unwrap()), "{uri}");
    }

    // A plain (unhashed) file is revalidated, never cached for good.
    let (status, headers, _) = get(&app, "/plain.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-cache");
}

#[tokio::test]
async fn only_hashed_assets_are_cached_for_a_year() {
    let web = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(web.path().join("assets")).unwrap();
    std::fs::write(
        web.path().join("index.html"),
        "<!doctype html><html><head><title>Quark</title></head><body></body></html>",
    )
    .unwrap();
    for (name, body) in [
        ("assets/index-jI6zjTN8.css", "css"),
        ("assets/index-Cn_GoIJC.js", "js"),
        ("assets/my-chunk-name-8f3a2B9c.js", "js"),
        ("assets/index-Ab1-XY_2.js", "js"),
        ("assets/apple-touch-icon.png", "png"),
        ("apple-touch-icon.png", "png"),
        ("favicon.svg", "svg"),
        ("assets/favicon.svg", "svg"),
    ] {
        std::fs::write(web.path().join(name), body).unwrap();
    }
    let app = web_router(web.path());
    let immutable = "public, max-age=31536000, immutable";
    for uri in [
        "/assets/index-jI6zjTN8.css",
        "/assets/index-Cn_GoIJC.js",
        "/assets/my-chunk-name-8f3a2B9c.js",
        "/assets/index-Ab1-XY_2.js",
    ] {
        let (status, headers, _) = get(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(headers["cache-control"], immutable, "{uri}");
    }
    for uri in [
        "/assets/apple-touch-icon.png",
        "/apple-touch-icon.png",
        "/favicon.svg",
        "/assets/favicon.svg",
    ] {
        let (status, headers, _) = get(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(headers["cache-control"], "no-cache", "{uri}");
    }

    // An error answer for a hashed name is not cached for a year either:
    // a range past the end of the file is 416.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/assets/index-jI6zjTN8.css")
                .header("host", "ws.quark.example")
                .header("range", "bytes=999-")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(res.headers()["cache-control"], "no-cache");
}

#[tokio::test]
async fn a_trusted_gateway_or_the_unsafe_override_lets_requests_through() {
    use quarkd::hosted_auth::HostedAuth;
    for auth in [HostedAuth::TrustGateway, HostedAuth::Open] {
        let app = auth.apply(
            axum::Router::new().route("/v1/health", axum::routing::get(|| async { "ok" })),
            None,
            None,
        );
        let res = app
            .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }
}
