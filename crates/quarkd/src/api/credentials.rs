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
    let audit = super::secret_audit::AuditCall::new(person, access);
    credentials(&state, &id).await?;
    let existed = state
        .accounts
        .credentials()
        .kept(PROJECT, &id, GITHUB_TOKEN)
        .ok()
        .flatten()
        .is_some();
    state
        .accounts
        .credentials()
        .set(PROJECT, &id, GITHUB_TOKEN, &input.token)
        .await?;
    let action = if existed { "replaced" } else { "created" };
    audit
        .record_after(
            &state,
            audit.record(
                "project_credential",
                action,
                GITHUB_TOKEN.to_string(),
                Some(id.clone()),
            ),
        )
        .await;
    tracing::info!(project = %id, "kept a GitHub token for the Project");
    Ok(Json(credentials(&state, &id).await?))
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
    let audit = super::secret_audit::AuditCall::new(person, access);
    credentials(&state, &id).await?;
    state
        .accounts
        .credentials()
        .clear(PROJECT, &id, GITHUB_TOKEN)
        .await?;
    audit
        .record_after(
            &state,
            audit.record(
                "project_credential",
                "deleted",
                GITHUB_TOKEN.to_string(),
                Some(id.clone()),
            ),
        )
        .await;
    Ok(Json(credentials(&state, &id).await?))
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
    let audit = super::secret_audit::AuditCall::new(person, access);
    credentials(&state, &id).await?;
    let existed = state
        .accounts
        .credentials()
        .kept(PROJECT, &id, JIRA_TOKEN)
        .ok()
        .flatten()
        .is_some();
    state
        .accounts
        .credentials()
        .set(PROJECT, &id, JIRA_TOKEN, &input.token)
        .await?;
    let action = if existed { "replaced" } else { "created" };
    audit
        .record_after(
            &state,
            audit.record(
                "project_credential",
                action,
                JIRA_TOKEN.to_string(),
                Some(id.clone()),
            ),
        )
        .await;
    tracing::info!(project = %id, "kept a Jira token for the Project");
    Ok(Json(credentials(&state, &id).await?))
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
    let audit = super::secret_audit::AuditCall::new(person, access);
    credentials(&state, &id).await?;
    state
        .accounts
        .credentials()
        .clear(PROJECT, &id, JIRA_TOKEN)
        .await?;
    audit
        .record_after(
            &state,
            audit.record(
                "project_credential",
                "deleted",
                JIRA_TOKEN.to_string(),
                Some(id.clone()),
            ),
        )
        .await;
    Ok(Json(credentials(&state, &id).await?))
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
    let audit = super::secret_audit::AuditCall::new(person, access);
    credentials(&state, &id).await?;
    let existed = state
        .accounts
        .credentials()
        .kept(PROJECT, &id, LINEAR_TOKEN)
        .ok()
        .flatten()
        .is_some();
    state
        .accounts
        .credentials()
        .set(PROJECT, &id, LINEAR_TOKEN, &input.token)
        .await?;
    let action = if existed { "replaced" } else { "created" };
    audit
        .record_after(
            &state,
            audit.record(
                "project_credential",
                action,
                LINEAR_TOKEN.to_string(),
                Some(id.clone()),
            ),
        )
        .await;
    tracing::info!(project = %id, "kept a Linear key for the Project");
    Ok(Json(credentials(&state, &id).await?))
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
    let audit = super::secret_audit::AuditCall::new(person, access);
    credentials(&state, &id).await?;
    state
        .accounts
        .credentials()
        .clear(PROJECT, &id, LINEAR_TOKEN)
        .await?;
    audit
        .record_after(
            &state,
            audit.record(
                "project_credential",
                "deleted",
                LINEAR_TOKEN.to_string(),
                Some(id.clone()),
            ),
        )
        .await;
    Ok(Json(credentials(&state, &id).await?))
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
