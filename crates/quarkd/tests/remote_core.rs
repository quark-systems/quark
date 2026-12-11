//! quarkd as a data-plane core: the public API's token gate and role
//! policy, and the core's registration and heartbeat with the control
//! plane (docs/engine/remote-core.md).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use quark_auth::{Issuer, Jwk, Jwks, KeyPair, Person, Role, TokenKind, Verifier};
use quarkd::api::{self, AppState};
use quarkd::chat::RecordingInput;
use quarkd::engine::StubEngine;
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::provision::Layout;
use quarkd::remote_core::{self, Auth, Core, CoreInfo, RemoteConfig};
use quarkd::secrets::{MemorySecrets, SecretStore};
use quarkd::store::Store;
use serde_json::{json, Value};
use time::OffsetDateTime;
use tower::ServiceExt;

const CP: &str = "https://cp.test";
const DP: &str = "dp_1";

fn api_router(home: &std::path::Path) -> Router {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        HostEnv::default(),
    ));
    api::core_router(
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
            sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
            layout: Layout::new(home),
            chat: Arc::new(RecordingInput::new()),
            forge: Arc::new(quarkd::forge::StubForge::new()),
            events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
            triggers: None,
            compaction: Default::default(),
            beads: Default::default(),
            coordinator: None,
            side_chats: None,
        },
        Arc::new(Default::default()),
        &[],
    )
}

struct Gate {
    _home: tempfile::TempDir,
    app: Router,
    cp: Issuer,
}

fn gate() -> Gate {
    let home = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    let auth = Arc::new(Auth::with_keys(CP, DP, Jwks::of(&[&key])));
    let info = CoreInfo {
        data_plane: DP.into(),
        org: "org_1".into(),
        control_plane: CP.into(),
        epoch: 7,
        version: "test".into(),
    };
    Gate {
        app: remote_core::public_router(api_router(home.path()), auth, info),
        _home: home,
        cp: Issuer::new(CP, key),
    }
}

impl Gate {
    fn token(&self, role: Role, aud: &str) -> String {
        self.cp
            .user(
                &Person {
                    sub: "usr_1",
                    org: "org_1",
                    role,
                    name: None,
                    github: None,
                },
                aud,
                Duration::from_secs(600),
                OffsetDateTime::now_utc(),
            )
            .unwrap()
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        let req = match body {
            Some(v) => b
                .header("content-type", "application/json")
                .body(Body::from(v.to_string())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test]
async fn the_public_api_needs_a_token_for_this_data_plane() {
    let g = gate();
    assert_eq!(
        g.call("GET", "/v1/health", None, None).await.0,
        StatusCode::OK
    );
    let (s, body) = g.call("GET", "/v1/projects", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    let other = g.token(Role::Admin, "dp_2");
    assert_eq!(
        g.call("GET", "/v1/projects", Some(&other), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    // A token from another issuer's key.
    let rogue = Issuer::new(CP, KeyPair::generate().unwrap())
        .user(
            &Person {
                sub: "u",
                org: "org_1",
                role: Role::Admin,
                name: None,
                github: None,
            },
            DP,
            Duration::from_secs(60),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    assert_eq!(
        g.call("GET", "/v1/projects", Some(&rogue), None).await.0,
        StatusCode::UNAUTHORIZED
    );

    let viewer = g.token(Role::Viewer, DP);
    assert_eq!(
        g.call("GET", "/v1/projects", Some(&viewer), None).await.0,
        StatusCode::OK
    );
    let (s, info) = g.call("GET", "/v1/remote", Some(&viewer), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(info["epoch"], 7);
    assert_eq!(info["data_plane"], DP);
}

#[tokio::test]
async fn the_public_api_has_no_workspace_shells() {
    let g = gate();
    let admin = g.token(Role::Admin, DP);
    for (method, path) in [
        ("GET", "/v1/shells"),
        ("POST", "/v1/shells"),
        ("DELETE", "/v1/shells/example"),
    ] {
        assert_eq!(
            g.call(method, path, Some(&admin), None).await.0,
            StatusCode::NOT_FOUND,
        );
    }
}

#[tokio::test]
async fn roles_decide_what_a_request_may_change() {
    let g = gate();
    let viewer = g.token(Role::Viewer, DP);
    let member = g.token(Role::Member, DP);
    let admin = g.token(Role::Admin, DP);
    let make = json!({"name": "p", "workspace": "/nowhere"});

    // Making a Project is admin work.
    assert_eq!(
        g.call("POST", "/v1/projects", Some(&viewer), Some(make.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        g.call("POST", "/v1/projects", Some(&member), Some(make.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (s, _) = g
        .call("POST", "/v1/projects", Some(&admin), Some(make))
        .await;
    assert!(
        s != StatusCode::FORBIDDEN && s != StatusCode::UNAUTHORIZED,
        "{s}"
    );

    // Accounts and credentials too.
    assert_eq!(
        g.call(
            "PUT",
            "/v1/accounts/a1/host-token",
            Some(&member),
            Some(json!({"token": "x"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    // Steering is member work; the request reaches the handler.
    let (s, _) = g
        .call(
            "POST",
            "/v1/tasks/t1/messages",
            Some(&viewer),
            Some(json!({"text": "hi"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = g
        .call(
            "POST",
            "/v1/tasks/t1/messages",
            Some(&member),
            Some(json!({"text": "hi"})),
        )
        .await;
    assert!(
        s != StatusCode::FORBIDDEN && s != StatusCode::UNAUTHORIZED,
        "{s}"
    );
    // A route nobody placed is admin-only.
    assert_eq!(
        g.call("POST", "/v1/not-a-route", Some(&member), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn a_websocket_upgrade_may_carry_its_token_in_the_query() {
    let g = gate();
    let t = g.token(Role::Viewer, DP);
    let req = |q: &str| {
        Request::builder()
            .uri(format!("/v1/events{q}"))
            .header("upgrade", "websocket")
            .header("connection", "upgrade")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap()
    };
    let res = g.app.clone().oneshot(req("")).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let res = g
        .app
        .clone()
        .oneshot(req(&format!("?access_token={t}")))
        .await
        .unwrap();
    assert_ne!(res.status(), StatusCode::UNAUTHORIZED);
    // Not for plain requests: tokens stay out of URLs otherwise.
    let res = g
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/v1/projects?access_token={t}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

/// A control plane that takes one registration and records heartbeats,
/// checking each against the key the core registered.
#[derive(Default)]
struct FakeCp {
    jwk: Mutex<Option<Jwk>>,
    beats: Mutex<Vec<Value>>,
}

async fn fake_cp() -> (String, Arc<FakeCp>) {
    let cp = Arc::new(FakeCp::default());
    let app = Router::new()
        .route(
            "/v1/data-planes/{dp}/register",
            post(|State(cp): State<Arc<FakeCp>>, Path(dp): Path<String>, Json(b): Json<Value>| async move {
                if b["code"] != "reg_secret" || dp != DP {
                    return (StatusCode::UNAUTHORIZED, Json(json!({})));
                }
                *cp.jwk.lock().unwrap() = Some(serde_json::from_value(b["jwk"].clone()).unwrap());
                (StatusCode::OK, Json(json!({"data_plane": DP, "org": "org_9"})))
            }),
        )
        .route(
            "/v1/data-planes/{dp}/heartbeat",
            post(|State(cp): State<Arc<FakeCp>>, headers: HeaderMap, Json(b): Json<Value>| async move {
                let token = headers["authorization"].to_str().unwrap().strip_prefix("Bearer ").unwrap().to_string();
                let jwk = cp.jwk.lock().unwrap().clone().unwrap();
                let base = format!("http://{}", headers["host"].to_str().unwrap());
                let claims = Verifier {
                    issuer: format!("quark-core:{DP}"),
                    audience: base,
                    kind: TokenKind::Core,
                    jwks: Jwks { keys: vec![jwk] },
                }
                .verify(&token, OffsetDateTime::now_utc());
                match claims {
                    Ok(c) if c.org.as_deref() == Some("org_9") => {
                        cp.beats.lock().unwrap().push(b);
                        StatusCode::NO_CONTENT
                    }
                    _ => StatusCode::UNAUTHORIZED,
                }
            }),
        )
        .with_state(cp.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, cp)
}

#[tokio::test]
async fn a_core_registers_once_and_heartbeats_with_its_own_key() {
    let (url, cp) = fake_cp().await;
    let home = tempfile::tempdir().unwrap();
    let secrets = MemorySecrets::new();
    secrets
        .set(remote_core::REGISTRATION_SERVICE, "reg_secret")
        .await
        .unwrap();
    let cfg = RemoteConfig {
        public_listen: "127.0.0.1:0".parse().unwrap(),
        data_plane: DP.into(),
        control_plane: url.clone(),
        address: "https://core.test/dp_1".into(),
        region: "us-west-2".into(),
        kms_key: None,
        node_listen: "127.0.0.1:0".parse().unwrap(),
        node_address: "127.0.0.1:0".into(),
    };
    let http = reqwest::Client::new();

    let core = Core::start(cfg.clone(), home.path(), &secrets, http.clone())
        .await
        .unwrap();
    assert_eq!(core.info.org, "org_9");
    assert_eq!(core.info.epoch, 1);
    // The code is spent and gone; the key is kept.
    assert_eq!(
        secrets.services(),
        vec![remote_core::KEY_SERVICE.to_string()]
    );
    core.heartbeat(2).await.unwrap();
    let beat = cp.beats.lock().unwrap()[0].clone();
    assert_eq!(beat["epoch"], 1);
    assert_eq!(beat["nodes"], 2);
    assert_eq!(beat["address"], "https://core.test/dp_1");

    // A restart reuses the key and registration, and bumps the epoch.
    let again = Core::start(cfg.clone(), home.path(), &secrets, http.clone())
        .await
        .unwrap();
    assert_eq!(again.info.epoch, 2);
    again.heartbeat(0).await.unwrap();
    assert_eq!(cp.beats.lock().unwrap().len(), 2);

    // A fresh home with no code can't start.
    let other = tempfile::tempdir().unwrap();
    let err = Core::start(cfg, other.path(), &MemorySecrets::new(), http)
        .await
        .err()
        .unwrap();
    assert!(
        format!("{err:#}").contains("no registration code"),
        "{err:#}"
    );
}
