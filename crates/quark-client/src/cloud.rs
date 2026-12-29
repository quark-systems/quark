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

/// Whether `u` is on this computer: `localhost`, a name under
/// `.localhost` (RFC 6761 keeps those on this machine, such as
/// `quark.localhost`) or a loopback address.
fn is_loopback_host(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// `https://…`, or a loopback `http://…` for a control plane run locally.
fn control_url(raw: &str) -> Result<String, String> {
    let u = url::Url::parse(raw.trim()).map_err(|_| format!("{raw} is not a URL"))?;
    if u.scheme() != "https" && !(u.scheme() == "http" && is_loopback_host(&u)) {
        return Err("the control plane's address must start with https://".into());
    }
    Ok(u.as_str().trim_end_matches('/').to_string())
}

/// Every Quark Cloud request goes through this client, which never follows
/// redirects: token exchange, refresh, device token requests and sign-out
/// carry a code, a verifier or a refresh token, and a redirect must be an
/// error, not a second address handed the secret. The console calls use it
/// too — none of them relies on a redirect, and a session token is no safer
/// than a refresh token on a second address.
fn http() -> reqwest::Client {
    crate::http_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .expect("http client")
}

/// The fixed text for a success answer Quark can't read: the parse
/// error itself can hold text from the server, so it is never shown.
const UNREADABLE_ANSWER: &str = "Quark Cloud gave an answer Quark can't read";

/// The fixed text for a redirect (301, 302, 307 or 308) on any request
/// except the start and discovery: the new address is never shown.
const MOVED: &str = "This Quark Cloud's address has moved";

fn is_moved(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::MOVED_PERMANENTLY
            | reqwest::StatusCode::FOUND
            | reqwest::StatusCode::TEMPORARY_REDIRECT
            | reqwest::StatusCode::PERMANENT_REDIRECT
    )
}

/// Text from a server is shown only from Quark's own JSON error
/// (`error.message`), cleaned and at most 300 characters. Web pages and
/// raw bodies are never shown.
///
/// Each line break (`\r\n` counts as one) and each tab becomes one
/// space. Control characters and invisible or format characters are
/// removed: U+061C, U+200B, U+200E, U+200F, U+2028 to U+202E, U+2060 to
/// U+206F, U+FEFF and U+E0000 to U+E007F. U+200C and U+200D stay: scripts
/// and emoji need them. Then the text is trimmed, then cut at 300
/// characters.
fn clean_message(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' => out.push(' '),
            c if c.is_control()
                || matches!(c as u32,
                    0x061C | 0x200B | 0x200E | 0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xFEFF
                    | 0xE0000..=0xE007F) =>
            {
                // Removed.
            }
            c => out.push(c),
        }
    }
    out.trim().chars().take(300).collect()
}

/// The message for a refused answer: Quark's JSON error when there is one
/// (and it cleans to something), the firewall text for a 403 without one,
/// and a plain status line for the rest (the start request says "Quark
/// Cloud", other calls "the control plane", as before). Sign-in requests
/// (start, token exchange, refresh, device sign-in) say the firewall
/// refused the sign-in; the console calls say it refused the request.
fn server_error_message(
    status: reqwest::StatusCode,
    body: &[u8],
    who: &str,
    sign_in: bool,
) -> String {
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        if let Some(m) = v["error"]["message"].as_str() {
            let cleaned = clean_message(m);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    if status == reqwest::StatusCode::FORBIDDEN {
        return if sign_in {
            "Quark Cloud's firewall refused the sign-in".to_string()
        } else {
            "Quark Cloud's firewall refused the request".to_string()
        };
    }
    format!("{who} answered {status}")
}

async fn answer<T: serde::de::DeserializeOwned>(
    r: reqwest::Response,
    sign_in: bool,
) -> Result<T, String> {
    let status = r.status();
    if is_moved(status) {
        return Err(MOVED.to_string());
    }
    let body = r.bytes().await.map_err(|e| e.without_url().to_string())?;
    if !status.is_success() {
        return Err(server_error_message(
            status,
            &body,
            "the control plane",
            sign_in,
        ));
    }
    serde_json::from_slice(&body).map_err(|_| UNREADABLE_ANSWER.to_string())
}

/// Reads at most `limit + 1` bytes of a response, so a caller can tell a
/// body over the limit from one at it without reading more. A connection
/// that breaks mid-body is an error, distinct from a short body: a body
/// cut off after the old refusal text is not the whole body.
async fn read_capped(mut r: reqwest::Response, limit: usize) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    while out.len() <= limit {
        match r.chunk().await {
            Ok(Some(chunk)) => {
                let room = limit + 1 - out.len();
                out.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            Ok(None) => break,
            Err(_) => return Err(()),
        }
    }
    Ok(out)
}

/// What `GET /.well-known/quark-cloud.json` told us about a Quark Cloud.
#[derive(Debug, PartialEq, Eq)]
enum Discovery {
    /// Schema 1, listing `redirect_port` and `S256`: start once, the new way.
    Supported,
    /// A valid answer from a Quark Cloud newer than this app: no start.
    Newer,
    /// "Not here": 404, a redirect, or a 200 web page. The start is tried
    /// once, and only the old refusal below may lead to the old way.
    NotHere,
    /// Anything else (403, 429, 5xx, a timeout, no connection, broken or
    /// non-discovery JSON, a 200 with another content type): the start is
    /// tried once, the old way never, and the exact old refusal means
    /// discovery itself could not be checked.
    Unknown,
}

/// A parseable discovery answer. `None` means the body is not a discovery
/// answer at all (broken JSON, or JSON without the discovery shape).
fn parse_discovery(body: &[u8]) -> Option<Discovery> {
    let v: Value = serde_json::from_slice(body).ok()?;
    // Read `schema` first: a higher integer schema is Newer whatever
    // else the answer holds, since a new number exists exactly for
    // changed shapes. Only schema 1 needs the rest to be read.
    let schema = v.get("schema")?.as_u64()?;
    if schema > 1 {
        return Some(Discovery::Newer);
    }
    if schema != 1 {
        return None;
    }
    let sign_in = v.get("sign_in")?.as_object()?;
    let params: Vec<&str> = sign_in
        .get("start_parameters")?
        .as_array()?
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    let methods: Vec<&str> = sign_in
        .get("code_challenge_methods")?
        .as_array()?
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    // The list says what quark-control takes, not what a firewall in front
    // of it lets through, so `redirect_uri` in the list never makes the app
    // send a loopback address: only `redirect_port` and S256 count here.
    // A list naming only `redirect_uri` is a newer server for this app.
    if params.contains(&"redirect_port") && methods.contains(&"S256") {
        Some(Discovery::Supported)
    } else {
        Some(Discovery::Newer)
    }
}

/// Classifies a discovery answer. A 200 counts only with a JSON content
/// type: a web page (text/html) is "not here", any other content type is
/// unknown. Extra fields in a valid answer are ignored.
fn classify_discovery(
    status: reqwest::StatusCode,
    content_type: Option<&str>,
    body: Option<&[u8]>,
) -> Discovery {
    if status.is_redirection() || status == reqwest::StatusCode::NOT_FOUND {
        return Discovery::NotHere;
    }
    if status != reqwest::StatusCode::OK {
        return Discovery::Unknown;
    }
    let is_json = content_type
        .and_then(|ct| ct.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return if content_type.is_some_and(|ct| {
            ct.split(';')
                .next()
                .is_some_and(|e| e.trim().eq_ignore_ascii_case("text/html"))
        }) {
            Discovery::NotHere
        } else {
            Discovery::Unknown
        };
    }
    match body.and_then(parse_discovery) {
        Some(d) => d,
        None => Discovery::Unknown,
    }
}

/// Asks Quark Cloud what sign-in it supports: 3 seconds per try, at
/// most two tries, no redirects followed, at most 16 KB read. One more
/// try only when no connection could be made; a timeout or an error
/// answer is not tried again.
async fn fetch_discovery(control: &str) -> Discovery {
    for _ in 0..2 {
        let client = crate::http_builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build();
        let Ok(client) = client else {
            return Discovery::Unknown;
        };
        let res = match client
            .get(format!("{control}/.well-known/quark-cloud.json"))
            .send()
            .await
        {
            Ok(res) => res,
            Err(e) if e.is_connect() => continue,
            Err(_) => return Discovery::Unknown,
        };
        let status = res.status();
        let content_type = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        if status == reqwest::StatusCode::OK
            && content_type.as_deref().is_some_and(|ct| {
                ct.split(';')
                    .next()
                    .is_some_and(|e| e.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            let Ok(body) = read_capped(res, 16 * 1024).await else {
                return Discovery::Unknown;
            };
            if body.len() > 16 * 1024 {
                return Discovery::Unknown;
            }
            return classify_discovery(status, content_type.as_deref(), Some(&body));
        }
        return classify_discovery(status, content_type.as_deref(), None);
    }
    Discovery::Unknown
}

/// The one refusal only a Quark Cloud from before #650 gives for a missing
/// `redirect_uri`: status 400 whose whole body is this text.
const LEGACY_REFUSAL: &str = "Failed to deserialize query string: missing field `redirect_uri`";

/// A start answer: the identity provider's page, or a refusal. `legacy`
/// says the refusal was the exact old one, byte for byte.
enum StartOutcome {
    Page(String),
    Refused { message: String, legacy: bool },
}

/// One start request with one redirect parameter. A redirect's address is
/// checked before it is returned, so `open` is never called with one that
/// is not a web address.
async fn do_start(
    control: &str,
    challenge: &str,
    state: &str,
    device: &str,
    key: &str,
    value: &str,
) -> Result<StartOutcome, String> {
    let client = http();
    let mut start =
        url::Url::parse(&format!("{control}/v1/auth/github/start")).map_err(|e| e.to_string())?;
    start
        .query_pairs_mut()
        .append_pair(key, value)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("device", device);
    let res = client
        .get(start)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let status = res.status();
    if status.is_redirection() {
        let to = res
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or("Quark Cloud didn't say where to sign in")?;
        let to = url::Url::parse(control)
            .and_then(|base| base.join(to))
            .map_err(|_| "Quark Cloud didn't say where to sign in".to_string())?;
        return validate_sign_in_page(control, &to).map(StartOutcome::Page);
    }
    // Up to 16 KB is read for the reason. The old refusal counts only
    // when the whole body is at most 1 KB and equal to the text, never
    // "contains", and a body cut off mid-read never counts.
    let Ok(body) = read_capped(res, 16 * 1024).await else {
        return Ok(StartOutcome::Refused {
            message: server_error_message(status, &[], "Quark Cloud", true),
            legacy: false,
        });
    };
    let legacy = status == reqwest::StatusCode::BAD_REQUEST
        && body.len() <= 1024
        && body == LEGACY_REFUSAL.as_bytes();
    Ok(StartOutcome::Refused {
        message: server_error_message(status, &body, "Quark Cloud", true),
        legacy,
    })
}

/// The sign-in page's address is opened only if it is https, or http on
/// this computer when Quark Cloud itself runs on this computer (the same
/// "on this computer" test as `control_url`: `is_loopback_host`).
fn validate_sign_in_page(control: &str, page: &url::Url) -> Result<String, String> {
    let local_control =
        url::Url::parse(control).is_ok_and(|c| c.scheme() == "http" && is_loopback_host(&c));
    if page.scheme() == "https"
        || (page.scheme() == "http" && is_loopback_host(page) && local_control)
    {
        Ok(page.as_str().to_string())
    } else {
        Err("The sign-in page must be a web address.".to_string())
    }
}

/// Starts a browser sign-in and returns the identity provider's page for
/// the browser to open.
///
/// This client asks Quark Cloud itself, so the browser never carries a
/// loopback URL in its query: AWS WAF in front of Quark Cloud refuses one
/// (403). Discovery is asked first (see `fetch_discovery`); with a valid
/// answer the start is sent once with `redirect_port`. Without one, the
/// start is still sent once that way, and the old way is tried only after
/// a "not here" from discovery and the exact old refusal.
async fn start_sign_in(
    control: &str,
    port: u16,
    challenge: &str,
    state: &str,
    device: &str,
) -> Result<String, String> {
    let discovery = fetch_discovery(control).await;
    if discovery == Discovery::Newer {
        return Err(
            "This Quark Cloud needs a newer version of Quark. Update the app and try again."
                .to_string(),
        );
    }
    match do_start(
        control,
        challenge,
        state,
        device,
        "redirect_port",
        &port.to_string(),
    )
    .await?
    {
        StartOutcome::Page(page) => Ok(page),
        StartOutcome::Refused { message, legacy } => match (discovery, legacy) {
            (Discovery::NotHere, true) => {
                legacy_start(control, port, challenge, state, device).await
            }
            (Discovery::Unknown, true) => Err(
                "Couldn't check what this Quark Cloud supports. Try again in a moment.".to_string(),
            ),
            _ => Err(message),
        },
    }
}

/// The old way, for Quark Clouds from before #650 only: 0.5.0-beta.1,
/// 0.5.0-beta.2 and builds up to fde1f85. It sends `redirect_uri` instead
/// of `redirect_port`, once. The WAF refuses `http://127.0.0.1…` in a
/// query but not this short spelling of the same address, which Quark
/// Cloud's URL parser reads as 127.0.0.1. Remove this function, and the
/// "not here" allowance for it, once the oldest supported Quark Cloud is
/// 0.5.0-beta.3 or later.
async fn legacy_start(
    control: &str,
    port: u16,
    challenge: &str,
    state: &str,
    device: &str,
) -> Result<String, String> {
    let loopback = format!("http://127.1:{port}/signed-in");
    match do_start(control, challenge, state, device, "redirect_uri", &loopback).await? {
        StartOutcome::Page(page) => Ok(page),
        StartOutcome::Refused { message, .. } => Err(message),
    }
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
                .map_err(|e| e.without_url().to_string())?,
            true,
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
            .map_err(|e| e.without_url().to_string())?;
        if res.status() == reqwest::StatusCode::UNAUTHORIZED {
            let _ = self.secrets.delete(&account);
            drop(lock);
            s.sessions.remove(control);
            self.mark_signed_in(control, false);
            return Err("signed out by Quark Cloud; sign in again".into());
        }
        let t: Tokens = answer(res, true).await?;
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
                .map_err(|e| e.without_url().to_string())?,
            false,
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
                .map_err(|e| e.without_url().to_string())?,
            false,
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
                .map_err(|e| e.without_url().to_string())?,
            false,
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
        let r = req.send().await.map_err(|e| e.without_url().to_string())?;
        if r.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        answer(r, false).await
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
                    .map_err(|e| e.without_url().to_string())?,
                false,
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
                .map_err(|e| e.without_url().to_string())?,
            false,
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
                .map_err(|e| e.without_url().to_string())?,
            true,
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
                .map_err(|e| e.without_url().to_string())?,
            true,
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
                .map_err(|e| e.without_url().to_string())?;
            let status = res.status();
            if status.is_success() {
                break res
                    .json()
                    .await
                    .map_err(|_| UNREADABLE_ANSWER.to_string())?;
            }
            if is_moved(status) {
                return Err(MOVED.to_string());
            }
            let body = res.bytes().await.map_err(|e| e.without_url().to_string())?;
            let code = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v["error"]["code"].as_str().map(String::from));
            match code.as_deref() {
                Some("authorization_pending") | Some("slow_down") => continue,
                _ => return Err(server_error_message(status, &body, "Quark Cloud", true)),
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
    fn discovery_classification_follows_the_table() {
        use reqwest::StatusCode as S;
        let ok = b"{\"schema\":1,\"sign_in\":{\"start_parameters\":[\"redirect_port\",\"redirect_uri\"],\"code_challenge_methods\":[\"S256\"]}}";
        assert_eq!(
            classify_discovery(S::OK, Some("application/json"), Some(ok)),
            Discovery::Supported
        );
        // Both names, in either order, still mean redirect_port only.
        let reversed = b"{\"schema\":1,\"sign_in\":{\"start_parameters\":[\"redirect_uri\",\"redirect_port\"],\"code_challenge_methods\":[\"S256\"]},\"extra\":true}";
        assert_eq!(
            classify_discovery(
                S::OK,
                Some("application/json; charset=utf-8"),
                Some(reversed)
            ),
            Discovery::Supported
        );
        // Only redirect_uri named: a newer server for this app.
        let only_uri = b"{\"schema\":1,\"sign_in\":{\"start_parameters\":[\"redirect_uri\"],\"code_challenge_methods\":[\"S256\"]}}";
        assert_eq!(
            classify_discovery(S::OK, Some("application/json"), Some(only_uri)),
            Discovery::Newer
        );
        let no_s256 = b"{\"schema\":1,\"sign_in\":{\"start_parameters\":[\"redirect_port\"],\"code_challenge_methods\":[\"S384\"]}}";
        assert_eq!(
            classify_discovery(S::OK, Some("application/json"), Some(no_s256)),
            Discovery::Newer
        );
        let newer = b"{\"schema\":2,\"sign_in\":{\"start_parameters\":[\"redirect_port\"],\"code_challenge_methods\":[\"S256\"]}}";
        assert_eq!(
            classify_discovery(S::OK, Some("application/json"), Some(newer)),
            Discovery::Newer
        );
        assert_eq!(
            classify_discovery(S::OK, Some("application/json"), Some(b"not json")),
            Discovery::Unknown
        );
        assert_eq!(
            classify_discovery(S::OK, Some("application/json"), Some(b"{\"schema\":1}")),
            Discovery::Unknown
        );
        assert_eq!(
            classify_discovery(S::OK, Some("text/html"), Some(b"<html>")),
            Discovery::NotHere
        );
        assert_eq!(
            classify_discovery(S::OK, Some("text/plain"), Some(b"hi")),
            Discovery::Unknown
        );
        assert_eq!(
            classify_discovery(S::NOT_FOUND, None, None),
            Discovery::NotHere
        );
        assert_eq!(
            classify_discovery(S::MOVED_PERMANENTLY, None, None),
            Discovery::NotHere
        );
        assert_eq!(
            classify_discovery(S::FORBIDDEN, None, None),
            Discovery::Unknown
        );
        assert_eq!(
            classify_discovery(S::INTERNAL_SERVER_ERROR, None, None),
            Discovery::Unknown
        );
    }

    #[test]
    fn discovery_shape_edge_cases_are_unknown_or_newer_not_a_panic() {
        use reqwest::StatusCode as S;
        let classify =
            |body: &[u8]| classify_discovery(S::OK, Some("application/json"), Some(body));
        // Missing keys in sign_in: Unknown, never a panic.
        assert_eq!(
            classify(br#"{"schema":1,"sign_in":{}}"#),
            Discovery::Unknown
        );
        assert_eq!(
            classify(br#"{"schema":1,"sign_in":{"start_parameters":["redirect_port"]}}"#),
            Discovery::Unknown
        );
        assert_eq!(
            classify(br#"{"schema":1,"sign_in":{"code_challenge_methods":["S256"]}}"#),
            Discovery::Unknown
        );
        assert_eq!(classify(br#"{"schema":1}"#), Discovery::Unknown);
        // Values of a wrong kind for schema, sign_in and both lists.
        let cases: &[&[u8]] = &[
            br#"{"schema":null,"sign_in":{}}"#,
            br#"{"schema":"1","sign_in":{}}"#,
            br#"{"schema":1.5,"sign_in":{}}"#,
            br#"{"schema":1,"sign_in":null}"#,
            br#"{"schema":1,"sign_in":"yes"}"#,
            br#"{"schema":1,"sign_in":3}"#,
            br#"{"schema":1,"sign_in":[]}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":null,"code_challenge_methods":[]}}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":"redirect_port","code_challenge_methods":[]}}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":3,"code_challenge_methods":[]}}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":{},"code_challenge_methods":[]}}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":[],"code_challenge_methods":null}}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":[],"code_challenge_methods":"S256"}}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":[],"code_challenge_methods":3}}"#,
            br#"{"schema":1,"sign_in":{"start_parameters":[],"code_challenge_methods":{}}}"#,
            br#"null"#,
            br#"[]"#,
            br#""1""#,
        ];
        for body in cases {
            assert_eq!(
                classify(body),
                Discovery::Unknown,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        // A higher integer schema is Newer whatever else it holds.
        let cases: &[&[u8]] = &[
            br#"{"schema":2}"#,
            br#"{"schema":2,"sign_in":[]}"#,
            br#"{"schema":2,"sign_in":{"start_parameters":[]}}"#,
            br#"{"schema":99}"#,
        ];
        for body in cases {
            assert_eq!(
                classify(body),
                Discovery::Newer,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn server_messages_are_plain_and_short() {
        assert_eq!(
            server_error_message(
                reqwest::StatusCode::FORBIDDEN,
                b"not json",
                "Quark Cloud",
                true
            ),
            "Quark Cloud's firewall refused the sign-in"
        );
        assert_eq!(
            server_error_message(
                reqwest::StatusCode::FORBIDDEN,
                b"not json",
                "the control plane",
                false
            ),
            "Quark Cloud's firewall refused the request"
        );
        assert_eq!(
            server_error_message(
                reqwest::StatusCode::BAD_REQUEST,
                br#"{"error":{"message":"bad\u0007thing"}}"#,
                "Quark Cloud",
                true,
            ),
            "badthing"
        );
        let long = format!(r#"{{"error":{{"message":"{}"}}}}"#, "x".repeat(400));
        assert_eq!(
            server_error_message(
                reqwest::StatusCode::BAD_REQUEST,
                long.as_bytes(),
                "Quark Cloud",
                true,
            )
            .chars()
            .count(),
            300
        );
        // A multibyte cut stays on a character boundary.
        let wide = format!(r#"{{"error":{{"message":"{}"}}}}"#, "é".repeat(400));
        assert_eq!(
            server_error_message(
                reqwest::StatusCode::BAD_REQUEST,
                wide.as_bytes(),
                "Quark Cloud",
                true,
            )
            .chars()
            .count(),
            300
        );
        assert_eq!(
            server_error_message(reqwest::StatusCode::BAD_GATEWAY, b"", "Quark Cloud", true),
            "Quark Cloud answered 502 Bad Gateway"
        );
        // A reason that cleans to nothing shows the no-reason text, not "".
        assert_eq!(
            server_error_message(
                reqwest::StatusCode::BAD_REQUEST,
                br#"{"error":{"message":"\u0007\u0008"}}"#,
                "Quark Cloud",
                true,
            ),
            "Quark Cloud answered 400 Bad Request"
        );
    }

    #[test]
    fn clean_message_removes_invisible_characters_and_keeps_joiners() {
        // Both ends of each removed range.
        for c in [
            '\u{061C}',
            '\u{200B}',
            '\u{200E}',
            '\u{200F}',
            '\u{2028}',
            '\u{202E}',
            '\u{2060}',
            '\u{206F}',
            '\u{FEFF}',
            '\u{E0000}',
            '\u{E007F}',
            '\u{0007}',
        ] {
            assert_eq!(clean_message(&format!("a{c}b")), "ab", "U+{:04X}", c as u32);
        }
        // U+200C and U+200D stay: an emoji joined with U+200D stays whole.
        assert_eq!(clean_message("a\u{200C}b"), "a\u{200C}b");
        assert_eq!(
            clean_message("\u{1F468}\u{200D}\u{1F469}"),
            "\u{1F468}\u{200D}\u{1F469}"
        );
        // Line breaks (\r\n is one) and tabs become one space.
        assert_eq!(clean_message("a\r\nb\rc\nd\te"), "a b c d e");
        // Trim, then at most 300 characters.
        assert_eq!(clean_message("  padded  "), "padded");
        assert_eq!(clean_message(&"x".repeat(400)).chars().count(), 300);
    }

    #[test]
    fn a_reason_of_only_removed_characters_uses_the_no_reason_text() {
        assert_eq!(
            server_error_message(
                reqwest::StatusCode::BAD_REQUEST,
                br#"{"error":{"message":"\u200B\uFEFF"}}"#,
                "Quark Cloud",
                true,
            ),
            "Quark Cloud answered 400 Bad Request"
        );
    }

    #[test]
    fn sign_in_pages_must_be_web_addresses() {
        let https = url::Url::parse("https://login.example.com").unwrap();
        assert!(validate_sign_in_page("https://cp.example.com", &https).is_ok());
        let other = url::Url::parse("http://evil.example.com").unwrap();
        assert_eq!(
            validate_sign_in_page("https://cp.example.com", &other).unwrap_err(),
            "The sign-in page must be a web address."
        );
        // http on this computer only when Quark Cloud itself is local.
        let local = url::Url::parse("http://127.0.0.1:1/cb").unwrap();
        assert!(validate_sign_in_page("http://127.0.0.1:8091", &local).is_ok());
        assert!(validate_sign_in_page("https://cp.example.com", &local).is_err());
        assert!(validate_sign_in_page(
            "http://127.0.0.1:8091",
            &url::Url::parse("file:///etc/passwd").unwrap()
        )
        .is_err());
        assert!(validate_sign_in_page(
            "http://127.0.0.1:8091",
            &url::Url::parse("javascript:alert(1)").unwrap()
        )
        .is_err());
        assert!(validate_sign_in_page(
            "http://127.0.0.1:8091",
            &url::Url::parse("quark://signed-in").unwrap()
        )
        .is_err());
    }

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        let (v, c) = pkce();
        assert_eq!(v.len(), 43);
        assert_eq!(c, B64.encode(Sha256::digest(v.as_bytes())));
    }
}
