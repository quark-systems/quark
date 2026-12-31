//! The HTTP API. Every route says who may call it; anything else is
//! refused.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use quark_auth::{Claims, Jwk, Jwks, Person, Role, TokenKind, Verifier};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use crate::db::{Accept, DataPlane, DevicePoll, Heartbeat, LoginState, MemberChange, Spend, User};
use crate::github::{self, GitHubPerson};
use crate::{
    secret, App, ACCESS_TTL, DEVICE_CODE_TTL, DEVICE_POLL_INTERVAL, INVITATION_TTL, LOGIN_CODE_TTL,
    LOGIN_STATE_TTL, REFRESH_RETRY, REFRESH_TTL,
};

pub(crate) type St = State<Arc<App>>;

/// Answers of the API hold tokens: no client or proxy may keep a copy.
async fn no_store(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let api = req.uri().path().starts_with("/v1/");
    let mut r = next.run(req).await;
    if api {
        r.headers_mut()
            .entry(axum::http::header::CACHE_CONTROL)
            .or_insert(axum::http::HeaderValue::from_static("no-store"));
    }
    r
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        // A browser: Quark Cloud's own pages (web.rs).
        .route("/", get(crate::web::home))
        .route("/auth/web/start", get(crate::web::start))
        .route("/auth/web/done", get(crate::web::done))
        .route("/auth/web/test", get(crate::web::test_person))
        .route("/auth/web/logout", post(crate::web::logout))
        .route(
            "/invite/{code}",
            get(crate::web::invitation).post(crate::web::join),
        )
        .route("/v1/auth/web/token", post(crate::web::token))
        .route("/v1/auth/web/session", post(crate::web::session_token))
        .route("/start-again", post(crate::web::start_again))
        .route("/orgs", post(crate::web::create_org))
        .route("/invitations/{id}/join", post(crate::web::join_waiting))
        .route(
            "/device",
            get(crate::web::device).post(crate::web::approve_device),
        )
        .route("/console", get(crate::web::console_root))
        .route("/console/", get(crate::web::console))
        .route("/console/{*path}", get(crate::web::console))
        .route("/.well-known/jwks.json", get(jwks))
        .route("/.well-known/quark-cloud.json", get(quark_cloud))
        // Sign-in (anyone).
        .route("/v1/auth/{provider}/start", get(auth_start))
        .route("/v1/auth/{provider}/callback", get(auth_callback))
        .route("/v1/auth/token", post(auth_token))
        .route("/v1/auth/refresh", post(auth_refresh))
        .route("/v1/auth/logout", post(auth_logout))
        // Device sign-in (RFC 8628): a new client asks and polls; a
        // signed-in person looks the code up and approves it.
        .route("/v1/auth/device", post(device_start))
        .route("/v1/auth/device/token", post(device_token))
        .route("/v1/auth/device/lookup", post(device_lookup))
        .route("/v1/auth/device/approve", post(device_approve))
        // A signed-in person (session token).
        .route("/v1/me", get(me))
        .route("/v1/sign-in", get(sign_in_list))
        .route("/v1/sign-in/rule", put(sign_in_rule))
        .route("/v1/sign-in/people", post(sign_in_add))
        .route("/v1/sign-in/people/{github_id}", delete(sign_in_remove))
        .route("/v1/releases", get(crate::releases::list))
        // The instance admin's fleet view (deployment admins).
        .route("/v1/instance/fleet", get(crate::instance::fleet))
        .route("/v1/instance/runtimes/{id}", get(crate::runtime_map::map))
        .route(
            "/v1/instance/runtimes/{id}/memory",
            put(crate::runtime_map::set_memory),
        )
        .route(
            "/v1/instance/nodes/{node}/hold",
            put(crate::instance::hold_node).delete(crate::instance::release_node),
        )
        .route("/v1/instance/alarms", get(crate::instance::alarms_now))
        .route("/v1/instance/history", get(crate::instance::history))
        .route(
            "/v1/instance/alarms/{id}/snooze",
            put(crate::instance::snooze).delete(crate::instance::snooze),
        )
        .route("/v1/me/identities", get(my_identities))
        .route("/v1/me/sessions", get(my_sessions))
        .route("/v1/me/sessions/{id}", delete(end_my_session))
        .route("/v1/me/devices", post(crate::push::register))
        .route("/v1/me/devices/{id}", delete(crate::push::forget))
        .route("/v1/me/agents", get(my_agents))
        .route(
            "/v1/me/agents/{kind}",
            put(set_my_agent).delete(remove_my_agent),
        )
        .route("/v1/me/agents/kiro/sso", post(start_my_kiro_sso))
        .route("/v1/me/agents/kiro/sso/finish", post(finish_my_kiro_sso))
        .route("/v1/me/agents/codex/chatgpt", post(start_my_chatgpt))
        .route(
            "/v1/me/agents/codex/chatgpt/finish",
            post(finish_my_chatgpt),
        )
        .route("/v1/orgs", post(create_org))
        .route("/v1/invitations/accept", post(accept_invitation))
        .route("/v1/tokens", post(issue_token))
        // A member of the org; admin where the handler says.
        .route("/v1/orgs/slug-available", get(slug_available))
        .route("/v1/orgs/{org}", patch(update_org).delete(delete_org))
        .route("/v1/orgs/{org}/members", get(members))
        .route(
            "/v1/orgs/{org}/members/{user}",
            patch(set_member_role).delete(remove_member),
        )
        .route("/v1/orgs/{org}/members/{user}/owner", put(set_owner))
        .route(
            "/v1/orgs/{org}/invitations",
            get(list_invitations).post(create_invitation),
        )
        .route("/v1/orgs/{org}/invitations/{id}", delete(revoke_invitation))
        .route(
            "/v1/orgs/{org}/invitations/{id}/link",
            post(renew_invitation),
        )
        .route(
            "/v1/orgs/{org}/data-planes",
            get(list_data_planes).post(create_data_plane),
        )
        .route("/v1/orgs/{org}/data-planes/{dp}", delete(delete_data_plane))
        .route(
            "/v1/orgs/{org}/data-planes/{dp}/remove",
            post(remove_data_plane),
        )
        .route(
            "/v1/orgs/{org}/data-planes/{dp}/{action}",
            post(data_plane_action),
        )
        .route("/v1/orgs/{org}/fleet", get(org_fleet))
        .route("/v1/orgs/{org}/usage", get(org_usage))
        .route(
            "/v1/orgs/{org}/github",
            get(org_github).put(link_github).delete(unlink_github),
        )
        .route("/v1/orgs/{org}/agent-policies", get(agent_policies))
        .route(
            "/v1/orgs/{org}/agent-policies/{harness}",
            axum::routing::put(set_agent_policy),
        )
        .route(
            "/v1/orgs/{org}/telemetry",
            get(crate::telemetry::get_telemetry).put(crate::telemetry::set_policy),
        )
        .route(
            "/v1/orgs/{org}/updates",
            get(crate::updates::get_policy).put(crate::updates::set_policy),
        )
        .route(
            "/v1/orgs/{org}/telemetry/me",
            put(crate::telemetry::set_mine),
        )
        .route(
            "/v1/orgs/{org}/telemetry/agree",
            post(crate::telemetry::agree),
        )
        .route("/v1/orgs/{org}/setup", get(org_setup))
        .route("/v1/orgs/{org}/setup/{step}", put(mark_setup))
        .route("/v1/orgs/{org}/summary", get(org_summary))
        .route("/v1/orgs/{org}/agent-consents", get(agent_consents))
        .route(
            "/v1/orgs/{org}/agent-consents/{harness}/{consent}",
            put(give_agent_consent),
        )
        .route(
            "/v1/orgs/{org}/aws/setup",
            get(crate::cloud_accounts::aws_setup),
        )
        .route(
            "/v1/orgs/{org}/cloud-accounts",
            get(crate::cloud_accounts::list).post(crate::cloud_accounts::add),
        )
        .route(
            "/v1/orgs/{org}/cloud-accounts/check",
            post(crate::cloud_accounts::check_new),
        )
        .route(
            "/v1/orgs/{org}/cloud-accounts/{id}",
            patch(crate::cloud_accounts::update).delete(crate::cloud_accounts::remove),
        )
        .route(
            "/v1/orgs/{org}/cloud-accounts/{id}/check",
            post(crate::cloud_accounts::check),
        )
        .route(
            "/v1/orgs/{org}/secret-policy",
            get(crate::secrets::get_policy).put(crate::secrets::set_policy),
        )
        .route(
            "/v1/data-planes/{dp}/secret-policy",
            get(crate::secrets::core_policy),
        )
        .route(
            "/v1/data-planes/{dp}/projects/{project}/secrets/{id}",
            put(crate::secrets::core_put_secret).delete(crate::secrets::core_remove_secret),
        )
        .route("/v1/me/cloud-accounts", get(crate::cloud_accounts::mine))
        .route(
            "/v1/data-planes/{dp}/cloud-accounts/{id}/credentials",
            post(crate::cloud_accounts::core_credentials),
        )
        .route(
            "/v1/orgs/{org}/trackers",
            get(crate::trackers::org_trackers),
        )
        .route(
            "/v1/orgs/{org}/trackers/jira/check",
            get(crate::trackers::check_jira_site),
        )
        .route(
            "/v1/orgs/{org}/trackers/{kind}",
            put(crate::trackers::set_org_tracker).delete(crate::trackers::remove_org_tracker),
        )
        .route("/v1/me/trackers", get(crate::trackers::my_trackers))
        .route(
            "/v1/me/trackers/{kind}",
            put(crate::trackers::set_my_tracker).delete(crate::trackers::remove_my_tracker),
        )
        .route("/v1/orgs/{org}/agents", get(org_agents))
        .route("/v1/orgs/{org}/projects", get(org_projects))
        .route(
            "/v1/orgs/{org}/agents/{kind}",
            put(set_org_agent).delete(remove_org_agent),
        )
        .route("/v1/data-planes/{dp}/github-token", post(github_token))
        .route("/v1/data-planes/{dp}/github-access", post(github_access))
        .route("/v1/data-planes/{dp}/org-agents", get(core_org_agents))
        .route("/v1/data-planes/{dp}/owner-agents", get(core_owner_agents))
        .route(
            "/v1/data-planes/{dp}/owner-agents/{kind}",
            post(core_move_owner_agent),
        )
        .route(
            "/v1/data-planes/{dp}/telemetry",
            get(crate::telemetry::core_telemetry),
        )
        .route(
            "/v1/data-planes/{dp}/agent-sidecar",
            get(crate::agent_sidecar::core_agent_sidecar),
        )
        .route(
            "/v1/data-planes/{dp}/agent-policies",
            get(core_agent_policies),
        )
        .route(
            "/v1/data-planes/{dp}/devices",
            get(crate::push::core_devices),
        )
        .route("/v1/data-planes/{dp}/push", post(crate::push::core_push))
        .route("/v1/data-planes/{dp}/machines", get(core_machines))
        .route(
            "/v1/data-planes/{dp}/machines/{name}",
            get(core_machine).put(core_machine).delete(core_machine),
        )
        .route(
            "/v1/data-planes/{dp}/machines/{name}/{action}",
            post(core_machine_action),
        )
        // A data-plane core.
        .route("/v1/data-planes/{dp}/register", post(register))
        .route("/v1/data-planes/{dp}/heartbeat", post(heartbeat))
        .route("/v1/data-planes/{dp}/jwks.json", get(data_plane_jwks))
        .layer(axum::middleware::from_fn(no_store))
        .with_state(app)
}

// ---- errors -------------------------------------------------------------

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    /// What to try instead, such as a free slug.
    suggestion: Option<String>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            suggestion: None,
        }
    }
    pub(crate) fn code(&self) -> &'static str {
        self.code
    }
    fn with_suggestion(mut self, s: Option<String>) -> Self {
        self.suggestion = s;
        self
    }
    pub(crate) fn unauthorized(m: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", m)
    }
    pub(crate) fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "not allowed for your role",
        )
    }
    pub(crate) fn not_found(what: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("no such {what}"),
        )
    }
    pub(crate) fn bad(m: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", m)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!(error = %format!("{e:#}"), "internal error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "internal error",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut r = (
            self.status,
            Json(match &self.suggestion {
                Some(s) => {
                    json!({"error": {"code": self.code, "message": self.message, "suggestion": s}})
                }
                None => json!({"error": {"code": self.code, "message": self.message}}),
            }),
        )
            .into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            r.headers_mut()
                .insert(header::WWW_AUTHENTICATE, "Bearer".parse().expect("valid"));
        }
        r
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

// ---- who is calling -------------------------------------------------------

fn bearer(headers: &HeaderMap) -> ApiResult<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError::unauthorized("missing bearer token"))
}

/// The signed-in person, from a session token.
pub(crate) fn session(app: &App, headers: &HeaderMap) -> ApiResult<Claims> {
    let v = Verifier {
        issuer: app.issuer.iss().into(),
        audience: app.issuer.iss().into(),
        kind: TokenKind::Session,
        jwks: Jwks::of(&[app.issuer.key()]),
    };
    v.verify(bearer(headers)?, OffsetDateTime::now_utc())
        .map_err(|e| ApiError::unauthorized(e.to_string()))
}

/// The caller's role in `org`, refusing non-members and anyone below `min`.
/// Non-members get 404, so org ids can't be probed.
pub(crate) async fn require_role(app: &App, org: &str, user: &str, min: Role) -> ApiResult<Role> {
    let role = app
        .db
        .role_in(org, user)
        .await?
        .ok_or_else(|| ApiError::not_found("org"))?;
    if role < min {
        return Err(ApiError::forbidden());
    }
    Ok(role)
}

// ---- health and keys --------------------------------------------------------

async fn healthz(State(app): St) -> ApiResult<Json<serde_json::Value>> {
    app.db.ping().await?;
    Ok(Json(
        json!({"ok": true, "version": env!("CARGO_PKG_VERSION"), "build": quark_build::build(),
            "release": crate::releases::current().map(|r| &r.id)}),
    ))
}

async fn jwks(State(app): St) -> Json<Jwks> {
    Json(Jwks::of(&[app.issuer.key()]))
}

/// What sign-in this installation takes, for a client to ask before it
/// signs in. Fixed content: no database access and no installation-specific
/// data — not its version, organisations or configuration — and the same
/// answer whether sign-in is configured or not. Fields may be added under
/// schema 1 and readers ignore what they don't know; a change that breaks
/// readers gets a new number.
async fn quark_cloud() -> Response {
    let mut r = Response::new(axum::body::Body::from(
        r#"{"schema":1,"sign_in":{"start_parameters":["redirect_port","redirect_uri"],"code_challenge_methods":["S256"]}}"#,
    ));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    h.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    r
}

// ---- sign-in ----------------------------------------------------------------

/// The start route's query. Whoever adds or removes a way to return, or a
/// challenge method, changes the list in `quark_cloud()` too; the test
/// proves that everything listed works, not that everything that works
/// is listed.
#[derive(Deserialize)]
struct StartQuery {
    #[serde(default)]
    redirect_uri: Option<String>,
    /// Instead of `redirect_uri`: the app's loopback port, for
    /// `http://127.0.0.1:<port>/signed-in`. A URL with a loopback address in
    /// the query trips AWS WAF's common rule set (403) in front of a Quark
    /// Cloud deployed behind it, so the desktop app sends only the port.
    #[serde(default)]
    redirect_port: Option<u16>,
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    device: Option<String>,
}

/// Where the app may receive its sign-in code: a loopback address on any
/// port (RFC 8252 §7.3) or Quark's own URL scheme. Nothing on the network.
fn redirect_allowed(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else {
        return false;
    };
    match u.scheme() {
        "quark" => true,
        "http" => {
            matches!(
                u.host(),
                Some(url::Host::Ipv4(ip)) if ip.is_loopback()
            ) || matches!(u.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
        }
        _ => false,
    }
}

fn provider_matches(app: &App, provider: &str) -> ApiResult<()> {
    if provider == app.idp.name() {
        Ok(())
    } else {
        Err(ApiError::not_found("identity provider"))
    }
}

pub(crate) fn callback_url(app: &App) -> String {
    format!("{}/v1/auth/{}/callback", app.url(), app.idp.name())
}

async fn auth_start(
    State(app): St,
    Path(provider): Path<String>,
    Query(q): Query<StartQuery>,
) -> ApiResult<Redirect> {
    provider_matches(&app, &provider)?;
    if !app.idp.ready() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_configured",
            "sign-in is not set up on this control plane yet",
        ));
    }
    let redirect_uri = match (q.redirect_port, q.redirect_uri) {
        (Some(port), None) if port != 0 => format!("http://127.0.0.1:{port}/signed-in"),
        (None, Some(uri)) => uri,
        _ => {
            return Err(ApiError::bad(
                "give either redirect_uri or a non-zero redirect_port",
            ))
        }
    };
    if !redirect_allowed(&redirect_uri) {
        return Err(ApiError::bad("redirect_uri must be loopback or quark://"));
    }
    if q.code_challenge_method.as_deref().unwrap_or("S256") != "S256"
        || q.code_challenge.len() != 43
    {
        return Err(ApiError::bad("code_challenge must be S256"));
    }
    Ok(Redirect::to(
        &begin_login(
            &app,
            &redirect_uri,
            q.state,
            &q.code_challenge,
            q.device.as_deref().unwrap_or("unknown device"),
        )
        .await?,
    ))
}

/// Starts a sign-in that comes back to `redirect_uri` (already checked) with
/// a one-time code, and returns the identity provider's address to send the
/// person to.
pub(crate) async fn begin_login(
    app: &App,
    redirect_uri: &str,
    app_state: Option<String>,
    code_challenge: &str,
    device: &str,
) -> ApiResult<String> {
    let state = begin_login_state(app, redirect_uri, app_state, code_challenge, device).await?;
    Ok(app.idp.authorize_url(&state, &callback_url(app)))
}

/// Starts a sign-in and returns its state, for a caller that sends the browser
/// to the callback itself (a test person).
pub(crate) async fn begin_login_state(
    app: &App,
    redirect_uri: &str,
    app_state: Option<String>,
    code_challenge: &str,
    device: &str,
) -> ApiResult<String> {
    if !app.idp.ready() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_configured",
            "sign-in is not set up on this control plane yet",
        ));
    }
    let state = secret::token("st");
    app.db
        .put_login_state(&LoginState {
            state_hash: secret::hash(&state),
            provider: app.idp.name().to_string(),
            redirect_uri: redirect_uri.to_string(),
            app_state,
            code_challenge: code_challenge.to_string(),
            device: clamp(device, 100),
            expires_at: OffsetDateTime::now_utc() + LOGIN_STATE_TTL,
        })
        .await?;
    Ok(state)
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: String,
    error: Option<String>,
}

async fn auth_callback(
    State(app): St,
    Path(provider): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> ApiResult<Redirect> {
    provider_matches(&app, &provider)?;
    let login = app
        .db
        .take_login_state(&secret::hash(&q.state))
        .await?
        .ok_or_else(|| ApiError::bad("sign-in expired; start again"))?;
    let mut back = url::Url::parse(&login.redirect_uri).map_err(|_| ApiError::bad("redirect"))?;
    if let Some(s) = &login.app_state {
        back.query_pairs_mut().append_pair("state", s);
    }
    let Some(code) = q.code.filter(|_| q.error.is_none()) else {
        back.query_pairs_mut().append_pair("error", "access_denied");
        return Ok(Redirect::to(back.as_str()));
    };
    let who = match app.idp.identify(&code, &callback_url(&app)).await {
        Ok(who) => who,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "identity provider refused sign-in");
            // A browser gets a page to try again from. The apps only wait for a
            // code, so their browser tab says what happened.
            if login.redirect_uri == crate::web::done_url(&app) {
                back.query_pairs_mut().append_pair("error", "idp");
                return Ok(Redirect::to(back.as_str()));
            }
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "idp",
                "the identity provider refused the sign-in",
            ));
        }
    };
    // An allowlisted Quark Cloud keeps out everyone it doesn't know, before
    // they get an account.
    if !crate::sign_in::may_sign_in(&app, app.idp.name(), &who.subject, who.login.as_deref())
        .await?
    {
        tracing::info!(login = ?who.login, "sign-in refused: not on the allowlist");
        back.query_pairs_mut().append_pair("error", "not_invited");
        return Ok(Redirect::to(back.as_str()));
    }
    let user = app
        .db
        .upsert_identity(
            app.idp.name(),
            &who.subject,
            who.login.as_deref(),
            &clamp(&who.name, 200),
        )
        .await?;
    if let (Some(gh), Some(clusters)) = (&who.github, &app.clusters) {
        // Best effort: sign-in works without it, and runtimes fall back to
        // their org's installation.
        if let Err(e) = clusters.set_person_github(&user.id, gh).await {
            tracing::warn!(error = %format!("{e:#}"), "the Quark Cluster didn't keep the person's GitHub sign-in");
        }
    }
    let one_time = secret::token("lc");
    app.db
        .put_login_code(
            &secret::hash(&one_time),
            &user.id,
            &login.code_challenge,
            &login.device,
            OffsetDateTime::now_utc() + LOGIN_CODE_TTL,
        )
        .await?;
    back.query_pairs_mut().append_pair("code", &one_time);
    Ok(Redirect::to(back.as_str()))
}

#[derive(Serialize)]
pub(crate) struct Tokens {
    pub(crate) refresh_token: String,
    access_token: String,
    expires_in: u64,
    user: User,
}

/// The first token pair of a sign-in.
async fn new_tokens(app: &App, user_id: &str, family: &str, device: &str) -> ApiResult<Tokens> {
    let user = signed_in_user(app, user_id).await?;
    let refresh = secret::token("rt");
    app.db
        .put_refresh(
            &secret::hash(&refresh),
            family,
            user_id,
            device,
            OffsetDateTime::now_utc() + REFRESH_TTL,
        )
        .await?;
    with_access(app, user, refresh)
}

/// The person `user_id`, while they may still use this Quark Cloud.
async fn signed_in_user(app: &App, user_id: &str) -> ApiResult<User> {
    if !crate::sign_in::user_may(app, user_id).await? {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "not_invited",
            "this Quark Cloud is invite-only, and you are no longer on its list",
        ));
    }
    app.db
        .user(user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))
}

/// `refresh`, already stored, with an access token to go with it.
fn with_access(app: &App, user: User, refresh: String) -> ApiResult<Tokens> {
    let access = app
        .issuer
        .session(
            &user.id,
            Some(&user.name),
            ACCESS_TTL,
            OffsetDateTime::now_utc(),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(Tokens {
        refresh_token: refresh,
        access_token: access,
        expires_in: ACCESS_TTL.as_secs(),
        user,
    })
}

#[derive(Deserialize)]
struct TokenRequest {
    code: String,
    code_verifier: String,
}

async fn auth_token(State(app): St, Json(r): Json<TokenRequest>) -> ApiResult<Json<Tokens>> {
    Ok(Json(finish_login(&app, &r.code, &r.code_verifier).await?))
}

/// Trades a sign-in's one-time code, with the PKCE verifier it was started
/// with, for a new token pair.
pub(crate) async fn finish_login(app: &App, code: &str, verifier: &str) -> ApiResult<Tokens> {
    let (user_id, challenge, device) = app
        .db
        .take_login_code(&secret::hash(code))
        .await?
        .ok_or_else(|| ApiError::unauthorized("unknown or expired code"))?;
    if !secret::pkce_matches(verifier, &challenge) {
        return Err(ApiError::unauthorized("code_verifier does not match"));
    }
    let family = secret::id("fam");
    new_tokens(app, &user_id, &family, &device).await
}

#[derive(Deserialize)]
struct RefreshRequest {
    refresh_token: String,
}

async fn auth_refresh(State(app): St, Json(r): Json<RefreshRequest>) -> ApiResult<Json<Tokens>> {
    let next = secret::token("rt");
    match app
        .db
        .rotate_refresh(
            &secret::hash(&r.refresh_token),
            &secret::hash(&next),
            OffsetDateTime::now_utc() + REFRESH_TTL,
            REFRESH_RETRY,
        )
        .await?
    {
        Spend::Ok { user_id } => {
            let user = signed_in_user(&app, &user_id).await?;
            Ok(Json(with_access(&app, user, next)?))
        }
        Spend::Unknown => Err(ApiError::unauthorized("unknown or expired refresh token")),
        Spend::Replayed => {
            tracing::warn!("refresh token replayed; its sign-in is revoked");
            Err(ApiError::unauthorized(
                "refresh token already used; sign in again",
            ))
        }
    }
}

async fn auth_logout(State(app): St, Json(r): Json<RefreshRequest>) -> ApiResult<StatusCode> {
    app.db
        .revoke_family_of(&secret::hash(&r.refresh_token))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- device sign-in ----------------------------------------------------------

#[derive(Deserialize)]
struct DeviceStart {
    #[serde(default)]
    device: Option<String>,
}

/// A client with no browser of its own asks to be signed in. It shows
/// `user_code` (or `verification_uri_complete` as a QR code) and polls
/// `/v1/auth/device/token` with `device_code` every `interval` seconds.
async fn device_start(
    State(app): St,
    Json(r): Json<DeviceStart>,
) -> ApiResult<Json<serde_json::Value>> {
    let device_code = secret::token("dc");
    let user_code = secret::user_code();
    app.db
        .put_device_code(
            &secret::hash(&device_code),
            &secret::hash(&user_code),
            &clamp(r.device.as_deref().unwrap_or("unknown device"), 100),
            OffsetDateTime::now_utc() + DEVICE_CODE_TTL,
        )
        .await?;
    let mut complete = url::Url::parse("quark://device").expect("valid");
    complete
        .query_pairs_mut()
        .append_pair("control", app.url())
        .append_pair("code", &user_code);
    Ok(Json(json!({
        "device_code": device_code,
        "user_code": user_code,
        "verification_uri": format!("{}/device", app.url()),
        "verification_uri_complete": complete.as_str(),
        "expires_in": DEVICE_CODE_TTL.as_secs(),
        "interval": DEVICE_POLL_INTERVAL,
    })))
}

#[derive(Deserialize)]
struct DeviceTokenRequest {
    device_code: String,
}

/// RFC 8628 §3.5: `authorization_pending` until approved, then the device's
/// own token pair (once), then `expired_token`.
async fn device_token(
    State(app): St,
    Json(r): Json<DeviceTokenRequest>,
) -> ApiResult<Json<Tokens>> {
    match app
        .db
        .take_device_code(&secret::hash(&r.device_code))
        .await?
    {
        DevicePoll::Approved { user_id, device } => {
            let family = secret::id("fam");
            Ok(Json(new_tokens(&app, &user_id, &family, &device).await?))
        }
        DevicePoll::Pending => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "authorization_pending",
            "waiting for someone signed in to approve this device",
        )),
        DevicePoll::Unknown => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "expired_token",
            "this sign-in expired or was used; start again",
        )),
    }
}

#[derive(Deserialize)]
struct UserCode {
    user_code: String,
}

pub(crate) fn user_code_hash(typed: &str) -> ApiResult<String> {
    secret::normalize_user_code(typed)
        .map(|c| secret::hash(&c))
        .ok_or_else(|| ApiError::bad("a code is eight letters, like BCDF-GHJK"))
}

/// What a code would sign in, so the person approving sees the device's
/// name before saying yes.
async fn device_lookup(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<UserCode>,
) -> ApiResult<Json<serde_json::Value>> {
    session(&app, &headers)?;
    let (device, expires) = app
        .db
        .pending_device(&user_code_hash(&r.user_code)?)
        .await?
        .ok_or_else(|| ApiError::not_found("pending sign-in for that code"))?;
    let left = (expires - OffsetDateTime::now_utc()).whole_seconds().max(0);
    Ok(Json(json!({"device": device, "expires_in": left})))
}

/// Signs the waiting device in as the caller.
async fn device_approve(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<UserCode>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let device = app
        .db
        .approve_device(&user_code_hash(&r.user_code)?, &who.sub)
        .await?
        .ok_or_else(|| ApiError::not_found("pending sign-in for that code"))?;
    tracing::info!(user = %who.sub, device = %device, "device sign-in approved");
    Ok(Json(json!({"device": device})))
}

// ---- people and orgs ----------------------------------------------------------

async fn me(State(app): St, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let user = app
        .db
        .user(&who.sub)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    let orgs = app.db.orgs_of(&who.sub).await?;
    let deployment_admin = crate::sign_in::is_admin(&app, &who.sub).await?;
    Ok(Json(
        json!({"user": user, "orgs": orgs, "deployment_admin": deployment_admin, "sign_in": crate::sign_in::mode(&app).await?}),
    ))
}

// ---- who may sign in (deployment admins) ----------------------------------

pub(crate) async fn require_deployment_admin(app: &App, headers: &HeaderMap) -> ApiResult<Claims> {
    let who = session(app, headers)?;
    if !crate::sign_in::is_admin(app, &who.sub).await? {
        return Err(ApiError::forbidden());
    }
    Ok(who)
}

/// Who may sign in: the rule, the admins' GitHub ids and the allowlist.
async fn sign_in_list(State(app): St, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    require_deployment_admin(&app, &headers).await?;
    Ok(Json(json!({
        "mode": crate::sign_in::mode(&app).await?,
        "admins": app.sign_in.admins,
        "people": app.db.sign_in_allowlist().await?,
    })))
}

#[derive(Deserialize)]
struct SignInRule {
    mode: String,
}

/// Changes who may sign in, at once and with no redeploy: `open` (anyone
/// with a GitHub account) or `allowlist`. People already signed in keep
/// their access only while the rule lets them in.
async fn sign_in_rule(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<SignInRule>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = require_deployment_admin(&app, &headers).await?;
    let mode = match r.mode.as_str() {
        "open" | "allowlist" => r.mode.as_str(),
        _ => return Err(ApiError::bad("mode is open or allowlist")),
    };
    app.db
        .set_instance_setting(crate::sign_in::RULE, mode, &who.sub)
        .await?;
    Ok(Json(json!({ "mode": mode })))
}

#[derive(Deserialize)]
struct AllowPerson {
    login: String,
}

/// Lets a GitHub account sign in, by its login as typed; kept by its id.
async fn sign_in_add(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<AllowPerson>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let who = require_deployment_admin(&app, &headers).await?;
    let login = r.login.trim().trim_start_matches('@');
    if login.is_empty()
        || login.len() > 39
        || !login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(ApiError::bad(
            "a GitHub login has letters, digits and dashes",
        ));
    }
    let Some((id, login)) = app.sign_in.lookup.github_user(login).await.map_err(|e| {
        tracing::warn!(error = %format!("{e:#}"), "looking up a GitHub login");
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "github",
            "GitHub didn't answer; try again",
        )
    })?
    else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no_such_login",
            "GitHub has no person with that login",
        ));
    };
    app.db
        .allow_sign_in(&id, Some(&login), "admin", Some(&who.sub))
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"github_id": id, "login": login})),
    ))
}

/// Stops a GitHub account signing in: its sign-ins end now, and invitations
/// waiting for it are withdrawn.
async fn sign_in_remove(
    State(app): St,
    headers: HeaderMap,
    Path(github_id): Path<String>,
) -> ApiResult<StatusCode> {
    require_deployment_admin(&app, &headers).await?;
    if app.sign_in.admins.contains(&github_id) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "admin",
            "a deployment admin is set in the deployment's config, not here",
        ));
    }
    if !app
        .db
        .disallow_sign_in(crate::sign_in::GITHUB, &github_id)
        .await?
    {
        return Err(ApiError::not_found("person on the list"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The ways the signed-in person signs in.
async fn my_identities(State(app): St, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    Ok(Json(
        json!({"identities": app.db.identities(&who.sub).await?}),
    ))
}

/// Where the signed-in person is signed in.
async fn my_sessions(State(app): St, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    Ok(Json(json!({"sessions": app.db.sessions(&who.sub).await?})))
}

/// Signs the person out of one place. Its access tokens run out within
/// their few minutes; it can't renew them.
async fn end_my_session(
    State(app): St,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    if app.db.revoke_session(&who.sub, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("session"))
    }
}

#[derive(Deserialize)]
struct NewOrg {
    name: String,
}

async fn create_org(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<NewOrg>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let who = session(&app, &headers)?;
    let name = name_of(&r.name)?;
    let org = app.db.create_org(&name, &who.sub).await?;
    Ok((StatusCode::CREATED, Json(json!(org))))
}

/// The caller must be one of the org's owners; non-members get 404.
async fn require_owner(app: &App, org: &str, user: &str) -> ApiResult<()> {
    require_role(app, org, user, Role::Viewer).await?;
    if !app.db.is_owner(org, user).await? {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

#[derive(Deserialize)]
struct OrgPatch {
    name: Option<String>,
    slug: Option<String>,
}

/// `PATCH /v1/orgs/{org}`: rename the org or change its slug. Owners only.
async fn update_org(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(r): Json<OrgPatch>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_owner(&app, &org, &who.sub).await?;
    let name = r.name.as_deref().map(name_of).transpose()?;
    if r.slug.as_deref().is_some_and(|s| !crate::db::slug_ok(s)) {
        return Err(ApiError::bad(
            "slug must be 2 to 39 lower case letters, digits and single dashes",
        ));
    }
    let done = app
        .db
        .update_org(&org, name.as_deref(), r.slug.as_deref())
        .await?;
    if let (crate::db::OrgUpdate::SlugTaken, Some(slug)) = (&done, r.slug.as_deref()) {
        let suggestion = app.db.free_slug(slug).await?;
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "slug_taken",
            "another org has that slug",
        )
        .with_suggestion(suggestion));
    }
    org_update(done)
}

/// `DELETE /v1/orgs/{org}`: delete the org, once its Clusters are deleted.
/// Owners only.
#[derive(Deserialize)]
struct SlugQuery {
    slug: String,
}

/// `GET /v1/orgs/slug-available?slug=`: whether a slug is well formed and
/// free, with a free one like it when it is taken. Anyone signed in.
async fn slug_available(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<SlugQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = match session(&app, &headers) {
        Ok(w) => Some(w.sub),
        Err(_) => crate::web::session_user(&app, &headers).await?,
    };
    if who.is_none() {
        return Err(ApiError::unauthorized("sign in first"));
    }
    let slug = q.slug.trim().to_ascii_lowercase();
    let valid = crate::db::slug_ok(&slug);
    let available = valid && app.db.slug_free(&slug).await?;
    let suggestion = if valid && !available {
        app.db.free_slug(&slug).await?
    } else {
        None
    };
    Ok(Json(
        json!({"slug": slug, "valid": valid, "available": available, "suggestion": suggestion}),
    ))
}

#[derive(Deserialize, Default)]
struct DeleteOrg {
    /// The org's name, typed: deletes its runtimes too, in one step.
    #[serde(default)]
    confirm_name: Option<String>,
}

async fn delete_org(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    body: Option<Json<DeleteOrg>>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if let Err(e) = require_owner(&app, &org, &who.sub).await {
        // The round may have finished the organisation first: a
        // confirmed deletion of an org that is gone worked, so the
        // owner hears 204, not 404. An org that still exists keeps
        // the 404. The ids are random, so the behaviour may stay.
        if e.code() == "not_found"
            && body.confirm_name.is_some()
            && !app.db.org_exists(&org).await?
        {
            return Ok(StatusCode::NO_CONTENT);
        }
        return Err(e);
    }
    if let Some(typed) = body.confirm_name.as_deref() {
        let name = app
            .db
            .orgs_of(&who.sub)
            .await?
            .into_iter()
            .find(|o| o.id == org)
            .map(|o| o.name)
            .ok_or_else(|| ApiError::not_found("org"))?;
        if typed.trim() != name {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "confirm_mismatch",
                "type the org's name exactly to delete it",
            ));
        }
        // The org is being deleted: no new Clusters, and each of its
        // Clusters goes first, confirmed by the Quark Cluster. The org
        // itself goes only once every Cluster is `deleted`; otherwise it
        // stays, still marked, and the background round finishes it.
        app.db.mark_org_deleting(&org).await?;
        let dps = app.db.data_planes_of(&org).await?;
        // Persist every Cluster's intent before asking the gateway for
        // any of them: a restart between asks leaves the rest `deleting`
        // for the background round, never active or pending again.
        for dp in &dps {
            if dp.status != "deleted" {
                let _ = app.db.begin_deleting(&dp.id).await?;
            }
        }
        let mut unfinished = false;
        for dp in &dps {
            if dp.status == "deleted" {
                continue;
            }
            match crate::deletions::delete_one(&app, dp).await? {
                crate::deletions::AskOutcome::Gone => {}
                _ => unfinished = true,
            }
        }
        if unfinished {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "delete_unfinished",
                "This organisation is still being deleted: some of its Clusters are not gone yet. Quark will keep trying, and you can try again.",
            ));
        }
        return match app.db.delete_org(&org).await? {
            crate::db::OrgUpdate::Done | crate::db::OrgUpdate::NotFound => {
                Ok(StatusCode::NO_CONTENT)
            }
            other => org_update(other),
        };
    }
    org_update(app.db.delete_org(&org).await?)
}

fn org_update(u: crate::db::OrgUpdate) -> ApiResult<StatusCode> {
    use crate::db::OrgUpdate;
    match u {
        OrgUpdate::Done => Ok(StatusCode::NO_CONTENT),
        OrgUpdate::NotFound => Err(ApiError::not_found("org")),
        OrgUpdate::Superseded => Err(ApiError::new(
            StatusCode::CONFLICT,
            "has_clusters",
            "a new Cluster was made in this organisation: delete its runtimes first",
        )),
        OrgUpdate::SlugTaken => Err(ApiError::new(
            StatusCode::CONFLICT,
            "slug_taken",
            "another org has that slug",
        )),
        OrgUpdate::HasClusters => Err(ApiError::new(
            StatusCode::CONFLICT,
            "has_clusters",
            "delete the org's runtimes first",
        )),
    }
}

#[derive(Deserialize)]
struct OwnerChange {
    owner: bool,
}

/// `PUT /v1/orgs/{org}/members/{user}/owner`: make a member an owner, or stop
/// them being one. Owners only.
async fn set_owner(
    State(app): St,
    headers: HeaderMap,
    Path((org, user)): Path<(String, String)>,
    Json(r): Json<OwnerChange>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_owner(&app, &org, &who.sub).await?;
    member_change(app.db.set_owner(&org, &user, r.owner).await?)
}

async fn members(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    // What each person uses and does is for admins, and for the person.
    let members: Vec<_> = app
        .db
        .members(&org)
        .await?
        .into_iter()
        .map(|m| {
            if role == Role::Admin || m.user.id == who.sub {
                m
            } else {
                m.private()
            }
        })
        .collect();
    Ok(Json(json!({"members": members})))
}

#[derive(Deserialize)]
struct RoleChange {
    role: Role,
}

async fn set_member_role(
    State(app): St,
    headers: HeaderMap,
    Path((org, user)): Path<(String, String)>,
    Json(r): Json<RoleChange>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let by_owner = app.db.is_owner(&org, &who.sub).await?;
    member_change(app.db.set_role(&org, &user, r.role, by_owner).await?)
}

async fn remove_member(
    State(app): St,
    headers: HeaderMap,
    Path((org, user)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    // Anyone may leave; removing someone else takes an admin.
    if user != who.sub {
        require_role(&app, &org, &who.sub, Role::Admin).await?;
    } else {
        require_role(&app, &org, &who.sub, Role::Viewer).await?;
    }
    // An owner may leave on their own, as long as another owner stays.
    let by_owner = user == who.sub || app.db.is_owner(&org, &who.sub).await?;
    // Their runtimes here, read while they still belong to the org,
    // including one being deleted: its sign-ins must stop too.
    let theirs = app
        .db
        .runtimes_of_including_deleting(&user, Some(&org))
        .await?;
    let done = member_change(app.db.remove_member(&org, &user, by_owner).await?)?;
    // Nobody can open those runtimes now, and their sign-ins stop going into
    // them: the edge adds a person's keys only to runtimes they still own.
    if let (Some(clusters), false) = (&app.clusters, theirs.is_empty()) {
        if let Err(e) = clusters.release_runtimes(&user, &theirs).await {
            tracing::warn!(org = %org, user = %user, error = %format!("{e:#}"), "the Quark Cluster didn't release the person's runtimes");
        }
        // Stopped, and kept for 30 days.
        for dp in &theirs {
            if let Err(e) = clusters
                .act(dp, crate::clusters::ClusterAction::Suspend)
                .await
            {
                tracing::warn!(org = %org, data_plane = %dp, error = %format!("{e:#}"), "couldn't stop a removed person's runtime");
            }
        }
    }
    Ok(done)
}

fn member_change(c: MemberChange) -> ApiResult<StatusCode> {
    match c {
        MemberChange::Done => Ok(StatusCode::NO_CONTENT),
        MemberChange::NotFound => Err(ApiError::not_found("member")),
        MemberChange::LastAdmin => Err(ApiError::new(
            StatusCode::CONFLICT,
            "last_admin",
            "an org needs at least one admin",
        )),
        MemberChange::LastOwner => Err(ApiError::new(
            StatusCode::CONFLICT,
            "last_owner",
            "an org needs at least one owner: make someone else an owner first",
        )),
        MemberChange::OwnerOnly => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "owner_only",
            "only an owner can change or remove an owner",
        )),
    }
}

#[derive(Deserialize)]
struct NewInvitation {
    role: Role,
    /// Only this GitHub login may accept, when set.
    #[serde(default)]
    login: Option<String>,
    /// One invitation for each of these GitHub logins; only that login may
    /// accept it.
    #[serde(default)]
    logins: Vec<String>,
    /// One invitation for each of these email addresses. A label only:
    /// Quark Cloud sends no mail and knows nobody's email, so anyone with the
    /// link may accept it.
    #[serde(default)]
    emails: Vec<String>,
}

/// The most invitations one request makes.
const MAX_INVITATIONS: usize = 50;

/// `POST /v1/orgs/{org}/invitations`: with `logins` or `emails`, one
/// invitation for each, as `{invitations: [...]}`; with neither, one open
/// link, as a single invitation. Each code is shown this once.
async fn create_invitation(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(r): Json<NewInvitation>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let clean = |v: &[String]| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for x in v
            .iter()
            .map(|x| x.trim().trim_start_matches('@'))
            .filter(|x| !x.is_empty())
        {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(x)) {
                out.push(x.to_string());
            }
        }
        out
    };
    let (logins, emails) = (clean(&r.logins), clean(&r.emails));
    if logins.len() + emails.len() > MAX_INVITATIONS {
        return Err(ApiError::bad("at most 50 invitations at once"));
    }
    if let Some(bad) = emails.iter().find(|e| !email_ok(e)) {
        return Err(ApiError::bad(format!("{bad} isn't an email address")));
    }
    let make = |login: Option<String>, email: Option<String>| {
        let (app, org, sub) = (app.clone(), org.clone(), who.sub.clone());
        async move {
            let code = secret::token("inv");
            let expires = OffsetDateTime::now_utc() + INVITATION_TTL;
            let id = app
                .db
                .create_invitation(
                    &org,
                    r.role,
                    login.as_deref(),
                    email.as_deref(),
                    &secret::hash(&code),
                    &sub,
                    expires,
                )
                .await?;
            Ok::<_, ApiError>(json!({"id": id, "code": code, "role": r.role,
                "login": login, "email": email,
                "expires_at": expires.format(&time::format_description::well_known::Rfc3339).ok()}))
        }
    };
    if logins.is_empty() && emails.is_empty() {
        let login = r
            .login
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from);
        return Ok((StatusCode::CREATED, Json(make(login, None).await?)));
    }
    let mut made = Vec::new();
    for l in logins {
        made.push(make(Some(l), None).await?);
    }
    for e in emails {
        made.push(make(None, Some(e)).await?);
    }
    Ok((StatusCode::CREATED, Json(json!({"invitations": made}))))
}

pub(crate) fn email_ok(e: &str) -> bool {
    e.len() <= 254
        && !e.chars().any(char::is_whitespace)
        && e.split_once('@').is_some_and(|(a, d)| {
            !a.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')
        })
}

/// `POST /v1/orgs/{org}/invitations/{id}/link`: a new code for an invitation
/// nobody has accepted, with a new expiry. Codes are kept only as hashes, so
/// the old one can't be shown again; it stops working. Admins only.
async fn renew_invitation(
    State(app): St,
    headers: HeaderMap,
    Path((org, id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let code = secret::token("inv");
    let expires = OffsetDateTime::now_utc() + INVITATION_TTL;
    if !app
        .db
        .renew_invitation(&org, &id, &secret::hash(&code), expires)
        .await?
    {
        return Err(ApiError::not_found("invitation"));
    }
    Ok(Json(json!({"id": id, "code": code,
        "expires_at": expires.format(&time::format_description::well_known::Rfc3339).ok()})))
}

async fn list_invitations(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    Ok(Json(
        json!({"invitations": app.db.invitations(&org).await?}),
    ))
}

async fn revoke_invitation(
    State(app): St,
    headers: HeaderMap,
    Path((org, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    if app.db.revoke_invitation(&org, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("invitation"))
    }
}

#[derive(Deserialize)]
struct AcceptRequest {
    code: String,
}

async fn accept_invitation(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<AcceptRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let user = app
        .db
        .user(&who.sub)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    match app
        .db
        .accept_invitation(&secret::hash(&r.code), &user)
        .await?
    {
        Accept::Joined { org_id } => {
            // Someone who comes back gets the runtimes they kept, and their
            // sign-ins go into them again.
            if let Some(clusters) = &app.clusters {
                let theirs = app.db.runtimes_of(&user.id, Some(&org_id)).await?;
                if !theirs.is_empty() {
                    if let Err(e) = clusters.reclaim_runtimes(&user.id, &theirs).await {
                        tracing::warn!(org = %org_id, user = %user.id, error = %format!("{e:#}"), "the Quark Cluster didn't give a returning person their runtimes");
                    }
                }
            }
            Ok(Json(json!({"org": org_id})))
        }
        Accept::Unknown => Err(ApiError::not_found("invitation")),
        Accept::NotForYou => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_for_you",
            "this invitation is for someone else",
        )),
    }
}

// ---- data planes ------------------------------------------------------------

async fn list_data_planes(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    Ok(Json(
        json!({"data_planes": app.db.data_planes_of(&org).await?}),
    ))
}

/// What the Quark Cluster says about each of the org's Clusters right now:
/// whether its core is awake, and its worker hosts. Best effort and quick: a
/// Cluster the Quark Cluster doesn't answer for in time has `state: null`, and
/// `reachable` is false when it answered for none.
async fn org_fleet(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let Some(clusters) = app.clusters.clone() else {
        return Ok(Json(json!({"reachable": false, "clusters": {}})));
    };
    let mut asks = tokio::task::JoinSet::new();
    for dp in app.db.data_planes_of(&org).await? {
        if dp.status != "active" {
            continue;
        }
        let clusters = clusters.clone();
        asks.spawn(async move {
            let ask = async {
                let state = clusters.state(&dp.id).await.ok();
                let hosts = match clusters.machines(&dp.id, "GET", "", None).await {
                    Ok((200, v)) => v,
                    _ => serde_json::Value::Null,
                };
                (state, hosts)
            };
            let got = tokio::time::timeout(std::time::Duration::from_secs(6), ask).await;
            (dp.id, got.ok())
        });
    }
    let mut out = serde_json::Map::new();
    let mut reachable = false;
    while let Some(Ok((id, got))) = asks.join_next().await {
        let (state, hosts) = match got {
            Some((Some(state), hosts)) => {
                reachable = true;
                (Some(state), hosts)
            }
            Some((None, hosts)) => (None, hosts),
            None => (None, serde_json::Value::Null),
        };
        let state = state.flatten();
        let current = state.as_ref().and_then(|s| s.current);
        let wake_error = state.as_ref().and_then(|s| s.wake_error.clone());
        let wake_error_since = state.as_ref().and_then(|s| s.wake_error_since.clone());
        let state = state.map(|s| s.state);
        out.insert(
            id,
            json!({"state": state, "current": current, "wake_error": wake_error,
                   "wake_error_since": wake_error_since, "worker_hosts": hosts}),
        );
    }
    Ok(Json(json!({"reachable": reachable, "clusters": out})))
}

#[derive(Deserialize)]
struct UsageQuery {
    /// `YYYY-MM`; this month when absent.
    #[serde(default)]
    month: Option<String>,
}

/// How long each of the org's Clusters was awake in a month (UTC), in
/// hours, in all and by day: what a Cluster costs is its awake time.
/// Measured from its core's heartbeats (db `heartbeat`). With the month
/// before's hours up to the same day, to compare.
async fn org_usage(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Query(q): Query<UsageQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let today = OffsetDateTime::now_utc().date();
    let from = match q.month.as_deref() {
        None | Some("") => today.replace_day(1).map_err(|e| anyhow::anyhow!(e))?,
        Some(m) => {
            let bad = || ApiError::bad("month must be YYYY-MM");
            let (y, mo) = m.split_once('-').ok_or_else(bad)?;
            let y: i32 = y.parse().map_err(|_| bad())?;
            let mo: u8 = mo.parse().map_err(|_| bad())?;
            let mo = time::Month::try_from(mo).map_err(|_| bad())?;
            time::Date::from_calendar_date(y, mo, 1).map_err(|_| bad())?
        }
    };
    let month_end = |d: time::Date| d.replace_day(d.month().length(d.year())).unwrap_or(d);
    let to = month_end(from).min(today);
    let mut out: std::collections::BTreeMap<String, (i64, Vec<serde_json::Value>)> =
        Default::default();
    for (dp, day, secs) in app.db.usage_of(&org, from, to).await? {
        let e = out.entry(dp).or_default();
        e.0 += i64::from(secs);
        e.1.push(json!({"day": day.to_string(), "hours": f64::from(secs) / 3600.0}));
    }
    // The month before, up to the same day of the month.
    let prev_from = from
        .previous_day()
        .and_then(|d| d.replace_day(1).ok())
        .unwrap_or(from);
    let prev_to = prev_from
        .replace_day(to.day().min(prev_from.month().length(prev_from.year())))
        .unwrap_or(prev_from);
    let previous: i64 = app
        .db
        .usage_of(&org, prev_from, prev_to)
        .await?
        .iter()
        .map(|(_, _, s)| i64::from(*s))
        .sum();
    let last_seen: std::collections::HashMap<String, Option<OffsetDateTime>> = app
        .db
        .data_planes_of(&org)
        .await?
        .into_iter()
        .map(|d| (d.id, d.last_seen))
        .collect();
    let clusters: serde_json::Map<String, serde_json::Value> = out
        .into_iter()
        .map(|(dp, (secs, days))| {
            let last = last_seen.get(&dp).copied().flatten().and_then(|t| {
                t.format(&time::format_description::well_known::Rfc3339)
                    .ok()
            });
            (
                dp,
                json!({"awake_hours": secs as f64 / 3600.0, "days": days, "last_awake": last}),
            )
        })
        .collect();
    Ok(Json(json!({
        "month": format!("{}-{:02}", from.year(), u8::from(from.month())),
        "from": from.to_string(),
        "to": to.to_string(),
        "clusters": clusters,
        "previous_awake_hours_to_date": previous as f64 / 3600.0,
    })))
}

#[derive(Deserialize)]
struct NewDataPlane {
    name: String,
    region: String,
}

async fn create_data_plane(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(r): Json<NewDataPlane>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let who = session(&app, &headers)?;
    // On the Quark Cluster it is a person's own runtime, which any member
    // starts for themselves; a core deployed elsewhere is an admin's.
    let need = if r.region == "cluster" {
        Role::Member
    } else {
        Role::Admin
    };
    require_role(&app, &org, &who.sub, need).await?;
    let name = name_of(&r.name)?;
    // "cluster": the Quark Cluster makes it (web::start_cluster); its core
    // registers by itself, so no code is shown.
    if r.region == "cluster" {
        let dp = crate::web::start_cluster(&app, &org, &name, &who.sub).await?;
        return Ok((StatusCode::CREATED, Json(json!({"data_plane": dp}))));
    }
    if !r
        .region
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        || r.region.is_empty()
    {
        return Err(ApiError::bad("region"));
    }
    let code = secret::token("reg");
    let dp = match app
        .db
        .create_data_plane(&org, &name, &r.region, &secret::hash(&code), Some(&who.sub))
        .await?
    {
        crate::db::CreateDataPlane::Created(dp) => *dp,
        crate::db::CreateDataPlane::BeingDeleted => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "org_deleting",
                "This organisation is being deleted.",
            ))
        }
        crate::db::CreateDataPlane::NoSuchOrg => return Err(ApiError::not_found("org")),
        crate::db::CreateDataPlane::HasOneAlready => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "has_runtime",
                "you already have a runtime in this org: start new projects in it",
            ))
        }
    };
    // The registration code is shown this once; the deployer writes it to
    // the data plane's own secret path and the core spends it on first
    // start.
    Ok((
        StatusCode::CREATED,
        Json(json!({"data_plane": dp, "registration_code": code})),
    ))
}

async fn delete_data_plane(
    State(app): St,
    headers: HeaderMap,
    Path((org, dp)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Member).await?;
    let found = app.db.data_plane(&dp).await?;
    let Some(d) = found.as_ref().filter(|d| d.org_id == org) else {
        return Err(ApiError::not_found("data plane"));
    };
    // Its owner or an admin.
    if role != Role::Admin && d.created_by.as_deref() != Some(who.sub.as_str()) {
        return Err(ApiError::forbidden());
    }
    if d.status == "deleted" {
        return Err(ApiError::not_found("data plane"));
    }
    // `deleting` is a retry: ask the Quark Cluster again. Otherwise mark
    // it `deleting` first, then ask. Either way it is `deleted` only
    // once the Quark Cluster confirms; until then Quark keeps trying.
    // A database error is an internal error, not an unfinished deletion.
    match crate::deletions::delete_one(&app, d).await? {
        crate::deletions::AskOutcome::Gone => Ok(StatusCode::NO_CONTENT),
        _ => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "delete_unfinished",
            crate::deletions::UNFINISHED_MESSAGE,
        )),
    }
}

#[derive(Deserialize)]
struct RemoveBody {
    /// The Cluster's id, typed: the second confirmation, that this is
    /// the one to leave behind.
    confirm_id: String,
}

/// `POST /v1/orgs/{org}/data-planes/{dp}/remove`: an instance
/// administrator's way out when a gateway is gone for good. Only a
/// Cluster still `deleting` after at least one failed try, only with
/// the Cluster's id typed, and only checked here, on the server. The
/// Cluster may be left behind at the gateway; the record of who did it
/// is kept apart from the org, so it outlives the org.
async fn remove_data_plane(
    State(app): St,
    headers: HeaderMap,
    Path((org, dp)): Path<(String, String)>,
    Json(body): Json<RemoveBody>,
) -> ApiResult<StatusCode> {
    let who = require_deployment_admin(&app, &headers).await?;
    let Some(d) = app.db.data_plane(&dp).await?.filter(|d| d.org_id == org) else {
        return Err(ApiError::not_found("data plane"));
    };
    if body.confirm_id != dp {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "confirm_mismatch",
            "type the Cluster's id exactly to remove it from Quark Cloud",
        ));
    }
    // The marking and the record happen in one transaction, guarded in
    // the SQL itself; the reads above only choose the answer.
    let Some((org_id, attempts)) = app.db.remove_deleting_cluster(&dp, &who.sub).await? else {
        return Err(if d.status != "deleting" {
            ApiError::new(
                StatusCode::CONFLICT,
                "not_deleting",
                "this Cluster is not being deleted",
            )
        } else if d.delete_attempts < 1 {
            ApiError::new(
                StatusCode::CONFLICT,
                "delete_not_attempted",
                "Quark hasn't tried to delete this Cluster yet",
            )
        } else {
            ApiError::new(
                StatusCode::CONFLICT,
                "not_deleting",
                "this Cluster is not being deleted",
            )
        });
    };
    tracing::info!(data_plane = %dp, org = %org_id, by = %who.sub, attempts, "removed from Quark Cloud anyway");
    // Freeing an organisation that could not be deleted because of this
    // Cluster: finish it now when its last Cluster is gone.
    if app.db.org_deleting(&org_id).await? && !app.db.has_live_clusters(&org_id).await? {
        let _ = app.db.delete_org(&org_id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Puts a Cluster to sleep (`suspend`) or moves it to the newest image
/// (`upgrade`). Its owner or an admin. It wakes on its next use either way.
async fn data_plane_action(
    State(app): St,
    headers: HeaderMap,
    Path((org, dp, action)): Path<(String, String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let action = match action.as_str() {
        "suspend" => Some(crate::clusters::ClusterAction::Suspend),
        "upgrade" => Some(crate::clusters::ClusterAction::Upgrade),
        "wake" => Some(crate::clusters::ClusterAction::Wake),
        "retry" => None,
        _ => return Err(ApiError::not_found("action")),
    };
    let found = app
        .db
        .data_plane(&dp)
        .await?
        .filter(|d| d.org_id == org)
        .ok_or_else(|| ApiError::not_found("data plane"))?;
    // A Cluster being deleted takes no actions: it is going away.
    if found.status == "deleting" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "deleting",
            "This Cluster is being deleted.",
        ));
    }
    if found.status == "deleted" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "deleted",
            "This Cluster has been deleted.",
        ));
    }
    if role != Role::Admin && found.created_by.as_deref() != Some(who.sub.as_str()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only the Cluster's owner or an admin can do that",
        ));
    }
    let clusters = match (&app.clusters, found.region.as_str()) {
        (Some(c), "cluster") => c,
        _ => {
            return Err(ApiError::bad(
                "this Cluster isn't on a Quark Cluster that Quark Cloud runs",
            ))
        }
    };
    let Some(action) = action else {
        // `retry`: a Cluster still waiting for its core to register (its core
        // restarted before it did, and lost its one-time code) is made again
        // with a new code. A registered one has nothing to retry.
        let code = secret::token("reg");
        if found.status != "pending"
            || !app.db.renew_registration(&dp, &secret::hash(&code)).await?
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "not_pending",
                "this Cluster isn't waiting to start",
            ));
        }
        let owner = found.created_by.clone().unwrap_or_default();
        crate::web::provision_cluster(&app, clusters.clone(), &dp, &org, &owner, code);
        return Ok(StatusCode::ACCEPTED);
    };
    clusters.act(&dp, action).await.map_err(|e| {
        if e.downcast_ref::<crate::clusters::NoRoom>().is_some() {
            return ApiError::new(
                StatusCode::CONFLICT,
                "no_room",
                "the Quark Cluster has no room for it right now: other runtimes are awake",
            );
        }
        tracing::warn!(data_plane = %dp, ?action, error = %format!("{e:#}"), "the Quark Cluster didn't do it");
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "unavailable",
            "the Quark Cluster didn't do it; try again",
        )
    })?;
    // A wake has started, not finished.
    Ok(if action == crate::clusters::ClusterAction::Wake {
        StatusCode::ACCEPTED
    } else {
        StatusCode::NO_CONTENT
    })
}

#[derive(Deserialize)]
struct IssueRequest {
    data_plane: String,
}

/// A person's token for one data plane, with their role in its org.
async fn issue_token(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<IssueRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    Ok(Json(
        user_token(&app, &who.sub, who.name.as_deref(), &r.data_plane).await?,
    ))
}

/// A `user` token for one of the person's data planes, with their role there.
pub(crate) async fn user_token(
    app: &App,
    user_id: &str,
    name: Option<&str>,
    data_plane: &str,
) -> ApiResult<serde_json::Value> {
    let dp = app
        .db
        .data_plane(data_plane)
        .await?
        .filter(|d| d.status == "active")
        .ok_or_else(|| ApiError::not_found("data plane"))?;
    let role = app
        .db
        .role_in(&dp.org_id, user_id)
        .await?
        .ok_or_else(|| ApiError::not_found("data plane"))?;
    // A project's runtime is its owner's alone (multi-person projects come
    // later): they run it as its admin. One made before projects had owners
    // is its org's admins'.
    let role = match dp.created_by.as_deref() {
        Some(owner) if owner == user_id => Role::Admin,
        None if role == Role::Admin => Role::Admin,
        _ => return Err(ApiError::not_found("data plane")),
    };
    // The org requires a telemetry level the person hasn't agreed to yet.
    if crate::telemetry::agreement_required(app, &dp.org_id, user_id).await? {
        return Err(crate::telemetry::agreement_refused());
    }
    // Their GitHub account, so the cluster stamps their commits with it.
    let github = match app.db.identity_of(user_id, "github").await? {
        Some((id, Some(login))) => Some((id, login)),
        _ => None,
    };
    let token = app
        .issuer
        .user(
            &Person {
                sub: user_id,
                org: &dp.org_id,
                role,
                name,
                github: github.as_ref().map(|(i, l)| (i.as_str(), l.as_str())),
            },
            &dp.id,
            ACCESS_TTL,
            OffsetDateTime::now_utc(),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(json!({
        "token": token,
        "expires_in": ACCESS_TTL.as_secs(),
        "role": role,
        "address": dp.address,
    }))
}

#[derive(Deserialize)]
struct Registration {
    code: String,
    jwk: Jwk,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

/// A core's first call: spend the registration code, record its key.
async fn register(
    State(app): St,
    Path(dp): Path<String>,
    Json(r): Json<Registration>,
) -> ApiResult<Json<serde_json::Value>> {
    let jwks = Jwks { keys: vec![r.jwk] };
    if jwks.keys[0].kty != "OKP" || jwks.keys[0].crv != "Ed25519" {
        return Err(ApiError::bad("jwk must be an Ed25519 key"));
    }
    if let Some(a) = &r.address {
        address_ok(a)?;
    }
    let ok = app
        .db
        .register_data_plane(
            &dp,
            &secret::hash(&r.code),
            &jwks,
            r.address.as_deref(),
            r.version.as_deref(),
        )
        .await?;
    if !ok {
        return Err(ApiError::unauthorized("unknown data plane or spent code"));
    }
    let d = app
        .db
        .data_plane(&dp)
        .await?
        .ok_or_else(|| ApiError::not_found("data plane"))?;
    Ok(Json(json!({
        "data_plane": d.id,
        "org": d.org_id,
        "control_plane": app.url(),
        "issuer": app.issuer.iss(),
        "core_issuer": App::core_issuer(&d.id),
    })))
}

/// The core's own token, checked against the key it registered.
pub(crate) async fn core_caller(app: &App, headers: &HeaderMap, dp: &str) -> ApiResult<DataPlane> {
    let d = app
        .db
        .data_plane(dp)
        .await?
        .filter(|d| d.status == "active")
        .ok_or_else(|| ApiError::unauthorized("unknown data plane"))?;
    let v = Verifier {
        issuer: App::core_issuer(&d.id),
        audience: app.issuer.iss().into(),
        kind: TokenKind::Core,
        jwks: d.jwks.clone().unwrap_or_default(),
    };
    let c = v
        .verify(bearer(headers)?, OffsetDateTime::now_utc())
        .map_err(|e| ApiError::unauthorized(e.to_string()))?;
    if c.sub != d.id || c.org.as_deref() != Some(d.org_id.as_str()) {
        return Err(ApiError::unauthorized("token is for another data plane"));
    }
    Ok(d)
}

async fn heartbeat(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
    Json(b): Json<Heartbeat>,
) -> ApiResult<StatusCode> {
    let d = core_caller(&app, &headers, &dp).await?;
    if let Some(a) = &b.address {
        address_ok(a)?;
    }
    if let Some(rs) = &b.refused_sign_ins {
        if rs.len() > 10
            || !rs
                .iter()
                .all(|r| PERSON_AGENT_KINDS.contains(&r.kind.as_str()) && r.since.len() <= 64)
        {
            return Err(ApiError::bad(
                "refused_sign_ins: each a sign-in kind and when",
            ));
        }
    }
    if let Some(qs) = &b.sign_in_quota {
        if qs.len() > 10
            || !qs.iter().all(|q| {
                PERSON_AGENT_KINDS.contains(&q.kind.as_str())
                    && q.quota.is_object()
                    && q.quota.to_string().len() <= 8 * 1024
            })
        {
            return Err(ApiError::bad(
                "sign_in_quota: each a sign-in kind and a quota reading of at most 8 KB",
            ));
        }
    }
    if let Some(ps) = &b.projects {
        let fits = |v: &str, n: usize| !v.is_empty() && v.len() <= n;
        if ps.len() > 1000
            || !ps.iter().all(|p| {
                fits(&p.id, 100)
                    && fits(&p.name, 200)
                    && fits(&p.status, 40)
                    && p.updated_at.len() <= 64
            })
        {
            return Err(ApiError::bad(
                "projects: at most 1000, each with a short id, name and status",
            ));
        }
    }
    app.db.heartbeat(&d.id, &b).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn data_plane_jwks(State(app): St, Path(dp): Path<String>) -> ApiResult<Json<Jwks>> {
    let d = app
        .db
        .data_plane(&dp)
        .await?
        .filter(|d| d.status == "active")
        .ok_or_else(|| ApiError::not_found("data plane"))?;
    Ok(Json(d.jwks.unwrap_or_default()))
}

// ---- GitHub ---------------------------------------------------------------------

fn github_off() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "not_configured",
        "the GitHub App is not set up on this control plane yet",
    )
}

/// The caller's GitHub identity, for what they may link.
async fn github_person(app: &App, user: &str) -> ApiResult<GitHubPerson> {
    match app.db.identity_of(user, "github").await? {
        Some((id, Some(login))) => Ok(GitHubPerson { id, login }),
        _ => Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_github",
            "sign in with GitHub to link a GitHub installation",
        )),
    }
}

/// The org's GitHub link; for an admin, also what they may link.
async fn org_github(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let installation = match app.db.org_github(&org).await? {
        Some((id, account)) => {
            let (kind, by, at) = app
                .db
                .org_github_detail(&org)
                .await?
                .unwrap_or((None, None, None));
            // Best effort: GitHub may be slow or down.
            let repositories = match tokio::time::timeout(
                std::time::Duration::from_secs(3),
                app.github.repository_count(id),
            )
            .await
            {
                Ok(Ok(n)) => n,
                _ => None,
            };
            let manage_url = match kind.as_deref() {
                Some("Organization") => Some(format!(
                    "https://github.com/organizations/{account}/settings/installations/{id}"
                )),
                Some(_) => Some(format!("https://github.com/settings/installations/{id}")),
                None => None,
            };
            Some(json!({
                "id": id,
                "account": account,
                "account_kind": kind,
                "repositories": repositories,
                "installed_by": by,
                "installed_at": at.and_then(|t| t.format(&time::format_description::well_known::Rfc3339).ok()),
                "manage_url": manage_url,
            }))
        }
        None => None,
    };
    if !app.github.ready() {
        return Ok(Json(
            json!({"ready": false, "installation": installation, "linkable": []}),
        ));
    }
    let linkable = if role == Role::Admin {
        let person = github_person(&app, &who.sub).await?;
        app.github.linkable(&person).await?
    } else {
        Vec::new()
    };
    Ok(Json(json!({
        "ready": true,
        "install_url": app.github.install_url().await?,
        "installation": installation,
        "linkable": linkable,
    })))
}

#[derive(Deserialize)]
struct Link {
    installation_id: i64,
}

/// Link an installation the admin may link: theirs, or a GitHub
/// organization's they own. Its access goes to the org's agents.
async fn link_github(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(l): Json<Link>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    if !app.github.ready() {
        return Err(github_off());
    }
    let person = github_person(&app, &who.sub).await?;
    let Some(i) = app
        .github
        .linkable(&person)
        .await?
        .into_iter()
        .find(|i| i.id == l.installation_id)
    else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "that installation is not yours or an organization you own",
        ));
    };
    if !app
        .db
        .set_org_github(
            &org,
            Some(crate::db::GitHubLink {
                installation: i.id,
                account: &i.account,
                kind: &i.kind,
                by: &who.sub,
            }),
        )
        .await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "linked_elsewhere",
            "that installation is linked to another org",
        ));
    }
    Ok(Json(
        json!({"installation": {"id": i.id, "account": i.account}}),
    ))
}

async fn unlink_github(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    app.db.set_org_github(&org, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Which agents the org allows and how its people may sign in to each. Only
/// the ones set; any other agent is allowed, either way. Any member.
async fn agent_policies(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    // Who in the org signed in to each agent themselves: a count for
    // everyone, and the people for admins.
    let mut connections = serde_json::Map::new();
    for (kind, user, at) in app.db.org_person_agents(&org).await? {
        let (harness, method) = match kind.as_str() {
            "claude" => ("claude-code", "subscription"),
            "claude:api_key" => ("claude-code", "api_key"),
            "codex:chatgpt" => ("codex", "subscription"),
            "kiro:sso" => ("kiro", "subscription"),
            other => (other, "api_key"),
        };
        let entry = connections
            .entry(harness.to_string())
            .or_insert_with(|| json!({"connected": 0}));
        entry["connected"] = json!(entry["connected"].as_i64().unwrap_or(0) + 1);
        if role == Role::Admin {
            let person = json!({"user": user, "method": method,
                "connected_at": at.format(&time::format_description::well_known::Rfc3339).ok()});
            match entry.get_mut("people").and_then(|p| p.as_array_mut()) {
                Some(people) => people.push(person),
                None => entry["people"] = json!([person]),
            }
        }
    }
    Ok(Json(json!({
        "policies": app.db.agent_policies(&org).await?,
        "connections": connections,
    })))
}

#[derive(Deserialize)]
struct AgentPolicyRequest {
    allowed: bool,
    subscription: bool,
    api_key: bool,
}

/// Allows or disallows an agent, and which ways of signing in it permits. Admin.
async fn set_agent_policy(
    State(app): St,
    headers: HeaderMap,
    Path((org, harness)): Path<(String, String)>,
    Json(r): Json<AgentPolicyRequest>,
) -> ApiResult<Json<crate::db::AgentPolicy>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let ok = !harness.is_empty()
        && harness.len() <= 40
        && harness
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        return Err(ApiError::not_found("agent"));
    }
    if r.allowed && !r.subscription && !r.api_key {
        return Err(ApiError::bad(
            "an allowed agent needs at least one way to sign in",
        ));
    }
    let p = crate::db::AgentPolicy {
        harness,
        allowed: r.allowed,
        subscription: r.subscription,
        api_key: r.api_key,
    };
    app.db.set_agent_policy(&org, &p, &who.sub).await?;
    Ok(Json(p))
}

/// Where the org's admins are in setting it up, for the console's Home:
/// GitHub linked, agents reviewed, people invited (or inviting skipped), and
/// how many projects it has. Admin.
async fn org_setup(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<crate::db::OrgSetup>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    Ok(Json(app.db.org_setup(&org).await?))
}

/// Marks a setup step done that the org itself can't show: `agents_chosen`
/// (the admin reviewed the agents and kept the defaults) or `invite_skipped`.
/// Admin.
async fn mark_setup(
    State(app): St,
    headers: HeaderMap,
    Path((org, step)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let step = match step.as_str() {
        "agents_chosen" => crate::db::SetupStep::AgentsChosen,
        "invite_skipped" => crate::db::SetupStep::InviteSkipped,
        _ => return Err(ApiError::not_found("setup step")),
    };
    app.db.mark_setup(&org, step).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The org at a glance: its admins (whom a member asks for things) and how
/// many people, open invitations, people with their own sign-ins, and
/// projects it has. Any member; the counts are an admin's only.
async fn org_summary(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let s = app.db.org_summary(&org).await?;
    if role != Role::Admin {
        return Ok(Json(json!({"admins": s.admins})));
    }
    Ok(Json(serde_json::to_value(s).map_err(anyhow::Error::from)?))
}

/// The one-time agreements an org's admin may accept for every runtime in
/// the org, by harness and consent id (keep in step with the harnesses'
/// manifests: `[[launch.consents]]`).
pub const AGENT_CONSENTS: &[(&str, &str)] = &[("bob", "license")];

/// The one-time agreements the org's admins accepted. Any member.
async fn agent_consents(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    Ok(Json(
        json!({"consents": app.db.agent_consents(&org).await?}),
    ))
}

/// Accepts an agent's one-time agreement (IBM Bob's license) for every
/// runtime in the org: the admin calling has read it and agrees. Each
/// runtime records it within a minute and writes the agent's own record on
/// every host before it starts, so no worker stops to ask. Admin.
async fn give_agent_consent(
    State(app): St,
    headers: HeaderMap,
    Path((org, harness, consent)): Path<(String, String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    if !AGENT_CONSENTS.contains(&(harness.as_str(), consent.as_str())) {
        return Err(ApiError::not_found("consent"));
    }
    app.db
        .give_agent_consent(&org, &harness, &consent, &who.sub)
        .await?;
    Ok(Json(
        json!({"consents": app.db.agent_consents(&org).await?}),
    ))
}

/// The agents an org can provide its members (keep in step with
/// workspace-gateway's orgAgentKinds and quarkd's org agents).
pub const ORG_AGENT_KINDS: &[&str] = &["anthropic", "bob", "kiro"];

fn org_agent_list(agents: Vec<(String, String)>) -> serde_json::Value {
    json!({"agents": agents.into_iter().map(|(kind, hint)| json!({"kind": kind, "hint": hint})).collect::<Vec<_>>()})
}

/// The org's Quark projects, as their runtimes last reported them, each with
/// its runtime and owner. An admin sees all; anyone else, their own.
async fn org_projects(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    // Admins see every project; anyone else, the ones in their own runtime.
    let only_of = (role != Role::Admin).then_some(who.sub.as_str());
    Ok(Json(
        json!({"projects": app.db.org_projects(&org, only_of).await?}),
    ))
}

/// The agents an org provides: kinds and hints, never keys. Any member.
async fn org_agents(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    Ok(Json(org_agent_list(app.db.org_agents(&org).await?)))
}

#[derive(Deserialize)]
struct OrgAgentRequest {
    key: String,
    /// A person's Claude sign-in only: `api_key` for an Anthropic API key,
    /// `subscription` (the default) for a `claude setup-token` token.
    #[serde(default)]
    method: Option<String>,
}

/// The org's Clusters on the Quark Cluster, which use its agents at their edge.
pub(crate) async fn org_clusters(app: &App, org: &str) -> anyhow::Result<Vec<String>> {
    Ok(app
        .db
        .data_planes_of(org)
        .await?
        .into_iter()
        .filter(|d| d.region == "cluster")
        .map(|d| d.id)
        .collect())
}

fn org_agent_kind(kind: &str) -> ApiResult<()> {
    if ORG_AGENT_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(ApiError::not_found("agent kind"))
    }
}

/// Gives the org an agent key. Admin. The key goes to the Quark Cluster's
/// edge and nowhere else: Quark Cloud keeps its last four characters.
async fn set_org_agent(
    State(app): St,
    headers: HeaderMap,
    Path((org, kind)): Path<(String, String)>,
    Json(r): Json<OrgAgentRequest>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    org_agent_kind(&kind)?;
    let key = r.key.trim();
    if key.len() < 8 || key.len() > 4096 || key.contains(char::is_whitespace) {
        return Err(ApiError::bad(
            "the key must be one word of 8 to 4096 characters",
        ));
    }
    let clusters = app
        .clusters
        .as_ref()
        .ok_or_else(|| ApiError::bad("this Quark Cloud has no Quark Cluster to keep agent keys"))?;
    clusters
        .set_org_agent(&org, &kind, Some(key), &org_clusters(&app, &org).await?)
        .await
        .map_err(|e| {
            tracing::warn!(org = %org, kind = %kind, error = %format!("{e:#}"), "the Quark Cluster didn't keep the org's agent");
            ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", "the Quark Cluster didn't keep the key; try again")
        })?;
    let hint: String = key
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    app.db.set_org_agent(&org, &kind, &hint, &who.sub).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Takes an org's agent away. Admin.
async fn remove_org_agent(
    State(app): St,
    headers: HeaderMap,
    Path((org, kind)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    org_agent_kind(&kind)?;
    // Forgotten here first, so cores stop offering it even if the Quark
    // Cluster can't be reached; its key then goes on the retry.
    app.db.delete_org_agent(&org, &kind).await?;
    if let Some(clusters) = &app.clusters {
        clusters
            .set_org_agent(&org, &kind, None, &org_clusters(&app, &org).await?)
            .await
            .map_err(|e| {
                tracing::warn!(org = %org, kind = %kind, error = %format!("{e:#}"), "the Quark Cluster didn't remove the org's agent");
                ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", "the Quark Cluster didn't remove the key; try again")
            })?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The agents a core's org provides, which its harnesses use with a
/// placeholder key that the Quark Cluster's edge replaces. Only a Cluster on
/// the Quark Cluster gets any: elsewhere there is no edge to add the key.
async fn core_org_agents(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let d = core_caller(&app, &headers, &dp).await?;
    if d.region != "cluster" || app.clusters.is_none() {
        return Ok(Json(org_agent_list(Vec::new())));
    }
    Ok(Json(org_agent_list(app.db.org_agents(&d.org_id).await?)))
}

/// The sign-ins a person keeps for themselves (keep in step with
/// workspace-gateway's personAgentKinds and quarkd's person agents): a Claude
/// token from `claude setup-token` or an Anthropic API key, a Kiro or an IBM
/// Bob API key, an OpenAI API key or a ChatGPT sign-in for Codex.
pub const PERSON_AGENT_KINDS: &[&str] = &["bob", "claude", "codex", "kiro"];

fn person_agent_kind(kind: &str) -> ApiResult<()> {
    if PERSON_AGENT_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(ApiError::not_found("agent kind"))
    }
}

/// The signed-in person's own agent sign-ins: kinds and hints, never keys.
async fn my_agents(State(app): St, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let rfc = &time::format_description::well_known::Rfc3339;
    let mut agents = Vec::new();
    // A sign-in an agent refused since it was saved is broken; the runtimes
    // say so in their heartbeats.
    let refused = app.db.refused_sign_ins(&who.sub).await?;
    // The latest reading of each, from the runtime that read it last.
    let mut quota = app.db.sign_in_quota(&who.sub).await?;
    let chatgpt = app.db.person_chatgpt(&who.sub).await?;
    let claude_key = app
        .db
        .person_agent_method(&who.sub, "claude")
        .await?
        .as_deref()
        == Some(CLAUDE_API_KEY);
    let kiro_sso = app.db.person_kiro_sso(&who.sub).await?.is_some();
    for (kind, hint, since) in app.db.person_agents(&who.sub).await? {
        let (harness, method) = match kind.as_str() {
            // Claude Code with the person's Anthropic API key.
            "claude" if claude_key => ("claude-code", "api_key"),
            "claude" => ("claude-code", "subscription"),
            // Codex signed in with the person's ChatGPT plan.
            "codex" if chatgpt.is_some() => ("codex", "subscription"),
            // Kiro signed in with the person's Builder ID.
            "kiro" if kiro_sso => ("kiro", "subscription"),
            other => (other, "api_key"),
        };
        let projects = app.db.projects_using(&who.sub, harness).await?;
        agents.push(json!({
            "kind": kind,
            "harness": harness,
            "method": method,
            "hint": hint,
            "since": since.format(rfc).ok(),
            "projects": projects,
            "quota": quota.remove(&kind),
            "plan": if harness == "codex" { chatgpt.as_ref().and_then(|(_, p)| p.clone()) } else { None },
            // Only Claude Code's refusals are noticed on a runtime (its
            // transcript says `authentication_failed`); other agents' state
            // is unknown.
            "state": match (kind.as_str(), refused.contains(&kind)) {
                ("claude", true) => json!("broken"),
                ("claude", false) => json!("ok"),
                _ => serde_json::Value::Null,
            },
        }));
    }
    Ok(Json(json!({
        "agents": agents,
        // Whether this Quark Cloud has an edge to keep them at.
        "ready": app.clusters.is_some(),
    })))
}

/// Keeps a sign-in for the signed-in person, used in every project runtime
/// they own. The key goes to the Quark Cluster's edge and nowhere else:
/// Quark Cloud keeps its last four characters.
/// A person may keep a sign-in of an agent only when one of their orgs
/// allows that agent and that way of signing in (a Claude token is a
/// subscription; an Anthropic, Bob, Kiro or OpenAI key is an API key).
/// Someone in no org yet may.
async fn person_agent_allowed(app: &App, user: &str, kind: &str, api_key: bool) -> ApiResult<()> {
    let (harness, subscription) = match kind {
        "claude" => ("claude-code", !api_key),
        other => (other, false),
    };
    person_agent_allowed_as(app, user, harness, subscription).await
}

/// Whether one of `user`'s orgs (or none) allows `harness`, signed in with
/// a subscription or with a key.
async fn person_agent_allowed_as(
    app: &App,
    user: &str,
    harness: &str,
    subscription: bool,
) -> ApiResult<()> {
    let orgs = app.db.orgs_of(user).await?;
    if orgs.is_empty() {
        return Ok(());
    }
    for o in &orgs {
        let policies = app.db.agent_policies(&o.id).await?;
        let ok = match policies.iter().find(|p| p.harness == harness) {
            None => true,
            Some(p) => {
                p.allowed
                    && if subscription {
                        p.subscription
                    } else {
                        p.api_key
                    }
            }
        };
        if ok {
            return Ok(());
        }
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "agent_not_allowed",
        "none of your orgs allows this agent, or signing in to it this way",
    ))
}

async fn set_my_agent(
    State(app): St,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Json(r): Json<OrgAgentRequest>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    person_agent_kind(&kind)?;
    let api_key = match (kind.as_str(), r.method.as_deref()) {
        (_, None) => claude_api_key(&kind, &r.key),
        ("claude", Some("api_key")) => true,
        ("claude", Some("subscription")) => false,
        (_, Some("api_key")) if kind != "claude" => false,
        _ => {
            return Err(ApiError::bad(
                "method is `subscription` or `api_key`, and only Claude takes both",
            ))
        }
    };
    keep_person_agent(&app, &who.sub, &kind, &r.key, api_key).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// How a person's Claude sign-in is kept when they signed in with an
/// Anthropic API key (person_agents.method), not a subscription's token.
const CLAUDE_API_KEY: &str = "api_key";

/// The edge's name for a person's Anthropic API key for Claude Code
/// (workspace-gateway egress-rules-person-agent-anthropic.yaml): it goes in
/// `x-api-key`, where a Claude token (`claude`) goes in `Authorization`.
const ANTHROPIC: &str = "anthropic";

/// Whether a Claude sign-in given without a method is an Anthropic API key,
/// by its shape (`sk-ant-api…`; `claude setup-token` makes `sk-ant-oat…`).
fn claude_api_key(kind: &str, key: &str) -> bool {
    kind == "claude" && key.trim().starts_with("sk-ant-api")
}

/// The edge's kind for `user`'s sign-in of `kind`, kept by `method`.
fn edge_kind(kind: &str, method: Option<&str>) -> &'static str {
    match (kind, method) {
        ("claude", Some(CLAUDE_API_KEY)) => ANTHROPIC,
        ("codex", Some("chatgpt")) => CHATGPT,
        ("kiro", Some(KIRO_SSO_METHOD)) => KIRO_SSO,
        ("claude", _) => "claude",
        ("codex", _) => "codex",
        ("bob", _) => "bob",
        ("kiro", _) => "kiro",
        _ => "",
    }
}

/// Keeps `key` as `user`'s sign-in of `kind`: the key at the Quark Cluster's
/// edge, its last four characters here.
async fn keep_person_agent(
    app: &App,
    user: &str,
    kind: &str,
    key: &str,
    api_key: bool,
) -> ApiResult<()> {
    person_agent_allowed(app, user, kind, api_key).await?;
    let before = app.db.person_agent_method(user, kind).await?;
    let method = if kind == "claude" && api_key {
        CLAUDE_API_KEY
    } else {
        "key"
    };
    let key = key.trim();
    if key.len() < 8 || key.len() > 4096 || key.contains(char::is_whitespace) {
        return Err(ApiError::bad(
            "the key must be one word of 8 to 4096 characters",
        ));
    }
    let clusters = app
        .clusters
        .as_ref()
        .ok_or_else(|| ApiError::bad("this Quark Cloud has no Quark Cluster to keep sign-ins"))?;
    let runtimes = app.db.runtimes_of(user, None).await?;
    let edge = edge_kind(kind, Some(method));
    clusters
        .set_person_agent(user, edge, Some(key), &runtimes)
        .await
        .map_err(|e| {
            tracing::warn!(kind = %kind, error = %format!("{e:#}"), "the Quark Cluster didn't keep the person's sign-in");
            ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", "the Quark Cluster didn't keep it; try again")
        })?;
    // One sign-in per agent: a key replaces Codex's ChatGPT sign-in, and a
    // Claude token and an Anthropic key replace each other.
    let old = before.as_deref().map(|m| edge_kind(kind, Some(m)));
    if let Some(old) = old.filter(|o| *o != edge) {
        if let Err(e) = clusters.set_person_agent(user, old, None, &runtimes).await {
            tracing::warn!(kind = %old, error = %format!("{e:#}"), "the Quark Cluster didn't drop the person's other sign-in");
        }
    }
    let hint: String = key
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    app.db
        .set_person_agent_as(user, kind, &hint, method)
        .await?;
    Ok(())
}

/// A runtime hands over a sign-in its owner kept in it, from before sign-ins
/// lived with the person's account: it becomes the owner's sign-in of that
/// kind, as if they had saved it themselves, and the runtime then drops its
/// copy. Never replaces one the owner already keeps (409 `exists`: the
/// runtime drops its copy all the same). 409 `no_owner` for a runtime whose
/// sign-ins Quark Cloud doesn't keep.
async fn core_move_owner_agent(
    State(app): St,
    headers: HeaderMap,
    Path((dp, kind)): Path<(String, String)>,
    Json(r): Json<OrgAgentRequest>,
) -> ApiResult<StatusCode> {
    let d = core_caller(&app, &headers, &dp).await?;
    person_agent_kind(&kind)?;
    let no_owner = || {
        ApiError::new(
            StatusCode::CONFLICT,
            "no_owner",
            "Quark Cloud keeps no sign-ins for this runtime",
        )
    };
    let owner = d.created_by.as_deref().ok_or_else(no_owner)?;
    if d.region != "cluster"
        || app.clusters.is_none()
        || app.db.role_in(&d.org_id, owner).await?.is_none()
    {
        return Err(no_owner());
    }
    if app
        .db
        .person_agents(owner)
        .await?
        .iter()
        .any(|(k, _, _)| *k == kind)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "exists",
            "the owner already keeps a sign-in of this kind",
        ));
    }
    keep_person_agent(&app, owner, &kind, &r.key, claude_api_key(&kind, &r.key)).await?;
    tracing::info!(data_plane = %d.id, kind = %kind, "a runtime's sign-in moved to its owner's account");
    Ok(StatusCode::NO_CONTENT)
}

/// Takes one of the signed-in person's sign-ins away.
async fn remove_my_agent(
    State(app): St,
    headers: HeaderMap,
    Path(kind): Path<String>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    person_agent_kind(&kind)?;
    // Forgotten here first, so runtimes stop offering it even if the Quark
    // Cluster can't be reached; its key then goes on the retry.
    let method = app.db.person_agent_method(&who.sub, &kind).await?;
    app.db.delete_person_agent(&who.sub, &kind).await?;
    if let Some(clusters) = &app.clusters {
        // Codex's ChatGPT sign-in is the edge's `chatgpt`, Claude's
        // Anthropic key its `anthropic`.
        let edge = edge_kind(&kind, method.as_deref());
        clusters
            .set_person_agent(&who.sub, edge, None, &app.db.runtimes_of(&who.sub, None).await?)
            .await
            .map_err(|e| {
                tracing::warn!(kind = %kind, error = %format!("{e:#}"), "the Quark Cluster didn't remove the person's sign-in");
                ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", "the Quark Cluster didn't remove it; try again")
            })?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The edge's name for Codex signed in with a person's ChatGPT plan
/// (workspace-gateway person_chatgpt.go).
const CHATGPT: &str = "chatgpt";

/// The edge's name for Kiro signed in with a person's Builder ID
/// (workspace-gateway person_kiro_sso.go), and how person_agents records it.
const KIRO_SSO: &str = "kiro-sso";
const KIRO_SSO_METHOD: &str = "sso";

/// Starts the signed-in person's Builder ID sign-in for Kiro: AWS's device
/// sign-in, whose code they approve at AWS. Then the page calls
/// [`finish_my_kiro_sso`] every `interval` seconds with `pending`.
async fn start_my_kiro_sso(
    State(app): St,
    headers: HeaderMap,
) -> ApiResult<Json<crate::kiro_sso::DeviceCode>> {
    let who = session(&app, &headers)?;
    person_agent_allowed_as(&app, &who.sub, "kiro", true).await?;
    if app.clusters.is_none() {
        return Err(ApiError::bad(
            "this Quark Cloud has no Quark Cluster to keep sign-ins",
        ));
    }
    let code = app.kiro.start().await.map_err(|e| {
        tracing::warn!(error = %format!("{e:#}"), "AWS didn't start a Builder ID sign-in");
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "unavailable",
            "AWS didn't start the sign-in; try again",
        )
    })?;
    Ok(Json(code))
}

#[derive(Debug, serde::Deserialize)]
struct FinishKiroSso {
    pending: String,
}

/// Finishes the signed-in person's Builder ID sign-in for Kiro once they
/// have approved it at AWS: `{"state": "pending"}` until then. The tokens
/// and the client that refreshes them go to the Quark Cluster's edge and
/// are forgotten here; the sign-in replaces a Kiro key the person kept.
async fn finish_my_kiro_sso(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<FinishKiroSso>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let pending = crate::kiro_sso::Pending::decode(&r.pending)
        .ok_or_else(|| ApiError::bad("expected the sign-in's pending value"))?;
    person_agent_allowed_as(&app, &who.sub, "kiro", true).await?;
    let clusters = app
        .clusters
        .as_ref()
        .ok_or_else(|| ApiError::bad("this Quark Cloud has no Quark Cluster to keep sign-ins"))?;
    let tokens = match app.kiro.finish(&pending).await {
        Ok(Some(t)) => t,
        Ok(None) => return Ok(Json(json!({"state": "pending"}))),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "AWS didn't finish a Builder ID sign-in");
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "AWS didn't finish the sign-in; start again",
            ));
        }
    };
    let before = app.db.person_agent_method(&who.sub, "kiro").await?;
    let runtimes = app.db.runtimes_of(&who.sub, None).await?;
    let key = crate::kiro_sso::edge_key(&tokens, &pending);
    clusters
        .set_person_agent(&who.sub, KIRO_SSO, Some(&key), &runtimes)
        .await
        .map_err(|e| {
            tracing::warn!(error = %format!("{e:#}"), "the Quark Cluster didn't keep the person's Builder ID sign-in");
            ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", "the Quark Cluster didn't keep it; start again")
        })?;
    // One sign-in per agent: it replaces a Kiro key.
    let old = before
        .as_deref()
        .map(|m| edge_kind("kiro", Some(m)))
        .filter(|o| *o != KIRO_SSO);
    if let Some(old) = old {
        if let Err(e) = clusters
            .set_person_agent(&who.sub, old, None, &runtimes)
            .await
        {
            tracing::warn!(error = %format!("{e:#}"), "the Quark Cluster didn't drop the person's Kiro key");
        }
    }
    app.db
        .set_person_kiro_sso(&who.sub, "Builder ID", &pending.start_url, &pending.region)
        .await?;
    tracing::info!("a person signed Kiro in with a Builder ID");
    Ok(Json(json!({"state": "done"})))
}

/// Starts the signed-in person's ChatGPT sign-in for Codex: OpenAI's device
/// sign-in, whose code they enter at OpenAI. Then the page calls
/// [`finish_my_chatgpt`] every `interval` seconds.
async fn start_my_chatgpt(
    State(app): St,
    headers: HeaderMap,
) -> ApiResult<Json<crate::chatgpt::DeviceCode>> {
    let who = session(&app, &headers)?;
    person_agent_allowed_as(&app, &who.sub, "codex", true).await?;
    if app.clusters.is_none() {
        return Err(ApiError::bad(
            "this Quark Cloud has no Quark Cluster to keep sign-ins",
        ));
    }
    let code = app.openai.start().await.map_err(|e| {
        tracing::warn!(error = %format!("{e:#}"), "OpenAI didn't start a ChatGPT sign-in");
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "unavailable",
            "OpenAI didn't start the sign-in; try again",
        )
    })?;
    Ok(Json(code))
}

#[derive(Debug, serde::Deserialize)]
struct FinishChatGpt {
    device_auth_id: String,
    user_code: String,
}

/// Finishes the signed-in person's ChatGPT sign-in for Codex once they have
/// entered the code at OpenAI: `{"state": "pending"}` until then. The tokens
/// go to the Quark Cluster's edge and are forgotten here; the sign-in
/// replaces a Codex key the person kept.
async fn finish_my_chatgpt(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<FinishChatGpt>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let ok = |s: &str| !s.is_empty() && s.len() <= 200 && s.chars().all(|c| c.is_ascii_graphic());
    if !ok(&r.device_auth_id) || !ok(&r.user_code) {
        return Err(ApiError::bad(
            "expected the sign-in's device_auth_id and user_code",
        ));
    }
    person_agent_allowed_as(&app, &who.sub, "codex", true).await?;
    let clusters = app
        .clusters
        .as_ref()
        .ok_or_else(|| ApiError::bad("this Quark Cloud has no Quark Cluster to keep sign-ins"))?;
    let tokens = match app.openai.finish(&r.device_auth_id, &r.user_code).await {
        Ok(Some(t)) => t,
        Ok(None) => return Ok(Json(json!({"state": "pending"}))),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "OpenAI didn't finish a ChatGPT sign-in");
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "OpenAI didn't finish the sign-in; start again",
            ));
        }
    };
    let account = crate::chatgpt::account_of(&tokens.id_token).ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "not_chatgpt",
            "OpenAI's answer names no ChatGPT account; sign in with a ChatGPT plan",
        )
    })?;
    let runtimes = app.db.runtimes_of(&who.sub, None).await?;
    clusters
        .set_person_agent(&who.sub, CHATGPT, Some(&crate::chatgpt::edge_key(&tokens)), &runtimes)
        .await
        .map_err(|e| {
            tracing::warn!(error = %format!("{e:#}"), "the Quark Cluster didn't keep the person's ChatGPT sign-in");
            ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", "the Quark Cluster didn't keep it; start again")
        })?;
    // One sign-in per agent: it replaces a Codex key.
    let had_key = app.db.person_chatgpt(&who.sub).await?.is_none()
        && app
            .db
            .person_agents(&who.sub)
            .await?
            .iter()
            .any(|(k, _, _)| k == "codex");
    if had_key {
        if let Err(e) = clusters
            .set_person_agent(&who.sub, "codex", None, &runtimes)
            .await
        {
            tracing::warn!(error = %format!("{e:#}"), "the Quark Cluster didn't drop the person's Codex key");
        }
    }
    let hint = account.email.clone().unwrap_or_else(|| "ChatGPT".into());
    app.db
        .set_person_chatgpt(
            &who.sub,
            &hint,
            &account.account_id,
            account.plan.as_deref(),
        )
        .await?;
    tracing::info!(plan = ?account.plan, "a person signed Codex in with ChatGPT");
    Ok(Json(
        json!({"state": "done", "email": account.email, "plan": account.plan}),
    ))
}

/// The sign-ins of the person who owns a runtime, for its core: it keeps an
/// account for each, owned by them, whose key is a placeholder the Quark
/// Cluster's edge replaces. None for a runtime off the Quark Cluster, or one
/// whose owner has left its org.
async fn core_owner_agents(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let d = core_caller(&app, &headers, &dp).await?;
    let none = || {
        Json(
            json!({"owner": null, "agents": [], "codex_chatgpt": null, "claude_api_key": false, "kiro_sso": null, "trackers": [], "cloud_accounts": []}),
        )
    };
    let Some(owner) = d.created_by.as_deref() else {
        return Ok(none());
    };
    if d.region != "cluster"
        || app.clusters.is_none()
        || app.db.role_in(&d.org_id, owner).await?.is_none()
    {
        return Ok(none());
    }
    let Some(user) = app.db.user(owner).await? else {
        return Ok(none());
    };
    let kinds: Vec<String> = app
        .db
        .person_agents(owner)
        .await?
        .into_iter()
        .map(|(kind, _, _)| kind)
        .collect();
    let trackers = crate::trackers::owner_trackers(&app, &d.org_id, owner).await?;
    let cloud_accounts = crate::cloud_accounts::owner_accounts(&app, &d.org_id, owner).await?;
    // Codex signed in with ChatGPT: the account its placeholder login names.
    let codex_chatgpt = app
        .db
        .person_chatgpt(owner)
        .await?
        .map(|(account_id, plan)| json!({"account_id": account_id, "plan": plan}));
    // Claude signs in with an Anthropic API key, not a subscription's token.
    let claude_api_key = app
        .db
        .person_agent_method(owner, "claude")
        .await?
        .as_deref()
        == Some(CLAUDE_API_KEY);
    let kiro_sso = app
        .db
        .person_kiro_sso(owner)
        .await?
        .map(|(start_url, region)| json!({"start_url": start_url, "region": region}));
    Ok(Json(json!({
        "owner": {"id": user.id, "name": user.name},
        "agents": kinds,
        "codex_chatgpt": codex_chatgpt,
        "claude_api_key": claude_api_key,
        // Kiro signed in with a Builder ID: where its placeholder login signs in.
        "kiro_sso": kiro_sso,
        "trackers": trackers,
        "cloud_accounts": cloud_accounts,
    })))
}

/// The org's agent policies, for its core: it refuses an account for an
/// agent, or a way of signing in to one, the org doesn't allow. With them,
/// the one-time agreements its admins accepted, which the core records.
async fn core_agent_policies(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let d = core_caller(&app, &headers, &dp).await?;
    let consents: Vec<_> = app
        .db
        .agent_consents(&d.org_id)
        .await?
        .into_iter()
        .map(|c| {
            let at =
                c.at.format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default();
            json!({"harness": c.harness, "consent": c.consent, "by": c.by, "at": at})
        })
        .collect();
    Ok(Json(json!({
        "policies": app.db.agent_policies(&d.org_id).await?,
        "consents": consents,
    })))
}

/// A worker host's name as a core gives it (the Quark Cluster's machineName).
fn machine_name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

/// A Cluster's call about its worker hosts, passed to the Quark Cluster
/// that runs them (workspace-gateway's cluster_workers.go). Only a Cluster
/// on the Quark Cluster has any.
async fn pass_machines(
    app: &App,
    headers: &HeaderMap,
    dp: &str,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> ApiResult<Response> {
    let d = core_caller(app, headers, dp).await?;
    let clusters = match (&app.clusters, d.region.as_str()) {
        (Some(c), "cluster") => c,
        _ => return Err(ApiError::not_found("worker hosts on this data plane")),
    };
    let (status, body) = clusters.machines(&d.id, method, path, body).await?;
    match status {
        200..=299 if body.is_null() => Ok(StatusCode::from_u16(status)
            .unwrap_or(StatusCode::NO_CONTENT)
            .into_response()),
        200..=299 => Ok((
            StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
            Json(body),
        )
            .into_response()),
        404 => Err(ApiError::not_found("worker host")),
        _ => {
            let message = body
                .pointer("/error/message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "cluster_error",
                format!("the Quark Cluster answered {status}: {message}"),
            ))
        }
    }
}

async fn core_machines(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Response> {
    pass_machines(&app, &headers, &dp, "GET", "", None).await
}

#[derive(serde::Deserialize)]
struct MachineRequest {
    /// The project a new worker host runs only, so its egress can carry that project's secrets (src/secrets.rs).
    project: Option<String>,
}

async fn core_machine(
    State(app): St,
    method: axum::http::Method,
    headers: HeaderMap,
    Path((dp, name)): Path<(String, String)>,
    body: Option<Json<MachineRequest>>,
) -> ApiResult<Response> {
    if !machine_name_ok(&name) {
        return Err(ApiError::bad("not a worker host name"));
    }
    let body = match body.and_then(|Json(b)| b.project) {
        Some(p) if method != axum::http::Method::PUT => {
            return Err(ApiError::bad(format!(
                "a project goes only with PUT, not {p}"
            )))
        }
        Some(p) if !crate::secrets::project_ok(&p) => {
            return Err(ApiError::bad("not a project id"))
        }
        Some(p) => Some(json!({ "project": p })),
        None => None,
    };
    pass_machines(
        &app,
        &headers,
        &dp,
        method.as_str(),
        &format!("/{name}"),
        body,
    )
    .await
}

#[derive(serde::Deserialize)]
struct LinkRequest {
    knock: String,
}

async fn core_machine_action(
    State(app): St,
    headers: HeaderMap,
    Path((dp, name, action)): Path<(String, String, String)>,
    body: Option<Json<LinkRequest>>,
) -> ApiResult<Response> {
    if !machine_name_ok(&name) {
        return Err(ApiError::bad("not a worker host name"));
    }
    let body = match action.as_str() {
        "suspend" | "revert" => None,
        "link" => {
            let Some(Json(r)) = body else {
                return Err(ApiError::bad("expected {\"knock\": ...}"));
            };
            if r.knock.is_empty() || r.knock.len() > 4096 || r.knock.contains(['\r', '\n']) {
                return Err(ApiError::bad("the knock is one line"));
            }
            Some(json!({ "knock": r.knock }))
        }
        _ => return Err(ApiError::not_found("worker host action")),
    };
    pass_machines(
        &app,
        &headers,
        &dp,
        "POST",
        &format!("/{name}/{action}"),
        body,
    )
    .await
}

/// A core's token for its org's installation. Minted per call, never
/// stored; it lasts an hour.
async fn github_token(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    // The Quark Cluster's credential provider takes the real token for one of
    // its Clusters; such a Cluster's own core gets a placeholder that the
    // Cluster's egress swaps for it, so no token is ever inside the Cluster.
    let (d, from_cluster) = match cluster_caller(&app, &headers, &dp).await? {
        Some(d) => (d, true),
        None => (core_caller(&app, &headers, &dp).await?, false),
    };
    if !app.github.ready() {
        return Err(github_off());
    }
    let at_egress = !from_cluster
        && d.region == "cluster"
        && app.clusters.as_ref().is_some_and(|c| c.github_at_egress());
    let linked = app.db.org_github(&d.org_id).await?;
    // At egress the core gets the placeholder even with no installation
    // linked: the egress adds the runtime owner's own GitHub sign-in, which
    // reaches every repo they can where the App is installed.
    let (installation, account) = match linked {
        Some((i, a)) => (Some(i), a),
        None if at_egress => (None, String::new()),
        None => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "not_linked",
                "the org has no GitHub installation linked",
            ))
        }
    };
    let t = if let (false, Some(installation)) = (at_egress, installation) {
        app.github.token(installation).await?
    } else {
        github::InstallationToken {
            token: EGRESS_GITHUB_TOKEN.into(),
            expires_at: OffsetDateTime::now_utc() + std::time::Duration::from_secs(3600),
        }
    };
    // Commits go out as the App's bot; without it they still work, as
    // whoever the host's git names.
    let bot = app.github.bot().await.unwrap_or_else(|e| {
        tracing::warn!(error = %format!("{e:#}"), "could not read the GitHub App's bot user");
        None
    });
    Ok(Json(json!({
        "bot": bot,
        "token": t.token,
        "expires_at": t.expires_at.format(&time::format_description::well_known::Rfc3339).map_err(anyhow::Error::from)?,
        "account": account,
    })))
}

/// What a Cluster's core is given in place of a GitHub token when its Quark
/// Cluster adds the token at egress. Shaped like an installation token, so
/// `gh` takes it; worthless anywhere else.
pub const EGRESS_GITHUB_TOKEN: &str = "ghs_QuarkAddsTheTokenAtEgress";

/// The Quark Cluster itself, presenting its cluster API token for one of its
/// own Clusters; `None` when the bearer is someone else's.
#[derive(Deserialize)]
struct RepoAsk {
    /// `owner/name` on github.com.
    repo: String,
}

/// Which GitHub credential a core's git and `gh` go out with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushCredential {
    /// The runtime's owner's own GitHub sign-in (a user token of Quark
    /// Cloud's App), added at the Quark Cluster's edge.
    OwnerSignIn { login: String },
    /// The org's linked installation of Quark Cloud's App.
    OrgInstallation { account: String },
    /// Neither.
    None,
}

/// Why a core can or can't push to one repository: the credential it
/// pushes with, the permission it lacks and how to give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushAccess {
    pub repo: String,
    /// `owner_sign_in`, `org_installation` or `none`.
    pub credential: &'static str,
    /// The credential, in words.
    pub credential_text: String,
    /// The edge replaces whatever token the runtime sends, so a Project's
    /// own GitHub token is never what GitHub sees.
    pub at_edge: bool,
    /// `None` when GitHub couldn't be asked.
    pub can_push: Option<bool>,
    /// The missing permission, in words.
    pub missing: Option<String>,
    /// What to do about it, in words.
    pub fix: Option<String>,
    pub install_url: Option<String>,
}

/// [`PushAccess`] from what is known: the credential, and what the App
/// can do in `repo` (`None`: unknown).
pub fn push_access(
    repo: &str,
    credential: &PushCredential,
    at_edge: bool,
    reach: Option<&github::RepoReach>,
    install_url: Option<String>,
) -> PushAccess {
    let owner = repo.split('/').next().unwrap_or(repo);
    let (kind, text) = match credential {
        PushCredential::OwnerSignIn { login } => (
            "owner_sign_in",
            format!(
                "the runtime owner's GitHub sign-in (@{login}) through Quark Cloud's GitHub App"
            ),
        ),
        PushCredential::OrgInstallation { account } => (
            "org_installation",
            format!("the org's installation of Quark Cloud's GitHub App on {account}"),
        ),
        PushCredential::None => ("none", "no GitHub credential".to_string()),
    };
    let install = install_url
        .as_deref()
        .map(|u| format!(" ({u})"))
        .unwrap_or_default();
    let (can_push, missing, fix) = match (credential, reach) {
        (PushCredential::None, _) => (
            Some(false),
            Some("a GitHub credential: the runtime's owner has no GitHub sign-in in Quark Cloud and the org links no GitHub installation".to_string()),
            Some("Sign in to Quark Cloud with GitHub again, or have an org admin link a GitHub installation in the console".to_string()),
        ),
        (_, None) => (None, None, None),
        (_, Some(github::RepoReach::NotInstalled)) => (
            Some(false),
            Some(format!(
                "Contents: write on {repo}: Quark Cloud's GitHub App is not installed on {owner}, or its installation there leaves {repo} out"
            )),
            Some(format!(
                "An owner of {owner} installs Quark Cloud's GitHub App and gives it {repo}{install}"
            )),
        ),
        (cred, Some(github::RepoReach::Installed { account, contents, person })) => {
            let contents_ok = contents.as_deref() == Some("write");
            let person_ok = match (cred, person.as_deref()) {
                (PushCredential::OwnerSignIn { .. }, Some(p)) => {
                    matches!(p, "admin" | "maintain" | "write")
                }
                _ => true,
            };
            match (cred, contents_ok, person_ok) {
                (PushCredential::OrgInstallation { account: linked }, _, _)
                    if !linked.eq_ignore_ascii_case(account) =>
                {
                    (
                        Some(false),
                        Some(format!(
                            "Contents: write on {repo}: the org's linked installation is on {linked}, and an installation reaches only its own account's repositories"
                        )),
                        Some(format!(
                            "Sign in to Quark Cloud with GitHub again, so pushes use your own sign-in, or have an org admin link the installation on {account}"
                        )),
                    )
                }
                (_, false, _) => (
                    Some(false),
                    Some(format!(
                        "Contents: write on {repo}: the App's installation on {account} has Contents: {}",
                        contents.as_deref().unwrap_or("none")
                    )),
                    Some(format!(
                        "An owner of {account} accepts the App's requested permissions in {account}'s GitHub App settings"
                    )),
                ),
                (PushCredential::OwnerSignIn { login }, true, false) => (
                    Some(false),
                    Some(format!(
                        "write access to {repo} for @{login}, who has {}",
                        person.as_deref().unwrap_or("none")
                    )),
                    Some(format!("An admin of {repo} gives @{login} write access")),
                ),
                _ => (Some(true), None, None),
            }
        }
    };
    PushAccess {
        repo: repo.to_string(),
        credential: kind,
        credential_text: text,
        at_edge,
        can_push,
        missing,
        fix,
        install_url,
    }
}

fn github_repo(s: &str) -> bool {
    let mut parts = s.split('/');
    let ok = |p: Option<&str>| {
        p.is_some_and(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.len() <= 100
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

/// Why a core can or can't push to a repository ([`PushAccess`]): asked
/// when GitHub refuses a push, so the refusal can name the credential and
/// the missing permission.
async fn github_access(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
    Json(ask): Json<RepoAsk>,
) -> ApiResult<Json<PushAccess>> {
    let d = core_caller(&app, &headers, &dp).await?;
    if !app.github.ready() {
        return Err(github_off());
    }
    let repo = ask.repo.trim().trim_end_matches(".git").to_string();
    if !github_repo(&repo) {
        return Err(ApiError::bad("repo must be owner/name"));
    }
    let at_edge =
        d.region == "cluster" && app.clusters.as_ref().is_some_and(|c| c.github_at_egress());
    let owner_login = match (at_edge, d.created_by.as_deref()) {
        (true, Some(owner)) => match app.db.identity_of(owner, "github").await? {
            Some((_, Some(login))) => Some(login),
            _ => None,
        },
        _ => None,
    };
    let credential = match (owner_login, app.db.org_github(&d.org_id).await?) {
        (Some(login), _) => PushCredential::OwnerSignIn { login },
        (None, Some((_, account))) => PushCredential::OrgInstallation { account },
        (None, None) => PushCredential::None,
    };
    let login = match &credential {
        PushCredential::OwnerSignIn { login } => Some(login.as_str()),
        _ => None,
    };
    let reach = match credential {
        PushCredential::None => None,
        _ => app
            .github
            .repo_reach(&repo, login)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(%repo, error = %format!("{e:#}"), "could not ask GitHub what the App reaches");
                None
            }),
    };
    let install_url = app.github.install_url().await.unwrap_or(None);
    Ok(Json(push_access(
        &repo,
        &credential,
        at_edge,
        reach.as_ref(),
        install_url,
    )))
}

async fn cluster_caller(app: &App, headers: &HeaderMap, dp: &str) -> ApiResult<Option<DataPlane>> {
    let Some(c) = &app.clusters else {
        return Ok(None);
    };
    let Ok(t) = bearer(headers) else {
        return Ok(None);
    };
    if !c.is_cluster(t) {
        return Ok(None);
    }
    app.db
        .data_plane(dp)
        .await?
        .filter(|d| d.status == "active" && d.region == "cluster")
        .map(Some)
        .ok_or_else(|| ApiError::not_found("no such Cluster"))
}

// ---- helpers ------------------------------------------------------------------

fn name_of(s: &str) -> ApiResult<String> {
    let s = s.trim();
    if s.is_empty() || s.chars().count() > 100 || s.chars().any(char::is_control) {
        return Err(ApiError::bad("name must be 1 to 100 printable characters"));
    }
    Ok(s.to_string())
}

/// A core's address is an https URL, or plain http on this machine (a
/// local Quark Cluster); nothing else is handed to clients.
fn address_ok(a: &str) -> ApiResult<()> {
    match url::Url::parse(a) {
        Ok(u) if u.scheme() == "https" && u.host().is_some() => Ok(()),
        Ok(u) if u.scheme() == "http" && crate::on_this_machine(&u) => Ok(()),
        _ => Err(ApiError::bad("address must be an https URL")),
    }
}

pub(crate) fn clamp(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_and_quark_redirects() {
        for ok in [
            "http://127.0.0.1:53211/cb",
            "http://[::1]:9/cb",
            "quark://signed-in",
        ] {
            assert!(redirect_allowed(ok), "{ok}");
        }
        for bad in [
            "https://evil.example/cb",
            "http://localhost:1/cb",
            "http://10.0.0.1/cb",
            "javascript:alert(1)",
            "nonsense",
        ] {
            assert!(!redirect_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn addresses_must_be_https() {
        assert!(address_ok("https://core.example/dp_1").is_ok());
        assert!(address_ok("http://core.example").is_err());
        assert!(address_ok("http://quark.localhost:8091/dp/dp_1").is_ok());
        assert!(address_ok("file:///etc/passwd").is_err());
    }

    #[test]
    fn a_push_the_app_cannot_make_names_the_credential_and_the_permission() {
        let me = PushCredential::OwnerSignIn {
            login: "matt".into(),
        };
        let url = Some("https://github.com/apps/q/installations/new".to_string());
        let a = push_access(
            "acme/app",
            &me,
            true,
            Some(&github::RepoReach::NotInstalled),
            url.clone(),
        );
        assert_eq!(a.can_push, Some(false));
        assert_eq!(a.credential, "owner_sign_in");
        assert!(a.credential_text.contains("@matt"), "{}", a.credential_text);
        let missing = a.missing.unwrap();
        assert!(
            missing.starts_with("Contents: write on acme/app"),
            "{missing}"
        );
        assert!(missing.contains("not installed on acme"), "{missing}");
        assert!(a.fix.unwrap().contains("installations/new"));

        // Installed with read only, and a person with read only.
        let read = github::RepoReach::Installed {
            account: "acme".into(),
            contents: Some("read".into()),
            person: Some("write".into()),
        };
        let a = push_access("acme/app", &me, true, Some(&read), None);
        assert!(a.missing.unwrap().contains("has Contents: read"));
        let reader = github::RepoReach::Installed {
            account: "acme".into(),
            contents: Some("write".into()),
            person: Some("read".into()),
        };
        let a = push_access("acme/app", &me, true, Some(&reader), None);
        assert_eq!(a.can_push, Some(false));
        assert!(a.missing.unwrap().contains("@matt, who has read"));

        // All there.
        let ok = github::RepoReach::Installed {
            account: "acme".into(),
            contents: Some("write".into()),
            person: Some("admin".into()),
        };
        let a = push_access("acme/app", &me, true, Some(&ok), None);
        assert_eq!((a.can_push, a.missing), (Some(true), None));

        // The org's installation reaches only its own account.
        let org = PushCredential::OrgInstallation {
            account: "other".into(),
        };
        let a = push_access("acme/app", &org, false, Some(&ok), None);
        assert_eq!(a.can_push, Some(false));
        assert!(a
            .missing
            .unwrap()
            .contains("linked installation is on other"));

        // Unknown: no verdict. No credential at all: says so.
        let a = push_access("acme/app", &me, true, None, None);
        assert_eq!(a.can_push, None);
        let a = push_access("acme/app", &PushCredential::None, true, None, None);
        assert_eq!(a.can_push, Some(false));
        assert!(a.missing.unwrap().starts_with("a GitHub credential"));
    }

    #[test]
    fn github_repos_are_owner_slash_name() {
        assert!(github_repo("acme/app.js"));
        assert!(github_repo("acme/.github"));
        assert!(!github_repo("acme"));
        assert!(!github_repo("acme/app/x"));
        assert!(!github_repo("../x"));
        assert!(!github_repo("acme/"));
    }
}
