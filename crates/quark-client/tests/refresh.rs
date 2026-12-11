//! Two clients (the desktop app and QuarkBar) sharing one Quark Cloud
//! sign-in: each refresh rotates the token and a reused one revokes the
//! sign-in, so they must take turns and re-read the secret.

use std::sync::{Arc, Mutex};

use quark_client::{Cloud, FileSecrets, Store};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct Plane {
    current: u32,
    revoked: bool,
    refreshes: u32,
    /// Device-code polls answered `authorization_pending` before approval.
    pending_polls: u32,
}

/// A control plane that rotates refresh tokens and revokes on reuse.
async fn control_plane() -> (String, Arc<Mutex<Plane>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let plane = Arc::new(Mutex::new(Plane::default()));
    let p = plane.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = l.accept().await.unwrap();
            let p = p.clone();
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
                let line = head.lines().next().unwrap().to_string();
                let (status, out) = {
                    let mut pl = p.lock().unwrap();
                    if line.starts_with("POST /v1/auth/refresh") {
                        let got: Value = serde_json::from_str(&body).unwrap();
                        if pl.revoked || got["refresh_token"] != format!("rt_{}", pl.current) {
                            pl.revoked = true;
                            (401, json!({"error": {"message": "revoked"}}))
                        } else {
                            pl.current += 1;
                            pl.refreshes += 1;
                            // Expires at once, so every call refreshes.
                            (
                                200,
                                json!({"refresh_token": format!("rt_{}", pl.current), "access_token": format!("at_{}", pl.current), "expires_in": 0}),
                            )
                        }
                    } else if line.starts_with("POST /v1/auth/device/token") {
                        if pl.pending_polls > 0 {
                            pl.pending_polls -= 1;
                            (
                                400,
                                json!({"error": {"code": "authorization_pending", "message": "waiting"}}),
                            )
                        } else {
                            (
                                200,
                                json!({"refresh_token": "rt_0", "access_token": "at_dev", "expires_in": 900}),
                            )
                        }
                    } else if line.starts_with("POST /v1/auth/device") {
                        (
                            200,
                            json!({"device_code": "dc_1", "user_code": "BCDF-GHJK", "expires_in": 600, "interval": 1,
                            "verification_uri_complete": "quark://device?code=BCDF-GHJK"}),
                        )
                    } else if line.starts_with("GET /v1/me") {
                        (200, json!({"orgs": []}))
                    } else {
                        (404, json!({}))
                    }
                };
                let body = out.to_string();
                let _ = sock
                    .write_all(format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes())
                    .await;
            });
        }
    });
    (url, plane)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_clients_share_one_rotating_sign_in_without_revoking_it() {
    let (url, plane) = control_plane().await;
    let dir = tempfile::tempdir().unwrap();
    FileSecrets::new(dir.path());
    let make = || {
        Arc::new(Cloud::new(
            Store::new(dir.path()),
            Box::new(FileSecrets::new(dir.path())),
            false,
        ))
    };
    // Signed in once: the first refresh token is on disk.
    quark_client::Secrets::set(
        &FileSecrets::new(dir.path()),
        &format!("cloud:{url}"),
        "rt_0",
    )
    .unwrap();
    let (app, bar) = (make(), make());

    let mut tasks = Vec::new();
    for i in 0..20 {
        let c = if i % 2 == 0 { app.clone() } else { bar.clone() };
        let url = url.clone();
        tasks.push(tokio::spawn(async move { c.me(&url).await }));
    }
    for t in tasks {
        t.await.unwrap().expect("signed in");
    }
    let p = plane.lock().unwrap();
    assert!(!p.revoked, "a stale refresh token was reused");
    assert_eq!(p.refreshes, 20);
}

#[tokio::test]
async fn a_revoked_sign_in_says_sign_in_again_and_forgets_the_secret() {
    let (url, plane) = control_plane().await;
    plane.lock().unwrap().revoked = true;
    let dir = tempfile::tempdir().unwrap();
    let secrets = FileSecrets::new(dir.path());
    quark_client::Secrets::set(&secrets, &format!("cloud:{url}"), "rt_0").unwrap();
    let c = Cloud::new(
        Store::new(dir.path()),
        Box::new(FileSecrets::new(dir.path())),
        false,
    );
    let err = c.me(&url).await.unwrap_err();
    assert!(err.contains("sign in again"), "{err}");
    assert_eq!(
        quark_client::Secrets::get(&secrets, &format!("cloud:{url}")).unwrap(),
        None
    );
    let err = c.me(&url).await.unwrap_err();
    assert!(err.contains("not signed in"), "{err}");
}

#[tokio::test]
async fn a_device_signs_in_once_its_code_is_approved_elsewhere() {
    let (url, plane) = control_plane().await;
    plane.lock().unwrap().pending_polls = 1;
    let dir = tempfile::tempdir().unwrap();
    let c = Cloud::new(
        Store::new(dir.path()),
        Box::new(FileSecrets::new(dir.path())),
        false,
    );
    let mut shown = None;
    c.device_sign_in(&url, "Quark CLI on test", |d| {
        shown = Some(d.user_code.clone())
    })
    .await
    .expect("signed in");
    assert_eq!(shown.as_deref(), Some("BCDF-GHJK"));
    assert_eq!(
        quark_client::Secrets::get(&FileSecrets::new(dir.path()), &format!("cloud:{url}"))
            .unwrap()
            .as_deref(),
        Some("rt_0")
    );
    assert_eq!(plane.lock().unwrap().pending_polls, 0);
}
