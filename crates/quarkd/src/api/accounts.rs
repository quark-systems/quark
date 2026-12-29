use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    Account, AccountChangeAction, AccountChangeApplied, AccountChangeOutcome, AccountChangePlan,
    AccountDisposition, ApplyAccountChange, CreateAccount, ErrorBody, PlanAccountChange,
    SetAccountKey, UpdateAccount,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use utoipa::{IntoParams, ToSchema};

use super::{db, ensure_secrets, ApiError, AppState};
use crate::account_change::{self, ProjectProfiles};
use crate::runtime::DaemonRuntime;
use crate::{classifier, crew_dispatch, project_repo};
use quark_auth::Claims;

/// The person a signed-in caller is, as an account's owner.
/// Built through [`crate::person::Person::from_claims`]: a node or
/// core token stands for no person and never becomes an owner.
fn owner_of(c: &Claims) -> Option<quark_systems::AccountOwner> {
    let person = crate::person::Person::from_claims(c)?;
    let name = c
        .github_account()
        .map(|(_, login)| login.to_string())
        .or_else(|| person.name.clone())
        .unwrap_or_else(|| person.subject.clone());
    Some(quark_systems::AccountOwner {
        user_id: person.subject,
        name,
        issuer: person.issuer,
    })
}

/// On a Quark Cluster an agent sign-in is only ever its owner's: they
/// alone change it. Admins choose which agents are available (the org's
/// agent policies); they don't add or change anyone's sign-in. What no one
/// added (the Cluster's built-in logins, and any from before sign-ins had
/// owners) is the Cluster's, which its admins look after. Off a Cluster (no
/// token) the person changes any on their own machine.
async fn ensure_may_change(
    state: &AppState,
    claims: Option<&Claims>,
    id: &str,
) -> Result<(), ApiError> {
    let Some(c) = claims else { return Ok(()) };
    let account = state.accounts.get(id).await?;
    let caller = Caller::from_claims(Some(c));
    let own = state.store.own_issuer();
    if may_change(
        &account,
        &caller,
        own.as_deref(),
        c.role == Some(quark_auth::Role::Admin),
    ) {
        return Ok(());
    }
    if !visible_to(&account, &caller, own.as_deref()) {
        return Err(ApiError::not_found());
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "not_your_account",
        "only the person who added this sign-in can change it; the Cluster's own, its admins",
    ))
}

fn account_owner_is(a: &Account, person: &crate::person::Person, own_issuer: Option<&str>) -> bool {
    a.owner.as_ref().is_some_and(|o| {
        crate::person::person_match(
            &crate::person::StoredPerson {
                issuer: o.issuer.clone(),
                subject: o.user_id.clone(),
                proof: "quark_cloud".into(),
            },
            person,
            own_issuer,
        )
    })
}

/// Who a request came from, for visibility and change checks. Keep
/// "no token" (the person's own computer) apart from "a token that
/// stands for no person" (a node or core token): the first sees
/// everything, the second only accounts without an owner.
enum Caller {
    Anonymous,
    NoPerson,
    Person(crate::person::Person),
}

impl Caller {
    fn from_claims(claims: Option<&Claims>) -> Self {
        match claims {
            None => Self::Anonymous,
            Some(c) => match crate::person::Person::from_claims(c) {
                Some(p) => Self::Person(p),
                None => Self::NoPerson,
            },
        }
    }
}

fn may_change(a: &Account, caller: &Caller, own_issuer: Option<&str>, is_admin: bool) -> bool {
    match (caller, &a.owner) {
        (Caller::Person(p), Some(_)) => account_owner_is(a, p, own_issuer),
        (_, None) => is_admin,
        _ => false,
    }
}

/// Refuse what the org's agent policies don't allow ([`crate::agent_policies`]).
fn ensure_allowed(harness: &str, way: crate::agent_policies::Way) -> Result<(), ApiError> {
    crate::agent_policies::check(&crate::agent_policies::all(), harness, way)
        .map_err(|m| ApiError::new(StatusCode::FORBIDDEN, "not_allowed_by_org", m))
}

/// The org's agent policies: which agents its people may use and the ways
/// they may sign in to each. None off a Quark Cluster, where every agent is
/// allowed either way.
#[utoipa::path(
    get,
    path = "/v1/agent-policies",
    tag = "accounts",
    responses((status = 200, body = AgentPolicies))
)]
pub async fn agent_policies() -> Json<AgentPolicies> {
    Json(AgentPolicies {
        policies: crate::agent_policies::all(),
    })
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AgentPolicies {
    /// Agents not listed are allowed either way.
    pub policies: Vec<crate::agent_policies::AgentPolicy>,
}

/// On a Quark Cluster a person's sign-in to an agent lives with their
/// account on Quark Cloud (its Your agents list), which signs every runtime
/// of theirs in; the runtime keeps none of its own.
fn ensure_kept_here(harness: &str) -> Result<(), ApiError> {
    if crate::person_agents::kept_with_account(harness) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            crate::person_agents::KEPT_WITH_ACCOUNT,
            "on Quark Cloud this sign-in is kept with your account: connect it under Your agents",
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AccountQuery {
    /// Only this harness's accounts, e.g. `claude-code`.
    pub harness: Option<String>,
    /// Read every listed account's quota now (one read each)
    /// instead of returning the last reading.
    #[serde(default)]
    pub refresh: bool,
}

/// Every account per harness, with credential health from the harness
/// adapter and the latest quota reading. A harness with accounts lists its
/// default account first.
#[utoipa::path(
    get,
    path = "/v1/accounts",
    tag = "accounts",
    params(AccountQuery),
    responses((status = 200, body = Vec<Account>))
)]
pub async fn list(
    State(state): State<AppState>,
    claims: Option<Extension<Claims>>,
    Query(q): Query<AccountQuery>,
) -> Result<Json<Vec<Account>>, ApiError> {
    if q.refresh {
        state.accounts.refresh_quota(None).await?;
    }
    let mut accounts = state.accounts.list().await?;
    let caller = Caller::from_claims(claims.as_deref());
    let own = state.store.own_issuer();
    accounts.retain(|a| visible_to(a, &caller, own.as_deref()));
    if let Some(h) = q.harness {
        accounts.retain(|a| a.harness == h);
    }
    Ok(Json(accounts))
}

/// Sign-ins are each person's own: on a Quark Cluster someone sees only
/// theirs, and the Cluster's own ones that nobody added (its harnesses'
/// built-in logins). Admins included. Off a Cluster (no token), all.
fn visible_to(a: &Account, caller: &Caller, own_issuer: Option<&str>) -> bool {
    match (caller, &a.owner) {
        (Caller::Anonymous, _) | (_, None) => true,
        (Caller::Person(p), Some(_)) => account_owner_is(a, p, own_issuer),
        (Caller::NoPerson, Some(_)) => false,
    }
}

/// One account.
#[utoipa::path(
    get,
    path = "/v1/accounts/{id}",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    responses((status = 200, body = Account), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    claims: Option<Extension<Claims>>,
    Path(id): Path<String>,
) -> Result<Json<Account>, ApiError> {
    let a = state.accounts.get(&id).await?;
    let caller = Caller::from_claims(claims.as_deref());
    if !visible_to(&a, &caller, state.store.own_issuer().as_deref()) {
        return Err(ApiError::not_found());
    }
    Ok(Json(a))
}

/// Add an account: a config directory for a harness that supports more than
/// one. Its quota is read right away and arrives as `account.quota_changed`.
#[utoipa::path(
    post,
    path = "/v1/accounts",
    tag = "accounts",
    request_body = CreateAccount,
    responses(
        (status = 201, body = Account),
        (status = 400, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The directory is already an account; or, on a Quark Cluster, a token or key for an agent whose sign-in is kept with the person's account on Quark Cloud (`kept_with_account`)")
    )
)]
pub async fn create(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    claims: Option<Extension<Claims>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<CreateAccount>,
) -> Result<(StatusCode, Json<Account>), ApiError> {
    // A token that stands for no person adds no owner, so refuse
    // before anything is created.
    if claims
        .as_deref()
        .is_some_and(|c| crate::person::Person::from_claims(c).is_none())
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "no_person",
            "adding a sign-in takes a signed-in person",
        ));
    }
    let keyed = input
        .api_key
        .as_deref()
        .is_some_and(|k| !k.trim().is_empty());
    use crate::agent_policies::Way;
    ensure_allowed(
        &input.harness,
        if keyed {
            Way::ApiKey
        } else {
            Way::Subscription
        },
    )?;
    if keyed || input.token.as_deref().is_some_and(|t| !t.trim().is_empty()) {
        ensure_kept_here(input.harness.trim())?;
    }
    if keyed {
        ensure_secrets(&rt)?;
    }
    let had_token = input.token.as_deref().is_some_and(|t| !t.trim().is_empty());
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let mut account = state.accounts.create(input).await?;
    // On a Quark Cluster the sign-in is the caller's own: only their
    // Projects' work runs under it.
    if let Some(owner) = claims.as_deref().and_then(owner_of) {
        account = state.accounts.set_owner(&account.id, owner).await?;
    }
    if keyed {
        audit
            .record_after(
                &state,
                audit.record("account_key", "created", account.id.clone(), None),
            )
            .await;
    }
    // An api_key takes precedence in Accounts::create, so a token
    // supplied alongside it is never stored.
    if had_token && !keyed {
        audit
            .record_after(
                &state,
                audit.record("account_host_token", "created", account.id.clone(), None),
            )
            .await;
    }
    let (accounts, id) = (state.accounts.clone(), account.id.clone());
    tokio::spawn(async move {
        if let Err(e) = accounts.refresh_quota(Some(&id)).await {
            tracing::warn!(account = %id, error = %e, "quota read failed");
        }
    });
    Ok((StatusCode::CREATED, Json(account)))
}

/// Rename an added account or replace any account's pools.
#[utoipa::path(
    patch,
    path = "/v1/accounts/{id}",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    request_body = UpdateAccount,
    responses(
        (status = 200, body = Account),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    Json(input): Json<UpdateAccount>,
) -> Result<Json<Account>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    Ok(Json(state.accounts.update(&id, input).await?))
}

/// Remove an added account. Its directory is left as it is. Refused for a
/// default account, while a task runs under the account, and while a
/// dispatch profile would be left with no enabled account; `POST
/// /v1/accounts/{id}/remove` handles both.
#[utoipa::path(
    delete,
    path = "/v1/accounts/{id}",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    responses(
        (status = 204, description = "The account is removed"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "A default account, one in use, or one a profile needs (`needs_disposition`)")
    )
)]
pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
) -> Result<StatusCode, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let (_, plan, _) = gather(&state, &id, AccountChangeAction::Remove).await?;
    account_change::check(&plan, &BTreeMap::new())
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, "needs_disposition", e))?;
    let outcomes = state.accounts.delete(&id).await?;
    record_account_outcomes(&state, &audit, &id, outcomes).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Read an account's quota waiting on the Mac's Keychain prompt for its
/// login's Keychain item (choose "Always Allow"), for a reading with
/// `keychain_grant`. Later reads use the grant. Answers with the account and
/// the new reading once the prompt is answered.
#[utoipa::path(
    post,
    path = "/v1/accounts/{id}/keychain-grant",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    responses(
        (status = 200, body = Account),
        (status = 400, body = ErrorBody, description = "A key account"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn keychain_grant(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    claims: Option<Extension<Claims>>,
    Path(id): Path<String>,
) -> Result<Json<Account>, ApiError> {
    ensure_secrets(&rt)?;
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    Ok(Json(state.accounts.grant_keychain(&id).await?))
}

/// Keep an API key in the Keychain for a default account to sign in with,
/// for a harness that takes keys (`HarnessInfo.key_env`, e.g. Kiro CLI).
/// Its launches and quota reads then use the key, not quarkd's own
/// environment, so a quarkd launchd started signs in too. Replaces an
/// earlier key. The account's quota is read again right away.
#[utoipa::path(
    put,
    path = "/v1/accounts/{id}/key",
    tag = "accounts",
    params(("id" = String, Path, description = "A default account's id, e.g. `default-kiro`")),
    request_body = SetAccountKey,
    responses(
        (status = 200, body = Account),
        (status = 400, body = ErrorBody, description = "Not a default account, or its harness takes no key"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn set_key(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<SetAccountKey>,
) -> Result<Json<Account>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let harness = state.accounts.get(&id).await?.harness;
    ensure_allowed(&harness, crate::agent_policies::Way::ApiKey)?;
    ensure_kept_here(&harness)?;
    // Presence from the secret store itself, not the marker: a
    // failed clear removes the marker while the key stays stored,
    // so this PUT replaces it, not creates it.
    let action = match state
        .accounts
        .credentials()
        .secrets()
        .lookup(&crate::accounts::key_service(&id))
        .await
    {
        quark_supervisor::Lookup::Found(_) => "replaced",
        quark_supervisor::Lookup::Absent => "created",
        quark_supervisor::Lookup::Failed(_) => "set",
    };
    let account = state.accounts.set_default_key(&id, &input.api_key).await?;
    audit
        .record_after(
            &state,
            audit.record("account_key", action, id.clone(), None),
        )
        .await;
    let accounts = state.accounts.clone();
    tokio::spawn(async move {
        if let Err(e) = accounts.refresh_quota(Some(&id)).await {
            tracing::warn!(account = %id, error = %e, "quota read failed");
        }
    });
    Ok(Json(account))
}

/// Forget a default account's kept key: it signs in from quarkd's own
/// environment again.
#[utoipa::path(
    delete,
    path = "/v1/accounts/{id}/key",
    tag = "accounts",
    params(("id" = String, Path, description = "A default account's id")),
    responses(
        (status = 200, body = Account),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn clear_key(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
) -> Result<Json<Account>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    // Presence from the secret store itself, not the marker:
    // `clear_default_key` clears the marker before deleting, so a
    // retry after a failed deletion must still see the key is there.
    let kept = {
        // A failed lookup counts as kept: do not skip the record.
        !matches!(
            state
                .accounts
                .credentials()
                .secrets()
                .lookup(&crate::accounts::key_service(&id))
                .await,
            quark_supervisor::Lookup::Absent
        )
    };
    let removed = state.accounts.clear_default_key(&id).await?;
    if kept {
        audit
            .record_after(
                &state,
                audit.record(
                    "account_key",
                    if removed { "deleted" } else { "delete_failed" },
                    id.clone(),
                    None,
                ),
            )
            .await;
    }
    // Read the account again, as before this change: the response
    // must describe the account without its key.
    Ok(Json(state.accounts.get(&id).await?))
}

/// Keep a token the account's workers sign in with on worker hosts, where
/// its config directory does not reach (for Claude Code, the output of
/// `claude setup-token`). Kept in the Keychain; never returned. Only for a
/// harness with `host_token_env`.
#[utoipa::path(
    put,
    path = "/v1/accounts/{id}/host-token",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    request_body = quark_systems::SetCredential,
    responses(
        (status = 200, body = Account),
        (status = 400, body = ErrorBody, description = "The harness takes no host token, or the token is not one word"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn set_host_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<quark_systems::SetCredential>,
) -> Result<Json<Account>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let harness = state.accounts.get(&id).await?.harness;
    ensure_allowed(&harness, crate::agent_policies::Way::Subscription)?;
    ensure_kept_here(&harness)?;
    let action = match state.accounts.credentials().kept(
        crate::credentials::ACCOUNT,
        &id,
        crate::credentials::HOST_TOKEN,
    ) {
        Ok(Some(_)) => "replaced",
        Ok(None) => "created",
        Err(_) => "set",
    };
    let account = state.accounts.set_host_token(&id, &input.token).await?;
    audit
        .record_after(
            &state,
            audit.record("account_host_token", action, id.clone(), None),
        )
        .await;
    Ok(Json(account))
}

/// Forget the account's host token: its workers no longer start on worker
/// hosts signed in.
#[utoipa::path(
    delete,
    path = "/v1/accounts/{id}/host-token",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    responses(
        (status = 200, body = Account),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn clear_host_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
) -> Result<Json<Account>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let kept = state.accounts.credentials().kept(
        crate::credentials::ACCOUNT,
        &id,
        crate::credentials::HOST_TOKEN,
    );
    let cleared = state.accounts.clear_host_token(&id).await;
    if !matches!(kept, Ok(None)) {
        // A refused removal still leaves the token in the store.
        let action = if cleared.is_ok() {
            "deleted"
        } else {
            "delete_failed"
        };
        audit
            .record_after(
                &state,
                audit.record("account_host_token", action, id.clone(), None),
            )
            .await;
    }
    let account = cleared?;
    Ok(Json(account))
}

/// What secrets an account holds, before it is deleted: whether it is a
/// non-default key account, and which credential kinds it keeps. Read
/// before the deletion, which forgets them.
async fn account_secrets_kept(state: &AppState, id: &str) -> (bool, Vec<String>) {
    let account = state.accounts.get(id).await.ok();
    let has_key = account.as_ref().is_some_and(|a| a.api_key && !a.default);
    let id2 = id.to_string();
    let kinds = db(state, move |s| {
        Ok(s.credentials()?
            .into_iter()
            .filter(|r| r.scope == crate::credentials::ACCOUNT && r.owner == id2)
            .map(|r| r.kind)
            .collect::<Vec<_>>())
    })
    .await
    .unwrap_or_default();
    (has_key, kinds)
}

async fn record_account_secrets(
    state: &AppState,
    audit: &super::audit::AuditCall,
    id: &str,
    before: (bool, Vec<String>),
    action: &'static str,
) {
    if before.0 {
        audit
            .record_after(
                state,
                audit.record("account_key", action, id.to_string(), None),
            )
            .await;
    }
    for kind in before.1 {
        let kind = if kind == crate::credentials::HOST_TOKEN {
            "account_host_token"
        } else {
            "account_key"
        };
        audit
            .record_after(state, audit.record(kind, action, id.to_string(), None))
            .await;
    }
}

/// Records deletion outcomes: `deleted` only for secrets really
/// removed, `delete_failed` for ones left behind.
async fn record_account_outcomes(
    state: &AppState,
    audit: &super::audit::AuditCall,
    id: &str,
    outcomes: Vec<(String, bool)>,
) {
    for (kind, removed) in outcomes {
        let kind = if kind == crate::credentials::HOST_TOKEN {
            "account_host_token"
        } else {
            "account_key"
        };
        audit
            .record_after(
                state,
                audit.record(
                    kind,
                    if removed { "deleted" } else { "delete_failed" },
                    id.to_string(),
                    None,
                ),
            )
            .await;
    }
}

/// What disabling or removing an account touches, before anything changes.
///
/// Lists the tasks and coordinators running under the account (they keep
/// running until they finish), and every dispatch profile and coordinator
/// agent, in every Project, that can run under it. A profile left with no
/// enabled account is `stranded`, with what Quark proposes for it in
/// `options`, the proposal first. Confirm with `POST
/// /v1/accounts/{id}/disable` or `/remove`.
#[utoipa::path(
    post,
    path = "/v1/accounts/{id}/plan",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    request_body = PlanAccountChange,
    responses(
        (status = 200, body = AccountChangePlan),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn plan(
    State(state): State<AppState>,
    claims: Option<Extension<Claims>>,
    Path(id): Path<String>,
    Json(input): Json<PlanAccountChange>,
) -> Result<Json<AccountChangePlan>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    Ok(Json(gather(&state, &id, input.action).await?.1))
}

/// Disable an account for Quark, in every Project.
///
/// From now on no task or coordinator starts under it; those running under
/// it carry on, and the account is `draining` until they finish. Every
/// profile the plan lists as `stranded` needs one of its options in
/// `dispositions`; those changes are committed to each Project's
/// `dispatch.yaml` (or set as its coordinator's agent for its next start)
/// first.
#[utoipa::path(
    post,
    path = "/v1/accounts/{id}/disable",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    request_body = ApplyAccountChange,
    responses(
        (status = 200, body = AccountChangeOutcome),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "A stranded profile has no choice (`needs_disposition`), or a Project's rules could not be saved")
    )
)]
pub async fn disable(
    State(state): State<AppState>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    Json(input): Json<ApplyAccountChange>,
) -> Result<Json<AccountChangeOutcome>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    let changed = settle(
        &state,
        &id,
        AccountChangeAction::Disable,
        &input.dispositions,
    )
    .await?;
    let account = state.accounts.disable(&id).await?;
    Ok(Json(AccountChangeOutcome {
        account: Some(account),
        removed: false,
        changed,
    }))
}

/// Remove an added account, once the work running under it finishes.
///
/// As `disable`, then the account is removed: now when nothing runs under
/// it, else when the last of that finishes (`removing` until then). Its
/// directory is left as it is; a key account's key leaves the Keychain.
#[utoipa::path(
    post,
    path = "/v1/accounts/{id}/remove",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    request_body = ApplyAccountChange,
    responses(
        (status = 200, body = AccountChangeOutcome),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "A default account, a stranded profile with no choice (`needs_disposition`), or a Project's rules could not be saved")
    )
)]
pub async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<ApplyAccountChange>,
) -> Result<Json<AccountChangeOutcome>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let before = account_secrets_kept(&state, &id).await;
    let changed = settle(
        &state,
        &id,
        AccountChangeAction::Remove,
        &input.dispositions,
    )
    .await?;
    let (removed, outcomes) = state.accounts.remove_when_idle(&id).await?;
    if removed {
        record_account_outcomes(&state, &audit, &id, outcomes).await;
    } else {
        // Put off until its work finishes: keep who asked, so the
        // later "deleted" rows (written by the cleanup, with no person
        // known) still have a person behind the request.
        record_account_secrets(&state, &audit, &id, before, "delete_requested").await;
    }
    let account = if removed {
        None
    } else {
        Some(state.accounts.get(&id).await?)
    };
    Ok(Json(AccountChangeOutcome {
        account,
        removed,
        changed,
    }))
}

/// Enable an account for Quark again; calls off a pending removal.
#[utoipa::path(
    post,
    path = "/v1/accounts/{id}/enable",
    tag = "accounts",
    params(("id" = String, Path, description = "Account id")),
    responses((status = 200, body = Account), (status = 404, body = ErrorBody))
)]
pub async fn enable(
    State(state): State<AppState>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
) -> Result<Json<Account>, ApiError> {
    ensure_may_change(&state, claims.as_deref(), &id).await?;
    let account = state.accounts.enable(&id).await?;
    let accounts = state.accounts.clone();
    tokio::spawn(async move {
        if let Err(e) = accounts.refresh_quota(Some(&id)).await {
            tracing::warn!(account = %id, error = %e, "quota read failed");
        }
    });
    Ok(Json(account))
}

/// The plan for `action` on account `id`, with the Projects it read.
async fn gather(
    state: &AppState,
    id: &str,
    action: AccountChangeAction,
) -> Result<(Account, AccountChangePlan, Vec<quark_systems::Project>), ApiError> {
    let accounts = state.accounts.list().await?;
    let target = accounts
        .iter()
        .find(|a| a.id == id)
        .cloned()
        .ok_or_else(ApiError::not_found)?;
    let projects = db(state, |s| s.list_projects()).await?;
    let user_config = state.layout.user_config();
    let defaults = super::dispatch::load_defaults(state).await?;
    let mut profiles = Vec::with_capacity(projects.len());
    for p in &projects {
        let rules = match p.project_repo_path.clone() {
            Some(bare) => {
                let (pid, user_config, defaults) =
                    (p.id.clone(), user_config.clone(), defaults.clone());
                let read = tokio::task::spawn_blocking(move || {
                    super::dispatch::read_rules(&pid, &PathBuf::from(bare), &user_config, &defaults)
                })
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
                match read {
                    // A Project following the default rules has none of its
                    // own to change.
                    Ok(r) if r.source == quark_systems::DispatchRulesSource::Defaults => None,
                    Ok(r) => Some(quark_systems::DispatchRulesDraft {
                        default_select: r.default_select,
                        rules: r.rules,
                        default: r.default,
                    }),
                    Err(e) => {
                        tracing::warn!(project = %p.id, error = %e.message(), "dispatch rules unreadable; left out of the account plan");
                        None
                    }
                }
            }
            None => None,
        };
        profiles.push(ProjectProfiles {
            id: p.id.clone(),
            name: p.name.clone(),
            rules,
            coordinator: p.agent_config.clone(),
        });
    }
    let id2 = id.to_string();
    let running = db(state, move |s| s.account_work(&id2)).await?;
    let harnesses = state.harnesses.clone();
    let resolve = move |name: &str| harnesses.resolve(name).map(|h| h.id().to_string());
    let plan = account_change::plan(&target, action, &accounts, &profiles, running, &resolve);
    Ok((target, plan, projects))
}

/// Checks the person's choices against a fresh plan and makes them, Project
/// by Project. Returns what changed.
async fn settle(
    state: &AppState,
    id: &str,
    action: AccountChangeAction,
    choices: &BTreeMap<String, AccountDisposition>,
) -> Result<Vec<AccountChangeApplied>, ApiError> {
    let (target, plan, projects) = gather(state, id, action).await?;
    account_change::check(&plan, choices)
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, "needs_disposition", e))?;
    let message = format!(
        "Move dispatch rules off the {} account `{}`",
        target.harness, target.label
    );
    let user_config = state.layout.user_config();
    let mut out = Vec::new();
    for p in projects {
        let mine = |r: &&quark_systems::AccountReference| r.project_id == p.id;
        let touched = |place: quark_systems::AccountPlace| {
            plan.references.iter().filter(mine).any(|r| {
                r.place == place
                    && choices
                        .get(&r.id)
                        .is_some_and(|c| !matches!(c, AccountDisposition::Keep))
            })
        };
        let rules = touched(quark_systems::AccountPlace::Rule)
            || touched(quark_systems::AccountPlace::Default);
        let coordinator = touched(quark_systems::AccountPlace::Coordinator);
        if !rules && !coordinator {
            continue;
        }
        let mut commit = None;
        if rules {
            let (Some(bare), Some(root)) = (p.project_repo_path.clone(), p.workspace_path.clone())
            else {
                continue;
            };
            let (bare, checkout) = (PathBuf::from(bare), PathBuf::from(root).join("project"));
            let (pid, choices, user_config, message) = (
                p.id.clone(),
                choices.clone(),
                user_config.clone(),
                message.clone(),
            );
            // Memory entries and rule edits are committed through the same checkout.
            let _one = crate::project_repo::COMMITTING.lock().await;
            commit = tokio::task::spawn_blocking(move || {
                project_repo::commit_file(
                    &bare,
                    &checkout,
                    crew_dispatch::FILE,
                    |current| {
                        let failed =
                            |e: String| ApiError::new(StatusCode::CONFLICT, "dispatch_invalid", e);
                        let text = current.map(|(_, t)| t).unwrap_or_default();
                        let written = crew_dispatch::as_written(text).map_err(failed)?;
                        let mut draft = crew_dispatch::draft(&written);
                        account_change::apply_rules(&pid, &mut draft, &choices).map_err(failed)?;
                        let body = crew_dispatch::render(&draft, current.map(|(_, t)| t))
                            .map_err(failed)?;
                        let user = classifier::user_default_at(&user_config).map_err(failed)?;
                        crew_dispatch::compile(&body, user.as_ref()).map_err(failed)?;
                        Ok::<_, ApiError>(body)
                    },
                    &message,
                )
            })
            .await
            .map_err(|e| ApiError::internal(e.to_string()))??;
        }
        let mut agent_changed = false;
        if coordinator {
            if let Some(agent) = p
                .agent_config
                .as_ref()
                .and_then(|a| account_change::apply_agent(&p.id, a, choices))
            {
                let pid = p.id.clone();
                db(state, move |s| s.set_project_agent(&pid, Some(agent))).await?;
                agent_changed = true;
            }
        }
        out.push(AccountChangeApplied {
            project_id: p.id,
            project_name: p.name,
            commit,
            coordinator: agent_changed,
        });
    }
    Ok(out)
}

/// This module's endpoints, plus schemas the generator does not reach from
/// them (event payloads), merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        list,
        get,
        create,
        agent_policies,
        update,
        delete,
        keychain_grant,
        set_key,
        clear_key,
        set_host_token,
        clear_host_token,
        plan,
        disable,
        remove,
        enable
    ),
    components(schemas(
        AgentPolicies,
        crate::agent_policies::AgentPolicy,
        quark_systems::QuotaState,
        quark_systems::AccountQuotaChanged,
        quark_systems::AccountChanged,
        quark_systems::AccountChange,
        quark_systems::AccountFailover,
        quark_systems::FailoverOutcome,
    ))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post, put};
    axum::Router::new()
        .route("/v1/accounts", get(list).post(create))
        .route("/v1/agent-policies", get(agent_policies))
        .route(
            "/v1/accounts/{id}",
            get(self::get).patch(update).delete(self::delete),
        )
        .route("/v1/accounts/{id}/keychain-grant", post(keychain_grant))
        .route("/v1/accounts/{id}/key", put(set_key).delete(clear_key))
        .route(
            "/v1/accounts/{id}/host-token",
            put(set_host_token).delete(clear_host_token),
        )
        .route("/v1/accounts/{id}/plan", post(plan))
        .route("/v1/accounts/{id}/disable", post(disable))
        .route("/v1/accounts/{id}/remove", post(remove))
        .route("/v1/accounts/{id}/enable", post(enable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::AccountOwner;

    fn account(owner: Option<&str>) -> Account {
        Account {
            id: "acc_1".into(),
            harness: "bob".into(),
            label: "Mine".into(),
            config_dir: None,
            api_key: true,
            key_kept_in: None,
            team_id: None,
            default: false,
            pools: vec![],
            health: quark_systems::HarnessAuth {
                state: quark_systems::AuthState::Configured,
                detail: String::new(),
            },
            quota: quark_systems::AccountQuota::empty(quark_systems::QuotaState::Known, None),
            active_tasks: 0,
            launchable: true,
            created_at: None,
            enabled: true,
            availability: quark_systems::AccountAvailability::Enabled,
            removing: false,
            host_token: None,
            token: false,
            source: None,
            identity: None,
            owner: owner.map(|u| AccountOwner {
                user_id: u.into(),
                name: u.into(),
                issuer: String::new(),
            }),
        }
    }

    fn person(sub: &str, issuer: &str, proof: crate::person::Proof) -> crate::person::Person {
        crate::person::Person {
            issuer: issuer.into(),
            subject: sub.into(),
            name: None,
            email: None,
            proof,
        }
    }

    #[test]
    fn owner_of_builds_from_a_person_and_never_from_a_node_or_core() {
        let claims_of_kind = |kind: &str, github: Option<&str>| {
            serde_json::from_value(serde_json::json!({
                "iss": "https://cp.example/", "sub": "usr_1", "aud": "dp", "iat": 0,
                "nbf": 0, "exp": 1, "jti": "j", "kind": kind, "org": "org_1",
                "role": "admin", "name": "Ada L", "github": github,
            }))
            .unwrap()
        };
        let o = owner_of(&claims_of_kind("user", Some("42:ada"))).unwrap();
        assert_eq!(
            (o.user_id.as_str(), o.name.as_str(), o.issuer.as_str()),
            ("usr_1", "ada", "https://cp.example")
        );
        let o = owner_of(&claims_of_kind("user", None)).unwrap();
        assert_eq!(o.name, "Ada L");
        assert!(owner_of(&claims_of_kind("node", Some("42:ada"))).is_none());
        assert!(owner_of(&claims_of_kind("core", Some("42:ada"))).is_none());
    }

    #[test]
    fn someone_sees_only_their_own_sign_ins_admins_included() {
        let own = Some("cp");
        let dana = person("usr_dana", "cp", crate::person::Proof::QuarkCloud);
        let admin = person("usr_admin", "cp", crate::person::Proof::QuarkCloud);
        assert!(visible_to(
            &account(Some("usr_dana")),
            &Caller::Person(dana.clone()),
            own
        ));
        assert!(!visible_to(
            &account(Some("usr_dana")),
            &Caller::Person(admin.clone()),
            own
        ));
        // The Cluster's own logins, which nobody added, and any on a Mac.
        assert!(visible_to(
            &account(None),
            &Caller::Person(dana.clone()),
            own
        ));
        assert!(visible_to(
            &account(Some("usr_dana")),
            &Caller::Anonymous,
            own
        ));
        // An OIDC person with the same subject is not the owner.
        let oidc = person("usr_dana", "https://id.example", crate::person::Proof::Oidc);
        assert!(!visible_to(
            &account(Some("usr_dana")),
            &Caller::Person(oidc),
            own
        ));
        // A declared person passes no check that needs a sign-in.
        let declared = person("usr_dana", "cp", crate::person::Proof::Declared);
        assert!(!visible_to(
            &account(Some("usr_dana")),
            &Caller::Person(declared),
            own
        ));
        // A token that stands for no person sees only ownerless
        // accounts, like on main; no token sees everything.
        assert!(!visible_to(
            &account(Some("usr_dana")),
            &Caller::NoPerson,
            own
        ));
        assert!(visible_to(&account(None), &Caller::NoPerson, own));
    }

    #[test]
    fn the_clusters_own_sign_ins_are_its_admins_to_look_after() {
        let own = Some("cp");
        let dana = person("usr_dana", "cp", crate::person::Proof::QuarkCloud);
        let admin = person("usr_admin", "cp", crate::person::Proof::QuarkCloud);
        // Someone's own: only them, admins included.
        assert!(may_change(
            &account(Some("usr_dana")),
            &Caller::Person(dana.clone()),
            own,
            false
        ));
        assert!(!may_change(
            &account(Some("usr_dana")),
            &Caller::Person(admin.clone()),
            own,
            true
        ));
        // No one's (built in, or from before owners): its admins.
        assert!(may_change(
            &account(None),
            &Caller::Person(admin.clone()),
            own,
            true
        ));
        assert!(!may_change(
            &account(None),
            &Caller::Person(dana.clone()),
            own,
            false
        ));
        // No person (a node or core token) changes nobody's sign-in.
        assert!(!may_change(
            &account(Some("usr_dana")),
            &Caller::NoPerson,
            own,
            false
        ));
    }
}
