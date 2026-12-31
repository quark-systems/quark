//! quarkd as a data-plane core (`docs/engine/remote-core.md`).
//!
//! A core is the same daemon with a second, public listener: the API the app
//! uses, behind the load balancer, where every request carries a person's
//! token from the control plane (`docs/engine/remote-auth.md`). The
//! loopback listener is unchanged and stays the only way in for workers,
//! hooks and the coordinator's hands, which reach it through the relay.
//!
//! The core also keeps its own signing key in the data plane's secret
//! store, registers with the control plane once, and sends a heartbeat
//! every minute with a token it signs itself (CRED-1: no secret of the
//! tenant leaves the data plane).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::extract::{Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_auth::policy::allows;
use quark_auth::{Action, AuthError, Claims, Issuer, Jwks, KeyPair, TokenKind, Verifier};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use crate::secrets::SecretStore;

/// The core's signing key, in the data plane's own secret store.
pub const KEY_SERVICE: &str = "quark/core/signing-key";
/// Written by whoever deployed the data plane; spent on registration.
pub const REGISTRATION_SERVICE: &str = "quark/core/registration-code";
const HEARTBEAT_EVERY: Duration = Duration::from_secs(60);
/// Installation tokens last an hour: take a new one at half-life.
const GITHUB_REFRESH: Duration = Duration::from_secs(30 * 60);
/// Asking again while the org has no installation linked.
const GITHUB_UNLINKED: Duration = Duration::from_secs(5 * 60);
/// How often a core asks which agents its org provides.
const ORG_AGENTS_EVERY: Duration = Duration::from_secs(5 * 60);
/// An unknown `kid` refetches the control plane's keys at most this often.
const JWKS_REFETCH: Duration = Duration::from_secs(60);

/// How this quarkd runs as a core (`quarkd serve --role core`).
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    /// Where the load balancer reaches the public API.
    pub public_listen: SocketAddr,
    pub data_plane: String,
    /// The control plane's URL; also the issuer of people's tokens.
    pub control_plane: String,
    /// Where this core reaches the control plane, when not at its public
    /// URL: in a Kubernetes cluster, its in-cluster service. Tokens are
    /// still checked against `control_plane` as their issuer.
    pub control_plane_internal: Option<String>,
    /// The URL clients reach this core at, given to the control plane.
    pub address: String,
    /// The AWS region of its secrets (Secrets Manager only).
    pub region: String,
    /// Keep secrets in a sealed file on the home, opened with the key in
    /// this file (handed in from outside the actor), instead of in Secrets
    /// Manager.
    pub secrets_key_file: Option<PathBuf>,
    /// The registration code in a file, for a core whose secret store the
    /// deployer can't write to (the sealed file): read once, on first start.
    pub registration_code_file: Option<PathBuf>,
    /// The data plane's KMS key for new secrets.
    pub kms_key: Option<String>,
    /// Where cloud nodes' relays dial in.
    pub node_listen: SocketAddr,
    /// The `host:port` nodes are told to dial.
    pub node_address: String,
}

/// Whether a URL's host is this machine: `localhost`, a name under
/// `.localhost` (RFC 6761) or a loopback address.
fn on_this_machine(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Whether a URL's host is a Kubernetes service name, reached only inside
/// the cluster.
fn in_cluster(url: &url::Url) -> bool {
    matches!(url.host(), Some(url::Host::Domain(d))
        if d.ends_with(".svc") || d.ends_with(".svc.cluster.local"))
}

impl RemoteConfig {
    /// URLs are https, except plain http on this machine (a Quark Cloud on
    /// a laptop) and, for the internal control plane address, inside the
    /// cluster.
    pub fn check(&self) -> anyhow::Result<()> {
        let mut urls = vec![
            ("control plane", &self.control_plane, false),
            ("address", &self.address, false),
        ];
        if let Some(i) = &self.control_plane_internal {
            urls.push(("internal control plane", i, true));
        }
        for (what, u, internal) in urls {
            let url = url::Url::parse(u).with_context(|| format!("{what} URL {u}"))?;
            let plain_ok = on_this_machine(&url) || (internal && in_cluster(&url));
            if url.scheme() != "https" && !(url.scheme() == "http" && plain_ok) {
                anyhow::bail!("the {what} URL must be https: {u}");
            }
        }
        if self.data_plane.is_empty() {
            anyhow::bail!("a core needs its data plane id");
        }
        if self.secrets_key_file.is_none() && self.region.is_empty() {
            anyhow::bail!("a core keeping secrets in Secrets Manager needs its region");
        }
        Ok(())
    }

    /// Where requests to the control plane go, without a trailing slash.
    pub fn reach(&self) -> &str {
        self.control_plane_internal
            .as_deref()
            .unwrap_or(&self.control_plane)
            .trim_end_matches('/')
    }

    pub fn core_issuer(&self) -> String {
        format!("quark-core:{}", self.data_plane)
    }
}

// ---- which action a request is ------------------------------------------

/// One row of the route policy: requests with one of `methods` whose path
/// matches `path` (`{x}` is any one segment, `{x}:verb` one ending in `:verb`, a trailing `*` any rest) need
/// `action`.
struct Rule {
    methods: &'static [&'static str],
    path: &'static str,
    action: Action,
}

const W: &[&str] = &["POST", "PUT", "PATCH", "DELETE"];
const POST: &[&str] = &["POST"];

/// Every route that changes something, read top to bottom, first match
/// wins. A read (`GET`, `HEAD`) is [`Action::View`]. A change no row
/// names needs [`Action::Admin`]: a new route is admin-only until it is
/// placed here.
const RULES: &[Rule] = &[
    // Reads that are POSTs.
    rule(POST, "/v1/terminals/{id}/snapshot", Action::View),
    // A split export reads the Project like the GET does (quark#614).
    rule(POST, "/v1/projects/{id}/export", Action::View),
    // Who and what the data plane trusts, and how it runs: admin.
    // Every member adds their own agent sign-ins and changes only those;
    // admins choose agents in Quark Cloud, not sign-ins
    // (api/accounts.rs `ensure_may_change`).
    rule(W, "/v1/accounts*", Action::Steer),
    rule(W, "/v1/projects/{id}/github-token", Action::Admin),
    // Holding a Project's own workers back is steering it, not changing its rules.
    rule(W, "/v1/projects/{id}/dispatch/queue", Action::Steer),
    rule(W, "/v1/projects/{id}/dispatch*", Action::Admin),
    rule(W, "/v1/dispatch/defaults", Action::Admin),
    rule(W, "/v1/harness-defaults", Action::Admin),
    rule(W, "/v1/process-only", Action::Admin),
    // Checking a coordinator choice changes nothing; the New project screen asks before it creates.
    rule(POST, "/v1/harnesses:validate", Action::Steer),
    // A member turning an agent on accepts its one-time license there.
    rule(POST, "/v1/harnesses/{id}/consents/{c}", Action::Steer),
    // Every member may move their own Projects in (quark#614); the
    // handler refuses a Project that is someone else's.
    rule(POST, "/v1/imports/project", Action::Steer),
    rule(POST, "/v1/projects/{id}/import", Action::Steer),
    rule(W, "/v1/imports/*", Action::Admin),
    rule(W, "/v1/personas/*", Action::Admin),
    rule(W, "/v1/projects/{id}/persona", Action::Admin),
    rule(W, "/v1/preferences", Action::Admin),
    rule(W, "/v1/projects/{id}/repos*", Action::Admin),
    rule(W, "/v1/projects/{id}/settings", Action::Admin),
    rule(W, "/v1/projects/{id}/triggers/*", Action::Admin),
    rule(W, "/v1/projects/{id}/away/policy", Action::Admin),
    rule(W, "/v1/projects/{id}/beads:setup", Action::Admin),
    rule(W, "/v1/projects/{id}/beads/sync-rules", Action::Admin),
    rule(W, "/v1/rules/*", Action::Admin),
    rule(W, "/v1/setup/*", Action::Admin),
    rule(W, "/v1/update/*", Action::Admin),
    rule(W, "/v1/coordinators/{id}/agent", Action::Admin),
    // Every member starts their own Projects, which run under their own sign-ins
    // (api/owners.rs), and may set one up again when its clone failed; changing
    // or removing a Project stays admin.
    rule(POST, "/v1/projects", Action::Steer),
    rule(POST, "/v1/projects/{id}:provision", Action::Steer),
    // Moving one's own Project, and archiving it as a move does; quarkd
    // checks the caller owns it (api/routes.rs owner_or_admin).
    rule(POST, "/v1/projects/{id}:move", Action::Steer),
    rule(POST, "/v1/projects/{id}:unmove", Action::Steer),
    rule(POST, "/v1/projects/{id}:return", Action::Steer),
    rule(POST, "/v1/projects/{id}:split", Action::Steer),
    rule(POST, "/v1/projects/{id}:unsplit", Action::Steer),
    rule(POST, "/v1/projects/{id}:archive", Action::Steer),
    rule(POST, "/v1/projects/{id}:unarchive", Action::Steer),
    rule(W, "/v1/projects/{id}/parent", Action::Steer),
    // The plan to split a Project; changes nothing until a person applies it.
    rule(W, "/v1/projects/{id}/split", Action::Steer),
    // Likewise the plan to hand work to another Project; applying it also
    // checks the caller owns that one (api/project_transfer.rs).
    rule(W, "/v1/projects/{id}/transfer", Action::Steer),
    rule(POST, "/v1/projects/{id}:transfer", Action::Steer),
    rule(POST, "/v1/projects/{id}:untransfer", Action::Steer),
    rule(W, "/v1/projects", Action::Admin),
    rule(W, "/v1/projects/{id}", Action::Admin),
    // Answering for the team.
    rule(POST, "/v1/decisions/{id}", Action::Answer),
    rule(
        POST,
        "/v1/projects/{id}/memory/proposals/{p}",
        Action::Answer,
    ),
    // Landing work.
    rule(POST, "/v1/pull-requests/{id}", Action::Merge),
    // Taking a stray one off a task; nothing changes on the forge.
    rule(&["DELETE"], "/v1/pull-requests/{id}", Action::Steer),
    // Doing the work.
    rule(W, "/v1/pull-requests/{id}/comments", Action::Steer),
    rule(W, "/v1/tasks/{id}", Action::Steer),
    rule(W, "/v1/tasks/{id}/messages*", Action::Steer),
    rule(W, "/v1/projects/{id}/tasks:clear", Action::Steer),
    rule(W, "/v1/coordinators/{id}", Action::Steer),
    rule(W, "/v1/coordinators/{id}/messages*", Action::Steer),
    rule(W, "/v1/terminals/{id}/input", Action::Steer),
    rule(W, "/v1/terminals/{id}/resize", Action::Steer),
    rule(W, "/v1/projects/{id}/side-chats", Action::Steer),
    rule(W, "/v1/side-chats/*", Action::Steer),
    rule(W, "/v1/projects/{id}/artifacts*", Action::Steer),
    rule(W, "/v1/projects/{id}/attachments", Action::Steer),
    rule(W, "/v1/projects/{id}/inbox", Action::Steer),
    rule(W, "/v1/projects/{id}/issue-drafts", Action::Steer),
    // An issue waiting on another Project's (quark#614).
    rule(W, "/v1/projects/{id}/links", Action::Steer),
    rule(W, "/v1/projects/{id}/links/outside", Action::Steer),
    rule(W, "/v1/issue-drafts/*", Action::Steer),
    rule(W, "/v1/projects/{id}/beads:sync", Action::Steer),
    rule(W, "/v1/projects/{id}/beads/memories/{key}", Action::Steer),
    rule(W, "/v1/projects/{id}/memory/{entry}", Action::Steer),
    rule(W, "/v1/collections*", Action::Steer),
];

const fn rule(methods: &'static [&'static str], path: &'static str, action: Action) -> Rule {
    Rule {
        methods,
        path,
        action,
    }
}

fn path_matches(pattern: &str, path: &str) -> bool {
    let (pattern, rest_ok) = match pattern.strip_suffix('*') {
        Some(p) => (p, true),
        None => (pattern, false),
    };
    let mut want = pattern.split('/');
    let mut got = path.split('/');
    loop {
        match (want.next(), got.next()) {
            (None, None) => return true,
            (None, Some(_)) => return rest_ok,
            (Some(w), None) => return rest_ok && w.is_empty(),
            (Some(w), Some(g)) => {
                let last = rest_ok && want.clone().next().is_none();
                let ok = if w.starts_with('{') && w.ends_with('}') {
                    !g.is_empty()
                } else if let Some((_, verb)) = w.strip_prefix('{').and_then(|w| w.split_once("}:"))
                {
                    // `{id}:verb`: any one segment ending in `:verb`.
                    g.strip_suffix(verb)
                        .and_then(|g| g.strip_suffix(':'))
                        .is_some_and(|id| !id.is_empty())
                } else if last {
                    g.starts_with(w)
                } else {
                    w == g
                };
                if !ok {
                    return false;
                }
            }
        }
    }
}

/// The action a request needs.
pub fn action_for(method: &Method, path: &str) -> Action {
    // A shell is the whole machine: watching one is as much as typing in it.
    if path == "/v1/shells" || path.starts_with("/v1/shells/") {
        return Action::Admin;
    }
    // The audit log names who did what: administrators only, for
    // every method (a GET here is not a plain read).
    if path == "/v1/audit-log" || path.starts_with("/v1/audit-log/") {
        return Action::Admin;
    }
    if method == Method::GET || method == Method::HEAD {
        return Action::View;
    }
    RULES
        .iter()
        .find(|r| r.methods.contains(&method.as_str()) && path_matches(r.path, path))
        .map(|r| r.action)
        .unwrap_or(Action::Admin)
}

// ---- checking people's tokens -----------------------------------------------

/// Checks people's tokens against the control plane's keys.
pub struct Auth {
    control_plane: String,
    /// Where the keys are fetched from ([`RemoteConfig::reach`]).
    reach: String,
    data_plane: String,
    jwks: RwLock<Jwks>,
    fetched: Mutex<Option<Instant>>,
    /// The last key fetch that was really tried failed. While true,
    /// an unknown key means the control plane is down, not a bad
    /// token; the refetch throttle keeps one failure from hammering it.
    fetch_failed: Mutex<bool>,
    http: reqwest::Client,
    audit: Arc<crate::audit_signin::AuditTracker>,
}

/// Why [`Auth::verify_classified`] refused a token, typed so the gate
/// can count unavailable control-plane keys apart from an invalid
/// token.
pub enum CloudFailure {
    /// The control plane's keys could not be fetched. The error is
    /// `Some` when a fetch was really tried, `None` when the
    /// throttle remembered the last failure.
    KeysUnavailable(Option<anyhow::Error>),
    /// Anything else the token check said.
    Other(AuthError),
}

impl Auth {
    pub fn new(cfg: &RemoteConfig, http: reqwest::Client) -> Self {
        Self::with_store(cfg, http, None)
    }

    pub fn with_store(
        cfg: &RemoteConfig,
        http: reqwest::Client,
        store: Option<Arc<crate::store::Store>>,
    ) -> Self {
        Self {
            control_plane: cfg.control_plane.trim_end_matches('/').into(),
            reach: cfg.reach().into(),
            data_plane: cfg.data_plane.clone(),
            jwks: RwLock::new(Jwks::default()),
            fetched: Mutex::new(None),
            fetch_failed: Mutex::new(false),
            http,
            audit: crate::audit_signin::AuditTracker::with_clock(
                store,
                Arc::new(crate::audit_signin::SystemClock),
            ),
        }
    }

    /// For tests: trust these keys and never fetch, with a store for
    /// audit entries.
    pub fn with_keys_store(
        control_plane: &str,
        data_plane: &str,
        jwks: Jwks,
        store: Option<Arc<crate::store::Store>>,
    ) -> Self {
        let mut auth = Self::with_keys(control_plane, data_plane, jwks);
        auth.audit = crate::audit_signin::AuditTracker::with_clock(
            store,
            Arc::new(crate::audit_signin::SystemClock),
        );
        auth
    }

    /// For tests: trust these keys and never fetch.
    pub fn with_keys(control_plane: &str, data_plane: &str, jwks: Jwks) -> Self {
        Self {
            control_plane: control_plane.into(),
            reach: control_plane.into(),
            data_plane: data_plane.into(),
            jwks: RwLock::new(jwks),
            fetched: Mutex::new(Some(Instant::now() + Duration::from_secs(1 << 30))),
            fetch_failed: Mutex::new(false),
            http: reqwest::Client::new(),
            audit: crate::audit_signin::AuditTracker::without_store(),
        }
    }

    fn verifier(&self) -> Verifier {
        Verifier {
            issuer: self.control_plane.clone(),
            audience: self.data_plane.clone(),
            kind: TokenKind::User,
            jwks: self.jwks.read().unwrap().clone(),
        }
    }

    pub async fn verify(&self, token: &str) -> Result<Claims, AuthError> {
        match self.verify_classified(token).await {
            Ok(claims) => Ok(claims),
            Err(CloudFailure::KeysUnavailable(_)) => Err(AuthError::UnknownKey),
            Err(CloudFailure::Other(e)) => Err(e),
        }
    }

    /// [`verify`](Self::verify) with a typed refusal, so the gate can
    /// count unavailable control-plane keys apart from an invalid
    /// token. A failed key fetch keeps the client's answer exactly
    /// as before: `unknown signing key`.
    pub async fn verify_classified(&self, token: &str) -> Result<Claims, CloudFailure> {
        match self.verifier().verify(token, OffsetDateTime::now_utc()) {
            Err(AuthError::UnknownKey) if self.may_refetch() => match self.refresh().await {
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "could not fetch the control plane's keys");
                    Err(CloudFailure::KeysUnavailable(Some(e)))
                }
                Ok(()) => self
                    .verifier()
                    .verify(token, OffsetDateTime::now_utc())
                    .map_err(CloudFailure::Other),
            },
            Err(AuthError::UnknownKey) if *self.fetch_failed.lock().unwrap() => {
                // The throttle says no, and the last real fetch
                // failed: still an outage, not a bad token.
                Err(CloudFailure::KeysUnavailable(None))
            }
            Ok(claims) => Ok(claims),
            Err(e) => Err(CloudFailure::Other(e)),
        }
    }

    fn may_refetch(&self) -> bool {
        let mut at = self.fetched.lock().unwrap();
        match *at {
            Some(t) if t.elapsed() < JWKS_REFETCH || t > Instant::now() => false,
            _ => {
                *at = Some(Instant::now());
                true
            }
        }
    }

    pub async fn refresh(&self) -> anyhow::Result<()> {
        let fetched: anyhow::Result<Jwks> = async {
            let jwks: Jwks = self
                .http
                .get(format!("{}/.well-known/jwks.json", self.reach))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(jwks)
        }
        .await;
        match fetched {
            Ok(jwks) => {
                *self.fetch_failed.lock().unwrap() = false;
                *self.jwks.write().unwrap() = jwks;
                Ok(())
            }
            Err(e) => {
                *self.fetch_failed.lock().unwrap() = true;
                Err(e)
            }
        }
    }
}

/// The WebSocket subprotocol a client offers next to its token, and the one
/// answered: a browser refuses a socket whose server picks none it offered.
pub(crate) const SOCKET_PROTOCOL: &str = "quark.v1";
/// Prefix of the subprotocol that carries the token.
pub(crate) const SOCKET_BEARER: &str = "bearer.";
/// On every answer: a socket's token may come as a subprotocol, so the
/// client keeps it out of the URL. A Quark Cluster's gateway replaces `core`
/// with `gateway`: behind one that doesn't, `core` must not be relied on.
pub(crate) const SOCKET_AUTH_HEADER: &str = "x-quark-socket-auth";

/// The subprotocols a WebSocket upgrade offers.
pub(crate) fn socket_protocols(req: &Request) -> impl Iterator<Item = &str> {
    req.headers()
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
}

/// The token on a request: the `Authorization` header, or for a WebSocket
/// upgrade (which a webview can't add headers to) a `bearer.<token>`
/// subprotocol. Apps from before that put it in the URL as `access_token`.
fn token_of(req: &Request) -> Option<String> {
    if let Some(t) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(t.trim().to_string());
    }
    let upgrade = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if !upgrade {
        return None;
    }
    if let Some(t) = socket_protocols(req).find_map(|p| p.strip_prefix(SOCKET_BEARER)) {
        return Some(t.to_string());
    }
    url::form_urlencoded::parse(req.uri().query()?.as_bytes())
        .find(|(k, _)| k == "access_token")
        .map(|(_, v)| v.into_owned())
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    let mut r = (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response();
    if status == StatusCode::UNAUTHORIZED {
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, "Bearer".parse().expect("valid"));
    }
    r
}

/// Paths the load balancer may call without a token.
const OPEN: &[&str] = &["/v1/health"];

/// The public listener's gate: a valid token for this data plane whose
/// role allows what the request does.
pub async fn require(State(auth): State<Arc<Auth>>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if req.method() == Method::OPTIONS
        || (req.method() == Method::GET && OPEN.contains(&path.as_str()))
        || (req.method() == Method::POST && path.starts_with(crate::api::ISSUE_HOOK_PATH))
    {
        return next.run(req).await;
    }
    let Some(token) = token_of(&req) else {
        auth.audit
            .refuse(crate::audit_signin::REFUSAL_CLOUD_MISSING);
        return refuse(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing bearer token",
        );
    };
    let claims = match auth.verify_classified(&token).await {
        Ok(c) => c,
        Err(CloudFailure::KeysUnavailable(error)) => {
            auth.audit
                .refuse(crate::audit_signin::REFUSAL_CLOUD_KEYS_UNAVAILABLE);
            if let Some(e) = error {
                tracing::warn!(error = %format!("{e:#}"), "refused a request: control plane keys unavailable");
            }
            return refuse(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                &AuthError::UnknownKey.to_string(),
            );
        }
        Err(CloudFailure::Other(e)) => {
            auth.audit
                .refuse(crate::audit_signin::REFUSAL_CLOUD_INVALID);
            return refuse(StatusCode::UNAUTHORIZED, "unauthorized", &e.to_string());
        }
    };
    let action = action_for(req.method(), &path);
    let Some(role) = claims.role else {
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized", "no role");
    };
    if !allows(role, action) {
        tracing::info!(user = %claims.sub, ?role, ?action, %path, "refused for role");
        return refuse(
            StatusCode::FORBIDDEN,
            "forbidden",
            "not allowed for your role",
        );
    }
    let by_protocol = socket_protocols(&req).any(|p| p == SOCKET_PROTOCOL);
    if let Some(person) = crate::person::Person::from_claims(&claims) {
        auth.audit.observe_person(&person);
        req.extensions_mut().insert(person);
    }
    req.extensions_mut().insert(claims);
    let mut r = next.run(req).await;
    if by_protocol && r.status() == StatusCode::SWITCHING_PROTOCOLS {
        r.headers_mut().insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            header::HeaderValue::from_static(SOCKET_PROTOCOL),
        );
    }
    r
}

/// The public API: the app's routes, each behind [`require`], plus
/// `GET /v1/remote` (this core's data plane and epoch). Never the worker
/// or coordinator routes.
pub fn public_router(api: axum::Router, auth: Arc<Auth>, info: CoreInfo) -> axum::Router {
    let info = Arc::new(info);
    api.route(
        "/v1/remote",
        axum::routing::get(move || {
            let info = info.clone();
            async move { Json((*info).clone()) }
        }),
    )
    .layer(axum::middleware::from_fn_with_state(auth.clone(), require))
    .layer(axum::middleware::map_response(|mut r: Response| async {
        r.headers_mut()
            .insert(SOCKET_AUTH_HEADER, header::HeaderValue::from_static("core"));
        r
    }))
}

/// A hosted core's app (a Quark Cluster in a Kubernetes actor): the web app
/// and the full API on the hosted listener, every request behind the token
/// gate and route policy. `api` is `api::router_with_runtime`, without the
/// worker and coordinator callbacks, which stay on loopback.
pub fn hosted_core_router(
    api: axum::Router,
    web_dir: Option<PathBuf>,
    auth: Arc<Auth>,
    info: CoreInfo,
) -> axum::Router {
    public_router(crate::guard::hosted_router(api, web_dir), auth, info)
}

// ---- the core's identity -------------------------------------------------------

/// What `GET /v1/remote` reports. The epoch rises on every start, so a
/// client that sees it change re-reads state instead of trusting its
/// event cursor (a restore can lose the last second of the log).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreInfo {
    pub data_plane: String,
    pub org: String,
    pub control_plane: String,
    pub epoch: u64,
    pub version: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Registered {
    data_plane: String,
    org: String,
    control_plane: String,
}

/// This core: its key, its org, and the client it talks to the control
/// plane with.
pub struct Core {
    cfg: RemoteConfig,
    issuer: Issuer,
    pub info: CoreInfo,
    http: reqwest::Client,
}

fn remote_dir(home: &Path) -> PathBuf {
    home.join("remote")
}

/// Bump and return the epoch kept in `<home>/remote/epoch`.
fn next_epoch(home: &Path) -> anyhow::Result<u64> {
    let p = remote_dir(home).join("epoch");
    let n = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    std::fs::write(&p, n.to_string())?;
    Ok(n)
}

impl Core {
    /// Load or make the signing key, register once, and bump the epoch.
    pub async fn start(
        cfg: RemoteConfig,
        home: &Path,
        secrets: &impl SecretStore,
        http: reqwest::Client,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(remote_dir(home))?;
        let key = match secrets.get(KEY_SERVICE).await {
            Ok(s) => KeyPair::from_secret(&s).context("the core's signing key")?,
            Err(_) => {
                let k = KeyPair::generate()?;
                secrets
                    .set(KEY_SERVICE, &k.to_secret())
                    .await
                    .map_err(|e| anyhow::anyhow!("keeping the core's signing key: {e}"))?;
                tracing::info!(kid = k.kid(), "made the core's signing key");
                k
            }
        };
        let issuer = Issuer::new(cfg.core_issuer(), key);
        let state_file = remote_dir(home).join("registered.json");
        let registered: Registered = match std::fs::read(&state_file) {
            Ok(b) => serde_json::from_slice(&b).context("reading registered.json")?,
            Err(_) => {
                let r = register(&cfg, &issuer, secrets, &http).await?;
                std::fs::write(&state_file, serde_json::to_vec_pretty(&r)?)?;
                // Spent either way; the core's role may not be allowed to
                // delete it, which is fine.
                let _ = secrets.delete(REGISTRATION_SERVICE).await;
                r
            }
        };
        if registered.data_plane != cfg.data_plane {
            anyhow::bail!(
                "this home is registered as {}, not {}",
                registered.data_plane,
                cfg.data_plane
            );
        }
        let info = CoreInfo {
            data_plane: cfg.data_plane.clone(),
            org: registered.org,
            control_plane: cfg.control_plane.clone(),
            epoch: next_epoch(home)?,
            // The full build, so Quark Cloud shows which commit each runtime runs.
            version: quark_build::VERSION.into(),
        };
        Ok(Self {
            cfg,
            issuer,
            info,
            http,
        })
    }

    /// What this core signs its own tokens with, nodes' included.
    pub fn issuer(&self) -> &Issuer {
        &self.issuer
    }

    /// One heartbeat to the control plane, with the Projects this runtime
    /// holds, for Quark Cloud's console to list (never their contents).
    pub async fn heartbeat(
        &self,
        nodes: i32,
        projects: &[ProjectSummary],
        refused: &[RefusedSignIn],
        quota: &[SignInQuota],
        fleet: Option<&crate::fleet_report::FleetReport>,
    ) -> anyhow::Result<()> {
        let token = self.issuer.core(
            &self.cfg.data_plane,
            self.cfg.control_plane.trim_end_matches('/'),
            &self.info.org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )?;
        self.http
            .post(format!(
                "{}/v1/data-planes/{}/heartbeat",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(token)
            .json(&json!({
                "address": self.cfg.address,
                "version": self.info.version,
                "epoch": self.info.epoch as i64,
                "nodes": nodes,
                "projects": projects,
                "refused_sign_ins": refused,
                "sign_in_quota": quota,
                "fleet": fleet,
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Heartbeat every minute until dropped. `places` holds the worker hosts
    /// to report; `None` when the runtime has none.
    pub fn spawn_heartbeats(
        self: Arc<Self>,
        store: Arc<crate::store::Store>,
        places: Option<crate::worker_hosts::Places>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let (s, places) = (store.clone(), places.clone().unwrap_or_default());
                let (projects, refused, quota, fleet) = tokio::task::spawn_blocking(move || {
                    // Read once for all three: it is every Project's tasks.
                    let read = projects_and_tasks(&s);
                    let (summaries, refused, fleet) = match &read {
                        Ok((projects, tasks)) => (
                            project_summaries(&s, projects, tasks).unwrap_or_default(),
                            refused_sign_ins(&s, tasks).unwrap_or_default(),
                            Some(crate::fleet_report::report(&s, &places, tasks)),
                        ),
                        Err(_) => Default::default(),
                    };
                    (
                        summaries,
                        refused,
                        sign_in_quota(&s).unwrap_or_default(),
                        fleet,
                    )
                })
                .await
                .unwrap_or_default();
                if let Err(e) = self
                    .heartbeat(0, &projects, &refused, &quota, fleet.as_ref())
                    .await
                {
                    tracing::warn!(error = %format!("{e:#}"), "control plane heartbeat failed");
                }
                tokio::time::sleep(HEARTBEAT_EVERY).await;
            }
        })
    }
}

/// One of the owner's own sign-ins (kept at the Quark Cluster's edge) that
/// its agent refused: a worker using it stopped and waits for a person.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct RefusedSignIn {
    /// The sign-in's kind on Quark Cloud: `claude`, `bob` or `kiro`.
    pub kind: &'static str,
    /// When the newest such worker stopped (its task's last change).
    pub since: String,
}

/// The owner's sign-ins whose agents refused them, from the tasks a refused
/// sign-in blocked. Quark Cloud shows such a sign-in as broken until it is
/// saved again after `since`.
fn refused_sign_ins(
    s: &crate::store::Store,
    tasks: &[quark_systems::Task],
) -> anyhow::Result<Vec<RefusedSignIn>> {
    Ok(refused_of(&s.account_rows()?, tasks))
}

fn refused_of(
    accounts: &[crate::store::AccountRow],
    tasks: &[quark_systems::Task],
) -> Vec<RefusedSignIn> {
    let theirs: std::collections::HashMap<&str, &'static str> = accounts
        .iter()
        .filter(|a| a.label == crate::person_agents::LABEL)
        .filter_map(|a| crate::person_agents::kind_of(&a.harness).map(|k| (a.id.as_str(), k)))
        .collect();
    let mut out: Vec<RefusedSignIn> = Vec::new();
    for t in tasks {
        let refused = t.state == quark_systems::TaskState::Blocked
            && t.state_note
                .as_deref()
                .is_some_and(crate::projector::is_auth_reason);
        let Some(kind) = t.account_id.as_deref().and_then(|a| theirs.get(a)) else {
            continue;
        };
        if !refused {
            continue;
        }
        match out.iter_mut().find(|r| r.kind == *kind) {
            Some(r) if r.since < t.updated_at => r.since = t.updated_at.clone(),
            Some(_) => {}
            None => out.push(RefusedSignIn {
                kind,
                since: t.updated_at.clone(),
            }),
        }
    }
    out
}

/// The latest quota reading of one of the owner's own sign-ins, for Quark
/// Cloud to show with the sign-in and share with the person's other
/// clients.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct SignInQuota {
    /// The sign-in's kind on Quark Cloud: `claude`, `bob` or `kiro`.
    pub kind: &'static str,
    pub quota: quark_systems::AccountQuota,
}

fn sign_in_quota(s: &crate::store::Store) -> anyhow::Result<Vec<SignInQuota>> {
    Ok(quota_of(&s.account_rows()?, &s.account_quotas()?))
}

/// Readings of the owner's sign-ins that have numbers or say why not; one
/// per kind.
fn quota_of(
    accounts: &[crate::store::AccountRow],
    quotas: &std::collections::HashMap<String, quark_systems::AccountQuota>,
) -> Vec<SignInQuota> {
    use quark_systems::QuotaState;
    let mut out: Vec<SignInQuota> = Vec::new();
    for a in accounts
        .iter()
        .filter(|a| a.label == crate::person_agents::LABEL)
    {
        let (Some(kind), Some(q)) = (crate::person_agents::kind_of(&a.harness), quotas.get(&a.id))
        else {
            continue;
        };
        if !matches!(q.state, QuotaState::Known | QuotaState::Error)
            || out.iter().any(|o| o.kind == kind)
        {
            continue;
        }
        out.push(SignInQuota {
            kind,
            quota: q.clone(),
        });
    }
    out
}

#[async_trait::async_trait]
impl crate::person_agents::MoveTo for Core {
    async fn move_owner_agent(
        &self,
        kind: &str,
        key: &str,
    ) -> anyhow::Result<crate::person_agents::Moved> {
        Core::move_owner_agent(self, kind, key).await
    }
}

#[cfg(test)]
mod refused_tests {
    use super::{refused_of, RefusedSignIn};
    use crate::store::AccountRow;

    fn account(id: &str, harness: &str, label: &str) -> AccountRow {
        AccountRow {
            id: id.into(),
            harness: harness.into(),
            label: label.into(),
            config_dir: String::new(),
            created_at: String::new(),
            team_id: None,
        }
    }

    fn task(account: &str, state: &str, note: Option<&str>, at: &str) -> quark_systems::Task {
        serde_json::from_value(serde_json::json!({
            "id": "t", "project_id": "p", "title": "T", "kind": null,
            "state": state, "state_note": note, "harness": "claude-code", "pull_request_url": null,
            "account_id": account, "created_at": at, "updated_at": at,
        }))
        .unwrap()
    }

    #[test]
    fn the_owners_sign_ins_report_their_quota() {
        use quark_systems::{AccountQuota, QuotaState};
        let accounts = [
            account("acc_mine", "claude-code", crate::person_agents::LABEL),
            account("acc_other", "claude-code", "Team"),
            account("acc_kiro", "kiro", crate::person_agents::LABEL),
        ];
        let known = AccountQuota {
            remaining_percent: Some(12.0),
            ..AccountQuota::empty(QuotaState::Known, None)
        };
        let quotas = std::collections::HashMap::from([
            ("acc_mine".to_string(), known.clone()),
            ("acc_other".to_string(), known.clone()),
            (
                "acc_kiro".to_string(),
                AccountQuota::empty(QuotaState::Pending, None),
            ),
        ]);
        let got = super::quota_of(&accounts, &quotas);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].kind, "claude");
        assert_eq!(got[0].quota.remaining_percent, Some(12.0));
    }

    #[test]
    fn only_the_owners_own_refused_sign_ins_are_reported() {
        let refused = crate::projector::auth_reason(Some("OAuth token has expired"));
        let accounts = [
            account("acc_mine", "claude-code", crate::person_agents::LABEL),
            account("acc_org", "claude-code", "Acme's key"),
            account("acc_kiro", "kiro", crate::person_agents::LABEL),
        ];
        let tasks = [
            task(
                "acc_mine",
                "blocked",
                Some(&refused),
                "2026-12-14T01:00:00Z",
            ),
            task(
                "acc_mine",
                "blocked",
                Some(&refused),
                "2026-12-14T03:00:00Z",
            ),
            // Blocked for something else, or the org's key: not theirs to fix.
            task(
                "acc_kiro",
                "blocked",
                Some("Waiting on CI"),
                "2026-12-14T02:00:00Z",
            ),
            task("acc_org", "blocked", Some(&refused), "2026-12-14T02:00:00Z"),
            task("acc_kiro", "running", None, "2026-12-14T02:00:00Z"),
        ];
        assert_eq!(
            refused_of(&accounts, &tasks),
            vec![RefusedSignIn {
                kind: "claude",
                since: "2026-12-14T03:00:00Z".into()
            }]
        );
    }
}

/// A Project as the heartbeat tells Quark Cloud of it: what its console lists.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub status: String,
    pub repos: usize,
    pub updated_at: String,
    pub created_at: String,
    /// `working` (a worker runs), `needs_you` (something waits on a person)
    /// or `idle`.
    pub activity: &'static str,
    /// The newest change to it, its workers, decisions or pull requests.
    pub last_active: String,
    /// The harnesses it uses: its coordinator's and its workers'.
    pub agents: Vec<String>,
    /// Its repositories: `owner/name` for GitHub, else their names.
    pub repositories: Vec<String>,
    /// Its issue tracker: `beads`, `github`, `jira` or `linear`.
    pub tracker: &'static str,
}

impl ProjectSummary {
    pub fn of(p: &quark_systems::Project) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            status: p.status.as_str().into(),
            repos: p.repos.len(),
            updated_at: p.updated_at.clone(),
            created_at: p.created_at.clone(),
            activity: "idle",
            last_active: p.updated_at.clone(),
            agents: p.agent_config.iter().map(|a| a.harness.clone()).collect(),
            repositories: p.repos.iter().map(repository_name).collect(),
            tracker: "beads",
        }
    }
}

/// `owner/name` for a GitHub repository, else its short name. Never the URL
/// itself: it may be a local path or carry a token.
fn repository_name(r: &quark_systems::RepoSource) -> String {
    let u = r.url.trim().trim_end_matches('/').trim_end_matches(".git");
    let u = match u.split_once("://") {
        Some((_, rest)) => rest.rsplit_once('@').map_or(rest, |(_, h)| h),
        None => u.rsplit_once('@').map_or(u, |(_, h)| h),
    };
    if let Some(rest) = u
        .strip_prefix("github.com/")
        .or_else(|| u.strip_prefix("github.com:"))
    {
        let parts: Vec<_> = rest.split('/').collect();
        if parts.len() == 2 && parts.iter().all(|p| !p.is_empty()) {
            return rest.to_string();
        }
    }
    r.name
        .clone()
        .unwrap_or_else(|| u.rsplit(['/', ':']).next().unwrap_or_default().to_string())
}

#[cfg(test)]
mod repository_name_tests {
    use super::repository_name;
    use quark_systems::RepoSource;

    fn of(url: &str, name: Option<&str>) -> String {
        repository_name(&RepoSource {
            url: url.into(),
            name: name.map(Into::into),
        })
    }

    #[test]
    fn names_a_repository_without_its_url() {
        assert_eq!(of("https://github.com/acme/app.git", None), "acme/app");
        assert_eq!(of("git@github.com:acme/app.git", Some("x")), "acme/app");
        assert_eq!(
            of(
                "https://x-access-token:ghs_secret@github.com/acme/app",
                None
            ),
            "acme/app"
        );
        assert_eq!(
            of("https://user:pw@gitlab.example/team/tool.git", None),
            "tool"
        );
        assert_eq!(of("/Users/someone/src/tool", None), "tool");
        assert_eq!(of("/Users/someone/src/tool", Some("mine")), "mine");
    }
}

/// Every Project, and every Project's tasks.
fn projects_and_tasks(
    s: &crate::store::Store,
) -> anyhow::Result<(Vec<quark_systems::Project>, Vec<quark_systems::Task>)> {
    let projects = s.list_projects()?;
    let mut tasks = Vec::new();
    for p in &projects {
        tasks.extend(s.list_tasks(&p.id)?);
    }
    Ok((projects, tasks))
}

/// Every Project with what is happening in it, as `GET /v1/status` folds it.
fn project_summaries(
    s: &crate::store::Store,
    projects: &[quark_systems::Project],
    tasks: &[quark_systems::Task],
) -> anyhow::Result<Vec<ProjectSummary>> {
    let mut decisions = s.list_decisions(Some(quark_systems::DecisionState::Open))?;
    decisions.extend(s.list_decisions(Some(quark_systems::DecisionState::Answered))?);
    let prs = s.list_pull_requests(None, None)?;
    let view = crate::status::fold(
        projects,
        tasks,
        &decisions,
        &prs,
        time::OffsetDateTime::now_utc(),
    );
    Ok(projects
        .iter()
        .map(|p| {
            let mut out = ProjectSummary::of(p);
            if let Some(v) = view.projects.iter().find(|v| v.id == p.id) {
                out.activity = if v.attention > 0 || v.counts.needs_you > 0 {
                    "needs_you"
                } else if v.counts.busy > 0 {
                    "working"
                } else {
                    "idle"
                };
                if !v.last_activity.is_empty() {
                    out.last_active = v.last_activity.clone();
                }
            }
            if let Ok(t) = s.issue_tracking(&p.id) {
                out.tracker = match t.provider {
                    quark_systems::IssueProviderKind::Builtin => "beads",
                    quark_systems::IssueProviderKind::Github => "github",
                    quark_systems::IssueProviderKind::Jira => "jira",
                    quark_systems::IssueProviderKind::Linear => "linear",
                };
            }
            for t in tasks.iter().filter(|t| t.project_id == p.id) {
                if let Some(h) = &t.harness {
                    if !out.agents.contains(h) {
                        out.agents.push(h.clone());
                    }
                }
            }
            out
        })
        .collect())
}

/// The org's GitHub installation token, from the control plane.
#[derive(Deserialize)]
pub struct GitHubToken {
    pub token: String,
    pub expires_at: String,
    #[serde(default)]
    pub account: String,
    /// The App's bot, whose name and email commits carry.
    #[serde(default)]
    pub bot: Option<GitBot>,
}

/// Quark Cloud's answer to why a core can or can't push to a repository.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct GitHubAccess {
    pub repo: String,
    /// The credential, in words.
    pub credential_text: String,
    /// The Quark Cluster's edge replaces the token the runtime sends.
    #[serde(default)]
    pub at_edge: bool,
    pub can_push: Option<bool>,
    pub missing: Option<String>,
    pub fix: Option<String>,
}

#[async_trait::async_trait]
impl crate::project_secrets::Cloud for Core {
    async fn rules(&self) -> anyhow::Result<Option<crate::project_secrets::CloudRules>> {
        let res = self
            .http
            .get(format!(
                "{}/v1/data-planes/{}/secret-policy",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(res.error_for_status()?.json().await?))
    }

    async fn put(
        &self,
        project: &str,
        id: &str,
        body: serde_json::Value,
    ) -> Result<(), crate::project_secrets::Refused> {
        use crate::project_secrets::Refused;
        let token = self.core_token().map_err(Refused::Unavailable)?;
        let res = self
            .http
            .put(self.project_secret_url(project, id))
            .bearer_auth(token)
            .json(&body)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| Refused::Unavailable(e.into()))?;
        let status = res.status();
        if status.is_success() {
            return Ok(());
        }
        let text = res.text().await.unwrap_or_default();
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.pointer("/error/message")?.as_str().map(str::to_string))
            .unwrap_or_else(|| text.trim().to_string());
        Err(match status {
            StatusCode::FORBIDDEN => Refused::Policy(message),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Refused::Invalid(message),
            s => Refused::Unavailable(anyhow::anyhow!("Quark Cloud answered {s}: {message}")),
        })
    }

    async fn remove(&self, project: &str, id: &str) -> anyhow::Result<()> {
        let res = self
            .http
            .delete(self.project_secret_url(project, id))
            .bearer_auth(self.core_token()?)
            .timeout(Duration::from_secs(60))
            .send()
            .await?;
        if !res.status().is_success() && res.status() != StatusCode::NOT_FOUND {
            anyhow::bail!("Quark Cloud answered {}", res.status());
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl crate::credentials::GitHubAccessSource for Core {
    async fn github_access(&self, repo: &str) -> anyhow::Result<Option<GitHubAccess>> {
        Core::github_access(self, repo).await
    }
}

/// A git identity: the GitHub App's bot user.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GitBot {
    pub name: String,
    pub email: String,
}

impl Core {
    fn core_token(&self) -> anyhow::Result<String> {
        Ok(self.issuer.core(
            &self.cfg.data_plane,
            self.cfg.control_plane.trim_end_matches('/'),
            &self.info.org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )?)
    }

    /// A token for the org's GitHub App installation; `None` while the org
    /// has none linked or the control plane has no App.
    pub async fn github_token(&self) -> anyhow::Result<Option<GitHubToken>> {
        let res = self
            .http
            .post(format!(
                "{}/v1/data-planes/{}/github-token",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        match res.status() {
            StatusCode::CONFLICT | StatusCode::SERVICE_UNAVAILABLE => Ok(None),
            _ => Ok(Some(res.error_for_status()?.json().await?)),
        }
    }

    /// Why this core can or can't push to `repo` (`owner/name` on
    /// github.com): the credential it pushes with and what it lacks.
    /// `None` from an older Quark Cloud or one with no GitHub App.
    pub async fn github_access(&self, repo: &str) -> anyhow::Result<Option<GitHubAccess>> {
        let res = self
            .http
            .post(format!(
                "{}/v1/data-planes/{}/github-access",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .json(&serde_json::json!({ "repo": repo }))
            .send()
            .await?;
        match res.status() {
            StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::SERVICE_UNAVAILABLE => Ok(None),
            _ => Ok(Some(res.error_for_status()?.json().await?)),
        }
    }

    /// The agents the org provides at the Quark Cluster's edge
    /// ([`crate::org_agents`]): kinds such as `bob`. None off a Quark Cluster.
    pub async fn org_agents(&self) -> anyhow::Result<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Agent {
            kind: String,
        }
        #[derive(serde::Deserialize)]
        struct Agents {
            agents: Vec<Agent>,
        }
        let res = self
            .http
            .get(format!(
                "{}/v1/data-planes/{}/org-agents",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new()); // an older Quark Cloud
        }
        let a: Agents = res.error_for_status()?.json().await?;
        Ok(a.agents.into_iter().map(|a| a.kind).collect())
    }

    /// The runtime's owner and the sign-ins they keep at the Quark Cluster's
    /// edge ([`crate::person_agents`]). None from an older Quark Cloud.
    pub async fn owner_agents(&self) -> anyhow::Result<crate::person_agents::OwnerAgents> {
        let res = self
            .http
            .get(format!(
                "{}/v1/data-planes/{}/owner-agents",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(Default::default());
        }
        Ok(res.error_for_status()?.json().await?)
    }

    /// The owner's devices that take notifications ([`crate::push`]). None
    /// from an older Quark Cloud, or one without a push key.
    pub async fn devices(&self) -> anyhow::Result<Vec<crate::push::Device>> {
        #[derive(serde::Deserialize)]
        struct Devices {
            devices: Vec<crate::push::Device>,
        }
        let res = self
            .http
            .get(format!(
                "{}/v1/data-planes/{}/devices",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let d: Devices = res.error_for_status()?.json().await?;
        Ok(d.devices)
    }

    /// Hands sealed notifications to Quark Cloud, which says what became of
    /// each, in order.
    pub async fn push(
        &self,
        messages: &[quark_apns::Message],
    ) -> anyhow::Result<Vec<quark_apns::Sent>> {
        #[derive(serde::Deserialize)]
        struct Results {
            results: Vec<quark_apns::Sent>,
        }
        let res = self
            .http
            .post(format!(
                "{}/v1/data-planes/{}/push",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .json(&json!({ "messages": messages }))
            .send()
            .await?;
        let r: Results = res.error_for_status()?.json().await?;
        Ok(r.results)
    }

    /// Hands a sign-in the owner kept in this runtime to their account on
    /// Quark Cloud, which keeps it at the Quark Cluster's edge
    /// ([`crate::person_agents::move_kept`]).
    pub async fn move_owner_agent(
        &self,
        kind: &str,
        key: &str,
    ) -> anyhow::Result<crate::person_agents::Moved> {
        use crate::person_agents::Moved;
        let res = self
            .http
            .post(format!(
                "{}/v1/data-planes/{}/owner-agents/{kind}",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .json(&serde_json::json!({ "key": key }))
            .send()
            .await?;
        let status = res.status();
        if status.is_success() {
            return Ok(Moved::Kept);
        }
        let code = res
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v["error"]["code"].as_str().map(str::to_string));
        match (status, code.as_deref()) {
            (StatusCode::CONFLICT, Some("exists")) => Ok(Moved::Exists),
            // No owner on Quark Cloud, not allowed by the org, a key it
            // won't take, or an older Quark Cloud without the route.
            (
                StatusCode::CONFLICT
                | StatusCode::FORBIDDEN
                | StatusCode::BAD_REQUEST
                | StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED,
                _,
            ) => Ok(Moved::Refused),
            _ => anyhow::bail!("Quark Cloud answered {status}"),
        }
    }

    /// An hour's credentials for one of the org's cloud accounts, for this
    /// runtime's owner's workers: the container-credentials answer. `None`
    /// when Quark Cloud refuses (the owner may not use it, or AWS refused).
    pub async fn cloud_credentials(
        &self,
        account: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let res = self
            .http
            .post(format!(
                "{}/v1/data-planes/{}/cloud-accounts/{account}/credentials",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        match res.status() {
            s if s.is_success() => Ok(Some(res.json().await?)),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
                Ok(None)
            }
            s => anyhow::bail!("Quark Cloud answered {s}"),
        }
    }

    /// The org's agent policies ([`crate::agent_policies`]); none from an
    /// older Quark Cloud.
    pub async fn agent_policies(
        &self,
    ) -> anyhow::Result<(
        Vec<crate::agent_policies::AgentPolicy>,
        Vec<crate::agent_policies::OrgConsent>,
    )> {
        #[derive(serde::Deserialize)]
        struct Policies {
            policies: Vec<crate::agent_policies::AgentPolicy>,
            #[serde(default)]
            consents: Vec<crate::agent_policies::OrgConsent>,
        }
        let res = self
            .http
            .get(format!(
                "{}/v1/data-planes/{}/agent-policies",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(Default::default());
        }
        let p: Policies = res.error_for_status()?.json().await?;
        Ok((p.policies, p.consents))
    }

    /// The level the org's telemetry policy sets for this runtime's owner;
    /// `None` from an older Quark Cloud.
    pub async fn telemetry_level(&self) -> anyhow::Result<Option<OrgTelemetry>> {
        let res = self
            .http
            .get(format!(
                "{}/v1/data-planes/{}/telemetry",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(res.error_for_status()?.json().await?))
    }

    /// The deployment's agent sidecar settings for this runtime
    /// ([`crate::agent_sidecar`]); `None` where it runs none: not a Quark
    /// Cluster, or an older Quark Cloud.
    pub async fn agent_sidecar(&self) -> anyhow::Result<Option<crate::agent_sidecar::Answer>> {
        let res = self
            .http
            .get(format!(
                "{}/v1/data-planes/{}/agent-sidecar",
                self.cfg.reach(),
                self.cfg.data_plane
            ))
            .bearer_auth(self.core_token()?)
            .send()
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(res.error_for_status()?.json().await?))
    }

    fn project_secret_url(&self, project: &str, id: &str) -> String {
        format!(
            "{}/v1/data-planes/{}/projects/{project}/secrets/{id}",
            self.cfg.reach(),
            self.cfg.data_plane
        )
    }

    fn machines_url(&self, rest: &str) -> String {
        format!(
            "{}/v1/data-planes/{}/machines{rest}",
            self.cfg.reach(),
            self.cfg.data_plane
        )
    }

    /// One call about the Cluster's worker hosts; `None` on 404.
    async fn machines_call(
        &self,
        method: Method,
        rest: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<Option<reqwest::Response>> {
        let mut req = self
            .http
            .request(method, self.machines_url(rest))
            .bearer_auth(self.core_token()?)
            // Making or waking an actor waits for it to run.
            .timeout(Duration::from_secs(300));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req.send().await.context("reaching Quark Cloud")?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            anyhow::bail!("Quark Cloud answered {status}: {}", text.trim());
        }
        Ok(Some(res))
    }

    /// Keep an account for each agent the org provides, so its members'
    /// agents start signed in ([`crate::org_agents`]), and record the
    /// agreements the org accepted in `consents_file`.
    pub fn spawn_org_agents(
        self: Arc<Self>,
        accounts: Arc<crate::accounts::Accounts>,
        consents_file: PathBuf,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                // A failed ask keeps the last answer.
                match self.agent_policies().await {
                    Ok((p, consents)) => {
                        crate::agent_policies::set(p);
                        // The agreements an org admin accepted, such as
                        // IBM Bob's license: recorded once, kept after.
                        match crate::agent_policies::record_org_consents(&consents_file, &consents)
                        {
                            Ok(added) => {
                                for c in added {
                                    tracing::info!(consent = %c, "accepted by the org");
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "could not record the org's consents")
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "asking for the org's agent policies failed")
                    }
                }
                // The org's telemetry policy decides what this runtime
                // sends. A failed ask keeps the last answer.
                match self.telemetry_level().await {
                    Ok(p) => {
                        if let Some(t) = quark_telemetry::global() {
                            t.set_org_level(p.as_ref().map(|p| p.level));
                            t.set_deployed_key(
                                p.as_ref().and_then(|p| p.key.clone().zip(p.host.clone())),
                            );
                            t.set_owner(p.and_then(|p| p.user_id.zip(p.org_id)));
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "asking for the org's telemetry policy failed")
                    }
                }
                // Every agent sign-in on a Cluster is a person's own; the org
                // holds none. Any org-provided key accounts left from before
                // are taken away (reconciling to no agents).
                match crate::org_agents::reconcile(&accounts, &[]).await {
                    Ok(changes) => {
                        for c in changes {
                            tracing::info!(change = %c, "org agent");
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "could not take away the org's agents")
                    }
                }
                // The owner's own sign-ins, which the edge adds to this
                // runtime's requests. A failed ask changes nothing.
                match self.owner_agents().await {
                    Ok(agents) => {
                        crate::person_agents::set_edge_trackers(agents.trackers.clone());
                        crate::person_agents::set_cloud_accounts(agents.cloud_accounts.clone());
                        crate::person_agents::set_edge_owner(agents.owner.clone());
                        let policies = crate::agent_policies::all();
                        // A sign-in the owner kept in this runtime, from
                        // before sign-ins lived with their account, moves
                        // there.
                        let agents = match crate::person_agents::move_kept(
                            &accounts,
                            agents.clone(),
                            self.as_ref(),
                        )
                        .await
                        {
                            Ok((a, changes)) => {
                                for c in changes {
                                    tracing::info!(change = %c, "owner's sign-in");
                                }
                                a
                            }
                            Err(e) => {
                                tracing::warn!(error = %format!("{e:#}"), "could not move the runtime's sign-ins");
                                agents
                            }
                        };
                        match crate::person_agents::reconcile(&accounts, &agents, &policies).await {
                            Ok(changes) => {
                                for c in changes {
                                    tracing::info!(change = %c, "owner's sign-in");
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %format!("{e:#}"), "could not keep the owner's sign-ins")
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "asking for the owner's sign-ins failed")
                    }
                }
                tokio::time::sleep(ORG_AGENTS_EVERY).await;
            }
        })
    }

    /// Keep the org's installation token fresh: in the secret store for
    /// Projects' workers ([`crate::credentials::CORE_GITHUB_TOKEN`]), and
    /// as this machine's `gh` login, which git uses too. GitHub's ssh is
    /// closed to a data plane, so git reaches it over https.
    pub fn spawn_github(
        self: Arc<Self>,
        secrets: Arc<dyn SecretStore>,
    ) -> tokio::task::JoinHandle<()> {
        crate::credentials::set_github_access(self.clone());
        tokio::spawn(async move {
            let mut git_set_up = false;
            loop {
                let wait = match self.github_token().await {
                    Ok(Some(t)) => match keep_github(&t, secrets.as_ref(), &mut git_set_up).await {
                        Ok(()) => {
                            crate::credentials::set_core_github(true);
                            crate::credentials::set_org_github_unlinked(false);
                            tracing::info!(account = %t.account, expires_at = %t.expires_at, "GitHub installation token refreshed");
                            GITHUB_REFRESH
                        }
                        Err(e) => {
                            tracing::warn!(error = %format!("{e:#}"), "could not keep the GitHub installation token");
                            HEARTBEAT_EVERY
                        }
                    },
                    Ok(None) => {
                        crate::credentials::set_core_github(false);
                        crate::credentials::set_org_github_unlinked(true);
                        GITHUB_UNLINKED
                    }
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "asking for a GitHub installation token failed");
                        HEARTBEAT_EVERY
                    }
                };
                tokio::time::sleep(wait).await;
            }
        })
    }
}

/// Whether the environment already signs `gh` in, so `gh auth login` would
/// refuse to run.
fn env_signs_gh_in(gh_token: Option<&str>) -> bool {
    gh_token.is_some_and(|t| !t.trim().is_empty())
}

async fn keep_github(
    t: &GitHubToken,
    secrets: &dyn SecretStore,
    git_set_up: &mut bool,
) -> anyhow::Result<()> {
    secrets
        .set(crate::credentials::CORE_GITHUB_TOKEN, &t.token)
        .await
        .map_err(|e| anyhow::anyhow!("keeping the token: {e}"))?;
    if env_signs_gh_in(std::env::var("GH_TOKEN").ok().as_deref()) {
        // The Cluster's image already signs gh in (GH_TOKEN) and git (its
        // gitconfig), with a placeholder the egress gateway swaps for this
        // token; `gh auth login` refuses to run while GH_TOKEN is set.
        return Ok(());
    }
    run_gh(
        &[
            "auth",
            "login",
            "--hostname",
            "github.com",
            "--git-protocol",
            "https",
            "--insecure-storage",
            "--with-token",
        ],
        Some(&t.token),
    )
    .await
    .context("gh auth login")?;
    if !*git_set_up {
        run_gh(&["auth", "setup-git", "--hostname", "github.com"], None)
            .await
            .context("gh auth setup-git")?;
        for from in ["git@github.com:", "ssh://git@github.com/"] {
            let pattern = format!("^{}$", from.replace('.', "\\."));
            run(
                &[
                    "git",
                    "config",
                    "--global",
                    "--replace-all",
                    "url.https://github.com/.insteadOf",
                    from,
                    &pattern,
                ],
                None,
            )
            .await
            .context("git config insteadOf")?;
        }
        *git_set_up = true;
    }
    // Commits on this machine (coordinators, workers placed here) carry the
    // App's bot; workers on worker hosts get it as variables (see
    // `worker_hosts::Place::env`).
    if let Some(bot) = &t.bot {
        let current = crate::credentials::core_git_identity();
        let wanted = (bot.name.clone(), bot.email.clone());
        if current.as_ref() != Some(&wanted) {
            for (key, value) in [("user.name", &bot.name), ("user.email", &bot.email)] {
                run(&["git", "config", "--global", key, value], None)
                    .await
                    .with_context(|| format!("git config {key}"))?;
            }
            crate::credentials::set_core_git_identity(Some(wanted));
        }
    }
    Ok(())
}

/// Longest one of the commands here may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);

/// Run `gh`, the secret (if any) on its stdin, never its arguments.
async fn run_gh(args: &[&str], stdin: Option<&str>) -> anyhow::Result<()> {
    let out = quark_gh::Gh::default()
        .run_with(args, stdin.map(str::as_bytes), usize::MAX, RUN_TIMEOUT)
        .await?;
    if !out.ok {
        anyhow::bail!("{}", out.error());
    }
    Ok(())
}

/// Run a command, the secret (if any) on its stdin, never its arguments.
async fn run(argv: &[&str], stdin: Option<&str>) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut cmd = tokio::process::Command::new(argv[0]);
    cmd.args(&argv[1..])
        .stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    if let (Some(s), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(s.as_bytes()).await?;
        drop(pipe);
    }
    let out = tokio::time::timeout(RUN_TIMEOUT, child.wait_with_output()).await??;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

async fn register(
    cfg: &RemoteConfig,
    issuer: &Issuer,
    secrets: &impl SecretStore,
    http: &reqwest::Client,
) -> anyhow::Result<Registered> {
    let code = match secrets.get(REGISTRATION_SERVICE).await {
        Ok(c) => c,
        Err(e) => match &cfg.registration_code_file {
            Some(f) => std::fs::read_to_string(f)
                .map(|c| c.trim().to_string())
                .ok()
                .filter(|c| !c.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "this core has not registered and has no registration code ({} is missing or empty)",
                        f.display()
                    )
                })?,
            None => anyhow::bail!(
                "this core has not registered and has no registration code ({e})"
            ),
        },
    };
    #[derive(Deserialize)]
    struct Answer {
        data_plane: String,
        org: String,
    }
    let res = http
        .post(format!(
            "{}/v1/data-planes/{}/register",
            cfg.reach(),
            cfg.data_plane
        ))
        .json(&json!({
            "code": code,
            "jwk": issuer.key().public(),
            "address": cfg.address,
            "version": quark_build::VERSION,
        }))
        .send()
        .await
        .context("reaching the control plane")?;
    if !res.status().is_success() {
        anyhow::bail!(
            "the control plane refused registration ({}): {}",
            res.status(),
            res.text().await.unwrap_or_default()
        );
    }
    let a: Answer = res.json().await?;
    tracing::info!(data_plane = %a.data_plane, org = %a.org, "registered with the control plane");
    Ok(Registered {
        data_plane: a.data_plane,
        org: a.org,
        control_plane: cfg.control_plane.clone(),
    })
}

/// Serve the public API until `shutdown`.
pub async fn serve_public(
    listen: SocketAddr,
    router: axum::Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    tracing::info!(addr = %listener.local_addr()?, "core API listening");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

/// A Quark Cluster's worker hosts, through Quark Cloud
/// ([`crate::cluster_machines`]).
#[async_trait::async_trait]
impl crate::cluster_machines::ClusterApi for Core {
    async fn machines(&self) -> anyhow::Result<Vec<crate::cluster_machines::MachineInfo>> {
        match self.machines_call(Method::GET, "", None).await? {
            Some(r) => Ok(r.json().await?),
            None => Ok(Vec::new()),
        }
    }

    async fn machine(
        &self,
        name: &str,
    ) -> anyhow::Result<Option<crate::cluster_machines::MachineInfo>> {
        match self
            .machines_call(Method::GET, &format!("/{name}"), None)
            .await?
        {
            Some(r) => Ok(Some(r.json().await?)),
            None => Ok(None),
        }
    }

    async fn put_machine(
        &self,
        name: &str,
        project: Option<&str>,
    ) -> anyhow::Result<crate::cluster_machines::MachineInfo> {
        let body = project.map(|p| serde_json::json!({ "project": p }));
        self.machines_call(Method::PUT, &format!("/{name}"), body)
            .await?
            .context("Quark Cloud runs no worker hosts for this Cluster")?
            .json()
            .await
            .map_err(Into::into)
    }

    async fn suspend_machine(&self, name: &str) -> anyhow::Result<()> {
        self.machines_call(Method::POST, &format!("/{name}/suspend"), None)
            .await
            .map(|_| ())
    }

    async fn revert_machine(&self, name: &str) -> anyhow::Result<()> {
        self.machines_call(Method::POST, &format!("/{name}/revert"), None)
            .await
            .map(|_| ())
    }

    async fn delete_machine(&self, name: &str) -> anyhow::Result<()> {
        self.machines_call(Method::DELETE, &format!("/{name}"), None)
            .await
            .map(|_| ())
    }

    async fn link_machine(&self, name: &str, knock: &str) -> anyhow::Result<()> {
        self.machines_call(
            Method::POST,
            &format!("/{name}/link"),
            Some(json!({ "knock": knock })),
        )
        .await?
        .context("Quark Cloud runs no worker hosts for this Cluster")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_gh_token_in_the_environment_already_signs_gh_in() {
        assert!(super::env_signs_gh_in(Some("placeholder")));
        assert!(!super::env_signs_gh_in(Some(" ")));
        assert!(!super::env_signs_gh_in(None));
    }

    use super::*;

    #[test]
    fn a_github_token_may_name_the_apps_bot() {
        let t: GitHubToken = serde_json::from_str(
            r#"{"token":"x","expires_at":"2026-12-10T00:00:00Z","account":"a","bot":{"name":"q[bot]","email":"1+q[bot]@users.noreply.github.com"}}"#,
        )
        .unwrap();
        assert_eq!(t.bot.unwrap().name, "q[bot]");
        let old: GitHubToken =
            serde_json::from_str(r#"{"token":"x","expires_at":"2026-12-10T00:00:00Z"}"#).unwrap();
        assert!(old.bot.is_none());
        let env = crate::credentials::git_identity_env(&("n".into(), "e".into()));
        assert_eq!(env[3], ("GIT_COMMITTER_EMAIL".to_string(), "e".to_string()));
    }

    #[test]
    fn reads_are_views_and_unknown_changes_are_admin() {
        assert_eq!(action_for(&Method::GET, "/v1/accounts"), Action::View);
        // The agents list is a read, like the task list: View, not Admin.
        assert_eq!(
            action_for(&Method::GET, "/v1/projects/prj_1/agents"),
            Action::View
        );
        assert_eq!(
            action_for(&Method::GET, "/v1/projects/prj_1/tasks"),
            Action::View
        );
        assert_eq!(action_for(&Method::GET, "/v1/events"), Action::View);
        assert_eq!(action_for(&Method::POST, "/v1/brand-new"), Action::Admin);
        assert_eq!(action_for(&Method::DELETE, "/v1/whatever/x"), Action::Admin);
    }

    #[test]
    fn the_audit_log_is_admin_for_every_method() {
        for m in [
            Method::GET,
            Method::HEAD,
            Method::PUT,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
        ] {
            assert_eq!(action_for(&m, "/v1/audit-log"), Action::Admin);
            assert_eq!(action_for(&m, "/v1/audit-log/search"), Action::Admin);
            assert_eq!(action_for(&m, "/v1/audit-log/settings"), Action::Admin);
        }
    }

    #[test]
    fn every_changing_route_is_placed() {
        use Action::*;
        let cases: &[(&str, &str, Action)] = &[
            ("POST", "/v1/accounts", Steer),
            ("PUT", "/v1/accounts/a1/host-token", Steer),
            ("POST", "/v1/accounts/a1/disable", Steer),
            ("PUT", "/v1/projects/p1/github-token", Admin),
            ("PATCH", "/v1/projects/p1/settings", Admin),
            ("PUT", "/v1/projects/p1/dispatch", Admin),
            ("POST", "/v1/projects/p1/dispatch:test", Admin),
            ("POST", "/v1/projects/p1/dispatch:reset", Admin),
            ("PUT", "/v1/dispatch/defaults", Admin),
            ("PUT", "/v1/harness-defaults", Admin),
            ("POST", "/v1/harnesses:validate", Steer),
            ("POST", "/v1/harnesses/bob/consents/license", Steer),
            ("POST", "/v1/imports/firstmate", Admin),
            ("POST", "/v1/imports/project", Steer),
            ("POST", "/v1/projects/p1/import", Steer),
            ("POST", "/v1/projects/p1:move", Steer),
            ("POST", "/v1/projects/p1:return", Steer),
            ("PUT", "/v1/projects/p1/transfer", Steer),
            ("POST", "/v1/projects/p1:transfer", Steer),
            ("POST", "/v1/projects/p1:untransfer", Steer),
            ("POST", "/v1/projects/p1:archive", Steer),
            ("DELETE", "/v1/projects/p1", Admin),
            ("POST", "/v1/projects/p1/export", View),
            ("PUT", "/v1/personas/default", Admin),
            ("PUT", "/v1/projects/p1/persona", Admin),
            ("PATCH", "/v1/preferences", Admin),
            ("POST", "/v1/projects/p1/repos", Admin),
            ("DELETE", "/v1/projects/p1/repos/web", Admin),
            ("PUT", "/v1/projects/p1/triggers/r1", Admin),
            ("PUT", "/v1/projects/p1/away/policy", Admin),
            ("POST", "/v1/projects/p1/beads:setup", Admin),
            ("PUT", "/v1/projects/p1/beads/sync-rules", Admin),
            ("POST", "/v1/rules/r1/decisions", Admin),
            ("POST", "/v1/setup/s1", Admin),
            ("POST", "/v1/update/install", Admin),
            ("PUT", "/v1/coordinators/c1/agent", Admin),
            ("POST", "/v1/projects", Steer),
            ("POST", "/v1/projects/p1:provision", Steer),
            ("PATCH", "/v1/projects/p1", Admin),
            ("DELETE", "/v1/projects/p1", Admin),
            ("POST", "/v1/decisions/d1", Answer),
            ("POST", "/v1/projects/p1/memory/proposals/m1", Answer),
            ("POST", "/v1/pull-requests/pr1", Merge),
            ("POST", "/v1/pull-requests/pr1/comments", Steer),
            ("POST", "/v1/tasks/t1", Steer),
            ("POST", "/v1/tasks/t1/messages", Steer),
            ("DELETE", "/v1/tasks/t1/messages/m1", Steer),
            ("PUT", "/v1/projects/p1/dispatch/queue", Steer),
            ("PUT", "/v1/dispatch/queue", Admin),
            ("POST", "/v1/projects/p1/tasks:clear", Steer),
            ("POST", "/v1/coordinators/c1", Steer),
            ("POST", "/v1/coordinators/c1/messages", Steer),
            ("PATCH", "/v1/coordinators/c1/messages/m1", Steer),
            ("POST", "/v1/terminals/t1/input", Steer),
            ("POST", "/v1/terminals/t1/resize", Steer),
            ("POST", "/v1/terminals/t1/snapshot", View),
            ("POST", "/v1/projects/p1/side-chats", Steer),
            ("POST", "/v1/side-chats/s1/briefs/b1", Steer),
            ("POST", "/v1/projects/p1/artifacts", Steer),
            ("POST", "/v1/projects/p1/artifacts/a1/comments/c1", Steer),
            ("POST", "/v1/projects/p1/attachments", Steer),
            ("POST", "/v1/projects/p1/inbox", Steer),
            ("POST", "/v1/projects/p1/issue-drafts", Steer),
            ("POST", "/v1/projects/p1/links", Steer),
            ("DELETE", "/v1/projects/p1/links", Steer),
            ("DELETE", "/v1/projects/p1/links/outside", Steer),
            ("PUT", "/v1/issue-drafts/i1", Steer),
            ("POST", "/v1/projects/p1/beads:sync", Steer),
            ("DELETE", "/v1/projects/p1/beads/memories/k", Steer),
            ("POST", "/v1/projects/p1/memory/e1", Steer),
            ("PATCH", "/v1/collections/c1", Steer),
        ];
        for (m, p, want) in cases {
            let m = Method::from_bytes(m.as_bytes()).unwrap();
            assert_eq!(action_for(&m, p), *want, "{m} {p}");
        }
    }

    #[test]
    fn patterns_match_whole_segments() {
        assert!(path_matches("/v1/tasks/{id}", "/v1/tasks/t1"));
        assert!(!path_matches("/v1/tasks/{id}", "/v1/tasks/t1/x"));
        assert!(!path_matches("/v1/tasks/{id}", "/v1/tasks/"));
        assert!(path_matches("/v1/accounts*", "/v1/accounts"));
        assert!(path_matches("/v1/accounts*", "/v1/accounts/a/key"));
        assert!(!path_matches(
            "/v1/projects/{id}",
            "/v1/projects/p1/github-token"
        ));
        assert!(path_matches(
            "/v1/projects/{id}/dispatch*",
            "/v1/projects/p/dispatch:test"
        ));
        assert!(!path_matches("/v1/update/*", "/v1/updates"));
    }

    #[tokio::test]
    async fn require_records_missing_invalid_keys_unavailable_and_accepted() {
        use axum::http::StatusCode;
        use quark_auth::{Issuer, Jwks, KeyPair, Person as AuthPerson, Role};
        use std::sync::Arc;
        use time::OffsetDateTime;
        use tower::ServiceExt as _;

        let key = KeyPair::generate().unwrap();
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let auth = Arc::new(Auth::with_keys_store(
            "https://cp.example",
            "dp1",
            Jwks::of(&[&key]),
            Some(store.clone()),
        ));
        let app = axum::Router::new()
            .route("/v1/status", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(auth.clone(), require))
            .with_state(store.clone());
        let req = |token: Option<String>| {
            let mut b = axum::http::Request::builder()
                .method("GET")
                .uri("/v1/status");
            if let Some(t) = token {
                b = b.header("authorization", format!("Bearer {t}"));
            }
            b.body(axum::body::Body::empty()).unwrap()
        };
        let res = app.clone().oneshot(req(None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        auth.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target_id, "cloud_missing");
        let other = KeyPair::generate().unwrap();
        let bad = Issuer::new("https://cp.example", other)
            .user(
                &AuthPerson {
                    sub: "usr_mallory",
                    org: "org_1",
                    role: Role::Admin,
                    name: Some("Mallory"),
                    github: None,
                },
                "dp1",
                std::time::Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        let res = app.clone().oneshot(req(Some(bad))).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        auth.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].target_id, "cloud_invalid");
        assert_eq!(rows[1].actor_kind, "unknown");
        assert!(!format!("{rows:?}").contains("Mallory"));
        let good = Issuer::new("https://cp.example", key)
            .user(
                &AuthPerson {
                    sub: "usr_ada",
                    org: "org_1",
                    role: Role::Admin,
                    name: Some("Ada Lovelace"),
                    github: None,
                },
                "dp1",
                std::time::Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        let res = app.oneshot(req(Some(good.clone()))).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        auth.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].action, "auth.sign_in");
        assert_eq!(rows[2].proof.as_deref(), Some("quark_cloud"));
        assert_eq!(rows[2].subject.as_deref(), Some("usr_ada"));

        // Keys that cannot be fetched: same 401, its own kind.
        let store2 = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let dead = Auth::with_keys_store(
            "http://127.0.0.1:1",
            "dp1",
            Jwks::default(),
            Some(store2.clone()),
        );
        *dead.fetched.lock().unwrap() = None;
        let dead = Arc::new(dead);
        let app = axum::Router::new()
            .route("/v1/status", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(dead.clone(), require))
            .with_state(store2.clone());
        let res = app.oneshot(req(Some(good))).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        dead.audit.wait_idle().await;
        let rows = store2.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target_id, "cloud_keys_unavailable");
    }

    #[tokio::test]
    async fn audit_log_through_the_public_router_is_admin_only() {
        use axum::http::StatusCode;
        use quark_auth::{Issuer, Jwks, KeyPair, Person as AuthPerson, Role};
        use std::sync::Arc;
        use time::OffsetDateTime;
        use tower::ServiceExt as _;

        let key = KeyPair::generate().unwrap();
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let auth = Arc::new(Auth::with_keys_store(
            "https://cp.example",
            "dp1",
            Jwks::of(&[&key]),
            Some(store.clone()),
        ));
        let inner = axum::Router::new()
            .route(
                "/v1/audit-log/search",
                axum::routing::post(|| async { "ok" }),
            )
            .route(
                "/v1/audit-log/settings",
                axum::routing::get(|| async { "ok" }).put(|| async { "ok" }),
            )
            .with_state(store.clone());
        let app = public_router(
            inner,
            auth.clone(),
            CoreInfo {
                data_plane: "dp1".into(),
                org: "org_1".into(),
                control_plane: "https://cp.example".into(),
                epoch: 1,
                version: "test".into(),
            },
        );
        let issuer = Issuer::new("https://cp.example", key);
        let user = |role: Role| {
            issuer
                .user(
                    &AuthPerson {
                        sub: "usr_ada",
                        org: "org_1",
                        role,
                        name: Some("Ada"),
                        github: None,
                    },
                    "dp1",
                    std::time::Duration::from_secs(300),
                    OffsetDateTime::now_utc(),
                )
                .unwrap()
        };
        let req = |method: &str, path: &str, token: Option<String>| {
            let mut b = axum::http::Request::builder().method(method).uri(path);
            if let Some(t) = token {
                b = b.header("authorization", format!("Bearer {t}"));
            }
            b.body(axum::body::Body::empty()).unwrap()
        };
        // Admin searches and changes the settings.
        assert_eq!(
            app.clone()
                .oneshot(req("POST", "/v1/audit-log/search", Some(user(Role::Admin))))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        // HEAD passes the gate (Admin) and is answered by the
        // router, which has no HEAD route for a POST-only path.
        assert_eq!(
            app.clone()
                .oneshot(req("HEAD", "/v1/audit-log/search", Some(user(Role::Admin))))
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            app.clone()
                .oneshot(req(
                    "PUT",
                    "/v1/audit-log/settings",
                    Some(user(Role::Admin))
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        // Viewers and members are refused, on every method.
        for role in [Role::Viewer, Role::Member] {
            assert_eq!(
                app.clone()
                    .oneshot(req("POST", "/v1/audit-log/search", Some(user(role))))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                app.clone()
                    .oneshot(req("HEAD", "/v1/audit-log/search", Some(user(role))))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                app.clone()
                    .oneshot(req("PUT", "/v1/audit-log/settings", Some(user(role))))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        // Node and core tokens are unauthorized, counted as
        // refused sign-ins like any other invalid token; no token
        // is unauthorized too.
        let node = issuer
            .node(
                "node_1",
                "dp1",
                "inst_1",
                None,
                std::time::Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(req("POST", "/v1/audit-log/search", Some(node)))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let core = issuer
            .core(
                "dp1",
                "dp1",
                "org_1",
                std::time::Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(req("POST", "/v1/audit-log/search", Some(core)))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        auth.audit.wait_idle().await;
        // The machine tokens were counted as refused sign-ins
        // (refusals are throttled to one entry an hour per kind, so
        // the second is counted in the same entry's tally).
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert!(
            rows.iter().any(|r| r.target_id == "cloud_invalid"),
            "expected a counted cloud_invalid refusal, rows: {rows:?}"
        );
        assert_eq!(
            app.clone()
                .oneshot(req("POST", "/v1/audit-log/search", None))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn require_outage_counts_every_request_as_keys_unavailable_until_keys_return() {
        use axum::http::StatusCode;
        use quark_auth::{Issuer, Jwks, KeyPair, Person as AuthPerson, Role};
        use std::sync::Arc;
        use time::OffsetDateTime;
        use tower::ServiceExt as _;

        let key = KeyPair::generate().unwrap();
        let dead_key = KeyPair::from_secret(&key.to_secret()).unwrap();
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let dead = Auth::with_keys_store(
            "http://127.0.0.1:1",
            "dp1",
            Jwks::default(),
            Some(store.clone()),
        );
        *dead.fetched.lock().unwrap() = None;
        let dead = Arc::new(dead);
        let app = axum::Router::new()
            .route("/v1/status", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(dead.clone(), require))
            .with_state(store.clone());
        let token = Issuer::new("http://127.0.0.1:1", key)
            .user(
                &AuthPerson {
                    sub: "usr_ada",
                    org: "org_1",
                    role: Role::Admin,
                    name: Some("Ada Lovelace"),
                    github: None,
                },
                "dp1",
                std::time::Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        let req = |t: &str| {
            axum::http::Request::builder()
                .method("GET")
                .uri("/v1/status")
                .header("authorization", format!("Bearer {t}"))
                .body(axum::body::Body::empty())
                .unwrap()
        };
        for _ in 0..3 {
            let res = app.clone().oneshot(req(&token)).await.unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        }
        dead.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1, "one hourly entry: {rows:?}");
        assert_eq!(rows[0].target_id, "cloud_keys_unavailable");
        // Keys return: an unknown key is an invalid proof again.
        *dead.jwks.write().unwrap() = Jwks::of(&[&dead_key]);
        *dead.fetch_failed.lock().unwrap() = false;
        *dead.fetched.lock().unwrap() = Some(Instant::now());
        let other = KeyPair::generate().unwrap();
        let bad = Issuer::new("http://127.0.0.1:1", other)
            .user(
                &AuthPerson {
                    sub: "usr_mallory",
                    org: "org_1",
                    role: Role::Admin,
                    name: Some("Mallory"),
                    github: None,
                },
                "dp1",
                std::time::Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        let res = app.oneshot(req(&bad)).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        dead.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].target_id, "cloud_invalid");
    }

    #[tokio::test]
    async fn require_puts_the_verified_person_on_the_request() {
        use axum::extract::State as AxState;
        use axum::http::StatusCode;
        use axum::routing::put;
        use quark_auth::{Issuer, Jwks, KeyPair, Person as AuthPerson, Role};
        use std::sync::Arc;
        use time::OffsetDateTime;

        let key = KeyPair::generate().unwrap();
        let auth = Arc::new(Auth::with_keys(
            "https://cp.example",
            "dp1",
            Jwks::of(&[&key]),
        ));
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let record =
            async move |AxState(store): AxState<Arc<crate::store::Store>>,
                        person: Option<axum::Extension<crate::person::Person>>| {
                let Some(axum::Extension(person)) = person else {
                    return StatusCode::UNAUTHORIZED;
                };
                let mut entry = crate::store::AuditEntry::new(
                    "credential.create",
                    "project_credential",
                    "github-token",
                )
                .by_person(person, None);
                entry.project_id = Some("p1".into());
                store.record_audit(&entry).unwrap();
                StatusCode::OK
            };
        let app = axum::Router::new()
            .route("/v1/projects/p1/github-token", put(record))
            .layer(axum::middleware::from_fn_with_state(auth.clone(), require))
            .with_state(store.clone());
        let issuer = Issuer::new("https://cp.example", key);
        let token = issuer
            .user(
                &AuthPerson {
                    sub: "usr_ada",
                    org: "org_1",
                    role: Role::Admin,
                    name: Some("Ada Lovelace"),
                    github: None,
                },
                "dp1",
                std::time::Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        // A caller-supplied identity header must change nothing: the
        // row names the token's person, not the header's.
        let req = axum::http::Request::builder()
            .method("PUT")
            .uri("/v1/projects/p1/github-token")
            .header("authorization", format!("Bearer {token}"))
            .header("x-quark-person", "mallory@evil.example")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].subject.as_deref(), Some("usr_ada"));
        assert_eq!(rows[0].name.as_deref(), Some("Ada Lovelace"));
        assert!(!format!("{rows:?}").contains("mallory"));
        // The header alone, without a token, gets nothing in.
        let app = axum::Router::new()
            .route("/v1/projects/p1/github-token", put(record))
            .layer(axum::middleware::from_fn_with_state(auth, require))
            .with_state(store.clone());
        let req = axum::http::Request::builder()
            .method("PUT")
            .uri("/v1/projects/p1/github-token")
            .header("x-quark-person", "mallory@evil.example")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 1);
    }

    #[test]
    fn the_epoch_rises_on_every_start() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(remote_dir(dir.path())).unwrap();
        assert_eq!(next_epoch(dir.path()).unwrap(), 1);
        assert_eq!(next_epoch(dir.path()).unwrap(), 2);
    }
}

/// What Quark Cloud says about this runtime's telemetry: its owner's level in
/// the org's policy, and whose events they are.
#[derive(Debug, serde::Deserialize)]
pub struct OrgTelemetry {
    pub level: quark_systems::TelemetryLevel,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub org_id: Option<String>,
    /// The PostHog key and host Quark Cloud was deployed with; none: it
    /// collects nothing (and `level` is off).
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
}
