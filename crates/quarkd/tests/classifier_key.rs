//! The classifier key API: save, replace and remove through the secret
//! store, with the value never coming back.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use quark_supervisor::Secrets as _;
use quarkd::accounts::Accounts;
use quarkd::api::{self, AppState};
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::secrets::{MemorySecrets, SecretStore as _};
use quarkd::store::Store;
use serde_json::{json, Value};

fn setup(dir: &Path) -> (axum::Router, Arc<MemorySecrets>) {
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
        store,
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
    (app, secrets)
}

async fn call(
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
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    // The value must never appear in any answer.
    assert!(!text.contains("sk-test-secret"), "{method} {uri}: {text}");
    assert!(!text.contains("sk-replaced"), "{method} {uri}: {text}");
    (
        status,
        serde_json::from_str(&text).unwrap_or_else(|_| json!({})),
    )
}

#[tokio::test]
async fn save_replace_and_remove_a_classifier_key() {
    let dir = tempfile::tempdir().unwrap();
    let (app, secrets) = setup(dir.path());
    let uri = "/v1/classifier-key?service=quark/classifier";

    let (status, got) = call(&app, "GET", uri, None).await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["saved"], false);

    let (status, got) = call(
        &app,
        "PUT",
        "/v1/classifier-key",
        Some(json!({"service": "quark/classifier", "provider": "system1", "value": "sk-test-secret"})),
    )
    .await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["saved"], true);
    assert_eq!(got["binding"]["provider"], "system1");
    assert_eq!(
        got["binding"]["url"],
        "https://api.typesafe.ai/v1/systemone"
    );
    // Key and binding are one value, written in one set: there is no
    // moment, and no crash point, with a key and no binding.
    assert_eq!(
        secrets.get("quark/classifier").await.unwrap(),
        "quark-classifier-key-v1|system1|https://api.typesafe.ai/v1/systemone|sk-test-secret"
    );
    assert_eq!(secrets.services(), ["quark/classifier"]);

    // Replace, bound to the new server, in the same single write.
    let (status, got) = call(
        &app,
        "PUT",
        "/v1/classifier-key",
        Some(json!({"service": "quark/classifier", "provider": "system1", "url": "https://other.example", "value": "sk-replaced"})),
    )
    .await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["binding"]["url"], "https://other.example/v1/systemone");
    assert_eq!(
        secrets.get("quark/classifier").await.unwrap(),
        "quark-classifier-key-v1|system1|https://other.example/v1/systemone|sk-replaced"
    );

    // A refused replace leaves the saved pair whole and usable.
    let (status, _) = call(
        &app,
        "PUT",
        "/v1/classifier-key",
        Some(json!({"service": "quark/classifier", "provider": "system1", "value": ""})),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(
        secrets.get("quark/classifier").await.unwrap(),
        "quark-classifier-key-v1|system1|https://other.example/v1/systemone|sk-replaced"
    );

    // Another of Quark's names is refused and stores nothing.
    let (status, _) = call(
        &app,
        "PUT",
        "/v1/classifier-key",
        Some(json!({"service": "quark/accounts/default-kiro", "provider": "system1", "value": "sk-test-secret"})),
    )
    .await;
    assert_eq!(status, 422);

    let (status, _) = call(&app, "DELETE", uri, None).await;
    assert_eq!(status, 204);
    let (status, got) = call(&app, "GET", uri, None).await;
    assert_eq!(status, 200);
    assert_eq!(got["saved"], false);
    assert!(secrets.services().is_empty(), "{:?}", secrets.services());
}

#[tokio::test]
async fn a_damaged_envelope_is_not_reported_as_a_plain_key() {
    let dir = tempfile::tempdir().unwrap();
    let (app, secrets) = setup(dir.path());
    secrets
        .set(
            "quark/classifier",
            "quark-classifier-key-v2|system1|https://api.typesafe.ai/v1/systemone|sk-test-secret",
        )
        .await
        .unwrap();
    let (status, got) = call(
        &app,
        "GET",
        "/v1/classifier-key?service=quark/classifier",
        None,
    )
    .await;
    assert_eq!(status, 500, "{got}");
    assert!(
        got["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("enter the key again"),
        "{got}"
    );
}

#[tokio::test]
async fn a_daemon_that_keeps_no_secrets_refuses_to_save() {
    let dir = tempfile::tempdir().unwrap();
    let (_app, _secrets) = setup(dir.path());
    // The same router, but with a runtime that keeps no secrets (a
    // hosted listener that checks no caller): the caller check refuses.
    let state = AppState {
        store: Arc::new(Store::open_in_memory().unwrap()),
        engine: Arc::new(quarkd::engine::StubEngine::new()),
        harnesses: Arc::new(HarnessRegistry::new(
            quarkd::harness::builtin(),
            HostEnv::default(),
        )),
        accounts: Arc::new(
            Accounts::new(
                Arc::new(Store::open_in_memory().unwrap()),
                Arc::new(HarnessRegistry::new(
                    quarkd::harness::builtin(),
                    HostEnv::default(),
                )),
                Arc::new(quarkd::accounts::StubQuota::new()),
                &["CLAUDE_CONFIG_DIR"],
            )
            .with_secrets(Arc::new(MemorySecrets::new())),
        ),
        sessions: quarkd::sessions::Sessions::disabled("not used"),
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
    };
    let mut rt = quarkd::runtime::DaemonRuntime::default();
    rt.capabilities.keychain = false;
    rt.capabilities.secrets_off = Some(quark_systems::SecretsOff::HostedUnchecked);
    let app = api::router_with_runtime(state, Arc::new(rt), &[]);
    let (status, got) = call(
        &app,
        "PUT",
        "/v1/classifier-key",
        Some(json!({"service": "quark/classifier", "provider": "system1", "value": "sk-test-secret"})),
    )
    .await;
    assert_eq!(status, 501, "{got}");
    assert_eq!(got["error"]["code"], "keychain_disabled");
    let _ = app;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_locked_keyring_keeps_the_key_in_the_sealed_file() {
    use quarkd::secrets::keyring::Keyring;
    use quarkd::secrets::local::LocalSecrets;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    // No bus: the keyring cannot be reached, so saving goes to the
    // sealed file and never waits on a prompt.
    let secrets = LocalSecrets::new(
        dir.path(),
        Keyring::at(format!("unix:path={}", dir.path().join("no-bus").display()))
            .with_timeout(Duration::from_millis(500)),
    );
    secrets
        .set(
            "quark/classifier",
            "quark-classifier-key-v1|system1|https://api.typesafe.ai/v1/systemone|sk-test-secret",
        )
        .await
        .unwrap();
    assert_eq!(
        secrets.get("quark/classifier").await.unwrap(),
        "quark-classifier-key-v1|system1|https://api.typesafe.ai/v1/systemone|sk-test-secret"
    );
    assert!(matches!(
        secrets.lookup("quark/classifier").await,
        quark_supervisor::Lookup::Found(_)
    ));
    assert!(matches!(
        secrets.lookup("quark/classifier/missing").await,
        quark_supervisor::Lookup::Absent
    ));
}
