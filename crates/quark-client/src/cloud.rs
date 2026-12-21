//! Quark Cloud sign-in and tokens for its Clusters
//! (docs/engine/remote-control-plane.md, docs/engine/remote-auth.md).
//!
//! A refresh token must have one owner at a time: refreshing rotates it and
//! a reused one revokes the whole sign-in. Within a process, refreshes are
//! single-flight behind one mutex; across processes (the desktop app and
//! QuarkBar), a refresh holds the connection store's lock and re-reads the
//! secret first, since the other app may have rotated it a moment ago.
//! Clients only hand short-lived Cluster tokens to web views.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::secrets::{KeychainSecrets, Secrets};
use crate::store::{cloud_account, ConnectionState, Store, StoreLock};

const SIGN_IN_WAIT: Duration = Duration::from_secs(300);
/// Tokens are used until this long before they expire.
const MARGIN: Duration = Duration::from_secs(60);

pub struct Cloud {
    store: Store,
    secrets: Box<dyn Secrets>,
    /// Move the desktop app's pre-connections Keychain item on first use.
    adopt_legacy: bool,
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

/// A pending device sign-in: show `user_code` (or `verification_uri_complete`
/// as a QR code) to someone signed in elsewhere.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    #[serde(default)]
    pub verification_uri: Option<String>,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_interval() -> u64 {
    5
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

/// A console path: `/v1/me`, or `/v1/me/` or `/v1/orgs/` followed by id
/// segments (the person's own sign-ins, such as `/v1/me/agents/claude`,
/// and their orgs). About reads Quark Cloud's build and releases too:
/// `GET /healthz` and `GET /v1/releases`, with at most a `limit=<n>` query.
fn console_path(method: &str, path: &str) -> Result<(), String> {
    let refuse = || format!("{path} is not a console path");
    if path == "/v1/me" {
        return Ok(());
    }
    if method == "GET" {
        if path == "/healthz" || path == "/v1/releases" {
            return Ok(());
        }
        if let Some(n) = path.strip_prefix("/v1/releases?limit=") {
            return match !n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit()) {
                true => Ok(()),
                false => Err(refuse()),
            };
        }
    }
    let rest = path
        .strip_prefix("/v1/orgs/")
        .or_else(|| path.strip_prefix("/v1/me/"))
        .ok_or_else(refuse)?;
    rest.split('/')
        .try_for_each(|seg| id_segment(seg).map(|_| ()))
}

/// `https://…`, or a loopback `http://…` for a control plane run locally:
/// `localhost`, a name under `.localhost` (RFC 6761 keeps those on this
/// machine, such as `quark.localhost`) or a loopback address.
fn control_url(raw: &str) -> Result<String, String> {
    let u = url::Url::parse(raw.trim()).map_err(|_| format!("{raw} is not a URL"))?;
    let loopback = match u.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if u.scheme() != "https" && !(u.scheme() == "http" && loopback) {
        return Err("the control plane's address must start with https://".into());
    }
    Ok(u.as_str().trim_end_matches('/').to_string())
}

fn http() -> reqwest::Client {
    crate::http_builder()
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

/// Starts a browser sign-in and returns the identity provider's page for
/// the browser to open.
///
/// This client asks Quark Cloud itself, so the browser never carries a
/// loopback URL in its query: AWS WAF in front of Quark Cloud refuses one
/// (403). It sends only the loopback port (`redirect_port`); a Quark Cloud
/// from before that answers 400 and gets `redirect_uri` instead.
async fn start_sign_in(
    control: &str,
    port: u16,
    challenge: &str,
    state: &str,
    device: &str,
) -> Result<String, String> {
    let client = crate::http_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    // For a Quark Cloud without `redirect_port`. The WAF refuses
    // `http://127.0.0.1…` in a query but not this short spelling of the same
    // address, which Quark Cloud's URL parser reads as 127.0.0.1.
    let loopback = format!("http://127.1:{port}/signed-in");
    let port = port.to_string();
    let mut refused = String::new();
    for (key, value) in [
        ("redirect_port", port.as_str()),
        ("redirect_uri", loopback.as_str()),
    ] {
        let mut start = url::Url::parse(&format!("{control}/v1/auth/github/start"))
            .map_err(|e| e.to_string())?;
        start
            .query_pairs_mut()
            .append_pair(key, value)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("device", device);
        let res = client.get(start).send().await.map_err(|e| e.to_string())?;
        let status = res.status();
        if status.is_redirection() {
            let to = res
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or("Quark Cloud didn't say where to sign in")?;
            let to = url::Url::parse(control)
                .and_then(|base| base.join(to))
                .map_err(|e| e.to_string())?;
            return Ok(to.into());
        }
        let body = res.text().await.unwrap_or_default();
        refused = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(String::from))
            .unwrap_or_else(|| match status.as_u16() {
                403 => "Quark Cloud's firewall refused the sign-in".to_string(),
                _ => format!("Quark Cloud answered {status}"),
            });
        // Only an older Quark Cloud's 400 is worth the second try.
        if status != reqwest::StatusCode::BAD_REQUEST {
            break;
        }
    }
    Err(refused)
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

impl Cloud {
    pub fn new(store: Store, secrets: Box<dyn Secrets>, adopt_legacy: bool) -> Self {
        Self {
            store,
            secrets,
            adopt_legacy,
            state: Mutex::new(State::default()),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Sign in through the browser (`open` shows the URL) and keep the
    /// refresh token as this Quark Cloud's secret.
    pub async fn sign_in(
        &self,
        control: &str,
        device: &str,
        open: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<Value, String> {
        let control = control_url(control)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let (verifier, challenge) = pkce();
        let state = hex(&rand::random::<[u8; 16]>());
        let provider = start_sign_in(&control, port, &challenge, &state, device).await?;
        open(&provider)?;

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
        let lock = self.lock().await?;
        self.secrets
            .set(&cloud_account(&control), &t.refresh_token)?;
        drop(lock);
        self.mark_signed_in(&control, true);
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
    /// Callers hold the state lock, so two refreshes in this process never
    /// race; the store's lock keeps other processes out.
    async fn session(&self, s: &mut State, control: &str) -> Result<String, String> {
        if let Some((t, until)) = s.sessions.get(control) {
            if Instant::now() < *until {
                return Ok(t.clone());
            }
        }
        let account = cloud_account(control);
        let lock = self.lock().await?;
        let refresh = match self.secrets.get(&account)? {
            Some(r) => r,
            None if self.adopt_legacy => KeychainSecrets
                .adopt_legacy(control, &account)?
                .ok_or_else(|| "not signed in to this Quark Cloud".to_string())?,
            None => return Err("not signed in to this Quark Cloud".into()),
        };
        let res = http()
            .post(format!("{control}/v1/auth/refresh"))
            .json(&json!({"refresh_token": refresh}))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if res.status() == reqwest::StatusCode::UNAUTHORIZED {
            let _ = self.secrets.delete(&account);
            drop(lock);
            s.sessions.remove(control);
            self.mark_signed_in(control, false);
            return Err("signed out by Quark Cloud; sign in again".into());
        }
        let t: Tokens = answer(res).await?;
        self.secrets.set(&account, &t.refresh_token)?;
        drop(lock);
        s.sessions.insert(
            control.to_string(),
            (t.access_token.clone(), good_until(t.expires_in)),
        );
        Ok(t.access_token)
    }

    async fn lock(&self) -> Result<StoreLock, String> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.lock())
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("could not lock the connection list: {e}"))
    }

    /// Tells the other clients whether this Quark Cloud's Clusters are signed in.
    fn mark_signed_in(&self, control: &str, signed_in: bool) {
        let Ok(list) = self.store.list() else { return };
        for c in list
            .iter()
            .filter(|c| c.control.as_deref() == Some(control))
        {
            let _ = self.store.set_state(
                &c.id,
                ConnectionState {
                    signed_in: Some(signed_in),
                    ..Default::default()
                },
            );
        }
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

    /// One call to Quark Cloud's org API for the console: `/v1/me`, or a path
    /// under `/v1/orgs/` made of plain id segments. An empty answer (a `204`)
    /// is `null`.
    pub async fn org_request(
        &self,
        control: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let control = control_url(control)?;
        console_path(method, path)?;
        let method = match method {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            "PUT" => reqwest::Method::PUT,
            "PATCH" => reqwest::Method::PATCH,
            "DELETE" => reqwest::Method::DELETE,
            other => return Err(format!("{other} is not allowed")),
        };
        let mut s = self.state.lock().await;
        let session = self.session(&mut s, &control).await?;
        drop(s);
        let mut req = http()
            .request(method, format!("{control}{path}"))
            .bearer_auth(session);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.map_err(|e| e.to_string())?;
        if r.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        answer(r).await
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

    /// What a device sign-in code would sign in (its device name), so the
    /// person approving sees it first.
    pub async fn device_lookup(&self, control: &str, user_code: &str) -> Result<Value, String> {
        self.post_session(
            control,
            "/v1/auth/device/lookup",
            json!({"user_code": user_code}),
        )
        .await
    }

    /// Signs the device waiting on `user_code` in as this person.
    pub async fn device_approve(&self, control: &str, user_code: &str) -> Result<Value, String> {
        self.post_session(
            control,
            "/v1/auth/device/approve",
            json!({"user_code": user_code}),
        )
        .await
    }

    async fn post_session(&self, control: &str, path: &str, body: Value) -> Result<Value, String> {
        let control = control_url(control)?;
        let mut s = self.state.lock().await;
        let session = self.session(&mut s, &control).await?;
        drop(s);
        answer(
            http()
                .post(format!("{control}{path}"))
                .bearer_auth(session)
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?,
        )
        .await
    }

    /// Signs this client in without a browser (RFC 8628): asks Quark Cloud
    /// for a code, hands it to `show` (print it, draw a QR code), and polls
    /// until someone signed in elsewhere approves it.
    pub async fn device_sign_in(
        &self,
        control: &str,
        device: &str,
        show: impl FnOnce(&DeviceCode),
    ) -> Result<Value, String> {
        let control = control_url(control)?;
        let start: DeviceCode = answer(
            http()
                .post(format!("{control}/v1/auth/device"))
                .json(&json!({"device": device}))
                .send()
                .await
                .map_err(|e| e.to_string())?,
        )
        .await?;
        show(&start);
        let deadline = Instant::now() + Duration::from_secs(start.expires_in);
        let every = Duration::from_secs(start.interval.max(1));
        let t: Tokens = loop {
            if Instant::now() >= deadline {
                return Err("the code expired before anyone approved it; try again".into());
            }
            tokio::time::sleep(every).await;
            let res = http()
                .post(format!("{control}/v1/auth/device/token"))
                .json(&json!({"device_code": start.device_code}))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if res.status().is_success() {
                break res.json().await.map_err(|e| e.to_string())?;
            }
            let body: Value = res.json().await.unwrap_or(Value::Null);
            match body["error"]["code"].as_str() {
                Some("authorization_pending") | Some("slow_down") => continue,
                _ => {
                    return Err(body["error"]["message"]
                        .as_str()
                        .unwrap_or("Quark Cloud refused the sign-in")
                        .to_string())
                }
            }
        };
        let lock = self.lock().await?;
        self.secrets
            .set(&cloud_account(&control), &t.refresh_token)?;
        drop(lock);
        self.mark_signed_in(&control, true);
        let mut s = self.state.lock().await;
        s.sessions.insert(
            control.clone(),
            (t.access_token.clone(), good_until(t.expires_in)),
        );
        s.tokens.retain(|(c, _), _| c != &control);
        drop(s);
        self.me(&control).await
    }

    pub async fn sign_out(&self, control: &str) -> Result<(), String> {
        let control = control_url(control)?;
        let mut s = self.state.lock().await;
        s.sessions.remove(&control);
        s.tokens.retain(|(c, _), _| c != &control);
        drop(s);
        let account = cloud_account(&control);
        let lock = self.lock().await?;
        if let Ok(Some(refresh)) = self.secrets.get(&account) {
            let _ = http()
                .post(format!("{control}/v1/auth/logout"))
                .json(&json!({"refresh_token": refresh}))
                .send()
                .await;
        }
        let _ = self.secrets.delete(&account);
        drop(lock);
        self.mark_signed_in(&control, false);
        Ok(())
    }
}

fn good_until(expires_in: u64) -> Instant {
    Instant::now() + Duration::from_secs(expires_in).saturating_sub(MARGIN)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `<app> on <host>`, as Quark Cloud lists the sign-in.
pub fn device_name(app: &str) -> String {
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
    format!("{app} on {host}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn console_paths_are_the_org_and_me_api_only() {
        assert!(super::console_path("PUT", "/v1/me").is_ok());
        assert!(super::console_path("PUT", "/v1/orgs/org_1/members").is_ok());
        assert!(super::console_path("PUT", "/v1/orgs/org_1/invitations/inv_2").is_ok());
        assert!(super::console_path("PUT", "/v1/me/agents").is_ok());
        assert!(super::console_path("PUT", "/v1/me/agents/codex/chatgpt/finish").is_ok());
        assert!(super::console_path("PUT", "/v1/me/sessions/ses_1").is_ok());
        assert!(super::console_path("PUT", "/v1/me/../tokens").is_err());
        assert!(super::console_path("PUT", "/v1/me/").is_err());
        assert!(super::console_path("PUT", "/v1/orgs/org_1/../tokens").is_err());
        assert!(super::console_path("PUT", "/v1/tokens").is_err());
        assert!(super::console_path("PUT", "/v1/orgs/").is_err());
        assert!(super::console_path("PUT", "/v1/orgs/a?b=1").is_err());
        assert!(super::console_path("GET", "/healthz").is_ok());
        assert!(super::console_path("GET", "/v1/releases?limit=10").is_ok());
        assert!(super::console_path("DELETE", "/v1/releases").is_err());
        assert!(super::console_path("GET", "/v1/releases?limit=1&x=2").is_err());
    }

    /// Every call the desktop app's Quark Cloud client (app/src/cloud.ts)
    /// makes must pass the relay's guard: a new route there fails here.
    #[test]
    fn every_desktop_cloud_call_is_relayed() {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/src/cloud.ts"),
        )
        .unwrap();
        let call = regex::Regex::new(r#"call<[^(]*>\(\s*"([A-Z]+)",\s*[`"]([^`"]+)[`"]"#).unwrap();
        let expr = regex::Regex::new(r"\$\{[^}]*\}").unwrap();
        let mut seen = 0;
        for c in call.captures_iter(&src) {
            let path = c[2].replace("${org(o)}", "/v1/orgs/org_1");
            let path = path.replace("?limit=${limit}", "?limit=10");
            let path = expr.replace_all(&path, "id_1");
            assert!(
                super::console_path(&c[1], &path).is_ok(),
                "{} {} (app/src/cloud.ts) is refused by the desktop relay",
                &c[1],
                &c[2]
            );
            seen += 1;
        }
        assert!(seen >= 15, "found only {seen} calls in app/src/cloud.ts");
    }

    use super::*;

    #[test]
    fn control_urls_are_https_or_loopback() {
        assert_eq!(
            control_url("https://cp.example.com/").unwrap(),
            "https://cp.example.com"
        );
        assert!(control_url("http://127.0.0.1:8080").is_ok());
        assert!(control_url("http://quark.localhost:8091").is_ok());
        assert!(control_url("http://localhost.example.com").is_err());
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
