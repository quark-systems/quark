//! quarkd as a data-plane core: the public API's token gate and role
//! policy, and the core's registration and heartbeat with the control
//! plane (docs/engine/remote-core.md).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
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
    build_api(home, api::core_router)
}

type BuildApi = fn(AppState, Arc<quarkd::runtime::DaemonRuntime>, &[String]) -> Router;

fn build_api(home: &std::path::Path, build: BuildApi) -> Router {
    build(state(home), Arc::new(Default::default()), &[])
}

fn state(home: &std::path::Path) -> AppState {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        HostEnv::default(),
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
        pushes: false,
    }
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
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "core.test");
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

    // A member starts their own Projects; a viewer starts none; removing one is admin work.
    assert_eq!(
        g.call("POST", "/v1/projects", Some(&viewer), Some(make.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    for who in [&member, &admin] {
        let (s, _) = g
            .call("POST", "/v1/projects", Some(who), Some(make.clone()))
            .await;
        assert!(
            s != StatusCode::FORBIDDEN && s != StatusCode::UNAUTHORIZED,
            "{s}"
        );
    }
    assert_eq!(
        g.call("DELETE", "/v1/projects/p1", Some(&member), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // Agent sign-ins are each person's own: a viewer adds none, a member
    // reaches the handler, which lets them change only their own (here
    // there is no such account).
    assert_eq!(
        g.call(
            "PUT",
            "/v1/accounts/a1/host-token",
            Some(&viewer),
            Some(json!({"token": "x"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        g.call(
            "PUT",
            "/v1/accounts/a1/host-token",
            Some(&member),
            Some(json!({"token": "x"}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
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
async fn a_websocket_takes_its_token_as_a_subprotocol_and_answers_the_other() {
    let g = gate();
    let t = g.token(Role::Viewer, DP);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = g.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // A real connection: only one can switch protocols.
    let upgrade = |protocols: String| async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(
            format!(
                "GET /v1/events HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\n\
                 Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                 Sec-WebSocket-Protocol: {protocols}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(s.read_u8().await.unwrap());
        }
        String::from_utf8(head).unwrap().to_ascii_lowercase()
    };
    let head = upgrade(format!("quark.v1, bearer.{t}")).await;
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(
        head.contains("sec-websocket-protocol: quark.v1\r\n"),
        "{head}"
    );
    assert!(head.contains("x-quark-socket-auth: core\r\n"), "{head}");
    let head = upgrade("quark.v1, bearer.nope".into()).await;
    assert!(head.starts_with("http/1.1 401"), "{head}");
}

/// Apps from before the subprotocol.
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
    pushed: Mutex<Vec<Value>>,
    asked_devices: Mutex<u32>,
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
        .route(
            "/v1/data-planes/{dp}/devices",
            get(|State(cp): State<Arc<FakeCp>>| async move {
                let mut asked = cp.asked_devices.lock().unwrap();
                *asked += 1;
                // Quark Cloud restarts the first time.
                if *asked == 1 {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                }
                // Any X25519 key: what is sealed is tested beside `push`.
                let key = "3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08";
                (StatusCode::OK, Json(json!({"devices": [{"id": "dev_1", "public_key": key}]})))
            }),
        )
        .route(
            "/v1/data-planes/{dp}/push",
            post(|State(cp): State<Arc<FakeCp>>, Json(b): Json<Value>| async move {
                let mut pushed = cp.pushed.lock().unwrap();
                pushed.push(b["messages"][0].clone());
                // Apple is busy the first time.
                let sent = if pushed.len() == 1 { "failed" } else { "sent" };
                Json(json!({"results": [sent]}))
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
        control_plane_internal: None,
        address: "https://core.test/dp_1".into(),
        region: "us-west-2".into(),
        secrets_key_file: None,
        registration_code_file: None,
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
    let selah = remote_core::ProjectSummary {
        id: "prj_1".into(),
        name: "Selah".into(),
        status: "ready".into(),
        repos: 2,
        updated_at: "2026-12-14T00:00:00Z".into(),
        created_at: "2026-12-01T00:00:00Z".into(),
        activity: "needs_you",
        last_active: "2026-12-14T01:00:00Z".into(),
        agents: vec!["claude-code".into()],
        repositories: vec!["acme/app".into(), "tool".into()],
        tracker: "jira",
    };
    let refused = remote_core::RefusedSignIn {
        kind: "claude",
        since: "2026-12-14T02:00:00Z".into(),
    };
    core.heartbeat(
        2,
        std::slice::from_ref(&selah),
        std::slice::from_ref(&refused),
        &[remote_core::SignInQuota {
            kind: "claude",
            quota: quark_systems::AccountQuota {
                remaining_percent: Some(12.0),
                ..quark_systems::AccountQuota::empty(quark_systems::QuotaState::Known, None)
            },
        }],
        Some(&quarkd::fleet_report::FleetReport {
            workers_total: 1,
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let beat = cp.beats.lock().unwrap()[0].clone();
    assert_eq!(beat["projects"][0]["name"], "Selah");
    assert_eq!(beat["projects"][0]["repos"], 2);
    assert_eq!(beat["projects"][0]["activity"], "needs_you");
    assert_eq!(beat["projects"][0]["repositories"][0], "acme/app");
    assert_eq!(beat["projects"][0]["tracker"], "jira");
    assert_eq!(beat["epoch"], 1);
    assert_eq!(beat["nodes"], 2);
    assert_eq!(
        beat["refused_sign_ins"],
        serde_json::json!([{"kind": "claude", "since": "2026-12-14T02:00:00Z"}])
    );
    assert_eq!(beat["sign_in_quota"][0]["kind"], "claude");
    assert_eq!(beat["sign_in_quota"][0]["quota"]["remaining_percent"], 12.0);
    assert_eq!(beat["fleet"]["workers_total"], 1);
    assert_eq!(beat["address"], "https://core.test/dp_1");

    // A restart reuses the key and registration, and bumps the epoch.
    let again = Core::start(cfg.clone(), home.path(), &secrets, http.clone())
        .await
        .unwrap();
    assert_eq!(again.info.epoch, 2);
    again.heartbeat(0, &[], &[], &[], None).await.unwrap();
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

fn cfg_with(control_plane: &str, internal: Option<&str>, address: &str) -> RemoteConfig {
    RemoteConfig {
        public_listen: "127.0.0.1:0".parse().unwrap(),
        data_plane: DP.into(),
        control_plane: control_plane.into(),
        control_plane_internal: internal.map(Into::into),
        address: address.into(),
        region: String::new(),
        secrets_key_file: Some("/run/quark/secrets-key".into()),
        registration_code_file: None,
        kms_key: None,
        node_listen: "127.0.0.1:0".parse().unwrap(),
        node_address: "127.0.0.1:0".into(),
    }
}

#[test]
fn a_core_in_a_cluster_may_use_plain_http_only_where_it_stays_private() {
    let ok = [
        cfg_with(
            "http://quark.localhost:8091",
            Some("http://quark-control.quark-cloud.svc.cluster.local:8080"),
            "http://localhost:8090/dp/dp_1",
        ),
        cfg_with(
            "https://cloud.example",
            Some("http://quark-control.quark-cloud.svc:8080"),
            "https://cloud.example/dp/dp_1",
        ),
        cfg_with(
            "https://cloud.example",
            None,
            "https://cloud.example/dp/dp_1",
        ),
    ];
    for c in ok {
        c.check().unwrap();
    }
    let refused = [
        // Only the internal address may be a cluster service over http.
        cfg_with(
            "http://quark-control.quark-cloud.svc:8080",
            None,
            "https://cloud.example/dp/dp_1",
        ),
        cfg_with(
            "http://cloud.example",
            None,
            "https://cloud.example/dp/dp_1",
        ),
        cfg_with(
            "https://cloud.example",
            Some("http://cloud.example"),
            "https://cloud.example/dp/dp_1",
        ),
        cfg_with(
            "https://cloud.example",
            None,
            "http://cloud.example/dp/dp_1",
        ),
    ];
    for c in refused {
        assert!(c.check().is_err(), "{c:?}");
    }
    // Secrets Manager needs its region; the sealed file doesn't.
    let mut aws = cfg_with(
        "https://cloud.example",
        None,
        "https://cloud.example/dp/dp_1",
    );
    aws.secrets_key_file = None;
    assert!(aws.check().is_err());
}

#[tokio::test]
async fn a_core_registers_at_its_internal_address_but_keeps_the_public_issuer() {
    let (internal, cp) = fake_cp().await;
    let home = tempfile::tempdir().unwrap();
    let secrets = MemorySecrets::new();
    secrets
        .set(remote_core::REGISTRATION_SERVICE, "reg_secret")
        .await
        .unwrap();
    let cfg = cfg_with(
        "http://quark.localhost:1",
        Some(&internal),
        "http://localhost:8090/dp/dp_1",
    );
    assert_eq!(cfg.reach(), internal);
    let core = Core::start(cfg, home.path(), &secrets, reqwest::Client::new())
        .await
        .unwrap();
    assert_eq!(core.info.org, "org_9");
    assert_eq!(core.info.control_plane, "http://quark.localhost:1");
    assert!(cp.jwk.lock().unwrap().is_some());
}

#[test]
fn shells_are_admin_only_even_to_watch() {
    use axum::http::Method;
    use quark_auth::Action;
    use remote_core::action_for;
    assert_eq!(
        action_for(&Method::GET, "/v1/shells/sh_1/stream"),
        Action::Admin
    );
    assert_eq!(action_for(&Method::POST, "/v1/shells"), Action::Admin);
    assert_eq!(action_for(&Method::GET, "/v1/projects"), Action::View);
}

#[tokio::test]
async fn a_hosted_core_serves_the_app_and_api_only_with_a_token() {
    let home = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    std::fs::write(
        web.path().join("index.html"),
        "<html><head></head><body>app</body></html>",
    )
    .unwrap();
    let key = KeyPair::generate().unwrap();
    let auth = Arc::new(Auth::with_keys(CP, DP, Jwks::of(&[&key])));
    let info = CoreInfo {
        data_plane: DP.into(),
        org: "org_1".into(),
        control_plane: CP.into(),
        epoch: 1,
        version: "test".into(),
    };
    let g = Gate {
        app: remote_core::hosted_core_router(
            build_api(home.path(), api::router_with_runtime),
            Some(web.path().to_path_buf()),
            auth,
            info,
        ),
        _home: home,
        cp: Issuer::new(CP, key),
    };
    let viewer = g.token(Role::Viewer, DP);
    let admin = g.token(Role::Admin, DP);
    let page = |token: Option<String>| {
        let app = g.app.clone();
        async move {
            let mut b = Request::builder()
                .uri("/projects/p_1")
                .header("host", "core.test");
            if let Some(t) = token {
                b = b.header("authorization", format!("Bearer {t}"));
            }
            let res = app.oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
            let status = res.status();
            let body = res.into_body().collect().await.unwrap().to_bytes();
            (status, String::from_utf8_lossy(&body).to_string())
        }
    };
    // The app's pages need a token too, and come with the hosted marker.
    assert_eq!(page(None).await.0, StatusCode::UNAUTHORIZED);
    let (s, html) = page(Some(viewer.clone())).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("quark-hosted"), "{html}");
    // The API is behind the same gate and roles.
    assert_eq!(
        g.call("GET", "/v1/projects", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        g.call("GET", "/v1/projects", Some(&viewer), None).await.0,
        StatusCode::OK
    );
    // Shells: admin only, even to watch.
    let watch = g
        .call("GET", "/v1/shells/sh_1/stream", Some(&viewer), None)
        .await
        .0;
    assert_eq!(watch, StatusCode::FORBIDDEN);
    let open = g
        .call("POST", "/v1/shells", Some(&viewer), Some(json!({})))
        .await
        .0;
    assert_eq!(open, StatusCode::FORBIDDEN);
    assert_ne!(
        g.call("POST", "/v1/shells", Some(&admin), Some(json!({})))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // Agent callbacks are never on this listener.
    let worker = g
        .call("POST", "/v1/worker/hello", Some(&admin), Some(json!({})))
        .await
        .0;
    assert_eq!(worker, StatusCode::NOT_FOUND);
    let coord = g
        .call("GET", "/v1/coordinator/state", Some(&admin), None)
        .await
        .0;
    assert_eq!(coord, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_core_takes_its_registration_code_from_a_file_once() {
    let (internal, cp) = fake_cp().await;
    let home = tempfile::tempdir().unwrap();
    let code = home.path().join("registration-code");
    std::fs::write(&code, "reg_secret\n").unwrap();
    let mut cfg = cfg_with(
        "http://quark.localhost:1",
        Some(&internal),
        "http://localhost:8090/dp/dp_1",
    );
    cfg.registration_code_file = Some(code.clone());
    let secrets = MemorySecrets::new();
    let core = Core::start(cfg.clone(), home.path(), &secrets, reqwest::Client::new())
        .await
        .unwrap();
    assert_eq!(core.info.org, "org_9");
    assert!(cp.jwk.lock().unwrap().is_some());
    // Registered: a restart needs no code.
    std::fs::remove_file(&code).unwrap();
    Core::start(cfg, home.path(), &secrets, reqwest::Client::new())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_decision_goes_to_the_owners_devices_and_its_answer_clears_it() {
    let (internal, cp) = fake_cp().await;
    let home = tempfile::tempdir().unwrap();
    let secrets = MemorySecrets::new();
    secrets
        .set(remote_core::REGISTRATION_SERVICE, "reg_secret")
        .await
        .unwrap();
    let cfg = cfg_with(
        "http://quark.localhost:1",
        Some(&internal),
        "http://localhost:8090/dp/dp_1",
    );
    let core = Core::start(cfg, home.path(), &secrets, reqwest::Client::new())
        .await
        .unwrap();
    let state = state(home.path());
    let store = state.store.clone();
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Orchard".into(),
            goal: None,
            workspace_path: None,
            repos: vec![],
            agent_config: None,
            dispatch_preset: None,
            delivery: None,
        })
        .unwrap();
    let before = store
        .ask_from_coordinator(&project.id, "b", "Keep it?", Default::default(), None)
        .unwrap();
    let task = quarkd::push::spawn(state, Arc::new(core));
    let d = store
        .ask_from_coordinator(&project.id, "k", "Ship it?", Default::default(), None)
        .unwrap();
    store.answer_decision(&d.id, "Yes", "Sam").unwrap();
    // The quarkd before this one may have sent this one.
    store.answer_decision(&before.id, "Yes", "Sam").unwrap();

    // The question, sent again after Apple was busy, then its answer.
    let pushed = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let p = cp.pushed.lock().unwrap().clone();
            if p.len() >= 4 {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert_eq!(pushed[0], pushed[1]);
    assert_eq!(pushed[1]["kind"], "urgent");
    assert_eq!(pushed[2]["kind"], "background");
    assert_eq!(pushed[1]["collapse"], pushed[2]["collapse"]);
    assert_eq!(pushed[3]["kind"], "background");
    assert_ne!(pushed[3]["collapse"], pushed[2]["collapse"]);
    // Quark Cloud and Apple are shown nothing of it.
    let seen = serde_json::to_string(&pushed).unwrap();
    assert!(!seen.contains("Ship") && !seen.contains("Orchard") && !seen.contains(&d.id));
}
