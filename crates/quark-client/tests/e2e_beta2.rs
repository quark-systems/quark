//! End to end against a v0.5.0-beta.2 quark-control, which has no
//! developer identity: it is run with a made-up GitHub client id and
//! secret, so `Cloud::sign_in` goes through discovery (404), the exact
//! old refusal, the legacy `redirect_uri` start, and reaches the
//! identity provider's page. The `open` here only records the address
//! and returns an error; it never opens or fetches it, so GitHub is
//! never contacted. Ignored by default: run with
//! `E2E_BETA2_URL=http://127.0.0.1:<port> cargo test -p quark-client
//! --test e2e_beta2 -- --ignored --nocapture` while that server is up.

use std::sync::{Arc, Mutex};

use quark_client::{Cloud, FileSecrets, Store};

#[test]
#[ignore = "needs a live v0.5.0-beta.2 quark-control with a made-up GitHub app; see the file header"]
fn sign_in_against_beta2_reaches_github_without_opening_it() {
    let url = std::env::var("E2E_BETA2_URL").expect("E2E_BETA2_URL");
    let dir = tempfile::tempdir().unwrap();
    let c = Cloud::new(
        Store::new(dir.path()),
        Box::new(FileSecrets::new(dir.path())),
        false,
    );
    let opened: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let opened2 = opened.clone();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let err = rt
        .block_on(c.sign_in(&url, "Quark on test", move |page| {
            *opened2.lock().unwrap() = Some(page.to_string());
            Err("browser not opened".to_string())
        }))
        .unwrap_err();
    assert_eq!(err, "browser not opened");
    let page = opened.lock().unwrap().clone().expect("open was not called");
    assert!(
        page.starts_with("https://github.com/login/oauth/authorize?"),
        "{page}"
    );
    assert!(page.contains("client_id=fake-client-id"), "{page}");
    assert!(page.contains("state=st_"), "{page}");
}
