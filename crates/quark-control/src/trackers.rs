//! An org's issue trackers (the console's Connections page) and each
//! person's sign-in to them (Your account).
//!
//! An admin turns Jira on with the org's site, or Linear on with its
//! workspace. Each person then signs in as themselves: a Jira API token with
//! its account's email, or a Linear personal API key. Quark Cloud keeps
//! neither token; it hands each to the Quark Cluster's edge, which seals it
//! and adds it to the requests their runtimes in that org make to the org's
//! own tracker host (the Jira site, or Linear's API) and nowhere else. The
//! runtime's core is told which trackers its owner signed in to
//! (`owner-agents`) and sends a placeholder the edge replaces.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use base64::Engine;
use quark_auth::Role;
use serde::Deserialize;
use serde_json::json;

use crate::api::{org_clusters, require_role, session, ApiError, ApiResult, St};
use crate::App;

/// The trackers an org can turn on and people sign in to.
pub const TRACKER_KINDS: &[&str] = &["jira", "linear"];

/// Linear's API host: where a Linear sign-in goes.
const LINEAR_HOST: &str = "api.linear.app";

/// Checks that a Jira Cloud site exists, before an org is pointed at it.
#[async_trait::async_trait]
pub trait Sites: Send + Sync {
    /// Whether `host` (`acme.atlassian.net`) is a Jira Cloud site.
    async fn jira_site(&self, host: &str) -> anyhow::Result<bool>;
    /// Whether the tracker takes a person's sign-in: a Jira API token with
    /// its email on `host`, or a Linear key. `Ok(false)` is a refusal.
    async fn signs_in(
        &self,
        kind: &str,
        host: &str,
        email: Option<&str>,
        token: &str,
    ) -> anyhow::Result<bool>;
}

/// Asks the site itself: every Atlassian Cloud site answers
/// `/_edge/tenant_info` with its cloud id, and a name nobody holds answers
/// 404. Only `*.atlassian.net` is asked (see [`jira_host`]), with no
/// redirects followed.
pub struct AtlassianSites {
    http: reqwest::Client,
}

impl AtlassianSites {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .user_agent("quark-control")
                .timeout(std::time::Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }
}

#[async_trait::async_trait]
impl Sites for AtlassianSites {
    async fn jira_site(&self, host: &str) -> anyhow::Result<bool> {
        anyhow::ensure!(jira_host(host).as_deref() == Some(host), "not a Jira site");
        let res = self
            .http
            .get(format!("https://{host}/_edge/tenant_info"))
            .send()
            .await?;
        match res.status() {
            s if s.is_success() => {
                let v: serde_json::Value = res.json().await.unwrap_or_default();
                Ok(v["cloudId"].as_str().is_some_and(|c| !c.is_empty()))
            }
            StatusCode::NOT_FOUND | StatusCode::GONE => Ok(false),
            s if s.is_redirection() => Ok(false),
            s => anyhow::bail!("the site answered {s}"),
        }
    }

    async fn signs_in(
        &self,
        kind: &str,
        host: &str,
        email: Option<&str>,
        token: &str,
    ) -> anyhow::Result<bool> {
        let req = match (kind, email) {
            ("jira", Some(email)) => {
                anyhow::ensure!(jira_host(host).as_deref() == Some(host), "not a Jira site");
                self.http
                    .get(format!("https://{host}/rest/api/3/myself"))
                    .basic_auth(email, Some(token))
            }
            ("linear", _) => self
                .http
                .post(format!("https://{LINEAR_HOST}/graphql"))
                .header("Authorization", token)
                .json(&json!({"query": "{ viewer { id } }"})),
            _ => anyhow::bail!("no sign-in check for {kind}"),
        };
        let res = req.send().await?;
        match res.status() {
            s if s.is_success() => {
                let v: serde_json::Value = res.json().await.unwrap_or_default();
                // Linear answers a refused key 200 with errors, or 400.
                Ok(v.get("errors").is_none())
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST => Ok(false),
            s => anyhow::bail!("the tracker answered {s}"),
        }
    }
}

/// A Jira Cloud site's host from what a person types: `acme`,
/// `acme.atlassian.net` or `https://acme.atlassian.net/jira/...`.
pub fn jira_host(typed: &str) -> Option<String> {
    let t = typed.trim().to_ascii_lowercase();
    let t = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))
        .unwrap_or(&t);
    let host = t.split(['/', '?', '#']).next().unwrap_or_default();
    let name = host.strip_suffix(".atlassian.net").unwrap_or(host);
    let ok = !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-');
    ok.then(|| format!("{name}.atlassian.net"))
}

/// A Linear workspace's URL key from what a person types: `acme` or
/// `https://linear.app/acme/...`.
pub fn linear_workspace(typed: &str) -> Option<String> {
    let t = typed.trim().to_ascii_lowercase();
    let t = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))
        .unwrap_or(&t);
    let t = t.strip_prefix("linear.app/").unwrap_or(t);
    let key = t.split(['/', '?', '#']).next().unwrap_or_default();
    let ok = !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !key.starts_with('-');
    ok.then(|| key.to_string())
}

/// Where a tracker's sign-ins go at the edge: the Jira site, or Linear's API.
fn edge_host(kind: &str, site: &str) -> String {
    match kind {
        "jira" => site.to_string(),
        _ => LINEAR_HOST.to_string(),
    }
}

fn tracker_kind(kind: &str) -> ApiResult<()> {
    if TRACKER_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(ApiError::not_found("tracker"))
    }
}

fn site_field(kind: &str) -> &'static str {
    if kind == "jira" {
        "site"
    } else {
        "workspace"
    }
}

fn edge_error(e: anyhow::Error, what: &str) -> ApiError {
    tracing::warn!(error = %format!("{e:#}"), "the Quark Cluster didn't {what}");
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "unavailable",
        "the Quark Cluster didn't take the change; try again",
    )
}

// ---- the org's trackers ---------------------------------------------------------

/// The org's trackers, on or off, with how many members signed in to each
/// and how many projects use it. Any member may look.
pub async fn org_trackers(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let on = app.db.org_trackers(&org).await?;
    // Who signed in to each, for admins: the "3 of 5 people connected" list.
    let signed_in = if role == Role::Admin {
        app.db.org_person_trackers(&org).await?
    } else {
        Vec::new()
    };
    let used = app.db.org_tracker_use(&org).await?;
    let members = app.db.member_count(&org).await?;
    let rfc = &time::format_description::well_known::Rfc3339;
    let trackers: Vec<_> = TRACKER_KINDS
        .iter()
        .map(|kind| {
            let row = on.iter().find(|(k, _, _)| k == kind);
            let (people, projects) = used.get(*kind).copied().unwrap_or((0, 0));
            let mut t = json!({
                "kind": kind,
                "on": row.is_some(),
                "connected": people,
                "members": members,
                "projects": projects,
                "since": row.and_then(|(_, _, at)| at.format(rfc).ok()),
            });
            t[site_field(kind)] = json!(row.map(|(_, site, _)| site));
            if role == Role::Admin {
                t["people"] = signed_in
                    .iter()
                    .filter(|(k, _, _)| k == kind)
                    .map(|(_, user, at)| json!({"user": user, "connected_at": at.format(rfc).ok()}))
                    .collect();
            }
            t
        })
        .collect();
    Ok(Json(json!({ "trackers": trackers })))
}

#[derive(Deserialize)]
pub struct SetTracker {
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
}

/// Turns a tracker on for the org (admins): Jira at its site, which must be
/// a Jira Cloud site (422 `site_not_found`), or Linear for its workspace.
/// The org's runtimes then add their owners' sign-ins on that host.
pub async fn set_org_tracker(
    State(app): St,
    headers: HeaderMap,
    Path((org, kind)): Path<(String, String)>,
    Json(r): Json<SetTracker>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    tracker_kind(&kind)?;
    let site = if kind == "jira" {
        let host = r
            .site
            .as_deref()
            .and_then(jira_host)
            .ok_or_else(|| ApiError::bad("site: a Jira Cloud site, as acme.atlassian.net"))?;
        jira_found(&app, &host).await?;
        host
    } else {
        r.workspace
            .as_deref()
            .and_then(linear_workspace)
            .ok_or_else(|| ApiError::bad("workspace: a Linear workspace, as linear.app/acme"))?
    };
    let clusters = app
        .clusters
        .as_ref()
        .ok_or_else(|| ApiError::bad("this Quark Cloud has no Quark Cluster to keep sign-ins"))?;
    clusters
        .set_org_tracker(
            &org,
            &kind,
            Some(&edge_host(&kind, &site)),
            &org_clusters(&app, &org).await?,
        )
        .await
        .map_err(|e| edge_error(e, "turn the tracker on"))?;
    app.db
        .set_org_tracker(&org, &kind, Some(&site), &who.sub)
        .await?;
    let mut out = json!({"kind": kind, "on": true});
    out[site_field(&kind)] = json!(site);
    Ok(Json(out))
}

async fn jira_found(app: &App, host: &str) -> ApiResult<()> {
    match app.sites.jira_site(host).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "site_not_found",
            format!("{host} is not a Jira Cloud site"),
        )),
        Err(e) => {
            tracing::warn!(host = %host, error = %format!("{e:#}"), "checking a Jira site");
            Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "check_failed",
                format!("{host} couldn't be checked; try again"),
            ))
        }
    }
}

/// Turns a tracker off for the org (admins). People's sign-ins are kept, but
/// no runtime in the org adds them any more.
pub async fn remove_org_tracker(
    State(app): St,
    headers: HeaderMap,
    Path((org, kind)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    tracker_kind(&kind)?;
    // Off here first, so it's off even if the Quark Cluster can't be reached.
    app.db.set_org_tracker(&org, &kind, None, &who.sub).await?;
    if let Some(clusters) = &app.clusters {
        clusters
            .set_org_tracker(&org, &kind, None, &org_clusters(&app, &org).await?)
            .await
            .map_err(|e| edge_error(e, "turn the tracker off"))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SiteQuery {
    site: String,
}

/// Whether what an admin typed is a Jira Cloud site, as they type it:
/// `{site, valid, found}`, `site` being the host it means.
pub async fn check_jira_site(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Query(q): Query<SiteQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let Some(host) = jira_host(&q.site) else {
        return Ok(Json(json!({"site": null, "valid": false, "found": false})));
    };
    let found = match jira_found(&app, &host).await {
        Ok(()) => true,
        Err(e) if e.code() == "site_not_found" => false,
        Err(e) => return Err(e),
    };
    Ok(Json(json!({"site": host, "valid": true, "found": found})))
}

// ---- a person's sign-ins ----------------------------------------------------------

/// The trackers the signed-in person signed in to, and the orgs of theirs
/// that have each on: `{trackers: [{kind, hint, email, since, orgs}]}`.
pub async fn my_trackers(State(app): St, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let rfc = &time::format_description::well_known::Rfc3339;
    let orgs = app.db.orgs_of(&who.sub).await?;
    let mut on: Vec<(String, String, String)> = Vec::new(); // kind, org id, site
    for o in &orgs {
        for (kind, site, _) in app.db.org_trackers(&o.id).await? {
            on.push((kind, o.id.clone(), site));
        }
    }
    let trackers: Vec<_> = app
        .db
        .person_trackers(&who.sub)
        .await?
        .into_iter()
        .map(|(kind, hint, email, since)| {
            let orgs: Vec<_> = on
                .iter()
                .filter(|(k, _, _)| *k == kind)
                .map(|(_, org, site)| json!({"org": org, site_field(&kind): site}))
                .collect();
            json!({
                "kind": kind,
                "hint": hint,
                "email": email,
                "since": since.format(rfc).ok(),
                "orgs": orgs,
            })
        })
        .collect();
    Ok(Json(json!({
        "trackers": trackers,
        // Which of their orgs have a tracker on, so the page can offer it.
        "available": TRACKER_KINDS
            .iter()
            .filter(|k| on.iter().any(|(kind, _, _)| kind == *k))
            .collect::<Vec<_>>(),
        "ready": app.clusters.is_some(),
    })))
}

#[derive(Deserialize)]
pub struct TrackerSignIn {
    /// A Jira API token, or a Linear personal API key.
    #[serde(alias = "key")]
    token: String,
    /// Jira: the Atlassian account's email the token belongs to.
    #[serde(default)]
    email: Option<String>,
}

/// Keeps the signed-in person's sign-in to a tracker one of their orgs has
/// on. The token goes to the Quark Cluster's edge only: Quark Cloud keeps
/// its last four characters, and the Jira email.
pub async fn set_my_tracker(
    State(app): St,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Json(r): Json<TrackerSignIn>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    tracker_kind(&kind)?;
    // The org's site this sign-in is checked on (Jira: the first of their
    // orgs with Jira on; a person rarely belongs to two with different sites).
    let mut site_on: Option<String> = None;
    for o in app.db.orgs_of(&who.sub).await? {
        if let Some((_, site, _)) = app
            .db
            .org_trackers(&o.id)
            .await?
            .into_iter()
            .find(|(k, _, _)| *k == kind)
        {
            site_on.get_or_insert(site);
        }
    }
    if site_on.is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "tracker_off",
            format!("none of your orgs has {kind} on"),
        ));
    }
    let token = r.token.trim();
    if token.len() < 8 || token.len() > 4096 || token.contains(char::is_whitespace) {
        return Err(ApiError::bad(
            "the token must be one word of 8 to 4096 characters",
        ));
    }
    let email = match kind.as_str() {
        "jira" => {
            let e = r.email.as_deref().map(str::trim).unwrap_or_default();
            if !crate::api::email_ok(e) {
                return Err(ApiError::bad(
                    "email: the Atlassian account's email the token belongs to",
                ));
            }
            Some(e.to_string())
        }
        _ => None,
    };
    // What the edge puts in Authorization: Jira takes Basic email:token.
    let credential = match &email {
        Some(e) => base64::engine::general_purpose::STANDARD.encode(format!("{e}:{token}")),
        None => token.to_string(),
    };
    // Checked against the org's own host before it is kept: a token the
    // tracker refuses is never handed to the edge.
    let host = match kind.as_str() {
        "jira" => site_on.clone().unwrap_or_default(),
        _ => LINEAR_HOST.to_string(),
    };
    match app
        .sites
        .signs_in(&kind, &host, email.as_deref(), token)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "refused",
                format!("{host} refused that sign-in"),
            ))
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "checking a tracker sign-in");
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "check_failed",
                format!("{host} couldn't be reached to check the sign-in; try again"),
            ));
        }
    }
    let clusters = app
        .clusters
        .as_ref()
        .ok_or_else(|| ApiError::bad("this Quark Cloud has no Quark Cluster to keep sign-ins"))?;
    clusters
        .set_person_agent(
            &who.sub,
            &kind,
            Some(&credential),
            &app.db.runtimes_of(&who.sub, None).await?,
        )
        .await
        .map_err(|e| edge_error(e, "keep the person's tracker sign-in"))?;
    let hint: String = token
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    app.db
        .set_person_tracker(&who.sub, &kind, &hint, email.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Takes the signed-in person's sign-in to a tracker away.
pub async fn remove_my_tracker(
    State(app): St,
    headers: HeaderMap,
    Path(kind): Path<String>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    tracker_kind(&kind)?;
    app.db.delete_person_tracker(&who.sub, &kind).await?;
    if let Some(clusters) = &app.clusters {
        clusters
            .set_person_agent(
                &who.sub,
                &kind,
                None,
                &app.db.runtimes_of(&who.sub, None).await?,
            )
            .await
            .map_err(|e| edge_error(e, "remove the person's tracker sign-in"))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The trackers a runtime's owner signed in to that its org has on, for its
/// core's `owner-agents`: `[{kind, site|workspace, email}]`.
pub async fn owner_trackers(
    app: &Arc<App>,
    org: &str,
    owner: &str,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let on = app.db.org_trackers(org).await?;
    Ok(app
        .db
        .person_trackers(owner)
        .await?
        .into_iter()
        .filter_map(|(kind, _, email, _)| {
            let (_, site, _) = on.iter().find(|(k, _, _)| *k == kind)?;
            let mut t = json!({"kind": kind, "email": email});
            t[site_field(&kind)] = json!(site);
            Some(t)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{jira_host, linear_workspace};

    #[test]
    fn a_jira_site_is_read_from_what_people_type() {
        for typed in [
            "acme",
            "Acme.atlassian.net",
            "https://acme.atlassian.net/jira/software/projects/QRK",
            " http://acme.atlassian.net/ ",
        ] {
            assert_eq!(
                jira_host(typed).as_deref(),
                Some("acme.atlassian.net"),
                "{typed}"
            );
        }
        for typed in [
            "",
            "acme.example.com",
            "acme.atlassian.net.evil.com",
            "evil.com/acme.atlassian.net",
            "-acme",
            "a@b.atlassian.net",
            "a.b.atlassian.net",
        ] {
            assert_eq!(jira_host(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_linear_workspace_is_read_from_what_people_type() {
        assert_eq!(linear_workspace("acme").as_deref(), Some("acme"));
        assert_eq!(
            linear_workspace("https://linear.app/Acme/team/QRK/active").as_deref(),
            Some("acme")
        );
        assert_eq!(linear_workspace("linear.app/"), None);
        assert_eq!(linear_workspace("a b"), None);
    }
}
