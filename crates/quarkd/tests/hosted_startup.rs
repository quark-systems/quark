//! A hosted listener as the built `quarkd` starts it: with nothing else
//! chosen, devices sign in with a code. These spawn the binary on a
//! temporary home and free ports only.

use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::Duration;

use futures_util::StreamExt as _;
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spawn(home: &std::path::Path, args: &[&str]) -> std::process::Child {
    spawn_at(home, free_port(), args)
}

fn spawn_at(home: &std::path::Path, port: u16, args: &[&str]) -> std::process::Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_quarkd"));
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("QUARK")) {
        cmd.env_remove(k);
    }
    cmd.env("HOME", home.parent().unwrap())
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent-quarkd-test-bus",
        )
        .arg("--home")
        .arg(home)
        .args(["--engine", "stub", "--listen", &format!("127.0.0.1:{port}")])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    cmd.spawn().unwrap()
}

async fn waits_for_health(port: u16) -> bool {
    for _ in 0..200 {
        if reqwest::get(format!("http://127.0.0.1:{port}/v1/health"))
            .await
            .is_ok()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// A running quarkd, killed when dropped.
struct Running {
    child: std::process::Child,
    loopback: String,
    hosted: String,
    _dir: tempfile::TempDir,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start(extra: &[&str]) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("index.html"), "<html><head></head></html>").unwrap();
    let (local, hosted) = (free_port(), free_port());
    let at = format!("127.0.0.1:{hosted}");
    let mut args = vec!["--hosted-listen", &at, "--web-dir", web.to_str().unwrap()];
    args.extend(extra);
    let child = spawn_at(&dir.path().join("quark"), local, &args);
    let r = Running {
        child,
        loopback: format!("http://127.0.0.1:{local}"),
        hosted: format!("http://{at}"),
        _dir: dir,
    };
    assert!(waits_for_health(local).await, "quarkd did not start");
    r
}

async fn code(q: &Running) -> serde_json::Value {
    let res = reqwest::Client::new()
        .post(format!("{}/v1/paired-devices/codes", q.loopback))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    res.json().await.unwrap()
}

async fn pair(q: &Running, code: &str, name: &str, kind: &str) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{}/v1/paired-devices/pair", q.hosted))
        .json(&json!({"code": code, "name": name, "kind": kind}))
        .send()
        .await
        .unwrap()
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn events(q: &Running, token: &str) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
    let mut req = format!("{}/v1/events", q.hosted.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "sec-websocket-protocol",
        format!("quark.v1, bearer.{token}").parse().unwrap(),
    );
    tokio_tungstenite::connect_async(req).await.map(|(s, _)| s)
}

#[tokio::test]
async fn a_device_signs_in_with_a_code_and_can_be_ended() {
    let q = start(&["--hosted-address", "https://quark.example.com/"]).await;
    let http = reqwest::Client::new();
    let health = format!("{}/v1/health", q.hosted);

    // Without a sign-in: the page, which asks for the code, and nothing else.
    assert_eq!(http.get(&q.hosted).send().await.unwrap().status(), 200);
    for path in [
        "/v1/health",
        "/v1/projects",
        "/v1/paired-devices",
        "/v1/openapi.json",
    ] {
        let res = http
            .get(format!("{}{path}", q.hosted))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 401, "{path}");
        let body: serde_json::Value = res.json().await.unwrap();
        assert_eq!(body["error"]["code"], "pairing_required", "{path}");
    }
    let res = http
        .post(format!("{}/v1/paired-devices/codes", q.hosted))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401, "a stranger can't make a code");
    // The desktop app's page can read why.
    let res = http
        .get(&health)
        .header("origin", "tauri://localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.headers()["access-control-allow-origin"],
        "tauri://localhost"
    );
    let res = http
        .get(&health)
        .header("origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert!(!res.headers().contains_key("access-control-allow-origin"));

    // The machine itself makes a code, which says where to go.
    let c = code(&q).await;
    let text = c["code"].as_str().unwrap();
    assert_eq!(c["address"], "https://quark.example.com");
    assert_eq!(
        c["link"],
        format!("quark://pair?address=https%3A%2F%2Fquark.example.com&code={text}")
    );
    assert!(c["qr"]["path"]
        .as_str()
        .unwrap()
        .starts_with("M0 0h7v1h-7z"));

    let res = pair(&q, "BCDF-GHJK", "Phone", "phone").await;
    assert_eq!(res.status(), 400);
    let res = pair(&q, &text.to_lowercase(), "Phone", "phone").await;
    assert_eq!(res.status(), 201);
    let paired: serde_json::Value = res.json().await.unwrap();
    let token = paired["token"].as_str().unwrap().to_string();
    assert_eq!(pair(&q, text, "Again", "phone").await.status(), 400);

    let res = http.get(&health).bearer_auth(&token).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-quark-socket-auth"], "core");
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["capabilities"]["pairing"], true);
    // A signed-in device lets in the next one.
    let res = http
        .post(format!("{}/v1/paired-devices/codes", q.hosted))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    // The agents' own endpoints are no nearer for it.
    let res = http
        .get(format!("{}/v1/internal/activity", q.hosted))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);

    // Ending the sign-in from the machine closes its stream.
    assert!(events(&q, "qkd_nope").await.is_err());
    let mut socket = events(&q, &token).await.unwrap();
    let id = paired["device"]["id"].as_str().unwrap();
    let res = http
        .delete(format!("{}/v1/paired-devices/{id}", q.loopback))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 204);
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(m)) = socket.next().await {
            if m.is_close() {
                break;
            }
        }
    })
    .await
    .expect("the stream closes");
    let res = http.get(&health).bearer_auth(&token).send().await.unwrap();
    assert_eq!(res.status(), 401);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], "device_signed_out");
}

#[tokio::test]
async fn a_browser_signs_in_with_a_cookie_its_page_cannot_read() {
    let q = start(&[]).await;
    let http = reqwest::Client::new();
    let c = code(&q).await;
    let res = pair(&q, c["code"].as_str().unwrap(), "Browser", "browser").await;
    assert_eq!(res.status(), 201);
    let set = res.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Strict"),
        "{set}"
    );
    assert!(!set.contains("Secure"), "plain http: {set}");
    let body: serde_json::Value = res.json().await.unwrap();
    assert!(body.get("token").is_none(), "{body}");
    let cookie = set.split(';').next().unwrap();
    let get = |origin: Option<&str>| {
        let mut r = http
            .get(format!("{}/v1/paired-devices", q.hosted))
            .header("cookie", format!("other=1; {cookie}"));
        if let Some(o) = origin {
            r = r.header("origin", o.to_string());
        }
        r.send()
    };
    let res = get(None).await.unwrap();
    assert_eq!(res.status(), 200);
    let list: serde_json::Value = res.json().await.unwrap();
    assert_eq!(list[0]["current"], true);
    // Another page can't borrow it, the desktop app's origins included.
    assert_eq!(
        get(Some("http://localhost:1420")).await.unwrap().status(),
        401
    );
    assert_eq!(
        get(Some("https://evil.example")).await.unwrap().status(),
        403
    );
    // Signing itself out forgets the cookie.
    let res = http
        .delete(format!("{}/v1/paired-devices/current", q.hosted))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 204);
    assert!(res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(get(None).await.unwrap().status(), 401);
}

#[tokio::test]
async fn pairing_is_off_where_something_else_decides() {
    let q = start(&["--hosted-trust-gateway"]).await;
    let res = reqwest::get(format!("{}/v1/paired-devices", q.hosted))
        .await
        .unwrap();
    assert_eq!(res.status(), 409);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], "pairing_off");
}

#[tokio::test]
async fn override_trust_gateway_and_oidc_start() {
    for extra in [
        vec!["--hosted-allow-anyone-unsafe".to_string()],
        vec!["--hosted-trust-gateway".to_string()],
        vec![
            "--hosted-oidc-issuer".into(),
            "https://id.example".into(),
            "--hosted-oidc-audience".into(),
            "quark".into(),
        ],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("quark");
        let port = free_port();
        let hosted = format!("127.0.0.1:{port}");
        let mut args: Vec<&str> = vec!["--hosted-listen", &hosted];
        args.extend(extra.iter().map(String::as_str));
        let mut child = spawn(&home, &args);
        let ok = waits_for_health(port).await;
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        assert!(
            ok,
            "did not start with {extra:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
