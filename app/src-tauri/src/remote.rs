//! Remote Quark: sign in to a control plane and get tokens for its data planes
//! (docs/engine/remote-control-plane.md, docs/engine/remote-auth.md).
//!
//! Everything that touches the control plane runs here, not in the webview:
//! the sign-in needs a loopback listener, the control plane serves no CORS,
//! and a refresh token must have one owner. Refreshing rotates it and a reused
//! one revokes the whole sign-in, so refreshes are single-flight behind one
//! lock, and the token lives in the system keychain, never in page storage.
//! The webview only ever holds short-lived data-plane tokens.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::AppHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

const KEYCHAIN_SERVICE: &str = "Quark remote";
const SIGN_IN_WAIT: Duration = Duration::from_secs(300);
/// Tokens are used until this long before they expire.
const MARGIN: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Remote {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// control URL → (session token, good until)
    sessions: HashMap<String, (String, Instant)>,
    /// (control URL, data plane) → token for it
    tokens: HashMap<(String, String), (DataPlaneToken, Instant)>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DataPlaneToken {
    pub token: String,
    pub address: Option<String>,
    pub role: Option<String>,
    pub expires_in: u64,
}

#[derive(Serialize)]
pub struct DataPlaneEntry {
    pub org: Value,
    pub data_plane: Value,
}

#[derive(Deserialize)]
struct Tokens {
    refresh_token: String,
    access_token: String,
    expires_in: u64,
}

/// An id from the control plane, safe as one path segment.
fn id_segment(id: &str) -> Result<&str, String> {
    if !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Ok(id)
    } else {
        Err(format!("{id:?} is not an id"))
    }
}

/// `https://…`, or a loopback `http://…` for a control plane run locally.
fn control_url(raw: &str) -> Result<String, String> {
    let u = url::Url::parse(raw.trim()).map_err(|_| format!("{raw} is not a URL"))?;
    let loopback = matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if u.scheme() != "https" && !(u.scheme() == "http" && loopback) {
        return Err("the control plane's address must start with https://".into());
    }
    Ok(u.as_str().trim_end_matches('/').to_string())
}

fn keychain(control: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, control).map_err(|e| e.to_string())
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("http client")
}

async fn answer<T: serde::de::DeserializeOwned>(r: reqwest::Response) -> Result<T, String> {
    let status = r.status();
    let body = r.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(String::from))
            .unwrap_or_else(|| format!("the control plane answered {status}"));
        return Err(msg);
    }
    serde_json::from_str(&body).map_err(|e| e.to_string())
}

/// A PKCE verifier and its S256 challenge.
fn pkce() -> (String, String) {
    let verifier = B64.encode(rand::random::<[u8; 32]>());
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// The `code` and `state` of the one request a browser sends the listener.
fn callback_params(request: &str) -> Option<(String, String)> {
    let target = request.lines().next()?.split_whitespace().nth(1)?;
    let u = url::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let mut code = None;
    let mut state = None;
    for (k, v) in u.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            _ => {}
        }
    }
    Some((code?, state?))
}

impl Remote {
    /// Sign in through the browser and keep the refresh token in the keychain.
    pub async fn sign_in(&self, app: &AppHandle, control: &str) -> Result<Value, String> {
        use tauri_plugin_opener::OpenerExt;
        let control = control_url(control)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let (verifier, challenge) = pkce();
        let state = hex(&rand::random::<[u8; 16]>());
        let mut start = url::Url::parse(&format!("{control}/v1/auth/github/start"))
            .map_err(|e| e.to_string())?;
        start
            .query_pairs_mut()
            .append_pair(
                "redirect_uri",
                &format!("http://127.0.0.1:{port}/signed-in"),
            )
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("device", &device_name());
        app.opener()
            .open_url(start.as_str(), None::<&str>)
            .map_err(|e| e.to_string())?;

        let code = tokio::time::timeout(SIGN_IN_WAIT, async {
            loop {
                let (mut sock, _) = listener.accept().await.map_err(|e| e.to_string())?;
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let Some((code, got_state)) = callback_params(&request) else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                        .await;
                    continue;
                };
                let ok = got_state == state;
                let page = if ok {
                    "Signed in to Quark. You can close this tab and go back to the app."
                } else {
                    "This sign-in was not started by Quark. Close this tab and try again."
                };
                let _ = sock
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
                            page.len()
                        )
                        .as_bytes(),
                    )
                    .await;
                if ok {
                    return Ok::<String, String>(code);
                }
            }
        })
        .await
        .map_err(|_| "sign-in timed out; try again".to_string())??;

        let t: Tokens = answer(
            http()
                .post(format!("{control}/v1/auth/token"))
                .json(&json!({"code": code, "code_verifier": verifier}))
                .send()
                .await
                .map_err(|e| e.to_string())?,
        )
        .await?;
        keychain(&control)?
            .set_password(&t.refresh_token)
            .map_err(|e| e.to_string())?;
        let mut s = self.state.lock().await;
        s.sessions.insert(
            control.clone(),
            (t.access_token.clone(), good_until(t.expires_in)),
        );
        s.tokens.retain(|(c, _), _| c != &control);
        drop(s);
        self.me(&control).await
    }

    /// A session token, refreshing (and rotating the refresh token) when due.
    /// Callers hold the state lock, so two refreshes never race.
    async fn session(&self, s: &mut State, control: &str) -> Result<String, String> {
        if let Some((t, until)) = s.sessions.get(control) {
            if Instant::now() < *until {
                return Ok(t.clone());
            }
        }
        let entry = keychain(control)?;
        let refresh = entry
            .get_password()
            .map_err(|_| "not signed in to this control plane".to_string())?;
        let res = http()
            .post(format!("{control}/v1/auth/refresh"))
            .json(&json!({"refresh_token": refresh}))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if res.status() == reqwest::StatusCode::UNAUTHORIZED {
            let _ = entry.delete_credential();
            s.sessions.remove(control);
            return Err("signed out by the control plane; sign in again".into());
        }
        let t: Tokens = answer(res).await?;
        entry
            .set_password(&t.refresh_token)
            .map_err(|e| e.to_string())?;
        s.sessions.insert(
            control.to_string(),
            (t.access_token.clone(), good_until(t.expires_in)),
        );
        Ok(t.access_token)
    }

    pub async fn me(&self, control: &str) -> Result<Value, String> {
        let control = control_url(control)?;
        let mut s = self.state.lock().await;
        let session = self.session(&mut s, &control).await?;
        drop(s);
        answer(
            http()
                .get(format!("{control}/v1/me"))
                .bearer_auth(session)
                .send()
                .await
                .map_err(|e| e.to_string())?,
        )
        .await
    }

    /// An org's GitHub link and, for an admin, the installations they may
    /// link.
    pub async fn org_github(&self, control: &str, org: &str) -> Result<Value, String> {
        let (control, org) = (control_url(control)?, id_segment(org)?);
        let mut s = self.state.lock().await;
        let session = self.session(&mut s, &control).await?;
        drop(s);
        answer(
            http()
                .get(format!("{control}/v1/orgs/{org}/github"))
                .bearer_auth(session)
                .send()
                .await
                .map_err(|e| e.to_string())?,
        )
        .await
    }

    /// Link `installation` to `org` (admins).
    pub async fn link_github(
        &self,
        control: &str,
        org: &str,
        installation: i64,
    ) -> Result<Value, String> {
        let (control, org) = (control_url(control)?, id_segment(org)?);
        let mut s = self.state.lock().await;
        let session = self.session(&mut s, &control).await?;
        drop(s);
        answer(
            http()
                .put(format!("{control}/v1/orgs/{org}/github"))
                .bearer_auth(session)
                .json(&serde_json::json!({"installation_id": installation}))
                .send()
                .await
                .map_err(|e| e.to_string())?,
        )
        .await
    }

    /// Every data plane of every org the user belongs to.
    pub async fn data_planes(&self, control: &str) -> Result<Vec<DataPlaneEntry>, String> {
        let control = control_url(control)?;
        let me = self.me(&control).await?;
        let mut s = self.state.lock().await;
        let session = self.session(&mut s, &control).await?;
        drop(s);
        let mut out = Vec::new();
        for org in me["orgs"].as_array().cloned().unwrap_or_default() {
            let id = org["id"].as_str().unwrap_or_default().to_string();
            let list: Value = answer(
                http()
                    .get(format!("{control}/v1/orgs/{id}/data-planes"))
                    .bearer_auth(&session)
                    .send()
                    .await
                    .map_err(|e| e.to_string())?,
            )
            .await?;
            for dp in list["data_planes"].as_array().cloned().unwrap_or_default() {
                out.push(DataPlaneEntry {
                    org: org.clone(),
                    data_plane: dp,
                });
            }
        }
        Ok(out)
    }

    /// A token for `data_plane`, minted again when it is near expiry or the
    /// caller saw it refused (`fresh`).
    pub async fn token(
        &self,
        control: &str,
        data_plane: &str,
        fresh: bool,
    ) -> Result<DataPlaneToken, String> {
        let control = control_url(control)?;
        let key = (control.clone(), data_plane.to_string());
        let mut s = self.state.lock().await;
        if !fresh {
            if let Some((t, until)) = s.tokens.get(&key) {
                if Instant::now() < *until {
                    return Ok(t.clone());
                }
            }
        }
        let session = self.session(&mut s, &control).await?;
        let t: DataPlaneToken = answer(
            http()
                .post(format!("{control}/v1/tokens"))
                .bearer_auth(session)
                .json(&json!({"data_plane": data_plane}))
                .send()
                .await
                .map_err(|e| e.to_string())?,
        )
        .await?;
        s.tokens.insert(key, (t.clone(), good_until(t.expires_in)));
        Ok(t)
    }

    pub async fn sign_out(&self, control: &str) -> Result<(), String> {
        let control = control_url(control)?;
        let mut s = self.state.lock().await;
        s.sessions.remove(&control);
        s.tokens.retain(|(c, _), _| c != &control);
        drop(s);
        let entry = keychain(&control)?;
        if let Ok(refresh) = entry.get_password() {
            let _ = http()
                .post(format!("{control}/v1/auth/logout"))
                .json(&json!({"refresh_token": refresh}))
                .send()
                .await;
        }
        let _ = entry.delete_credential();
        Ok(())
    }
}

fn good_until(expires_in: u64) -> Instant {
    Instant::now() + Duration::from_secs(expires_in).saturating_sub(MARGIN)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn device_name() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        })
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "this computer".into());
    format!("Quark app on {host}")
}

// ---- commands -------------------------------------------------------------

#[tauri::command]
pub async fn remote_sign_in(
    app: AppHandle,
    remote: tauri::State<'_, Remote>,
    control: String,
) -> Result<Value, String> {
    remote.sign_in(&app, &control).await
}

#[tauri::command]
pub async fn remote_me(remote: tauri::State<'_, Remote>, control: String) -> Result<Value, String> {
    remote.me(&control).await
}

#[tauri::command]
pub async fn remote_data_planes(
    remote: tauri::State<'_, Remote>,
    control: String,
) -> Result<Vec<DataPlaneEntry>, String> {
    remote.data_planes(&control).await
}

#[tauri::command]
pub async fn remote_token(
    remote: tauri::State<'_, Remote>,
    control: String,
    data_plane: String,
    fresh: bool,
) -> Result<DataPlaneToken, String> {
    remote.token(&control, &data_plane, fresh).await
}

#[tauri::command]
pub async fn remote_org_github(
    remote: tauri::State<'_, Remote>,
    control: String,
    org: String,
) -> Result<Value, String> {
    remote.org_github(&control, &org).await
}

#[tauri::command]
pub async fn remote_link_github(
    remote: tauri::State<'_, Remote>,
    control: String,
    org: String,
    installation: i64,
) -> Result<Value, String> {
    remote.link_github(&control, &org, installation).await
}

#[tauri::command]
pub async fn remote_sign_out(
    remote: tauri::State<'_, Remote>,
    control: String,
) -> Result<(), String> {
    remote.sign_out(&control).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_urls_are_https_or_loopback() {
        assert_eq!(
            control_url("https://cp.example.com/").unwrap(),
            "https://cp.example.com"
        );
        assert!(control_url("http://127.0.0.1:8080").is_ok());
        assert!(control_url("http://cp.example.com").is_err());
        assert!(control_url("cp.example.com").is_err());
    }

    #[test]
    fn the_callback_gives_code_and_state() {
        let req = "GET /signed-in?code=lc_abc&state=s1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(
            callback_params(req),
            Some(("lc_abc".to_string(), "s1".to_string()))
        );
        assert_eq!(callback_params("GET /favicon.ico HTTP/1.1\r\n\r\n"), None);
    }

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        let (v, c) = pkce();
        assert_eq!(v.len(), 43);
        assert_eq!(c, B64.encode(Sha256::digest(v.as_bytes())));
    }
}
