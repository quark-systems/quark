//! Browser sign-in asks Quark Cloud what it supports first
//! (`GET /.well-known/quark-cloud.json`), then sends one start request.
//! These local servers count requests and keep their queries, so each row
//! of the table in docs/engine/remote-control-plane.md is checked here.

use std::io::Write;
use std::sync::{Arc, Mutex};

use quark_client::{Cloud, FileSecrets, Secrets, Store};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SUPPORTED: &str = r#"{"schema":1,"sign_in":{"start_parameters":["redirect_port","redirect_uri"],"code_challenge_methods":["S256"]}}"#;
const LEGACY: &str = "Failed to deserialize query string: missing field `redirect_uri`";
const NEWER: &str =
    "This Quark Cloud needs a newer version of Quark. Update the app and try again.";

#[derive(Clone, Debug)]
struct Req {
    target: String,
    body: String,
}

#[derive(Clone)]
struct Resp {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
    delay_ms: u64,
    /// Write only this many body bytes, while content-length says the
    /// full body: a connection cut off mid-body.
    write_only: Option<usize>,
}

impl Resp {
    fn json(status: u16, body: Value) -> Self {
        Resp {
            status,
            headers: vec![("content-type", "application/json".into())],
            body: body.to_string(),
            delay_ms: 0,
            write_only: None,
        }
    }
    fn text(status: u16, body: impl Into<String>) -> Self {
        Resp {
            status,
            headers: vec![("content-type", "text/plain".into())],
            body: body.into(),
            delay_ms: 0,
            write_only: None,
        }
    }
    fn redirect(location: impl Into<String>) -> Self {
        Self::redirect_status(307, location)
    }
    fn redirect_status(status: u16, location: impl Into<String>) -> Self {
        Resp {
            status,
            headers: vec![("location", location.into())],
            body: String::new(),
            delay_ms: 0,
            write_only: None,
        }
    }
}

type Handler = Arc<dyn Fn(&Req) -> Resp + Send + Sync>;

async fn serve(handler: Handler) -> (String, Arc<Mutex<Vec<Req>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else {
                return;
            };
            let seen = seen2.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let head = text[..i].to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break (
                                head,
                                String::from_utf8_lossy(&buf[i + 4..i + 4 + len]).to_string(),
                            );
                        }
                    }
                };
                let line = head.lines().next().unwrap_or("").to_string();
                let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let req = Req { target, body };
                seen.lock().unwrap().push(req.clone());
                let resp = handler(&req);
                if resp.delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(resp.delay_ms)).await;
                }
                let reason = match resp.status {
                    200 => "OK",
                    302 => "Found",
                    307 => "Temporary Redirect",
                    308 => "Permanent Redirect",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    404 => "Not Found",
                    429 => "Too Many Requests",
                    502 => "Bad Gateway",
                    _ => "X",
                };
                let mut out = format!("HTTP/1.1 {} {reason}\r\n", resp.status);
                for (k, v) in &resp.headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str(&format!(
                    "content-length: {}\r\nconnection: close\r\n\r\n",
                    resp.body.len()
                ));
                let _ = sock.write_all(out.as_bytes()).await;
                let n = resp
                    .write_only
                    .unwrap_or(resp.body.len())
                    .min(resp.body.len());
                let _ = sock.write_all(resp.body.as_bytes()[..n].as_ref()).await;
            });
        }
    });
    (url, seen)
}

/// A second address that must receive nothing: any request is recorded.
async fn sink() -> (String, Arc<Mutex<Vec<Req>>>) {
    serve(Arc::new(|_r: &Req| Resp::text(200, "never"))).await
}

fn make_cloud(dir: &tempfile::TempDir) -> Cloud {
    Cloud::new(
        Store::new(dir.path()),
        Box::new(FileSecrets::new(dir.path())),
        false,
    )
}

fn query(target: &str) -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    if let Some(q) = target.split_once('?').map(|x| x.1) {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                m.insert(percent_decode(k), percent_decode(v));
            }
        }
    }
    m
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(n) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(n);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Simulates the browser: calls back on the listener port from the start
/// query, first with a wrong state, then with the right one, when asked.
fn callback(port: u16, state: &str, wrong_first: bool) {
    let state = state.to_string();
    std::thread::spawn(move || {
        let send = |code: &str, state: &str| {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
            let req =
                format!("GET /signed-in?code={code}&state={state} HTTP/1.1\r\nhost: x\r\n\r\n");
            s.write_all(req.as_bytes()).ok();
            Some(())
        };
        if wrong_first {
            send("wrong_code", "wrong-state");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        send("code_1", &state);
    });
}

fn port_of(q: &std::collections::HashMap<String, String>) -> u16 {
    if let Some(p) = q.get("redirect_port") {
        return p.parse().unwrap();
    }
    let uri = q["redirect_uri"].clone();
    uri.rsplit(':')
        .next()
        .unwrap()
        .trim_end_matches("/signed-in")
        .parse()
        .unwrap()
}

/// The start route: `port_ok` answers the redirect_port form, `uri_ok` the
/// redirect_uri form; a form not ok gets `refusal`.
struct StartCfg {
    port_ok: bool,
    uri_ok: bool,
    refusal: Resp,
    page: String,
    wrong_first: bool,
    token_ok: bool,
}

fn start_resp(cfg: &StartCfg, q: &std::collections::HashMap<String, String>) -> Resp {
    let ok = if q.contains_key("redirect_port") {
        cfg.port_ok
    } else {
        cfg.uri_ok
    };
    if ok {
        let (port, state) = (port_of(q), q["state"].clone());
        let wrong = cfg.wrong_first;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            callback(port, &state, wrong);
        });
        Resp {
            status: 302,
            headers: vec![("location", cfg.page.clone())],
            body: String::new(),
            delay_ms: 0,
            write_only: None,
        }
    } else {
        Resp {
            status: cfg.refusal.status,
            headers: cfg.refusal.headers.clone(),
            body: cfg.refusal.body.clone(),
            delay_ms: 0,
            write_only: None,
        }
    }
}

/// Token exchange that checks the verifier against the captured challenge.
fn token_resp(body: &str, challenge: &Arc<Mutex<Option<String>>>) -> Resp {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let verifier = v["code_verifier"].as_str().unwrap_or("");
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let got = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let want = challenge.lock().unwrap().clone().unwrap_or_default();
    if got == want {
        Resp::json(
            200,
            json!({"refresh_token":"rt_1","access_token":"at_1","expires_in":3600}),
        )
    } else {
        Resp::json(400, json!({"error": {"message": "bad verifier"}}))
    }
}

/// A server whose discovery is `discovery` and whose start is `cfg`, plus
/// token and /v1/me. `challenge` is captured from the first start query.
async fn cloud_server(
    discovery: Resp,
    cfg: StartCfg,
) -> (String, Arc<Mutex<Vec<Req>>>, Arc<Mutex<Option<String>>>) {
    let challenge: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let c2 = challenge.clone();
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/.well-known/quark-cloud.json") {
            return discovery.clone();
        }
        if req.target.starts_with("/v1/auth/github/start") {
            let q = query(&req.target);
            if c2.lock().unwrap().is_none() {
                *c2.lock().unwrap() = q.get("code_challenge").cloned();
            }
            return start_resp(&cfg, &q);
        }
        if req.target.starts_with("/v1/auth/token") {
            if !cfg.token_ok {
                return Resp::json(400, json!({"error": {"message": "bad verifier"}}));
            }
            return token_resp(&req.body, &c2);
        }
        if req.target.starts_with("/v1/me") {
            return Resp::json(200, json!({"user": {"login": "octo", "name": "Octo"}}));
        }
        Resp::text(404, "no")
    });
    let (url, seen) = serve(handler).await;
    (url, seen, challenge)
}

fn ok_cfg() -> StartCfg {
    StartCfg {
        port_ok: true,
        uri_ok: true,
        refusal: Resp::text(400, LEGACY),
        page: "https://idp.example/sign-in".into(),
        wrong_first: false,
        token_ok: true,
    }
}

fn starts(seen: &Arc<Mutex<Vec<Req>>>) -> Vec<Req> {
    seen.lock()
        .unwrap()
        .clone()
        .into_iter()
        .filter(|r| r.target.starts_with("/v1/auth/github/start"))
        .collect()
}
fn count(seen: &Arc<Mutex<Vec<Req>>>, prefix: &str) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r.target.starts_with(prefix))
        .count()
}

#[tokio::test]
async fn supported_discovery_sends_one_start_with_redirect_port() {
    let (url, seen, _) = cloud_server(
        Resp::json(200, serde_json::from_str(SUPPORTED).unwrap()),
        ok_cfg(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut opened = None;
    let me = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |p| {
            opened = Some(p.to_string());
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(me["user"]["login"], "octo");
    assert_eq!(opened.as_deref(), Some("https://idp.example/sign-in"));
    assert_eq!(count(&seen, "/.well-known/quark-cloud.json"), 1);
    let s = starts(&seen);
    assert_eq!(s.len(), 1);
    let q = query(&s[0].target);
    assert!(q.contains_key("redirect_port"));
    assert!(!q.contains_key("redirect_uri"));
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(count(&seen, "/v1/auth/token"), 1);
}

#[tokio::test]
async fn supported_discovery_start_400_json_shows_reason_once() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    cfg.refusal = Resp::json(400, json!({"error": {"message": "sign-in is off"}}));
    let (url, seen, _) = cloud_server(
        Resp::json(200, serde_json::from_str(SUPPORTED).unwrap()),
        cfg,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "sign-in is off");
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn supported_discovery_exact_old_text_gets_no_second_request() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false; // refusal is the exact legacy text
    let (url, seen, _) = cloud_server(
        Resp::json(200, serde_json::from_str(SUPPORTED).unwrap()),
        cfg,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let _ = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn not_here_404_old_server_uses_the_old_way_once() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    let (url, seen, _) = cloud_server(Resp::text(404, "no"), cfg).await;
    let dir = tempfile::tempdir().unwrap();
    make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap();
    let s = starts(&seen);
    assert_eq!(s.len(), 2);
    assert!(query(&s[0].target).contains_key("redirect_port"));
    let q = query(&s[1].target);
    assert!(q["redirect_uri"].starts_with("http://127.1:"));
    assert!(q["redirect_uri"].ends_with("/signed-in"));
    assert_eq!(q["code_challenge"], query(&s[0].target)["code_challenge"]);
    assert_eq!(q["state"], query(&s[0].target)["state"]);
}

#[tokio::test]
async fn web_page_discovery_old_server_uses_the_old_way() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    let discovery = Resp {
        status: 200,
        headers: vec![("content-type", "text/html".into())],
        body: "<html>home</html>".into(),
        delay_ms: 0,
        write_only: None,
    };
    let (url, seen, _) = cloud_server(discovery, cfg).await;
    let dir = tempfile::tempdir().unwrap();
    make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(starts(&seen).len(), 2);
}

#[tokio::test]
async fn web_page_discovery_new_server_starts_once() {
    let discovery = Resp {
        status: 200,
        headers: vec![("content-type", "text/html".into())],
        body: "<html>home</html>".into(),
        delay_ms: 0,
        write_only: None,
    };
    let (url, seen, _) = cloud_server(discovery, ok_cfg()).await;
    let dir = tempfile::tempdir().unwrap();
    make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn redirect_discovery_is_not_followed_and_start_is_once() {
    let discovery = Resp::redirect("/elsewhere");
    let (url, seen, _) = cloud_server(discovery, ok_cfg()).await;
    let dir = tempfile::tempdir().unwrap();
    make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(count(&seen, "/.well-known/quark-cloud.json"), 1);
    assert_eq!(count(&seen, "/elsewhere"), 0);
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn discovery_403_start_refusal_is_shown_without_the_old_way() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    cfg.refusal = Resp::json(400, json!({"error": {"message": "nope"}}));
    let (url, seen, _) = cloud_server(Resp::text(403, "blocked"), cfg).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "nope");
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn discovery_403_exact_old_text_says_discovery_could_not_be_checked() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    let (url, seen, _) = cloud_server(Resp::text(403, "blocked"), cfg).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Couldn't check what this Quark Cloud supports. Try again in a moment."
    );
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn discovery_timeout_is_not_retried() {
    let mut discovery = Resp::json(200, serde_json::from_str(SUPPORTED).unwrap());
    discovery.delay_ms = 4000;
    let mut cfg = ok_cfg();
    cfg.port_ok = false; // exact old refusal
    let (url, seen, _) = cloud_server(discovery, cfg).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Couldn't check what this Quark Cloud supports. Try again in a moment."
    );
    assert_eq!(count(&seen, "/.well-known/quark-cloud.json"), 1);
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn discovery_body_over_16kb_is_unknown() {
    let mut big = serde_json::from_str::<Value>(SUPPORTED).unwrap();
    big["padding"] = json!("x".repeat(20_000));
    let mut cfg = ok_cfg();
    cfg.port_ok = false; // exact old refusal
    let (url, seen, _) = cloud_server(Resp::json(200, big), cfg).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Couldn't check what this Quark Cloud supports. Try again in a moment."
    );
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn broken_json_discovery_is_unknown_and_start_refusal_shows() {
    let (url, seen, _) = cloud_server(
        Resp {
            status: 200,
            headers: vec![("content-type", "application/json".into())],
            body: "{".into(),
            delay_ms: 0,
            write_only: None,
        },
        {
            let mut cfg = ok_cfg();
            cfg.port_ok = false; // exact old refusal
            cfg
        },
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Couldn't check what this Quark Cloud supports. Try again in a moment."
    );
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn newer_schema_and_redirect_uri_only_discovery_send_no_start() {
    for discovery in [
        r#"{"schema":2,"sign_in":{"start_parameters":["redirect_port"],"code_challenge_methods":["S256"]}}"#,
        r#"{"schema":1,"sign_in":{"start_parameters":["redirect_uri"],"code_challenge_methods":["S256"]}}"#,
    ] {
        let (url, seen, _) = cloud_server(
            Resp::json(200, serde_json::from_str(discovery).unwrap()),
            ok_cfg(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let err = make_cloud(&dir)
            .sign_in(&url, "Quark on test", |_| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(err, NEWER, "{discovery}");
        assert_eq!(starts(&seen).len(), 0, "{discovery}");
    }
}

#[tokio::test]
async fn near_miss_legacy_texts_get_no_second_request() {
    for refusal in [
        Resp::text(400, format!("{LEGACY} ")),
        Resp::text(400, format!("x{LEGACY}")),
        Resp::json(400, json!({"error": {"message": LEGACY}})),
        Resp::text(400, format!("{LEGACY}{}", "x".repeat(2000))),
    ] {
        let mut cfg = ok_cfg();
        cfg.port_ok = false;
        cfg.refusal = refusal;
        let (url, seen, _) = cloud_server(Resp::text(404, "no"), cfg).await;
        let dir = tempfile::tempdir().unwrap();
        let _ = make_cloud(&dir)
            .sign_in(&url, "Quark on test", |_| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(starts(&seen).len(), 1);
    }
}

#[tokio::test]
async fn sign_in_page_not_https_is_refused_before_open() {
    let mut cfg = ok_cfg();
    cfg.page = "http://evil.example/sign-in".into();
    let (url, _, _) = cloud_server(
        Resp::json(200, serde_json::from_str(SUPPORTED).unwrap()),
        cfg,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut opened = false;
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| {
            opened = true;
            Ok(())
        })
        .await
        .unwrap_err();
    assert_eq!(err, "The sign-in page must be a web address.");
    assert!(!opened);
}

#[tokio::test]
async fn wrong_state_first_then_right_state_only_the_right_code_is_used() {
    for legacy in [false, true] {
        let mut cfg = ok_cfg();
        cfg.wrong_first = true;
        if legacy {
            cfg.port_ok = false;
        }
        let discovery = if legacy {
            Resp::text(404, "no")
        } else {
            Resp::json(200, serde_json::from_str(SUPPORTED).unwrap())
        };
        let (url, seen, _) = cloud_server(discovery, cfg).await;
        let dir = tempfile::tempdir().unwrap();
        make_cloud(&dir)
            .sign_in(&url, "Quark on test", |_| Ok(()))
            .await
            .unwrap();
        let token_bodies: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.target.starts_with("/v1/auth/token"))
            .map(|r| r.body.clone())
            .collect();
        assert_eq!(token_bodies.len(), 1, "legacy={legacy}");
        let body: Value = serde_json::from_str(&token_bodies[0]).unwrap();
        assert_eq!(body["code"], "code_1", "legacy={legacy}");
    }
}

#[tokio::test]
async fn wrong_pkce_verifier_is_shown_and_nothing_is_kept() {
    for legacy in [false, true] {
        let mut cfg = ok_cfg();
        cfg.token_ok = false;
        if legacy {
            cfg.port_ok = false;
        }
        let discovery = if legacy {
            Resp::text(404, "no")
        } else {
            Resp::json(200, serde_json::from_str(SUPPORTED).unwrap())
        };
        let (url, _, _) = cloud_server(discovery, cfg).await;
        let dir = tempfile::tempdir().unwrap();
        let err = make_cloud(&dir)
            .sign_in(&url, "Quark on test", |_| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(err, "bad verifier", "legacy={legacy}");
        assert_eq!(
            Secrets::get(&FileSecrets::new(dir.path()), &format!("cloud:{url}")).unwrap(),
            None,
            "legacy={legacy}"
        );
    }
}

#[tokio::test]
async fn redirect_at_token_exchange_sends_nothing_to_the_second_address() {
    let (sink_url, sink_seen) = sink().await;
    let challenge: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let sink_url2 = sink_url.clone();
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/.well-known/") {
            return Resp::json(200, serde_json::from_str(SUPPORTED).unwrap());
        }
        if req.target.starts_with("/v1/auth/github/start") {
            let q = query(&req.target);
            *challenge.lock().unwrap() = q.get("code_challenge").cloned();
            let (port, state) = (port_of(&q), q["state"].clone());
            std::thread::spawn(move || callback(port, &state, false));
            return Resp {
                status: 302,
                headers: vec![("location", "https://idp.example/".into())],
                body: String::new(),
                delay_ms: 0,
                write_only: None,
            };
        }
        if req.target.starts_with("/v1/auth/token") {
            return Resp::redirect(&sink_url2);
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "This Quark Cloud's address has moved");
    assert!(sink_seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn redirect_at_refresh_keeps_the_refresh_token() {
    let (sink_url, sink_seen) = sink().await;
    let sink_url2 = sink_url.clone();
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/v1/auth/refresh") {
            return Resp::redirect(&sink_url2);
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = FileSecrets::new(dir.path());
    Secrets::set(&secrets, &format!("cloud:{url}"), "rt_kept").unwrap();
    let err = make_cloud(&dir).me(&url).await.unwrap_err();
    assert_eq!(err, "This Quark Cloud's address has moved");
    assert!(sink_seen.lock().unwrap().is_empty());
    assert_eq!(
        Secrets::get(&secrets, &format!("cloud:{url}"))
            .unwrap()
            .as_deref(),
        Some("rt_kept")
    );
}

#[tokio::test]
async fn redirect_at_device_token_sends_nothing_to_the_second_address() {
    let (sink_url, sink_seen) = sink().await;
    let sink_url2 = sink_url.clone();
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/v1/auth/device/token") {
            return Resp::redirect(&sink_url2);
        }
        if req.target.starts_with("/v1/auth/device") {
            return Resp::json(
                200,
                json!({"device_code":"dc","user_code":"ABCD-EFGH","expires_in":60,"interval":1}),
            );
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .device_sign_in(&url, "Quark CLI on test", |_| {})
        .await
        .unwrap_err();
    assert_eq!(err, "This Quark Cloud's address has moved");
    assert!(sink_seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn redirect_at_sign_out_sends_nothing_to_the_second_address() {
    let (sink_url, sink_seen) = sink().await;
    let sink_url2 = sink_url.clone();
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/v1/auth/logout") {
            return Resp::redirect(&sink_url2);
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = FileSecrets::new(dir.path());
    Secrets::set(&secrets, &format!("cloud:{url}"), "rt_1").unwrap();
    make_cloud(&dir).sign_out(&url).await.unwrap();
    assert!(sink_seen.lock().unwrap().is_empty());
    assert_eq!(
        Secrets::get(&secrets, &format!("cloud:{url}")).unwrap(),
        None
    );
}

#[tokio::test]
async fn discovery_429_and_502_are_unknown() {
    for status in [429u16, 502] {
        let mut cfg = ok_cfg();
        cfg.port_ok = false; // exact old refusal
        let (url, seen, _) = cloud_server(Resp::text(status, "no"), cfg).await;
        let dir = tempfile::tempdir().unwrap();
        let err = make_cloud(&dir)
            .sign_in(&url, "Quark on test", |_| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(
            err, "Couldn't check what this Quark Cloud supports. Try again in a moment.",
            "status {status}"
        );
        assert_eq!(starts(&seen).len(), 1, "status {status}");
    }
}

#[tokio::test]
async fn redirect_discovery_old_server_uses_the_old_way() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    let (url, seen, _) = cloud_server(Resp::redirect("/elsewhere"), cfg).await;
    let dir = tempfile::tempdir().unwrap();
    make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(count(&seen, "/elsewhere"), 0);
    assert_eq!(starts(&seen).len(), 2);
}

#[tokio::test]
async fn not_here_404_new_server_starts_once_and_signs_in() {
    let (url, seen, _) = cloud_server(Resp::text(404, "no"), ok_cfg()).await;
    let dir = tempfile::tempdir().unwrap();
    make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn redirect_308_at_device_token_sends_nothing_to_the_second_address() {
    let (sink_url, sink_seen) = sink().await;
    let sink_url2 = sink_url.clone();
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/v1/auth/device/token") {
            return Resp::redirect_status(308, &sink_url2);
        }
        if req.target.starts_with("/v1/auth/device") {
            return Resp::json(
                200,
                json!({"device_code":"dc","user_code":"ABCD-EFGH","expires_in":60,"interval":1}),
            );
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .device_sign_in(&url, "Quark CLI on test", |_| {})
        .await
        .unwrap_err();
    assert_eq!(err, "This Quark Cloud's address has moved");
    assert!(sink_seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sign_in_pages_with_bad_schemes_are_refused_before_open() {
    for page in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "quark://signed-in",
    ] {
        let mut cfg = ok_cfg();
        cfg.page = page.into();
        let (url, _, _) = cloud_server(
            Resp::json(200, serde_json::from_str(SUPPORTED).unwrap()),
            cfg,
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let opened = Arc::new(Mutex::new(false));
        let opened2 = opened.clone();
        let err = make_cloud(&dir)
            .sign_in(&url, "Quark on test", move |_| {
                *opened2.lock().unwrap() = true;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err, "The sign-in page must be a web address.", "{page}");
        assert!(!*opened.lock().unwrap(), "{page}");
    }
}

#[tokio::test]
async fn json_reason_longer_than_1kb_is_shown() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    cfg.refusal = Resp::json(400, json!({"error": {"message": "reason ".repeat(300)}}));
    let (url, seen, _) = cloud_server(
        Resp::json(200, serde_json::from_str(SUPPORTED).unwrap()),
        cfg,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err.chars().count(), 300);
    assert!(err.starts_with("reason reason"));
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn body_cut_off_after_the_old_text_is_not_the_old_refusal() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    // Content-length says a 2000-byte body, but only the old text is sent
    // before the connection closes: the whole body was never read.
    cfg.refusal = Resp::text(400, format!("{LEGACY}{}", "x".repeat(2000)));
    cfg.refusal.write_only = Some(LEGACY.len());
    let (url, seen, _) = cloud_server(Resp::text(404, "no"), cfg).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud answered 400 Bad Request");
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn empty_reason_shows_the_no_reason_text() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false;
    cfg.refusal = Resp::json(400, json!({"error": {"message": ""}}));
    let (url, _, _) = cloud_server(
        Resp::json(200, serde_json::from_str(SUPPORTED).unwrap()),
        cfg,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud answered 400 Bad Request");
}

#[tokio::test]
async fn firewall_403_without_reason_on_token_exchange_says_sign_in() {
    let challenge: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/.well-known/") {
            return Resp::json(200, serde_json::from_str(SUPPORTED).unwrap());
        }
        if req.target.starts_with("/v1/auth/github/start") {
            let q = query(&req.target);
            *challenge.lock().unwrap() = q.get("code_challenge").cloned();
            let (port, state) = (port_of(&q), q["state"].clone());
            std::thread::spawn(move || callback(port, &state, false));
            return Resp {
                status: 302,
                headers: vec![("location", "https://idp.example/".into())],
                body: String::new(),
                delay_ms: 0,
                write_only: None,
            };
        }
        if req.target.starts_with("/v1/auth/token") {
            return Resp::text(403, "blocked");
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud's firewall refused the sign-in");
}

#[tokio::test]
async fn firewall_403_without_reason_on_me_says_request() {
    let handler: Handler = Arc::new(|req: &Req| {
        if req.target.starts_with("/v1/auth/refresh") {
            return Resp::json(
                200,
                json!({"refresh_token":"rt_2","access_token":"at_2","expires_in":3600}),
            );
        }
        if req.target.starts_with("/v1/me") {
            return Resp::text(403, "blocked");
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    Secrets::set(
        &FileSecrets::new(dir.path()),
        &format!("cloud:{url}"),
        "rt_1",
    )
    .unwrap();
    let err = make_cloud(&dir).me(&url).await.unwrap_err();
    assert_eq!(err, "Quark Cloud's firewall refused the request");
}

#[tokio::test]
async fn no_connection_error_shows_no_address() {
    // Bind then drop: nothing answers on this port.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&format!("http://127.0.0.1:{port}"), "Quark on test", |_| {
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(!err.contains("127.0.0.1"), "{err}");
    assert!(!err.contains(&port.to_string()), "{err}");
}

#[tokio::test]
async fn discovery_no_connection_is_tried_exactly_once_more() {
    // Over https, the TLS handshake fails while connecting, so both
    // discovery tries are connect errors. The listener counts every
    // connection it accepts, without stopping: two for discovery and
    // one for the start request, and a third discovery try would show.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://127.0.0.1:{}", l.local_addr().unwrap().port());
    let accepts = Arc::new(Mutex::new(0usize));
    let accepts2 = accepts.clone();
    tokio::spawn(async move {
        loop {
            if let Ok((_sock, _)) = l.accept().await {
                *accepts2.lock().unwrap() += 1;
            }
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let _ = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(*accepts.lock().unwrap(), 3);
}

#[tokio::test]
async fn discovery_dropped_connection_is_not_retried() {
    // Over http, an accepted and dropped connection is not a connect
    // error, so discovery is tried once. The listener counts every
    // connection it accepts, without stopping: one for discovery and
    // one for the start request, and a retry would show.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let accepts = Arc::new(Mutex::new(0usize));
    let accepts2 = accepts.clone();
    tokio::spawn(async move {
        loop {
            if let Ok((_sock, _)) = l.accept().await {
                *accepts2.lock().unwrap() += 1;
            }
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let _ = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(*accepts.lock().unwrap(), 2);
}

#[tokio::test]
async fn device_token_403_without_reason_says_firewall() {
    let handler: Handler = Arc::new(|req: &Req| {
        if req.target.starts_with("/v1/auth/device/token") {
            return Resp::text(403, "blocked");
        }
        if req.target.starts_with("/v1/auth/device") {
            return Resp::json(
                200,
                json!({"device_code":"dc","user_code":"ABCD-EFGH","expires_in":60,"interval":1}),
            );
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .device_sign_in(&url, "Quark CLI on test", |_| {})
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud's firewall refused the sign-in");
}

#[tokio::test]
async fn device_token_empty_reason_shows_the_no_reason_text() {
    let handler: Handler = Arc::new(|req: &Req| {
        if req.target.starts_with("/v1/auth/device/token") {
            return Resp::json(400, json!({"error": {"message": ""}}));
        }
        if req.target.starts_with("/v1/auth/device") {
            return Resp::json(
                200,
                json!({"device_code":"dc","user_code":"ABCD-EFGH","expires_in":60,"interval":1}),
            );
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .device_sign_in(&url, "Quark CLI on test", |_| {})
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud answered 400 Bad Request");
}

#[tokio::test]
async fn unreadable_token_answer_shows_the_fixed_text_not_the_body() {
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/.well-known/") {
            return Resp::json(200, serde_json::from_str(SUPPORTED).unwrap());
        }
        if req.target.starts_with("/v1/auth/github/start") {
            let q = query(&req.target);
            let (port, state) = (port_of(&q), q["state"].clone());
            std::thread::spawn(move || callback(port, &state, false));
            return Resp {
                status: 302,
                headers: vec![("location", "https://idp.example/".into())],
                body: String::new(),
                delay_ms: 0,
                write_only: None,
            };
        }
        if req.target.starts_with("/v1/auth/token") {
            // A bare JSON string where a Tokens object belongs.
            return Resp {
                status: 200,
                headers: vec![("content-type", "application/json".into())],
                body: r#""rt_made_up_new_token""#.into(),
                delay_ms: 0,
                write_only: None,
            };
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud gave an answer Quark can't read");
    assert!(!err.contains("rt_made_up_new_token"));
}

#[tokio::test]
async fn unreadable_refresh_answer_keeps_the_refresh_token() {
    let handler: Handler = Arc::new(|req: &Req| {
        if req.target.starts_with("/v1/auth/refresh") {
            return Resp {
                status: 200,
                headers: vec![("content-type", "application/json".into())],
                body: r#""rt_made_up_new_token""#.into(),
                delay_ms: 0,
                write_only: None,
            };
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = FileSecrets::new(dir.path());
    Secrets::set(&secrets, &format!("cloud:{url}"), "rt_kept").unwrap();
    let err = make_cloud(&dir).me(&url).await.unwrap_err();
    assert_eq!(err, "Quark Cloud gave an answer Quark can't read");
    assert!(!err.contains("rt_made_up_new_token"));
    assert_eq!(
        Secrets::get(&secrets, &format!("cloud:{url}"))
            .unwrap()
            .as_deref(),
        Some("rt_kept")
    );
}

#[tokio::test]
async fn unreadable_device_token_answer_shows_the_fixed_text() {
    let handler: Handler = Arc::new(|req: &Req| {
        if req.target.starts_with("/v1/auth/device/token") {
            return Resp {
                status: 200,
                headers: vec![("content-type", "application/json".into())],
                body: r#""rt_made_up_new_token""#.into(),
                delay_ms: 0,
                write_only: None,
            };
        }
        if req.target.starts_with("/v1/auth/device") {
            return Resp::json(
                200,
                json!({"device_code":"dc","user_code":"ABCD-EFGH","expires_in":60,"interval":1}),
            );
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .device_sign_in(&url, "Quark CLI on test", |_| {})
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud gave an answer Quark can't read");
    assert!(!err.contains("rt_made_up_new_token"));
}

#[tokio::test]
async fn a_5000_character_value_in_the_wrong_place_shows_the_fixed_text() {
    let handler: Handler = Arc::new(move |req: &Req| {
        if req.target.starts_with("/.well-known/") {
            return Resp::json(200, serde_json::from_str(SUPPORTED).unwrap());
        }
        if req.target.starts_with("/v1/auth/github/start") {
            let q = query(&req.target);
            let (port, state) = (port_of(&q), q["state"].clone());
            std::thread::spawn(move || callback(port, &state, false));
            return Resp {
                status: 302,
                headers: vec![("location", "https://idp.example/".into())],
                body: String::new(),
                delay_ms: 0,
                write_only: None,
            };
        }
        if req.target.starts_with("/v1/auth/token") {
            // expires_in is a number; a 5000-character string is in its place.
            return Resp::json(
                200,
                json!({"refresh_token":"rt","access_token":"at","expires_in":"x".repeat(5000)}),
            );
        }
        Resp::text(404, "no")
    });
    let (url, _) = serve(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, "Quark Cloud gave an answer Quark can't read");
}

#[tokio::test]
async fn redirect_301_and_302_at_token_exchange_say_the_address_has_moved() {
    for status in [301u16, 302] {
        let (sink_url, sink_seen) = sink().await;
        let sink_url2 = sink_url.clone();
        let handler: Handler = Arc::new(move |req: &Req| {
            if req.target.starts_with("/.well-known/") {
                return Resp::json(200, serde_json::from_str(SUPPORTED).unwrap());
            }
            if req.target.starts_with("/v1/auth/github/start") {
                let q = query(&req.target);
                let (port, state) = (port_of(&q), q["state"].clone());
                std::thread::spawn(move || callback(port, &state, false));
                return Resp {
                    status: 302,
                    headers: vec![("location", "https://idp.example/".into())],
                    body: String::new(),
                    delay_ms: 0,
                    write_only: None,
                };
            }
            if req.target.starts_with("/v1/auth/token") {
                return Resp::redirect_status(status, &sink_url2);
            }
            Resp::text(404, "no")
        });
        let (url, _) = serve(handler).await;
        let dir = tempfile::tempdir().unwrap();
        let err = make_cloud(&dir)
            .sign_in(&url, "Quark on test", |_| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(
            err, "This Quark Cloud's address has moved",
            "status {status}"
        );
        assert!(sink_seen.lock().unwrap().is_empty(), "status {status}");
    }
}

#[tokio::test]
async fn empty_sign_in_discovery_is_unknown_and_never_uses_the_old_way() {
    let mut cfg = ok_cfg();
    cfg.port_ok = false; // exact old refusal
    let (url, seen, _) = cloud_server(
        Resp::json(
            200,
            serde_json::from_str(r#"{"schema":1,"sign_in":{}}"#).unwrap(),
        ),
        cfg,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let err = make_cloud(&dir)
        .sign_in(&url, "Quark on test", |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Couldn't check what this Quark Cloud supports. Try again in a moment."
    );
    assert_eq!(starts(&seen).len(), 1);
}

#[tokio::test]
async fn higher_schema_discovery_needs_a_newer_app_and_sends_no_start() {
    for discovery in [r#"{"schema":2}"#, r#"{"schema":2,"sign_in":[]}"#] {
        let (url, seen, _) = cloud_server(
            Resp::json(200, serde_json::from_str(discovery).unwrap()),
            ok_cfg(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let err = make_cloud(&dir)
            .sign_in(&url, "Quark on test", |_| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(err, NEWER, "{discovery}");
        assert_eq!(starts(&seen).len(), 0, "{discovery}");
    }
}
