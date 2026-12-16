//! An org's telemetry policy for its Quark Cloud projects, and each member's
//! level inside it (docs/configuration/telemetry.md).
//!
//! An admin sets the level members start at (the default), the least they
//! may choose (the floor) and the most (the highest allowed). A member
//! chooses their own level between the floor and the highest allowed. Every
//! member is shown the org's telemetry notice when they join; while the
//! floor is above what they last agreed to, Quark Cloud gives them no token
//! for their runtimes until they agree again. Each runtime's quarkd asks for
//! its owner's level and sends at it, with this Quark Cloud's key.
//!
//! All of it needs a PostHog key set when Quark Cloud is deployed
//! (`POSTHOG_KEY`). Without one, telemetry is off everywhere and nothing about
//! it is shown to anyone.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use quark_auth::Role;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{core_caller, require_role, session, ApiError, ApiResult, St};
use crate::db::MemberTelemetry;
use crate::App;

/// The levels, least first.
pub const LEVELS: &[&str] = &["off", "usage", "content"];

fn rank(level: &str) -> usize {
    LEVELS.iter().position(|l| *l == level).unwrap_or(0)
}

fn level_ok(level: &str) -> ApiResult<()> {
    if LEVELS.contains(&level) {
        Ok(())
    } else {
        Err(ApiError::bad("level must be off, usage or content"))
    }
}

/// An org's policy: what members start at, the least, and the most.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub default_level: String,
    pub floor: String,
    pub max: String,
}

impl Default for Policy {
    /// Quark Cloud's default: usage, nothing required, content allowed.
    fn default() -> Self {
        Self {
            default_level: "usage".into(),
            floor: "off".into(),
            max: "content".into(),
        }
    }
}

impl Policy {
    /// The level a member with `chosen` sends at: their choice, or the
    /// default, kept between the floor and the highest allowed.
    pub fn level_for(&self, chosen: Option<&str>) -> &str {
        let want = chosen.unwrap_or(&self.default_level);
        let r = rank(want).clamp(rank(&self.floor), rank(&self.max));
        LEVELS[r]
    }

    /// Whether a member who agreed to `agreed` must agree again.
    pub fn needs_agreement(&self, agreed: Option<&str>) -> bool {
        rank(&self.floor) > agreed.map_or(0, rank)
    }
}

/// The PostHog project key this Quark Cloud was deployed with (`POSTHOG_KEY`), and its host
/// (`POSTHOG_HOST`, PostHog's US cloud by default). Without a key, telemetry is off for the
/// whole Quark Cloud and none of it is shown: no policy, no notice, nothing to agree to.
pub fn deploy_key() -> Option<(String, String)> {
    let get = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let key = get("POSTHOG_KEY")?;
    let host = get("POSTHOG_HOST")
        .map(|h| h.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| "https://us.i.posthog.com".into());
    Some((key, host))
}

/// Whether this Quark Cloud collects telemetry: it was deployed with a key, and
/// `QUARK_CONTROL_TELEMETRY=off` (or `DO_NOT_TRACK`) doesn't turn it off.
pub fn enabled() -> bool {
    let off = std::env::var("QUARK_CONTROL_TELEMETRY").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    });
    let dnt = std::env::var("DO_NOT_TRACK").is_ok_and(|v| {
        let v = v.trim();
        !v.is_empty() && v != "0" && v != "false"
    });
    deploy_key().is_some() && !off && !dnt
}

pub(crate) async fn policy(app: &App, org: &str) -> anyhow::Result<Policy> {
    Ok(app
        .db
        .telemetry_policy(org)
        .await?
        .map(|p| Policy {
            default_level: p.default_level,
            floor: p.floor,
            max: p.max,
        })
        .unwrap_or_default())
}

/// Whether `user` must agree to the org's telemetry notice before using it:
/// the floor is above what they last agreed to.
pub(crate) async fn agreement_required(app: &App, org: &str, user: &str) -> anyhow::Result<bool> {
    let p = policy(app, org).await?;
    if p.floor == "off" || !enabled() {
        return Ok(false);
    }
    let m = app
        .db
        .member_telemetry(org, user)
        .await?
        .unwrap_or_default();
    Ok(p.needs_agreement(m.agreed.as_deref()))
}

async fn view(app: &App, org: &str, user: &str) -> ApiResult<Json<Value>> {
    let stored = app.db.telemetry_policy(org).await?;
    let p = policy(app, org).await?;
    let m: MemberTelemetry = app
        .db
        .member_telemetry(org, user)
        .await?
        .unwrap_or_default();
    let rfc = |t: time::OffsetDateTime| {
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    };
    let on = enabled();
    let (key, host) = deploy_key().filter(|_| on).unzip();
    Ok(Json(json!({
        // Off for this whole Quark Cloud (deployed without a key): nothing is collected or shown.
        "enabled": on,
        // Where the console sends its own analytics.
        "key": key,
        "host": host,
        "policy": {
            "default": p.default_level,
            "floor": p.floor,
            "max": p.max,
            "set_by": stored.as_ref().and_then(|s| s.set_by_name.clone().or(s.set_by.clone())),
            "set_at": stored.as_ref().map(|s| rfc(s.set_at)),
        },
        "me": {
            "chosen": m.level,
            "level": if on { p.level_for(m.level.as_deref()) } else { "off" },
            "agreed": m.agreed,
            "agreed_at": m.agreed_at.map(rfc),
            // Never shown the notice, or the floor rose past what they agreed to.
            "notice_due": on && (m.agreed_at.is_none() || p.needs_agreement(m.agreed.as_deref())),
            "agreement_required": on && p.needs_agreement(m.agreed.as_deref()),
        },
    })))
}

/// The org's telemetry policy and the caller's own level in it. Any member.
pub async fn get_telemetry(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    view(&app, &org, &who.sub).await
}

#[derive(Deserialize)]
pub struct PolicyBody {
    default: String,
    floor: String,
    max: String,
}

/// Sets the org's telemetry policy. Raising the floor above what a member
/// agreed to asks them to agree again before they use the org. Admin.
pub async fn set_policy(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(b): Json<PolicyBody>,
) -> ApiResult<Json<Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    if !enabled() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "telemetry_off",
            "this Quark Cloud collects no telemetry",
        ));
    }
    for l in [&b.default, &b.floor, &b.max] {
        level_ok(l)?;
    }
    if !(rank(&b.floor) <= rank(&b.default) && rank(&b.default) <= rank(&b.max)) {
        return Err(ApiError::bad(
            "the required level must be at most the default, and the default at most the highest allowed",
        ));
    }
    app.db
        .set_telemetry_policy(&org, &b.default, &b.floor, &b.max, &who.sub)
        .await?;
    // The admin setting it has read it.
    app.db.agree_telemetry(&org, &who.sub, &b.floor).await?;
    view(&app, &org, &who.sub).await
}

#[derive(Deserialize)]
pub struct MineBody {
    /// `None` goes back to the org's default.
    level: Option<String>,
}

/// Sets the caller's own level, between the org's floor and highest allowed.
pub async fn set_mine(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(b): Json<MineBody>,
) -> ApiResult<Json<Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    if let Some(l) = &b.level {
        level_ok(l)?;
        let p = policy(&app, &org).await?;
        if rank(l) < rank(&p.floor) || rank(l) > rank(&p.max) {
            return Err(ApiError::bad(format!(
                "this org allows {} to {}",
                p.floor, p.max
            )));
        }
    }
    app.db
        .set_member_telemetry(&org, &who.sub, b.level.as_deref())
        .await?;
    view(&app, &org, &who.sub).await
}

/// Records that the caller read the org's telemetry notice and agrees to
/// the level it requires.
pub async fn agree(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let p = policy(&app, &org).await?;
    app.db.agree_telemetry(&org, &who.sub, &p.floor).await?;
    view(&app, &org, &who.sub).await
}

/// The level a runtime's quarkd sends at: its owner's level in the org's
/// policy (the org's default for a runtime with no owner).
pub async fn core_telemetry(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<Value>> {
    let d = core_caller(&app, &headers, &dp).await?;
    let p = policy(&app, &d.org_id).await?;
    let chosen = match d.created_by.as_deref() {
        Some(owner) => app
            .db
            .member_telemetry(&d.org_id, owner)
            .await?
            .and_then(|m| m.level),
        None => None,
    };
    let on = enabled();
    let level = if on {
        p.level_for(chosen.as_deref())
    } else {
        "off"
    };
    let (key, host) = deploy_key().filter(|_| on).unzip();
    Ok(Json(json!({
        "level": level,
        // The runtime sends with Quark Cloud's key, whatever its build carries.
        "key": key,
        "host": host,
        "floor": p.floor,
        "max": p.max,
        // Events are the owner's, grouped under the org (ids only).
        "user_id": d.created_by,
        "org_id": d.org_id,
    })))
}

/// The refusal for a token while the caller must agree to the notice.
pub(crate) fn agreement_refused() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "telemetry_agreement_required",
        "agree to this org's telemetry notice in the console before using it",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(d: &str, f: &str, m: &str) -> Policy {
        Policy {
            default_level: d.into(),
            floor: f.into(),
            max: m.into(),
        }
    }

    #[test]
    fn a_members_level_stays_inside_the_policy() {
        let pol = p("usage", "usage", "usage");
        assert_eq!(pol.level_for(None), "usage");
        assert_eq!(pol.level_for(Some("off")), "usage");
        assert_eq!(pol.level_for(Some("content")), "usage");
        let pol = Policy::default();
        assert_eq!(pol.level_for(None), "usage");
        assert_eq!(pol.level_for(Some("off")), "off");
        assert_eq!(pol.level_for(Some("content")), "content");
    }

    #[test]
    fn agreeing_again_is_needed_only_when_the_floor_rises() {
        let pol = p("usage", "usage", "content");
        assert!(pol.needs_agreement(None));
        assert!(pol.needs_agreement(Some("off")));
        assert!(!pol.needs_agreement(Some("usage")));
        assert!(!Policy::default().needs_agreement(None));
    }
}
