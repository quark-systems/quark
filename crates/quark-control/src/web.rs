//! Quark Cloud in a browser: signing in, and what a signed-in browser gets
//! at `/`, which is its Cluster's app at `/dp/<id>/`.
//!
//! A browser's sign-in is the same PKCE flow the apps use, with Quark Cloud
//! as the client: the verifier waits in a short cookie, and the session is
//! a refresh token in an httpOnly, SameSite=Lax cookie that is never spent,
//! only looked up. The front door (workspace-gateway's cluster listener)
//! trades that cookie for a short `user` token for a Cluster at
//! `/v1/auth/web/token` and sends the token to the core.

use std::sync::Arc;

use axum::extract::{Form, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use axum::Json;
use serde::Deserialize;

use crate::api::{self, ApiError, ApiResult};
use crate::db::DataPlane;
use crate::pages;
use crate::{secret, App, ACCESS_TTL, REFRESH_TTL};

pub const SESSION_COOKIE: &str = "quark_cloud_session";
const PKCE_COOKIE: &str = "quark_cloud_pkce";
const PKCE_TTL_SECS: u64 = 600;
/// An invitation opened before signing in, so sign-in comes back to it.
/// Where to go after signing in, when sign-in started from an invitation
/// link or the device page: a path [`next_ok`] accepts.
const NEXT_COOKIE: &str = "quark_cloud_next";
/// The org the person last opened, so `/` doesn't ask again each visit.
const ORG_COOKIE: &str = "quark_cloud_org";
const ORG_COOKIE_TTL_SECS: u64 = 400 * 24 * 3600;

type St = State<Arc<App>>;

pub(crate) fn done_url(app: &App) -> String {
    format!("{}/auth/web/done", app.url())
}

/// `name=value` of one cookie in the request, if it is there.
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

fn set_cookie(app: &App, name: &str, value: &str, path: &str, max_age: u64) -> String {
    let secure = if app.url().starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    format!("{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}")
}

/// A browser's sign-in as its person reads it, such as "Chrome on macOS",
/// from its User-Agent; "Web browser" when it says nothing useful.
pub fn browser_name(headers: &HeaderMap) -> String {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let browser = if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Firefox/") {
        "Firefox"
    } else if ua.contains("Chrome/") || ua.contains("CriOS/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        return "Web browser".into();
    };
    let os = if ua.contains("iPhone") || ua.contains("iPad") {
        Some("iOS")
    } else if ua.contains("Android") {
        Some("Android")
    } else if ua.contains("Mac OS X") || ua.contains("Macintosh") {
        Some("macOS")
    } else if ua.contains("Windows") {
        Some("Windows")
    } else if ua.contains("Linux") {
        Some("Linux")
    } else {
        None
    };
    match os {
        Some(os) => format!("{browser} on {os}"),
        None => browser.into(),
    }
}

/// The signed-in person of a browser session cookie.
pub async fn session_user(app: &App, headers: &HeaderMap) -> ApiResult<Option<String>> {
    let Some(token) = cookie(headers, SESSION_COOKIE) else {
        return Ok(None);
    };
    Ok(app.db.peek_refresh(&secret::hash(token)).await?)
}

pub async fn start(State(app): St, headers: HeaderMap) -> ApiResult<Response> {
    let verifier = secret::token("pv");
    let challenge = secret::pkce_challenge(&verifier);
    let device = browser_name(&headers);
    let to = api::begin_login(&app, &done_url(&app), None, &challenge, &device).await?;
    Ok((
        [(
            header::SET_COOKIE,
            set_cookie(&app, PKCE_COOKIE, &verifier, "/auth/web", PKCE_TTL_SECS),
        )],
        Redirect::to(&to),
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct TestPersonQuery {
    login: String,
}

/// Signs the browser in as a made-up test person, when this Quark Cloud
/// allows them (on this machine only): the same sign-in as GitHub's, with
/// the test person's code in place of GitHub's.
pub async fn test_person(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<TestPersonQuery>,
) -> ApiResult<Response> {
    if !app.idp.test_people() {
        return Err(ApiError::not_found("page"));
    }
    let login = q.login.trim();
    if !crate::idp::test_login_ok(login) {
        return Err(ApiError::bad(
            "a test person's name is letters, digits and -",
        ));
    }
    let verifier = secret::token("pv");
    let challenge = secret::pkce_challenge(&verifier);
    let state = api::begin_login_state(
        &app,
        &done_url(&app),
        None,
        &challenge,
        &browser_name(&headers),
    )
    .await?;
    let mut to =
        url::Url::parse(&api::callback_url(&app)).map_err(|_| ApiError::bad("callback"))?;
    to.query_pairs_mut()
        .append_pair("state", &state)
        .append_pair("code", &crate::idp::test_code(login));
    Ok((
        [(
            header::SET_COOKIE,
            set_cookie(&app, PKCE_COOKIE, &verifier, "/auth/web", PKCE_TTL_SECS),
        )],
        Redirect::to(to.as_str()),
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct DoneQuery {
    code: Option<String>,
    error: Option<String>,
}

pub async fn done(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<DoneQuery>,
) -> ApiResult<Response> {
    let clear = set_cookie(&app, PKCE_COOKIE, "", "/auth/web", 0);
    if q.error.as_deref() == Some("not_invited") {
        return Ok(([(header::SET_COOKIE, clear)], pages::invite_only()).into_response());
    }
    if q.error.as_deref() == Some("idp") {
        return Ok(([(header::SET_COOKIE, clear)], pages::sign_in_refused()).into_response());
    }
    let (Some(code), None, Some(verifier)) = (q.code, q.error, cookie(&headers, PKCE_COOKIE))
    else {
        return Ok(([(header::SET_COOKIE, clear)], pages::sign_in_unfinished()).into_response());
    };
    let tokens = api::finish_login(&app, &code, verifier).await?;
    let session = set_cookie(
        &app,
        SESSION_COOKIE,
        &tokens.refresh_token,
        "/",
        REFRESH_TTL.as_secs(),
    );
    // An invitation or the device page opened before signing in: back to it.
    let next = cookie(&headers, NEXT_COOKIE)
        .filter(|c| next_ok(c))
        .unwrap_or("/")
        .to_string();
    // AppendHeaders: a plain array keeps only the last Set-Cookie.
    Ok((
        AppendHeaders([
            (header::SET_COOKIE, clear),
            (header::SET_COOKIE, session),
            (
                header::SET_COOKIE,
                set_cookie(&app, NEXT_COOKIE, "", "/", 0),
            ),
        ]),
        Redirect::to(&next),
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct NextQuery {
    next: Option<String>,
}

/// Signs the browser out; `?next=` (an invitation or the device page) is
/// where it goes after, to sign in as someone else.
pub async fn logout(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> ApiResult<Response> {
    if let Some(t) = cookie(&headers, SESSION_COOKIE) {
        app.db.revoke_family_of(&secret::hash(t)).await?;
    }
    let next = q.next.filter(|n| next_ok(n)).unwrap_or_else(|| "/".into());
    Ok((
        [(
            header::SET_COOKIE,
            set_cookie(&app, SESSION_COOKIE, "", "/", 0),
        )],
        Redirect::to(&next),
    )
        .into_response())
}

/// A path sign-in may return to: an invitation link, the device page or a
/// console page. Only plain paths, so it can't send the browser elsewhere.
fn next_ok(path: &str) -> bool {
    path == "/device"
        || path.strip_prefix("/invite/").is_some_and(invite_code_ok)
        || path.strip_prefix("/console/").is_some_and(|rest| {
            rest.len() <= 200
                && !rest.contains("//")
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_'))
        })
}

/// Where the console's built files are (`npm run build:console` in app/).
fn console_dir() -> std::path::PathBuf {
    std::env::var_os("QUARK_CONTROL_CONSOLE_DIR")
        .map(Into::into)
        .unwrap_or_else(|| "/usr/share/quark-control/console".into())
}

/// `/console`: the admin console's home is `/console/`, which its relative
/// asset paths need.
pub async fn console_root() -> Redirect {
    Redirect::permanent("/console/")
}

/// `/console/...`: the admin console, a web app of its own. Its built files
/// are served as they are; any other path is one of its pages, so it gets
/// the app's console.html, after signing in.
pub async fn console(
    State(app): St,
    headers: HeaderMap,
    path: Option<Path<String>>,
) -> ApiResult<Response> {
    let rest = path.map(|Path(p)| p).unwrap_or_default();
    let dir = console_dir();
    let safe = !rest.is_empty()
        && rest
            .split('/')
            .all(|part| !part.is_empty() && part != ".." && part != "." && !part.contains('\\'));
    if safe {
        if let Ok(bytes) = tokio::fs::read(dir.join(&rest)).await {
            let cache = if rest.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            return Ok((
                [
                    (header::CONTENT_TYPE, content_type(&rest)),
                    (header::CACHE_CONTROL, cache),
                ],
                bytes,
            )
                .into_response());
        }
        if rest.starts_with("assets/") {
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
    }
    if session_user(&app, &headers).await?.is_none() {
        let back = format!("/console/{rest}");
        let back = if next_ok(&back) {
            back
        } else {
            "/console/".into()
        };
        let next = set_cookie(&app, NEXT_COOKIE, &back, "/", PKCE_TTL_SECS);
        return Ok((
            [(header::SET_COOKIE, next)],
            pages::sign_in(app.idp.test_people()),
        )
            .into_response());
    }
    match tokio::fs::read(dir.join("console.html")).await {
        Ok(index) => Ok((
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            index,
        )
            .into_response()),
        Err(_) => Ok(pages::console_missing().into_response()),
    }
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "json" | "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Links the GitHub App's installation on the person's own GitHub account to
/// their org, when the org has none: their projects' repos then work without a
/// trip to settings. Best effort: an org of someone else's, an installation
/// another org has, or no installation at all leaves it for settings.
async fn link_own_github(app: &App, org: &str, user_id: &str) {
    if !app.github.ready() {
        return;
    }
    let linked = async {
        if app.db.org_github(org).await?.is_some() {
            return anyhow::Ok(());
        }
        let Some((id, Some(login))) = app.db.identity_of(user_id, "github").await? else {
            return Ok(());
        };
        let person = crate::github::GitHubPerson { id, login };
        let own = app
            .github
            .linkable(&person)
            .await?
            .into_iter()
            .find(|i| i.kind == "User" && i.account.eq_ignore_ascii_case(&person.login));
        if let Some(i) = own {
            app.db
                .set_org_github(
                    org,
                    Some(crate::db::GitHubLink {
                        installation: i.id,
                        account: &i.account,
                        kind: &i.kind,
                        by: user_id,
                    }),
                )
                .await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = linked {
        tracing::warn!(org, error = %format!("{e:#}"), "linking the person's GitHub installation");
    }
}

#[derive(Deserialize, Default)]
pub struct HomeQuery {
    org: Option<String>,
}

/// `/`: the sign-in page; for someone in no org yet, setting one up (or
/// joining one that invited them); for someone in several, choosing one;
/// then the org's Cluster, its first one made when an admin first comes.
pub async fn home(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<HomeQuery>,
) -> ApiResult<Response> {
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(pages::sign_in(app.idp.test_people()).into_response());
    };
    let user = app
        .db
        .user(&user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    let orgs = app.db.orgs_of(&user_id).await?;
    let waiting = match &user.login {
        Some(l) => app.db.invitations_for_login(l).await?,
        None => Vec::new(),
    };
    let last = cookie(&headers, ORG_COOKIE);
    let chosen = match &q.org {
        Some(id) => orgs.iter().find(|o| &o.id == id),
        None if orgs.len() == 1 => orgs.first(),
        None => last.and_then(|id| orgs.iter().find(|o| o.id == id)),
    };
    let Some(org) = chosen else {
        if orgs.is_empty() {
            return Ok(pages::set_up(&(&user).into(), &waiting).into_response());
        }
        let list: Vec<pages::OrgChoice> = orgs
            .iter()
            .map(|o| pages::OrgChoice {
                id: &o.id,
                name: &o.name,
                role: if o.owner {
                    "an owner"
                } else {
                    role_word(o.role)
                },
            })
            .collect();
        return Ok(pages::choose_org(&(&user).into(), &list, &waiting).into_response());
    };
    let mut page = open_org(&app, &user, org).await?;
    if q.org.is_some() && last != Some(org.id.as_str()) {
        let c = set_cookie(&app, ORG_COOKIE, &org.id, "/", ORG_COOKIE_TTL_SECS);
        if let Ok(v) = header::HeaderValue::from_str(&c) {
            page.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    Ok(page)
}

/// `/` once the org is known: the console until the org is set up and the
/// person has a project, then their runtime, which holds their projects.
async fn open_org(
    app: &Arc<App>,
    user: &crate::db::User,
    org: &crate::db::Org,
) -> ApiResult<Response> {
    let user_id = &user.id;
    if org.role == quark_auth::Role::Admin {
        link_own_github(app, &org.id, user_id).await;
    }
    let console = || Redirect::to(&format!("/console/?org={}", org.id)).into_response();
    // The console until the org is set up (for its admins) and the person has
    // a project: Home there walks them through both, and New project starts
    // their runtime.
    if org.role == quark_auth::Role::Admin {
        let s = app.db.org_setup(&org.id).await?;
        if !(s.github_connected && s.agents_chosen && (s.invited || s.invite_skipped)) {
            return Ok(console());
        }
    }
    if app
        .db
        .org_projects(&org.id, Some(user_id))
        .await?
        .is_empty()
    {
        return Ok(console());
    }
    let planes = app.db.data_planes_of(&org.id).await?;
    // Only the person's own projects decide what `/` shows: a colleague's
    // starting or failed one is theirs to see.
    let own: Vec<&DataPlane> = planes.iter().filter(|d| mine(d, user_id, org)).collect();
    if let Some(dp) = own.iter().find(|d| d.status == "active") {
        return Ok(Redirect::to(&format!("/dp/{}/", dp.id)).into_response());
    }
    if own.iter().any(|d| d.status == "pending") {
        return Ok(starting(user).into_response());
    }
    // A project that couldn't be made waits for the person: making a new one
    // on every refresh of a failing page would pile them up.
    if own.iter().any(|d| d.status == "failed") {
        return Ok(pages::could_not_start(&org.id).into_response());
    }
    // Their projects' runtime is gone: the console, where New project starts another.
    Ok(console())
}

/// Whether `d` is `user_id`'s own project. One made before projects had
/// owners is its org's admins'.
fn mine(d: &DataPlane, user_id: &str, org: &crate::db::Org) -> bool {
    match d.created_by.as_deref() {
        Some(by) => by == user_id,
        None => org.role == quark_auth::Role::Admin,
    }
}

/// What a person's runtime is called: theirs, by name.
pub fn runtime_name(user: &crate::db::User) -> String {
    api::clamp(&format!("{}'s runtime", user.name.trim()), 100)
}

#[derive(Deserialize)]
pub struct NewOrgForm {
    name: String,
}

/// `POST /orgs`: the signed-in person makes an org and is its owner, then
/// goes on to it. Same-origin only, like every browser form here.
pub async fn create_org(
    State(app): St,
    headers: HeaderMap,
    Form(f): Form<NewOrgForm>,
) -> ApiResult<Response> {
    if !same_origin(&app, &headers) {
        return Err(ApiError::forbidden());
    }
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(Redirect::to("/").into_response());
    };
    let name = f.name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Ok(Redirect::to("/").into_response());
    }
    let org = app.db.create_org(&api::clamp(name, 100), &user_id).await?;
    link_own_github(&app, &org.id, &user_id).await;
    Ok(Redirect::to(&format!("/?org={}", org.id)).into_response())
}

/// `POST /invitations/{id}/join`: accept an invitation that names the
/// signed-in person's GitHub login, from Quark Cloud's own pages.
pub async fn join_waiting(
    State(app): St,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    if !same_origin(&app, &headers) {
        return Err(ApiError::forbidden());
    }
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(Redirect::to("/").into_response());
    };
    let user = app
        .db
        .user(&user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    match app.db.accept_invitation_for_me(&id, &user).await? {
        crate::db::Accept::Joined { org_id } => {
            Ok(Redirect::to(&format!("/?org={org_id}")).into_response())
        }
        crate::db::Accept::Unknown => Ok(pages::invitation_unusable().into_response()),
        crate::db::Accept::NotForYou => Ok(pages::invitation_not_for_you().into_response()),
    }
}

#[derive(Deserialize, Default)]
pub struct StartAgainForm {
    org: Option<String>,
}

/// `POST /start-again`: forget the org's Clusters that couldn't be made and
/// make a new one. Same-origin only, like every browser form here.
pub async fn start_again(
    State(app): St,
    headers: HeaderMap,
    Query(f): Query<StartAgainForm>,
) -> ApiResult<Response> {
    if !same_origin(&app, &headers) {
        return Err(ApiError::forbidden());
    }
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(Redirect::to("/").into_response());
    };
    let orgs = app.db.orgs_of(&user_id).await?;
    let org = match &f.org {
        Some(id) => orgs.into_iter().find(|o| &o.id == id),
        None => orgs.into_iter().next(),
    };
    let Some(org) = org else {
        return Ok(Redirect::to("/").into_response());
    };
    let back = format!("/?org={}", org.id);
    if org.role == quark_auth::Role::Viewer {
        return Ok(Redirect::to(&back).into_response());
    }
    // Only the person's own projects: a colleague's failed one is theirs.
    let planes = app.db.data_planes_of(&org.id).await?;
    let own: Vec<&DataPlane> = planes.iter().filter(|d| mine(d, &user_id, &org)).collect();
    // Nothing to start again while one of theirs is up or starting.
    if own
        .iter()
        .any(|d| d.status == "active" || d.status == "pending")
    {
        return Ok(Redirect::to(&back).into_response());
    }
    // Mark the old ones `deleting` at once, and ask the Quark Cluster
    // in the background: the new Cluster starts now, even while the
    // old ones are still being taken away, and a second click finds
    // the new one pending.
    let mut taking_away: Vec<String> = Vec::new();
    for dp in own
        .iter()
        .filter(|d| d.status == "failed" || d.status == "deleting")
    {
        if app.db.begin_deleting(&dp.id).await.is_ok() {
            taking_away.push(dp.id.clone());
        }
    }
    if !taking_away.is_empty() {
        let app = app.clone();
        tokio::spawn(async move {
            for id in taking_away {
                if let Ok(Some(dp)) = app.db.data_plane(&id).await {
                    let _ = crate::deletions::delete_one(&app, &dp).await;
                }
            }
        });
    }
    if app.clusters.is_some() {
        let name = match app.db.user(&user_id).await? {
            Some(u) => runtime_name(&u),
            None => org.name.clone(),
        };
        // A second start-again that lost the race to one already live
        // is the normal outcome: go back as if nothing more to do.
        if let Err(e) = start_cluster(&app, &org.id, &name, &user_id).await {
            if e.code() == "has_runtime" {
                return Ok(Redirect::to(&back).into_response());
            }
            return Err(e);
        }
    }
    Ok(Redirect::to(&back).into_response())
}

/// Creates a Cluster in `org` and has the Quark Cluster make it, in the
/// background: the data plane is `pending` until its core registers. A make
/// that fails is undone on the Quark Cluster, as far as it got, and the data
/// plane is marked `failed`, so nothing retries until the person asks.
pub async fn start_cluster(
    app: &Arc<App>,
    org: &str,
    name: &str,
    by: &str,
) -> ApiResult<DataPlane> {
    let clusters = app.clusters.clone().ok_or_else(|| {
        ApiError::bad("this Quark Cloud has no Quark Cluster to make Clusters in")
    })?;
    let code = secret::token("reg");
    let dp = match app
        .db
        .create_data_plane(org, name, "cluster", &secret::hash(&code), Some(by))
        .await?
    {
        crate::db::CreateDataPlane::Created(dp) => *dp,
        // Start again is the normal way back from one already live.
        crate::db::CreateDataPlane::HasOneAlready => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "has_runtime",
                "you already have a runtime in this org: start new projects in it",
            ))
        }
        crate::db::CreateDataPlane::BeingDeleted => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "org_deleting",
                "This organisation is being deleted.",
            ))
        }
        crate::db::CreateDataPlane::NoSuchOrg => return Err(ApiError::not_found("org")),
    };
    provision_cluster(app, clusters, &dp.id, org, by, code);
    Ok(dp)
}

/// Makes (or makes again) the Cluster `id` on the Quark Cluster in the
/// background and hands its core `code`; a failure marks it failed and takes
/// it away, unless its core registered meanwhile.
pub fn provision_cluster(
    app: &Arc<App>,
    clusters: Arc<dyn crate::clusters::Clusters>,
    id: &str,
    org: &str,
    owner: &str,
    code: String,
) {
    let (app, id, org, owner) = (
        app.clone(),
        id.to_string(),
        org.to_string(),
        owner.to_string(),
    );
    tokio::spawn(async move {
        if let Err(e) = clusters.provision(&id, &org, Some(&owner), &code).await {
            tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "making the Cluster failed");
            // Marked first: a make that timed out while its core was
            // registering left an active Cluster, which must not be undone.
            match app.db.fail_data_plane(&id).await {
                Ok(true) => {
                    // Ask the Quark Cluster once to undo what was made,
                    // and leave the status `failed` whatever it answers:
                    // the person sees it failed and can start again.
                    if let Err(e) = clusters.delete(&id).await {
                        tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "undoing the failed Cluster");
                    }
                }
                Ok(false) => {
                    // Not pending any more: it registered, or it is being
                    // deleted. Say which is true.
                    match app.db.data_plane(&id).await {
                        Ok(Some(dp)) if dp.status == "active" => {
                            tracing::info!(data_plane = %id, "the Cluster registered after all; kept")
                        }
                        Ok(Some(dp)) if dp.status == "deleting" => {
                            tracing::info!(data_plane = %id, "the Cluster is being deleted; left alone")
                        }
                        Ok(_) => {
                            tracing::info!(data_plane = %id, "the Cluster is no longer pending; left alone")
                        }
                        Err(e) => {
                            tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "looking at the Cluster that was not marked failed")
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "marking the Cluster failed")
                }
            }
        }
    });
}

#[derive(Deserialize)]
pub struct WebTokenRequest {
    data_plane: String,
}

/// The front door trades a browser's session cookie for a `user` token for
/// one Cluster.
pub async fn token(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<WebTokenRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let user_id = session_user(&app, &headers)
        .await?
        .ok_or_else(|| ApiError::unauthorized("not signed in"))?;
    let user = app
        .db
        .user(&user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    Ok(Json(
        api::user_token(&app, &user_id, Some(&user.name), &r.data_plane).await?,
    ))
}

/// A signed-in browser trades its session cookie for a short `session`
/// token, so the Quark app running in that browser can call Quark Cloud's own
/// API (orgs, people, Clusters) from the same origin. Only a request from
/// Quark Cloud's own origin gets one.
pub async fn session_token(
    State(app): St,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    if !same_origin(&app, &headers) {
        return Err(ApiError::forbidden());
    }
    let user_id = session_user(&app, &headers)
        .await?
        .ok_or_else(|| ApiError::unauthorized("not signed in"))?;
    let user = app
        .db
        .user(&user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    let access = app
        .issuer
        .session(
            &user_id,
            Some(&user.name),
            ACCESS_TTL,
            time::OffsetDateTime::now_utc(),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
    // Which sign-in this browser is, so the person's page can mark it.
    let this = match cookie(&headers, SESSION_COOKIE) {
        Some(t) => app.db.family_of(&secret::hash(t)).await?,
        None => None,
    };
    Ok(Json(serde_json::json!({
        "access_token": access,
        "expires_in": ACCESS_TTL.as_secs(),
        "user": user,
        "session": this,
    })))
}

/// The request's `Origin` is Quark Cloud's own address. Browsers send it on
/// every `POST`, so a page on another site can't get a token this way.
fn same_origin(app: &App, headers: &HeaderMap) -> bool {
    headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|o| o.trim_end_matches('/') == app.url())
}

/// An invitation code as `secret::token("inv")` makes them.
fn invite_code_ok(code: &str) -> bool {
    code.starts_with("inv_")
        && code.len() <= 128
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `/invite/<code>`: what the invitation offers, and a button to join. Someone
/// not signed in signs in first and comes back here.
pub async fn invitation(
    State(app): St,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> ApiResult<Response> {
    let offer = if invite_code_ok(&code) {
        app.db.invitation_offer(&secret::hash(&code)).await?
    } else {
        None
    };
    let Some(o) = offer else {
        return Ok(pages::invitation_unusable().into_response());
    };
    let me = match session_user(&app, &headers).await? {
        Some(id) => app.db.user(&id).await?,
        None => None,
    };
    let html = pages::invitation(&pages::InviteView {
        code: &code,
        org: &o.org_name,
        invited_by: &o.invited_by,
        role: o.role,
        for_login: o.login.as_deref(),
        me: me.as_ref().map(Into::into),
        expires: Some(o.expires_at),
        test_people: app.idp.test_people(),
    });
    if me.is_none() {
        let back = set_cookie(
            &app,
            NEXT_COOKIE,
            &format!("/invite/{code}"),
            "/",
            PKCE_TTL_SECS,
        );
        return Ok(([(header::SET_COOKIE, back)], html).into_response());
    }
    Ok(html.into_response())
}

#[derive(Deserialize)]
pub struct DeviceQuery {
    code: Option<String>,
}

/// `/device`: where another device's sign-in is approved, by the code it
/// shows (`verification_uri`). Signed out, it signs in first and comes back.
pub async fn device(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<DeviceQuery>,
) -> ApiResult<Response> {
    let code = q.code.unwrap_or_default();
    let Some(user_id) = session_user(&app, &headers).await? else {
        let back = set_cookie(&app, NEXT_COOKIE, "/device", "/", PKCE_TTL_SECS);
        return Ok((
            [(header::SET_COOKIE, back)],
            pages::device(&pages::DeviceView::SignedOut),
        )
            .into_response());
    };
    if code.trim().is_empty() {
        return Ok(pages::device(&pages::DeviceView::Enter {
            code: "",
            error: None,
        })
        .into_response());
    }
    // A code that is waiting: say which device it is before connecting it.
    let Some(shown) = crate::secret::normalize_user_code(&code) else {
        return Ok(pages::device(&pages::DeviceView::Enter {
            code: &code,
            error: Some(CODE_SHAPE),
        })
        .into_response());
    };
    let Some((device, _)) = app.db.pending_device(&secret::hash(&shown)).await? else {
        return Ok(pages::device(&pages::DeviceView::Enter {
            code: &code,
            error: Some(CODE_NOT_WAITING),
        })
        .into_response());
    };
    let user = app
        .db
        .user(&user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    // The org they work in: the one they opened last, or their only one.
    let orgs = app.db.orgs_of(&user_id).await?;
    let last = cookie(&headers, ORG_COOKIE);
    let org = match last.and_then(|id| orgs.iter().find(|o| o.id == id)) {
        Some(o) => Some(o),
        None if orgs.len() == 1 => orgs.first(),
        None => None,
    };
    Ok(pages::device(&pages::DeviceView::Confirm {
        code: &shown,
        device: &device,
        me: (&user).into(),
        org: org.map(|o| o.name.as_str()),
    })
    .into_response())
}

const CODE_SHAPE: &str = "A code is eight letters, like BCDF-GHJK.";
const CODE_NOT_WAITING: &str =
    "That code isn't waiting to sign in. It may have expired: ask the device for a new one.";

#[derive(Deserialize)]
pub struct DeviceForm {
    code: String,
}

/// `POST /device`: signs the waiting device in as the signed-in person.
pub async fn approve_device(
    State(app): St,
    headers: HeaderMap,
    Form(f): Form<DeviceForm>,
) -> ApiResult<Response> {
    if !same_origin(&app, &headers) {
        return Err(ApiError::forbidden());
    }
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(Redirect::to("/device").into_response());
    };
    let Ok(hash) = api::user_code_hash(&f.code) else {
        return Ok(pages::device(&pages::DeviceView::Enter {
            code: &f.code,
            error: Some(CODE_SHAPE),
        })
        .into_response());
    };
    match app.db.approve_device(&hash, &user_id).await? {
        Some(device) => {
            tracing::info!(user = %user_id, device = %device, "device sign-in approved");
            Ok(pages::device_done(&device).into_response())
        }
        None => Ok(pages::device(&pages::DeviceView::Enter {
            code: &f.code,
            error: Some(CODE_NOT_WAITING),
        })
        .into_response()),
    }
}

/// `POST /invite/<code>`: the signed-in person joins the invitation's org.
pub async fn join(
    State(app): St,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> ApiResult<Response> {
    if !same_origin(&app, &headers) || !invite_code_ok(&code) {
        return Err(ApiError::forbidden());
    }
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(Redirect::to(&format!("/invite/{code}")).into_response());
    };
    let user = app
        .db
        .user(&user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    match app
        .db
        .accept_invitation(&secret::hash(&code), &user)
        .await?
    {
        crate::db::Accept::Joined { org_id } => {
            Ok(Redirect::to(&format!("/?org={org_id}")).into_response())
        }
        crate::db::Accept::Unknown => Ok(Redirect::to(&format!("/invite/{code}")).into_response()),
        crate::db::Accept::NotForYou => Ok(pages::invitation_not_for_you().into_response()),
    }
}

fn role_word(r: quark_auth::Role) -> &'static str {
    match r {
        quark_auth::Role::Admin => "an admin",
        quark_auth::Role::Member => "a member",
        quark_auth::Role::Viewer => "a viewer",
    }
}

/// The page while the person's first Cluster is made: it reloads itself.
fn starting(user: &crate::db::User) -> impl IntoResponse {
    let who = user.login.as_deref().unwrap_or(&user.name);
    (
        StatusCode::OK,
        [(header::REFRESH, "3")],
        pages::getting_ready(who),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn finds_the_session_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            HeaderValue::from_static("a=1; quark_cloud_session=rt_x; b=2"),
        );
        h.append(
            header::COOKIE,
            HeaderValue::from_static("quark_cloud_pkce=pv_y"),
        );
        assert_eq!(cookie(&h, SESSION_COOKIE), Some("rt_x"));
        assert_eq!(cookie(&h, PKCE_COOKIE), Some("pv_y"));
        assert_eq!(cookie(&h, "quark_cloud"), None);
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("quark_cloud_session="),
        );
        assert_eq!(cookie(&h, SESSION_COOKIE), None);
    }

    #[test]
    fn a_verifier_matches_its_challenge() {
        let v = secret::token("pv");
        assert!(secret::pkce_matches(&v, &secret::pkce_challenge(&v)));
        assert!(!secret::pkce_matches(
            &secret::token("pv"),
            &secret::pkce_challenge(&v)
        ));
    }
}

#[cfg(test)]
mod browser_name_tests {
    use super::*;

    fn named(ua: &str) -> String {
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, ua.parse().unwrap());
        browser_name(&h)
    }

    #[test]
    fn a_browser_is_named_as_people_read_it() {
        assert_eq!(named("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"), "Chrome on macOS");
        assert_eq!(named("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0"), "Edge on Windows");
        assert_eq!(named("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1"), "Safari on iOS");
        assert_eq!(
            named("Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0"),
            "Firefox on Linux"
        );
        assert_eq!(named("curl/8"), "Web browser");
    }
}
