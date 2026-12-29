//! A Project's credentials: the GitHub token its workers on worker hosts
//! clone, push and open pull requests with, and the Jira token for its Jira
//! issue tracker. Kept in the Keychain
//! ([`crate::credentials`]); never returned.

use std::sync::Arc;

use axum::extract::{Extension, Path, State};
use axum::Json;
use quark_systems::{ErrorBody, ProjectCredentials, SetCredential};

use super::{db, ensure_secrets, ApiError, AppState};
use crate::credentials::{GITHUB_TOKEN, JIRA_TOKEN, LINEAR_TOKEN, PROJECT};
use crate::runtime::DaemonRuntime;

async fn credentials(state: &AppState, id: &str) -> Result<ProjectCredentials, ApiError> {
    let pid = id.to_string();
    db(state, move |s| s.get_project(&pid)).await?;
    Ok(ProjectCredentials {
        github_token: state
            .accounts
            .credentials()
            .kept(PROJECT, id, GITHUB_TOKEN)?,
        jira_token: state.accounts.credentials().kept(PROJECT, id, JIRA_TOKEN)?,
        linear_token: state
            .accounts
            .credentials()
            .kept(PROJECT, id, LINEAR_TOKEN)?,
    })
}

/// The credentials kept for a Project: only when each was set and its last
/// four characters.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/credentials",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectCredentials),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectCredentials>, ApiError> {
    Ok(Json(credentials(&state, &id).await?))
}

/// Whether a value was kept before a change. A failed check is
/// `Unknown`, never silently "not kept": a set then records `set`,
/// and a clear still records (the delete may have removed something).
enum Prior {
    Kept,
    Absent,
    Unknown,
}

fn prior_of(
    kept: Result<Option<quark_systems::KeptCredential>, crate::store::StoreError>,
) -> Prior {
    match kept {
        Ok(Some(_)) => Prior::Kept,
        Ok(None) => Prior::Absent,
        Err(_) => Prior::Unknown,
    }
}

/// Keep `kind` for the Project, then record it. The prior check, the
/// write and the row live in one place so every token kind agrees.
async fn set_token(
    state: &AppState,
    audit: &super::audit::AuditCall,
    id: &str,
    kind: &str,
    label: &str,
    token: &str,
) -> Result<Json<ProjectCredentials>, ApiError> {
    credentials(state, id).await?;
    let prior = prior_of(state.accounts.credentials().kept(PROJECT, id, kind));
    state
        .accounts
        .credentials()
        .set(PROJECT, id, kind, token)
        .await?;
    let action = match prior {
        Prior::Kept => "replaced",
        Prior::Absent => "created",
        Prior::Unknown => "set",
    };
    audit
        .record_after(
            state,
            audit.record(
                "project_credential",
                action,
                kind.to_string(),
                Some(id.to_string()),
            ),
        )
        .await;
    tracing::info!(project = %id, "kept a {label} for the Project");
    Ok(Json(credentials(state, id).await?))
}

/// Forget `kind` for the Project, then record it — only when one was
/// kept, so clearing nothing writes no row.
async fn clear_token(
    state: &AppState,
    audit: &super::audit::AuditCall,
    id: &str,
    kind: &str,
) -> Result<Json<ProjectCredentials>, ApiError> {
    credentials(state, id).await?;
    let prior = prior_of(state.accounts.credentials().kept(PROJECT, id, kind));
    // The action follows from the deletion's own result, not from the
    // earlier check: a failed check still allows a successful delete.
    let cleared = state.accounts.credentials().clear(PROJECT, id, kind).await;
    if !matches!(prior, Prior::Absent) {
        audit
            .record_after(
                state,
                audit.record(
                    "project_credential",
                    if cleared.is_ok() {
                        "deleted"
                    } else {
                        "delete_failed"
                    },
                    kind.to_string(),
                    Some(id.to_string()),
                ),
            )
            .await;
    }
    cleared?;
    Ok(Json(credentials(state, id).await?))
}

/// Keep a GitHub token for the Project, replacing any earlier one. Its
/// workers on worker hosts clone, push and use `gh` with it (a
/// fine-grained token for the Project's repos). This machine's workers
/// keep using its own git and `gh` sign-in.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/github-token",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SetCredential,
    responses(
        (status = 200, body = ProjectCredentials),
        (status = 400, body = ErrorBody, description = "Not one word, or the secret store refused it"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn set_github_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<SetCredential>,
) -> Result<Json<ProjectCredentials>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    set_token(
        &state,
        &audit,
        &id,
        GITHUB_TOKEN,
        "GitHub token",
        &input.token,
    )
    .await
}

/// Forget the Project's GitHub token, from where it is kept too.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/github-token",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectCredentials),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn clear_github_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
) -> Result<Json<ProjectCredentials>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    clear_token(&state, &audit, &id, GITHUB_TOKEN).await
}

/// Keep the Atlassian API token Quark uses for the Project's Jira issues,
/// replacing any earlier one. It belongs to the account named in the
/// Project's Jira issue tracking.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/jira-token",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SetCredential,
    responses(
        (status = 200, body = ProjectCredentials),
        (status = 400, body = ErrorBody, description = "Not one word, or the secret store refused it"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn set_jira_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<SetCredential>,
) -> Result<Json<ProjectCredentials>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    set_token(&state, &audit, &id, JIRA_TOKEN, "Jira token", &input.token).await
}

/// Forget the Project's Jira token, from where it is kept too.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/jira-token",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectCredentials),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn clear_jira_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
) -> Result<Json<ProjectCredentials>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    clear_token(&state, &audit, &id, JIRA_TOKEN).await
}

/// Keep the Linear API key Quark uses for the Project's Linear issues,
/// replacing any earlier one. Quark's writes go as its owner.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/linear-token",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SetCredential,
    responses(
        (status = 200, body = ProjectCredentials),
        (status = 400, body = ErrorBody, description = "Not one word, or the secret store refused it"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn set_linear_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<SetCredential>,
) -> Result<Json<ProjectCredentials>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    set_token(
        &state,
        &audit,
        &id,
        LINEAR_TOKEN,
        "Linear key",
        &input.token,
    )
    .await
}

/// Forget the Project's Linear API key, from where it is kept too.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/linear-token",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectCredentials),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn clear_linear_token(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
) -> Result<Json<ProjectCredentials>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    clear_token(&state, &audit, &id, LINEAR_TOKEN).await
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        get,
        set_github_token,
        clear_github_token,
        set_jira_token,
        clear_jira_token,
        set_linear_token,
        clear_linear_token
    ),
    components(schemas(quark_systems::KeptCredential))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, put};
    axum::Router::new()
        .route("/v1/projects/{id}/credentials", get(self::get))
        .route(
            "/v1/projects/{id}/github-token",
            put(set_github_token).delete(clear_github_token),
        )
        .route(
            "/v1/projects/{id}/jira-token",
            put(set_jira_token).delete(clear_jira_token),
        )
        .route(
            "/v1/projects/{id}/linear-token",
            put(set_linear_token).delete(clear_linear_token),
        )
}
