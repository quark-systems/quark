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

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{AppendHeaders, Html, IntoResponse, Redirect, Response};
use axum::Json;
use serde::Deserialize;

use crate::api::{self, ApiError, ApiResult};
use crate::db::DataPlane;
use crate::{secret, App, ACCESS_TTL, REFRESH_TTL};

pub const SESSION_COOKIE: &str = "quark_cloud_session";
const PKCE_COOKIE: &str = "quark_cloud_pkce";
const PKCE_TTL_SECS: u64 = 600;
/// An invitation opened before signing in, so sign-in comes back to it.
const INVITE_COOKIE: &str = "quark_cloud_invite";

type St = State<Arc<App>>;

fn done_url(app: &App) -> String {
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

/// The signed-in person of a browser session cookie.
pub async fn session_user(app: &App, headers: &HeaderMap) -> ApiResult<Option<String>> {
    let Some(token) = cookie(headers, SESSION_COOKIE) else {
        return Ok(None);
    };
    Ok(app.db.peek_refresh(&secret::hash(token)).await?)
}

pub async fn start(State(app): St) -> ApiResult<Response> {
    let verifier = secret::token("pv");
    let challenge = secret::pkce_challenge(&verifier);
    let to = api::begin_login(&app, &done_url(&app), None, &challenge, "browser").await?;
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
    let (Some(code), None, Some(verifier)) = (q.code, q.error, cookie(&headers, PKCE_COOKIE))
    else {
        return Ok((
            [(header::SET_COOKIE, clear)],
            page("Sign-in didn't finish", SIGN_IN_AGAIN),
        )
            .into_response());
    };
    let tokens = api::finish_login(&app, &code, verifier).await?;
    let session = set_cookie(
        &app,
        SESSION_COOKIE,
        &tokens.refresh_token,
        "/",
        REFRESH_TTL.as_secs(),
    );
    // An invitation opened before signing in: back to it, to join.
    let next = cookie(&headers, INVITE_COOKIE)
        .filter(|c| invite_code_ok(c))
        .map_or_else(|| "/".to_string(), |c| format!("/invite/{c}"));
    // AppendHeaders: a plain array keeps only the last Set-Cookie.
    Ok((
        AppendHeaders([
            (header::SET_COOKIE, clear),
            (header::SET_COOKIE, session),
            (
                header::SET_COOKIE,
                set_cookie(&app, INVITE_COOKIE, "", "/", 0),
            ),
        ]),
        Redirect::to(&next),
    )
        .into_response())
}

pub async fn logout(State(app): St, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(t) = cookie(&headers, SESSION_COOKIE) {
        app.db.revoke_family_of(&secret::hash(t)).await?;
    }
    Ok((
        [(
            header::SET_COOKIE,
            set_cookie(&app, SESSION_COOKIE, "", "/", 0),
        )],
        Redirect::to("/"),
    )
        .into_response())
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
            app.db.set_org_github(org, Some((i.id, &i.account))).await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = linked {
        tracing::warn!(org, error = %format!("{e:#}"), "linking the person's GitHub installation");
    }
}

/// `/`: the sign-in page, or the person's Cluster, made on their first visit.
pub async fn home(State(app): St, headers: HeaderMap) -> ApiResult<Response> {
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(page("Quark Cloud", SIGN_IN).into_response());
    };
    let user = app
        .db
        .user(&user_id)
        .await?
        .ok_or_else(|| ApiError::unauthorized("no such user"))?;
    let org = match app.db.orgs_of(&user_id).await?.into_iter().next() {
        Some(o) => o,
        None => {
            let name = user.login.clone().unwrap_or_else(|| user.name.clone());
            let o = app.db.create_org(&api::clamp(&name, 100), &user_id).await?;
            app.db
                .orgs_of(&user_id)
                .await?
                .into_iter()
                .find(|x| x.id == o.id)
                .ok_or_else(|| ApiError::not_found("org"))?
        }
    };
    if org.role == quark_auth::Role::Admin {
        link_own_github(&app, &org.id, &user_id).await;
    }
    let planes = app.db.data_planes_of(&org.id).await?;
    if let Some(dp) = planes.iter().find(|d| d.status == "active") {
        return Ok(Redirect::to(&format!("/dp/{}/", dp.id)).into_response());
    }
    if planes.iter().any(|d| d.status == "pending") {
        return Ok(starting().into_response());
    }
    // A Cluster that couldn't be made waits for the person: making a new one
    // on every refresh of a failing page would pile them up.
    if planes.iter().any(|d| d.status == "failed") {
        return Ok(page("Quark couldn't start", COULD_NOT_START).into_response());
    }
    if app.clusters.is_none() {
        return Ok(page(
            "Quark isn't ready yet",
            "<p>This Quark Cloud has nowhere to run your projects yet. Ask whoever runs it to finish setting it up.</p>",
        )
        .into_response());
    }
    start_cluster(&app, &org.id, "Personal").await?;
    Ok(starting().into_response())
}

/// `POST /start-again`: forget the Clusters that couldn't be made and make a
/// new one. Same-origin only, like every browser form here.
pub async fn start_again(State(app): St, headers: HeaderMap) -> ApiResult<Response> {
    if !same_origin(&app, &headers) {
        return Err(ApiError::forbidden());
    }
    let Some(user_id) = session_user(&app, &headers).await? else {
        return Ok(Redirect::to("/").into_response());
    };
    if let Some(org) = app.db.orgs_of(&user_id).await?.into_iter().next() {
        let planes = app.db.data_planes_of(&org.id).await?;
        if planes
            .iter()
            .any(|d| d.status == "active" || d.status == "pending")
        {
            return Ok(Redirect::to("/").into_response());
        }
        for dp in planes.iter().filter(|d| d.status == "failed") {
            app.db.delete_data_plane(&dp.id).await?;
        }
        if app.clusters.is_some() {
            start_cluster(&app, &org.id, "Personal").await?;
        }
    }
    Ok(Redirect::to("/").into_response())
}

/// Creates a Cluster in `org` and has the Quark Cluster make it, in the
/// background: the data plane is `pending` until its core registers. A make
/// that fails is undone on the Quark Cluster, as far as it got, and the data
/// plane is marked `failed`, so nothing retries until the person asks.
pub async fn start_cluster(app: &Arc<App>, org: &str, name: &str) -> ApiResult<DataPlane> {
    let clusters = app.clusters.clone().ok_or_else(|| {
        ApiError::bad("this Quark Cloud has no Quark Cluster to make Clusters in")
    })?;
    let code = secret::token("reg");
    let dp = app
        .db
        .create_data_plane(org, name, "cluster", &secret::hash(&code))
        .await?;
    let (app, id, org) = (app.clone(), dp.id.clone(), org.to_string());
    tokio::spawn(async move {
        if let Err(e) = clusters.provision(&id, &org, &code).await {
            tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "making the Cluster failed");
            // Marked first: a make that timed out while its core was
            // registering left an active Cluster, which must not be undone.
            match app.db.fail_data_plane(&id).await {
                Ok(true) => {
                    if let Err(e) = clusters.delete(&id).await {
                        tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "undoing the failed Cluster");
                    }
                }
                Ok(false) => {
                    tracing::info!(data_plane = %id, "the Cluster registered after all; kept")
                }
                Err(e) => {
                    tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "marking the Cluster failed")
                }
            }
        }
    });
    Ok(dp)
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
    Ok(Json(serde_json::json!({
        "access_token": access,
        "expires_in": ACCESS_TTL.as_secs(),
        "user": user,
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
        return Ok(page(
            "This invitation can't be used",
            "<p>It has expired, was withdrawn, or someone already used it. Ask whoever sent it for a new one.</p>",
        )
        .into_response());
    };
    let org = escape(&o.org_name);
    let lead = format!(
        "<p>{} invited you to <strong>{org}</strong> as {}{}.</p>",
        escape(&o.invited_by),
        role_word(o.role),
        o.login
            .as_deref()
            .map(|l| format!(" (for GitHub user {})", escape(l)))
            .unwrap_or_default(),
    );
    if session_user(&app, &headers).await?.is_none() {
        return Ok((
            [(
                header::SET_COOKIE,
                set_cookie(&app, INVITE_COOKIE, &code, "/", PKCE_TTL_SECS),
            )],
            page(
                &format!("Join {org} on Quark Cloud"),
                &format!("{lead}{SIGN_IN_AGAIN}"),
            ),
        )
            .into_response());
    }
    Ok(page(
        &format!("Join {org} on Quark Cloud"),
        &format!(
            r#"{lead}<form method="post" action="/invite/{code}"><button class="button" type="submit">Join {org}</button></form>"#
        ),
    )
    .into_response())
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
    match app.db.accept_invitation(&secret::hash(&code), &user).await? {
        crate::db::Accept::Joined { .. } => Ok(Redirect::to("/").into_response()),
        crate::db::Accept::Unknown => Ok(Redirect::to(&format!("/invite/{code}")).into_response()),
        crate::db::Accept::NotForYou => Ok(page(
            "This invitation is for someone else",
            "<p>It names a different GitHub account. Sign in as that account, or ask for an invitation of your own.</p>",
        )
        .into_response()),
    }
}

fn role_word(r: quark_auth::Role) -> &'static str {
    match r {
        quark_auth::Role::Admin => "an admin",
        quark_auth::Role::Member => "a member",
        quark_auth::Role::Viewer => "a viewer",
    }
}

/// Text for an HTML page.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn starting() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::REFRESH, "3")],
        page(
            "Getting Quark ready",
            "<p>Quark is getting ready for your first project. This page moves on by itself in a minute or two.</p>",
        ),
    )
}

const COULD_NOT_START: &str = r#"<p>Something went wrong while getting Quark ready. Nothing of yours was lost.</p>
<form method="post" action="/start-again"><button class="button" type="submit">Try again</button></form>
<p>If it keeps happening, tell whoever runs this Quark Cloud.</p>"#;
const SIGN_IN: &str = r#"<p>Agents for your projects, in the cloud.</p>
<p><a class="button" href="/auth/web/start">Sign in with GitHub</a></p>"#;
const SIGN_IN_AGAIN: &str =
    r#"<p><a class="button" href="/auth/web/start">Sign in with GitHub</a></p>"#;

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title><style>
body{{font:16px/1.5 system-ui,sans-serif;margin:0;display:grid;place-items:center;min-height:100vh;background:#fafaf9;color:#1c1917}}
main{{max-width:28rem;padding:2rem}}h1{{font-size:1.5rem;margin:0 0 .5rem}}
.button{{display:inline-block;border:0;font:inherit;cursor:pointer;background:#1c1917;color:#fff;padding:.6rem 1rem;border-radius:.5rem;text-decoration:none}}
@media (prefers-color-scheme:dark){{body{{background:#1c1917;color:#fafaf9}}.button{{background:#fafaf9;color:#1c1917}}}}
</style></head><body><main><h1>{title}</h1>{body}</main></body></html>"#
    ))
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
