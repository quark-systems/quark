//! Sign-in for a person's own Quark: each device pairs once with a code.
//!
//! The hosted listener (`--hosted-listen`) is reached over a network, with no
//! Quark Cloud in front of it. Unless the operator chose another check
//! ([`crate::hosted_auth`]), every caller there must be a device that signed
//! in:
//!
//! 1. Someone who is already in (on the machine itself with `quarkd pair`,
//!    or on a signed-in device) asks for a code: `POST /v1/paired-devices/codes`.
//!    It is good once, for ten minutes.
//! 2. The new device sends it with its name to `POST /v1/paired-devices/pair`, the
//!    one endpoint open to a caller that hasn't signed in, and gets a token
//!    of its own. A browser gets it as a cookie its page can't read.
//! 3. It sends the token on every request: `Authorization: Bearer`, the
//!    `bearer.<token>` subprotocol on a WebSocket, or the cookie.
//!
//! Ending a device's sign-in refuses its next request and closes the
//! WebSockets it holds open. Only hashes of tokens and codes are stored.
//!
//! The loopback listener stays as it was: whoever is on the machine is in.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use quark_systems::{ErrorBody, ErrorDetail};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;
use tokio::sync::watch;

use crate::remote_core::{socket_protocols, SOCKET_AUTH_HEADER, SOCKET_BEARER, SOCKET_PROTOCOL};
use crate::store::pairing::DeviceRow;
use crate::store::Store;

/// How long a code is good for.
pub const CODE_TTL: time::Duration = time::Duration::minutes(10);
/// The path a device that isn't signed in yet sends its code to.
pub const PAIR_PATH: &str = "/v1/paired-devices/pair";
/// Wrong codes taken in [`WRONG_WINDOW`] before every code is refused for a
/// while. There are 20^8 codes, so guessing one at this pace takes ages.
const WRONG_MAX: usize = 30;
const WRONG_WINDOW: Duration = Duration::from_secs(60);
/// How stale "last seen" may be, so a busy device isn't a write per request.
const SEEN_EVERY: time::Duration = time::Duration::minutes(1);
/// The browser's cookie, with the listener's port after it, and for how long
/// it keeps it. Browsers share cookies between the ports of a host, so two
/// quarkds on one machine need names of their own.
const COOKIE: &str = "quark_device_";
const COOKIE_MAX_AGE: u32 = 400 * 24 * 3600;
/// The letters of a code: no vowels, so it spells nothing (RFC 8628, 6.1).
const LETTERS: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";

/// Pairing on this quarkd's hosted listener, shared by the listener's gate
/// and the API.
pub struct Pairing {
    store: Arc<Store>,
    listen: SocketAddr,
    /// `--hosted-address`: where people reach the listener.
    address: Option<String>,
    wrong: Mutex<VecDeque<Instant>>,
    /// Counts sign-ins that ended, so open WebSockets look again.
    ended: watch::Sender<u64>,
    audit: Arc<crate::audit_signin::AuditTracker>,
}

/// Why a code did not sign a device in.
#[derive(Debug, PartialEq, Eq)]
pub enum PairError {
    /// Unknown, used or out of time.
    WrongCode,
    /// Too many wrong codes lately.
    TooMany,
    Internal(String),
}

impl Pairing {
    pub fn new(store: Arc<Store>, listen: SocketAddr, address: Option<String>) -> Self {
        Self {
            store: store.clone(),
            listen,
            address: address
                .map(|a| a.trim().trim_end_matches('/').to_string())
                .filter(|a| !a.is_empty()),
            wrong: Mutex::default(),
            ended: watch::Sender::new(0),
            audit: crate::audit_signin::AuditTracker::with_clock(
                Some(store.clone()),
                Arc::new(crate::audit_signin::SystemClock),
            ),
        }
    }

    /// A new code, as people read it (`BCDF-GHJK`), and when it runs out.
    pub async fn new_code(&self) -> Result<(String, String), PairError> {
        let code = random_code();
        let now = time::OffsetDateTime::now_utc();
        let expires = rfc3339(now + CODE_TTL);
        let (hash, until) = (code_hash(&code).expect("well formed"), expires.clone());
        self.blocking(move |s| s.add_pairing_code(&hash, &until, &rfc3339(now)))
            .await?;
        Ok((code, expires))
    }

    /// Signs a device in with `code`: its row and its token, which is shown
    /// only now.
    pub async fn pair(
        &self,
        code: &str,
        name: &str,
        kind: &str,
    ) -> Result<(DeviceRow, String), PairError> {
        if self.too_many_wrong() {
            self.audit.refuse(crate::audit_signin::REFUSAL_PAIR_CODE);
            return Err(PairError::TooMany);
        }
        let Some(hash) = code_hash(code) else {
            // Not a code at all: a slip of the finger, not a guess.
            return Err(PairError::WrongCode);
        };
        let token = new_token();
        let now = rfc3339(time::OffsetDateTime::now_utc());
        let device = DeviceRow {
            id: format!("dev_{}", uuid::Uuid::new_v4().simple()),
            name: name.to_string(),
            kind: kind.to_string(),
            paired_at: now.clone(),
            last_seen_at: now,
        };
        let (row, hashed) = (device.clone(), sha256(&token));
        if !self
            .blocking(move |s| s.pair_device(&hash, &row, &hashed))
            .await?
        {
            self.wrong
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(Instant::now());
            self.audit.refuse(crate::audit_signin::REFUSAL_PAIR_CODE);
            return Err(PairError::WrongCode);
        }
        self.audit.observe_device(&device.id);
        tracing::info!(device = %device.id, kind = %device.kind, "a device signed in");
        Ok((device, token))
    }

    fn too_many_wrong(&self) -> bool {
        let mut wrong = self.wrong.lock().unwrap_or_else(|e| e.into_inner());
        while wrong.front().is_some_and(|t| t.elapsed() > WRONG_WINDOW) {
            wrong.pop_front();
        }
        wrong.len() >= WRONG_MAX
    }

    /// Ends a device's sign-in and closes what it holds open. False when
    /// there is no such device.
    pub async fn end(&self, id: &str) -> Result<bool, PairError> {
        let gone = id.to_string();
        let ended = self
            .blocking(move |s| s.delete_paired_device(&gone))
            .await?;
        if ended {
            tracing::info!(device = %id, "a device's sign-in ended");
            self.ended.send_modify(|n| *n += 1);
        }
        Ok(ended)
    }

    pub async fn devices(&self) -> Result<Vec<DeviceRow>, PairError> {
        self.blocking(Store::paired_devices).await
    }

    /// The device `token` belongs to.
    async fn check(self: &Arc<Self>, token: &str) -> Result<Option<Access>, PairError> {
        // Before the lookup, so an ending in between is not missed.
        let ended = self.ended.subscribe();
        let hash = sha256(token);
        let Some(device) = self
            .blocking(move |s| s.paired_device_by_token(&hash))
            .await?
        else {
            return Ok(None);
        };
        let now = time::OffsetDateTime::now_utc();
        let stale = time::OffsetDateTime::parse(&device.last_seen_at, &Rfc3339)
            .map_or(true, |seen| now - seen > SEEN_EVERY);
        if stale {
            let id = device.id.clone();
            self.blocking(move |s| s.paired_device_seen(&id, &rfc3339(now)))
                .await?;
        }
        self.audit.observe_device(&device.id);
        Ok(Some(Access {
            device: device.id,
            pairing: self.clone(),
            ended,
        }))
    }

    /// Where another device reaches this Quark: `--hosted-address`, or this
    /// machine's Tailscale name. `None` when neither says.
    pub async fn address(&self) -> Option<String> {
        if self.address.is_some() {
            return self.address.clone();
        }
        let ip = self.listen.ip();
        let maybe_tailnet = ip.is_loopback() || ip.is_unspecified() || on_tailnet(ip);
        if !maybe_tailnet {
            return None;
        }
        let (status, serve) = tokio::join!(
            tailscale(&["status", "--json"]),
            tailscale(&["serve", "status", "--json"])
        );
        tailscale_address(self.listen, &status?, serve.as_ref())
    }

    async fn blocking<T, F>(&self, f: F) -> Result<T, PairError>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> crate::store::Result<T> + Send + 'static,
    {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&store))
            .await
            .map_err(|e| PairError::Internal(e.to_string()))?
            .map_err(|e| PairError::Internal(e.to_string()))
    }
}

/// The signed-in device a request came from, in the request's extensions.
#[derive(Clone)]
pub struct Access {
    pub device: String,
    pairing: Arc<Pairing>,
    ended: watch::Receiver<u64>,
}

impl Access {
    /// An `Access` for a paired device id, for tests that drive a
    /// request as that device without going through pairing.
    pub fn for_device(device: String, pairing: Arc<Pairing>) -> Self {
        Self {
            device,
            pairing: pairing.clone(),
            ended: pairing.ended.subscribe(),
        }
    }

    /// Returns once `access`'s sign-in has ended; never for a caller that
    /// isn't a paired device (loopback, a gateway).
    pub async fn ended(access: Option<Access>) {
        let Some(mut a) = access else {
            return std::future::pending().await;
        };
        while a.ended.changed().await.is_ok() {
            let id = a.device.clone();
            // An unreadable store is no reason to keep a stream open.
            let there = a.pairing.blocking(move |s| s.paired_device(&id)).await;
            if !matches!(there, Ok(Some(_))) {
                return;
            }
        }
    }
}

/// The hosted listener's gate: lets signed-in devices reach the API, and
/// anyone the web app's files (its page asks for the code) and
/// [`PAIR_PATH`].
pub async fn gate(pairing: Arc<Pairing>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let api = path == "/v1" || path.starts_with("/v1/");
    let open = !api
        || req.method() == Method::OPTIONS
        || (req.method() == Method::POST
            && (path == PAIR_PATH || path.starts_with(crate::api::ISSUE_HOOK_PATH)));
    if open {
        strip(req.headers_mut());
        return next.run(req).await;
    }
    let from_app = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|o| crate::api::APP_ORIGINS.contains(o))
        .map(str::to_string);
    let cookies = from_app.is_none().then_some(pairing.listen.port());
    let Some(token) = token_of(&req, cookies) else {
        pairing
            .audit
            .refuse(crate::audit_signin::REFUSAL_DEVICE_MISSING);
        return refuse(
            from_app,
            "pairing_required",
            "this device is not signed in to this Quark; pair it with a code from `quarkd pair`",
        );
    };
    let access = match pairing.check(&token).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            pairing
                .audit
                .refuse(crate::audit_signin::REFUSAL_DEVICE_UNKNOWN);
            return refuse(
                from_app,
                "device_signed_out",
                "this device's sign-in has ended; pair it again with a code from `quarkd pair`",
            );
        }
        Err(e) => {
            tracing::error!(error = ?e, "checking a device's sign-in");
            return answer(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "internal store error",
            );
        }
    };
    let by_protocol = socket_protocols(&req).any(|p| p == SOCKET_PROTOCOL);
    strip(req.headers_mut());
    req.extensions_mut().insert(access);
    let mut res = next.run(req).await;
    if by_protocol && res.status() == StatusCode::SWITCHING_PROTOCOLS {
        res.headers_mut().insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static(SOCKET_PROTOCOL),
        );
    }
    // The app may send its token as a subprotocol here (see remote_core).
    res.headers_mut()
        .insert(SOCKET_AUTH_HEADER, HeaderValue::from_static("core"));
    res
}

/// The request's token. A cookie counts only from the page this listener
/// served (`cookies` is its port): the desktop app's origins always send
/// their own.
fn token_of(req: &Request, cookies: Option<u16>) -> Option<String> {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim);
    bearer
        .or_else(|| socket_protocols(req).find_map(|p| p.strip_prefix(SOCKET_BEARER)))
        .or_else(|| cookie(req.headers(), cookies?))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

fn cookie(headers: &HeaderMap, port: u16) -> Option<&str> {
    let name = format!("{COOKIE}{port}");
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(name.as_str())?.strip_prefix('='))
}

/// The token goes no further than the gate.
fn strip(headers: &mut HeaderMap) {
    headers.remove(header::AUTHORIZATION);
    headers.remove(header::COOKIE);
}

/// `Set-Cookie` for a browser's token on `pairing`'s listener, or to forget
/// it (`None`).
pub fn set_cookie(pairing: &Pairing, token: Option<&str>, https: bool) -> HeaderValue {
    let (value, age) = token.map_or(("", 0), |t| (t, COOKIE_MAX_AGE));
    let port = pairing.listen.port();
    let secure = if https { "; Secure" } else { "" };
    let mut v = HeaderValue::from_str(&format!(
        "{COOKIE}{port}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}"
    ))
    .expect("a token is base64url");
    v.set_sensitive(true);
    v
}

fn answer(status: StatusCode, code: &str, message: &str) -> Response {
    let body = ErrorBody {
        error: ErrorDetail {
            code: code.into(),
            message: message.into(),
        },
    };
    (status, axum::Json(body)).into_response()
}

/// A 401. The API's CORS layer is behind the gate, so the desktop app's
/// webview needs the headers from here to read why.
fn refuse(app_origin: Option<String>, code: &str, message: &str) -> Response {
    let mut res = answer(StatusCode::UNAUTHORIZED, code, message);
    let h = res.headers_mut();
    h.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(SOCKET_AUTH_HEADER, HeaderValue::from_static("core"));
    if let Some(origin) = app_origin.and_then(|o| HeaderValue::from_str(&o).ok()) {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static(SOCKET_AUTH_HEADER),
        );
    }
    res
}

// ---- codes and tokens ------------------------------------------------------

fn rfc3339(t: time::OffsetDateTime) -> String {
    // Whole seconds, so the stored times compare as text.
    t.replace_nanosecond(0)
        .expect("0 is a nanosecond")
        .format(&Rfc3339)
        .expect("UTC formats")
}

fn sha256(s: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(s.as_bytes()))
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    SystemRandom::new()
        .fill(&mut b)
        .expect("the system's random numbers");
    b
}

fn new_token() -> String {
    format!(
        "qkd_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random::<32>())
    )
}

fn random_code() -> String {
    let mut letters = String::with_capacity(9);
    while letters.len() < 9 {
        let [b] = random::<1>();
        // 240 is a multiple of 20: every letter is as likely.
        if b < 240 {
            if letters.len() == 4 {
                letters.push('-');
            }
            letters.push(char::from(LETTERS[usize::from(b) % LETTERS.len()]));
        }
    }
    letters
}

/// The hash of a code however it was typed (`bcdf ghjk`), or `None` for what
/// can't be one.
fn code_hash(typed: &str) -> Option<String> {
    let code: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == 8 && code.bytes().all(|b| LETTERS.contains(&b))).then(|| sha256(&code))
}

/// What a QR code or a link holds: the app opens it and signs in.
pub fn pair_link(address: &str, code: &str) -> String {
    let q = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("address", address)
        .append_pair("code", code)
        .finish();
    format!("quark://pair?{q}")
}

// ---- Tailscale -------------------------------------------------------------

/// Tailscale's own addresses (100.64.0.0/10 and fd7a:115c:a1e0::/48).
fn on_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]),
        IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

async fn tailscale(args: &[&str]) -> Option<serde_json::Value> {
    const MAC_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
    let bin = if cfg!(target_os = "macos") && Path::new(MAC_APP).exists() {
        MAC_APP
    } else {
        "tailscale"
    };
    let run = tokio::process::Command::new(bin)
        .args(args)
        .current_dir(quark_core::probe_dir::probe_dir())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(3), run)
        .await
        .ok()?
        .ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

/// The address of `listen` on the tailnet: what `tailscale serve` puts in
/// front of its port, else the machine's own name and that port.
fn tailscale_address(
    listen: SocketAddr,
    status: &serde_json::Value,
    serve: Option<&serde_json::Value>,
) -> Option<String> {
    let served = serve
        .and_then(|s| s["Web"].as_object())
        .into_iter()
        .flatten()
        .find(|(_, web)| {
            web["Handlers"]["/"]["Proxy"]
                .as_str()
                .and_then(|p| url::Url::parse(p).ok())
                .is_some_and(|p| p.port_or_known_default() == Some(listen.port()))
        })
        .map(|(host, _)| host);
    if let Some(host) = served {
        // Serve speaks http only on port 80.
        return Some(match host.rsplit_once(':') {
            Some((name, "443")) => format!("https://{name}"),
            Some((name, "80")) => format!("http://{name}"),
            _ => format!("https://{host}"),
        });
    }
    if listen.ip().is_loopback() || status["BackendState"] != "Running" {
        return None;
    }
    let name = status["Self"]["DNSName"].as_str()?.trim_end_matches('.');
    (!name.is_empty()).then(|| format!("http://{name}:{}", listen.port()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pairing() -> Arc<Pairing> {
        Arc::new(Pairing::new(
            Arc::new(Store::open_in_memory().unwrap()),
            "127.0.0.1:1".parse().unwrap(),
            None,
        ))
    }

    #[test]
    fn codes_read_back_however_they_are_typed() {
        for _ in 0..50 {
            let c = random_code();
            assert_eq!(c.len(), 9, "{c}");
            assert_eq!(c.as_bytes()[4], b'-', "{c}");
            assert!(code_hash(&c).is_some(), "{c}");
        }
        let want = code_hash("BCDF-GHJK");
        assert!(want.is_some());
        assert_eq!(code_hash(" bcdf ghjk "), want);
        for bad in ["", "BCDF-GHJ", "BCDF-GHJKL", "ABCD-EFGH", "BCDF-GHJ1"] {
            assert_eq!(code_hash(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn a_code_works_once_and_not_after_its_time() {
        let p = pairing();
        let (code, _) = p.new_code().await.unwrap();
        let (device, token) = p.pair(&code, "Phone", "phone").await.unwrap();
        assert_eq!(p.check(&token).await.unwrap().unwrap().device, device.id);
        assert_eq!(
            p.pair(&code, "Other", "phone").await.unwrap_err(),
            PairError::WrongCode
        );
        let old = code_hash("BCDF-GHJK").unwrap();
        p.store
            .add_pairing_code(&old, "2020-01-01T00:10:00Z", "2020-01-01T00:00:00Z")
            .unwrap();
        assert_eq!(
            p.pair("BCDF-GHJK", "Late", "phone").await.unwrap_err(),
            PairError::WrongCode
        );
        assert_eq!(p.devices().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn wrong_codes_are_counted_as_one_refusal_entry() {
        let p = pairing();
        for _ in 0..3 {
            assert_eq!(
                p.pair("BCDF-GHJK", "x", "cli").await.unwrap_err(),
                PairError::WrongCode
            );
        }
        p.audit.wait_idle().await;
        let rows = p.store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "auth.refuse");
        assert_eq!(rows[0].target_id, "pair_code");
        assert_eq!(rows[0].count, Some(1));
        // A correct code records a device sign-in, not a refusal.
        let (code, _) = p.new_code().await.unwrap();
        p.pair(&code, "Phone", "phone").await.unwrap();
        p.audit.wait_idle().await;
        let rows = p.store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].action, "auth.sign_in");
        assert_eq!(rows[1].actor_kind, "device");
    }

    #[tokio::test]
    async fn gate_records_missing_and_unknown_devices_and_accepts_a_paired_one() {
        use axum::http::StatusCode;
        use axum::middleware::from_fn;
        use tower::ServiceExt as _;
        let p = pairing();
        let app = axum::Router::new()
            .route("/v1/ping", axum::routing::get(|| async { "ok" }))
            .layer(from_fn({
                let p = p.clone();
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let p = p.clone();
                    async move { gate(p, req, next).await }
                }
            }));
        let req = |token: Option<&str>| {
            let mut b = axum::http::Request::builder().method("GET").uri("/v1/ping");
            if let Some(t) = token {
                b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
            }
            b.body(axum::body::Body::empty()).unwrap()
        };
        let body = |res: axum::response::Response| async move {
            String::from_utf8(
                axum::body::to_bytes(res.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap()
        };
        let res = app.clone().oneshot(req(None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(body(res).await.contains("pairing_required"));
        p.audit.wait_idle().await;
        let rows = p.store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target_id, "device_missing");
        let res = app.clone().oneshot(req(Some("qkd_bogus"))).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(body(res).await.contains("device_signed_out"));
        p.audit.wait_idle().await;
        let rows = p.store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].target_id, "device_unknown");
        let (code, _) = p.new_code().await.unwrap();
        let (_device, token) = p.pair(&code, "Phone", "phone").await.unwrap();
        let res = app.oneshot(req(Some(&token))).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        p.audit.wait_idle().await;
        let rows = p.store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].action, "auth.sign_in");
        assert_eq!(rows[2].actor_kind, "device");
    }

    #[tokio::test]
    async fn two_devices_racing_for_one_code_sign_in_one() {
        let p = pairing();
        let (code, _) = p.new_code().await.unwrap();
        let (a, b) = tokio::join!(p.pair(&code, "A", "cli"), p.pair(&code, "B", "cli"));
        assert_eq!(u8::from(a.is_ok()) + u8::from(b.is_ok()), 1);
        assert_eq!(p.devices().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn guessing_is_slowed_down() {
        let p = pairing();
        for _ in 0..WRONG_MAX {
            assert_eq!(
                p.pair("BCDF-GHJK", "x", "cli").await.unwrap_err(),
                PairError::WrongCode
            );
        }
        let (code, _) = p.new_code().await.unwrap();
        assert_eq!(
            p.pair(&code, "x", "cli").await.unwrap_err(),
            PairError::TooMany
        );
    }

    #[tokio::test]
    async fn ending_one_sign_in_ends_only_that_one() {
        let p = pairing();
        let mut access = Vec::new();
        for name in ["one", "two"] {
            let (code, _) = p.new_code().await.unwrap();
            let (d, token) = p.pair(&code, name, "cli").await.unwrap();
            access.push((d, p.check(&token).await.unwrap().unwrap(), token));
        }
        let (one, one_open, one_token) = access.remove(0);
        let (_, two_open, two_token) = access.remove(0);
        assert!(p.end(&one.id).await.unwrap());
        assert!(!p.end(&one.id).await.unwrap());
        let wait = Duration::from_millis(500);
        tokio::time::timeout(wait, Access::ended(Some(one_open)))
            .await
            .expect("its streams close");
        assert!(
            tokio::time::timeout(wait, Access::ended(Some(two_open)))
                .await
                .is_err(),
            "the other's stay"
        );
        assert!(p.check(&one_token).await.unwrap().is_none());
        assert!(p.check(&two_token).await.unwrap().is_some());
    }

    #[test]
    fn the_tailscale_address_is_what_reaches_the_listener() {
        let status = json!({"BackendState": "Running",
            "Self": {"DNSName": "box.tail1234.ts.net."}});
        let serve = |host: &str| json!({"Web": {host: {"Handlers": {"/": {"Proxy": "http://100.70.1.2:7381"}}}}});
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        let tailnet = at("100.70.1.2:7381");
        assert_eq!(
            tailscale_address(tailnet, &status, None).as_deref(),
            Some("http://box.tail1234.ts.net:7381")
        );
        for (host, want) in [
            ("box.tail1234.ts.net:443", "https://box.tail1234.ts.net"),
            (
                "box.tail1234.ts.net:8443",
                "https://box.tail1234.ts.net:8443",
            ),
            ("box.tail1234.ts.net:80", "http://box.tail1234.ts.net"),
        ] {
            assert_eq!(
                tailscale_address(tailnet, &status, Some(&serve(host))).as_deref(),
                Some(want)
            );
        }
        // Serve in front of something else says nothing about this one.
        let other = serve("box.tail1234.ts.net:443");
        assert_eq!(
            tailscale_address(at("0.0.0.0:9000"), &status, Some(&other)).as_deref(),
            Some("http://box.tail1234.ts.net:9000")
        );
        // Loopback is reached only through serve.
        assert_eq!(tailscale_address(at("127.0.0.1:9000"), &status, None), None);
        let stopped = json!({"BackendState": "Stopped", "Self": {"DNSName": "box.t.ts.net."}});
        assert_eq!(tailscale_address(tailnet, &stopped, None), None);
        assert!(on_tailnet("100.127.0.1".parse().unwrap()));
        assert!(!on_tailnet("100.128.0.1".parse().unwrap()));
        assert!(!on_tailnet("192.168.1.2".parse().unwrap()));
    }

    #[test]
    fn a_link_carries_the_address_and_the_code() {
        assert_eq!(
            pair_link("https://box.tail1234.ts.net:8443", "BCDF-GHJK"),
            "quark://pair?address=https%3A%2F%2Fbox.tail1234.ts.net%3A8443&code=BCDF-GHJK"
        );
    }
}
