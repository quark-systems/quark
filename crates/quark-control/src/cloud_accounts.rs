//! An org's cloud accounts (the console's Connections page). An admin adds
//! an AWS account by creating a role in it that trusts the Quark Cluster's
//! own AWS identity with the org's external id; Quark Cloud keeps the role's
//! ARN and who may use it, never a key. A runtime's core asks for short-lived
//! credentials for its owner's workers, and gets them only when its owner may
//! use the account: the Quark Cluster's edge assumes the role then.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use quark_auth::Role;
use serde::Deserialize;
use serde_json::json;

use crate::api::{core_caller, require_role, session, ApiError, ApiResult, St};
use crate::clusters::Assumed;
use crate::db::{CloudAccount, NewCloudAccount};
use crate::App;

/// The cloud providers Connections lists that can't be added yet.
const COMING: &[&str] = &["gcp", "azure"];

fn rfc(t: time::OffsetDateTime) -> Option<String> {
    t.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// Whether `role_arn` is in the Quark Cluster's own AWS account. Such a role
/// may trust that account without an external id, so the org's external id
/// wouldn't keep one org from using it: no org adds one.
fn in_own_account(principal: &str, role_arn: &str) -> bool {
    let own = principal
        .strip_prefix("arn:aws:iam::")
        .and_then(|r| r.split_once(':'))
        .map(|(a, _)| a);
    own.is_some() && own == role_account(role_arn)
}

fn own_account() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "own_account",
        "role_arn: a role in your org's AWS account, not in Quark's",
    )
}

/// An AWS role ARN, and the account it is in.
fn role_account(arn: &str) -> Option<&str> {
    let rest = arn.strip_prefix("arn:aws:iam::")?;
    let (account, role) = rest.split_once(":role/")?;
    let ok = account.len() == 12
        && account.bytes().all(|b| b.is_ascii_digit())
        && !role.is_empty()
        && role.len() <= 512
        && role
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+=,.@_/-".contains(c));
    ok.then_some(account)
}

/// An AWS account id as typed: `4418 0932 4821` or `441809324821`.
fn account_id(typed: &str) -> Option<String> {
    let d: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    (d.len() == 12 && d.bytes().all(|b| b.is_ascii_digit())).then_some(d)
}

fn view(a: &CloudAccount, admin: bool, me: &str) -> serde_json::Value {
    let mut v = json!({
        "id": a.id,
        "provider": a.provider,
        "name": a.name,
        "account": a.account,
        "role_arn": a.role_arn,
        "everyone": a.everyone,
        "state": a.state,
        "checked_at": rfc(a.checked_at),
        "may_use": a.allows(me),
    });
    if admin {
        v["people"] = json!(a.people);
    }
    v
}

fn no_aws() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "not_configured",
        "this Quark Cloud's Quark Cluster can't assume AWS roles",
    )
}

/// What an admin needs to create the role: the principal it trusts and the
/// org's external id, as a trust policy to paste.
pub async fn aws_setup(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let principal = app
        .clusters
        .as_ref()
        .and_then(|c| c.aws_principal())
        .ok_or_else(no_aws)?;
    let external_id = app.db.org_external_id(&org).await?;
    Ok(Json(json!({
        "principal": principal,
        "external_id": external_id,
        "trust_policy": {
            "Version": "2012-10-17",
            // Two statements: the Quark Cluster's own AWS identity (EKS Pod
            // Identity) carries session tags, so AWS also checks
            // sts:TagSession, and an sts:ExternalId condition never matches
            // that check. TagSession alone grants nothing; the session still
            // needs the AssumeRole statement, external id and all.
            "Statement": [
                {
                    "Effect": "Allow",
                    "Principal": {"AWS": principal},
                    "Action": "sts:AssumeRole",
                    "Condition": {"StringEquals": {"sts:ExternalId": external_id}},
                },
                {
                    "Effect": "Allow",
                    "Principal": {"AWS": principal},
                    "Action": "sts:TagSession",
                },
            ],
        },
        "create_role_url": "https://console.aws.amazon.com/iam/home#/roles/create",
    })))
}

/// The org's cloud accounts; who may use each is for admins. Any member.
pub async fn list(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let role = require_role(&app, &org, &who.sub, Role::Viewer).await?;
    let admin = role == Role::Admin;
    let accounts: Vec<_> = app
        .db
        .cloud_accounts(&org)
        .await?
        .iter()
        .map(|a| view(a, admin, &who.sub))
        .collect();
    Ok(Json(json!({
        "accounts": accounts,
        "coming": COMING,
        "ready": app.clusters.as_ref().and_then(|c| c.aws_principal()).is_some(),
    })))
}

/// Assumes the role once to see whether AWS lets Quark in; records it on an
/// account that is kept.
async fn check_role(app: &App, org: &str, role_arn: &str) -> ApiResult<bool> {
    let clusters = app.clusters.as_ref().ok_or_else(no_aws)?;
    let Some(principal) = clusters.aws_principal() else {
        return Err(no_aws());
    };
    if in_own_account(&principal, role_arn) {
        return Err(own_account());
    }
    let external_id = app.db.org_external_id(org).await?;
    match clusters
        .assume_role(role_arn, &external_id, "quark-check")
        .await
    {
        Ok(Assumed::Credentials(_)) => Ok(true),
        Ok(Assumed::Refused) => Ok(false),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "checking an AWS role");
            Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "check_failed",
                "AWS couldn't be reached to check the role; try again",
            ))
        }
    }
}

#[derive(Deserialize)]
pub struct CheckRole {
    role_arn: String,
}

/// Whether Quark may assume a role, before it is added: `{state}`, working
/// or refused.
pub async fn check_new(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(r): Json<CheckRole>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let arn = r.role_arn.trim();
    if role_account(arn).is_none() {
        return Err(ApiError::bad(
            "role_arn: an IAM role, as arn:aws:iam::123456789012:role/QuarkAgents",
        ));
    }
    let working = check_role(&app, &org, arn).await?;
    Ok(Json(
        json!({"state": if working { "working" } else { "refused" }}),
    ))
}

#[derive(Deserialize)]
pub struct AddAccount {
    name: String,
    account: String,
    role_arn: String,
    #[serde(default = "yes")]
    everyone: bool,
    #[serde(default)]
    people: Vec<String>,
}

fn yes() -> bool {
    true
}

fn good_name(name: &str) -> ApiResult<&str> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 64 {
        return Err(ApiError::bad("name: 1 to 64 characters"));
    }
    Ok(n)
}

/// Adds an AWS account (admins): its role must already let Quark in (422
/// `refused` otherwise), and be in the account named.
pub async fn add(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(r): Json<AddAccount>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let name = good_name(&r.name)?;
    let account = account_id(&r.account)
        .ok_or_else(|| ApiError::bad("account: the AWS account's 12-digit id"))?;
    let arn = r.role_arn.trim();
    if role_account(arn) != Some(account.as_str()) {
        return Err(ApiError::bad(format!(
            "role_arn: an IAM role in account {account}, as arn:aws:iam::{account}:role/QuarkAgents"
        )));
    }
    if r.people.len() > 500 {
        return Err(ApiError::bad("people: at most 500"));
    }
    if !check_role(&app, &org, arn).await? {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "refused",
            "AWS refused the role: its trust policy must name Quark Cloud with your org's external id",
        ));
    }
    let new = NewCloudAccount {
        name,
        account: &account,
        role_arn: arn,
        everyone: r.everyone,
        people: &r.people,
    };
    let Some(id) = app.db.add_cloud_account(&org, &new, &who.sub).await? else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "exists",
            "the org already has an account with that name or role",
        ));
    };
    let a = app
        .db
        .cloud_account(&org, &id)
        .await?
        .ok_or_else(|| ApiError::not_found("account"))?;
    Ok((StatusCode::CREATED, Json(view(&a, true, &who.sub))))
}

#[derive(Deserialize)]
pub struct UpdateAccount {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    everyone: Option<bool>,
    #[serde(default)]
    people: Option<Vec<String>>,
}

/// Renames an account or changes who may use it (admins).
pub async fn update(
    State(app): St,
    headers: HeaderMap,
    Path((org, id)): Path<(String, String)>,
    Json(r): Json<UpdateAccount>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let a = app
        .db
        .cloud_account(&org, &id)
        .await?
        .ok_or_else(|| ApiError::not_found("account"))?;
    let name = r.name.as_deref().map(good_name).transpose()?;
    let people = r.people.unwrap_or_else(|| a.people.clone());
    if people.len() > 500 {
        return Err(ApiError::bad("people: at most 500"));
    }
    let access = r.everyone.map(|e| (e, people.as_slice())).or_else(|| {
        // People alone keeps whether everyone may.
        (people != a.people).then_some((a.everyone, people.as_slice()))
    });
    if !app.db.update_cloud_account(&org, &id, name, access).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "exists",
            "the org already has an account with that name",
        ));
    }
    let a = app
        .db
        .cloud_account(&org, &id)
        .await?
        .ok_or_else(|| ApiError::not_found("account"))?;
    Ok(Json(view(&a, true, &who.sub)))
}

/// Takes an account away (admins). Workers already given credentials keep
/// them until they expire, within the hour.
pub async fn remove(
    State(app): St,
    headers: HeaderMap,
    Path((org, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    if app.db.delete_cloud_account(&org, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("account"))
    }
}

/// Checks an account again (admins): after fixing its trust policy, say.
pub async fn check(
    State(app): St,
    headers: HeaderMap,
    Path((org, id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let a = app
        .db
        .cloud_account(&org, &id)
        .await?
        .ok_or_else(|| ApiError::not_found("account"))?;
    let working = check_role(&app, &org, &a.role_arn).await?;
    app.db.set_cloud_account_state(&id, working).await?;
    let a = app
        .db
        .cloud_account(&org, &id)
        .await?
        .ok_or_else(|| ApiError::not_found("account"))?;
    Ok(Json(view(&a, true, &who.sub)))
}

/// The cloud accounts the signed-in person may use, in every org of theirs:
/// `{accounts: [{org, id, name, account, provider, state}]}`.
pub async fn mine(State(app): St, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    let mut out = Vec::new();
    for o in app.db.orgs_of(&who.sub).await? {
        for a in app.db.cloud_accounts(&o.id).await? {
            if a.allows(&who.sub) {
                out.push(
                    json!({"org": o.id, "org_name": o.name, "id": a.id, "provider": a.provider,
                    "name": a.name, "account": a.account, "state": a.state}),
                );
            }
        }
    }
    Ok(Json(json!({ "accounts": out })))
}

/// The accounts a runtime's owner may use, for its core: `[{id, name,
/// account, provider}]`.
pub async fn owner_accounts(
    app: &App,
    org: &str,
    owner: &str,
) -> anyhow::Result<Vec<serde_json::Value>> {
    Ok(app
        .db
        .cloud_accounts(org)
        .await?
        .iter()
        .filter(|a| a.allows(owner))
        .map(|a| json!({"id": a.id, "name": a.name, "account": a.account, "provider": a.provider}))
        .collect())
}

/// Short-lived credentials for a runtime's workers, for its core: the
/// container-credentials answer (`AccessKeyId`, `SecretAccessKey`, `Token`,
/// `Expiration`). Only for an account the runtime's owner may use, while they
/// belong to the org; the session is named for them, so AWS's own logs say
/// whose workers it was.
pub async fn core_credentials(
    State(app): St,
    headers: HeaderMap,
    Path((dp, id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    let d = core_caller(&app, &headers, &dp).await?;
    let forbidden = || {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "not_allowed",
            "this runtime's owner may not use that account",
        )
    };
    let owner = d.created_by.as_deref().ok_or_else(forbidden)?;
    if app.db.role_in(&d.org_id, owner).await?.is_none() {
        return Err(forbidden());
    }
    let a = app
        .db
        .cloud_account(&d.org_id, &id)
        .await?
        .ok_or_else(|| ApiError::not_found("account"))?;
    if !a.allows(owner) {
        return Err(forbidden());
    }
    let clusters = app.clusters.as_ref().ok_or_else(no_aws)?;
    if in_own_account(&clusters.aws_principal().unwrap_or_default(), &a.role_arn) {
        return Err(forbidden());
    }
    let login = app
        .db
        .user(owner)
        .await?
        .and_then(|u| u.login)
        .unwrap_or_else(|| owner.to_string());
    let session: String = format!("quark-{login}")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "+=,.@_-".contains(*c))
        .take(64)
        .collect();
    let external_id = app.db.org_external_id(&d.org_id).await?;
    match clusters
        .assume_role(&a.role_arn, &external_id, &session)
        .await
    {
        Ok(Assumed::Credentials(c)) => {
            if a.state != "working" {
                app.db.set_cloud_account_state(&a.id, true).await?;
            }
            Ok(Json(c))
        }
        Ok(Assumed::Refused) => {
            app.db.set_cloud_account_state(&a.id, false).await?;
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "refused",
                format!("AWS refused {}'s role; an admin needs to fix it", a.name),
            ))
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "assuming an AWS role for a core");
            Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "AWS couldn't be reached",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{account_id, role_account};

    #[test]
    fn roles_and_accounts_are_read_as_typed() {
        assert_eq!(
            account_id("4418 0932 4821").as_deref(),
            Some("441809324821")
        );
        assert_eq!(account_id("4418-0932-482"), None);
        assert_eq!(
            role_account("arn:aws:iam::441809324821:role/QuarkAgents"),
            Some("441809324821")
        );
        assert_eq!(
            role_account("arn:aws:iam::441809324821:role/team/QuarkAgents"),
            Some("441809324821")
        );
        assert_eq!(role_account("arn:aws:iam::441809324821:user/ada"), None);
        assert_eq!(role_account("arn:aws:iam::44180932482:role/x"), None);
        assert_eq!(role_account("arn:aws:iam::441809324821:role/a b"), None);
    }
}
