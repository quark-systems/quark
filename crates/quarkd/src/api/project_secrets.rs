//! A Project's custom secrets ([`crate::project_secrets`]): the app's
//! project Settings > Connections > Secrets. Values go in and never come
//! out; a secret shows only its last 4 characters.

use std::sync::Arc;

use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{ErrorBody, SecretPlace, SecretStorage};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{db, ensure_secrets, ApiError, AppState};
use crate::project_secrets::{
    self as ps, env_problem, header_problem, host_problem, Refused, Rules, HOSTS_MAX, VALUE_MAX,
};
use crate::runtime::DaemonRuntime;
use crate::store::ProjectSecretRow;

/// One of a Project's secrets, without its value.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectSecret {
    pub id: String,
    pub name: String,
    pub env: String,
    pub hosts: Vec<String>,
    pub header: String,
    pub prefix: String,
    /// `edge` or `value`.
    pub mode: String,
    /// The value's last 4 characters.
    pub hint: String,
    /// When the value was last set.
    pub since: String,
    /// When a worker last received this value, or null when Quark has
    /// no record (no launch since recording started, or the value was
    /// replaced). Null does not prove the secret was never used.
    pub last_used: Option<String>,
    /// Which store has the value; none at the edge, or when the store has
    /// lost it.
    pub kept_in: Option<SecretPlace>,
    /// Its earlier value may still be in the system keyring, which couldn't
    /// be reached; Quark deletes it once it can.
    pub old_copy: bool,
}

impl ProjectSecret {
    fn new(r: ProjectSecretRow, state: &AppState) -> Self {
        let kept = (r.mode == "value")
            .then(|| {
                let credentials = state.accounts.credentials();
                credentials
                    .secrets()
                    .kept(&ps::service(&r.project_id, &r.id))
            })
            .flatten();
        Self {
            kept_in: kept.map(|k| k.place),
            old_copy: kept.is_some_and(|k| k.old_copy),
            id: r.id,
            name: r.name,
            env: r.env,
            hosts: r.hosts,
            header: r.header,
            prefix: r.prefix,
            mode: r.mode,
            hint: r.hint,
            since: r.set_at,
            last_used: r.last_used,
        }
    }
}

/// The Project's secrets, what its org allows, and where they are kept.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectSecrets {
    pub secrets: Vec<ProjectSecret>,
    pub rules: Rules,
    /// `cloud`: at a Quark Cluster's edge; `local`: workers get the value.
    #[serde(rename = "where")]
    pub where_: String,
    /// Where this daemon keeps values now, or why it keeps none.
    pub storage: SecretStorage,
}

/// The secret store didn't do it: nothing the request got wrong.
fn store_failed(e: String) -> ApiError {
    tracing::warn!(error = %e, "the secret store failed");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "secret_store", e)
}

/// A secret to add, or a change to one (no value keeps it).
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetProjectSecret {
    pub name: String,
    pub env: String,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub prefix: String,
    /// `edge` (only on a Quark Cluster) or `value`.
    pub mode: String,
    #[serde(default)]
    pub value: Option<String>,
}

/// The org's rules and whether this runtime has an edge.
async fn rules() -> Result<(Rules, bool), ApiError> {
    let Some(cloud) = ps::cloud() else {
        return Ok((Rules::local(), false));
    };
    match cloud.rules().await {
        Ok(Some(r)) => Ok((r.rules, r.edge)),
        // An older Quark Cloud keeps no policy: no edge, the person's call.
        Ok(None) => Ok((Rules::local(), false)),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "could not read the org's secret policy");
            Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "Quark Cloud couldn't be reached for your org's rules; try again",
            ))
        }
    }
}

async fn list(state: &AppState, id: &str) -> Result<ProjectSecrets, ApiError> {
    let pid = id.to_string();
    let rows = db(state, move |s| {
        s.get_project(&pid)?;
        s.project_secrets(&pid)
    })
    .await?;
    let (rules, edge) = rules().await?;
    Ok(ProjectSecrets {
        storage: state.accounts.credentials().secrets().storage().await,
        secrets: rows
            .into_iter()
            .map(|r| ProjectSecret::new(r, state))
            .collect(),
        rules,
        where_: if edge { "cloud" } else { "local" }.into(),
    })
}

/// The Project's custom secrets.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/secrets",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = ProjectSecrets), (status = 404, body = ErrorBody))
)]
pub async fn get_secrets(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectSecrets>, ApiError> {
    Ok(Json(list(&state, &id).await?))
}

fn policy(m: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "policy", m)
}

fn unprocessable(m: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", m)
}

/// `input` checked and tidied, against `rules` and the Project's other
/// secrets. `old` is the secret it changes.
fn checked(
    mut input: SetProjectSecret,
    rules: &Rules,
    edge: bool,
    old: Option<&ProjectSecretRow>,
    others: &[ProjectSecretRow],
) -> Result<SetProjectSecret, ApiError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.chars().count() > 64 {
        return Err(unprocessable("name it in 1 to 64 characters"));
    }
    input.env = input.env.trim().to_string();
    if let Some(p) = env_problem(&input.env) {
        return Err(unprocessable(p));
    }
    match input.mode.as_str() {
        "edge" if !edge => {
            return Err(unprocessable(
                "this runtime has no Quark Cluster edge: its workers get the value",
            ))
        }
        "edge" | "value" => {}
        _ => return Err(unprocessable("mode must be edge or value")),
    }
    input.hosts = input
        .hosts
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();
    input.hosts.dedup();
    if input.hosts.len() > HOSTS_MAX || (input.mode == "edge" && input.hosts.is_empty()) {
        return Err(unprocessable("a secret at the edge goes to 1 to 16 hosts"));
    }
    if let Some(p) = input.hosts.iter().find_map(|h| host_problem(h)) {
        return Err(unprocessable(p));
    }
    input.header = input.header.trim().to_string();
    if input.mode == "edge" || !input.header.is_empty() {
        if let Some(p) = header_problem(&input.header) {
            return Err(unprocessable(p));
        }
    }
    if input.prefix.chars().count() > 64 || input.prefix.contains(['\r', '\n', '\0']) {
        return Err(unprocessable("the prefix must be short and on one line"));
    }
    if !rules.allowed {
        return Err(policy("your org doesn't allow custom secrets"));
    }
    if input.mode == "value" && !rules.value_mode {
        return Err(policy(
            "your org allows custom secrets only at the edge, not their real value in the worker",
        ));
    }
    if let Some(h) = input.hosts.iter().find(|h| !rules.allows(h)) {
        return Err(policy(format!("your org doesn't allow secrets to {h}")));
    }
    if let Some(v) = &input.value {
        let v = v.trim();
        if v.is_empty() || v.len() > VALUE_MAX || v.contains(['\r', '\n', '\0']) {
            return Err(ApiError::invalid(
                "the value must be one line, at most 8 KiB",
            ));
        }
        input.value = Some(v.to_string());
    }
    // A new secret, or one that moves between the edge and the worker,
    // needs its value: neither side can hand it to the other.
    if input.value.is_none() && old.is_none_or(|o| o.mode != input.mode) {
        return Err(unprocessable("the secret needs its value"));
    }
    let id = old.map(|o| o.id.as_str());
    for o in others.iter().filter(|o| Some(o.id.as_str()) != id) {
        if o.env == input.env {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "exists",
                format!("{} already gives this project {}", o.name, o.env),
            ));
        }
        let same_way = o.mode == "edge"
            && input.mode == "edge"
            && o.header.eq_ignore_ascii_case(&input.header)
            && o.hosts.iter().any(|h| input.hosts.contains(h));
        if same_way {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "clash",
                format!(
                    "{} already goes in {} to one of these hosts; the edge can send only one",
                    o.name, o.header
                ),
            ));
        }
    }
    Ok(input)
}

fn refused(e: Refused) -> ApiError {
    match e {
        Refused::Policy(m) => policy(m),
        Refused::Invalid(m) => unprocessable(m),
        Refused::Unavailable(e) => {
            tracing::warn!(error = %format!("{e:#}"), "Quark Cloud didn't take the secret");
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "Quark Cloud didn't take the secret; try again",
            )
        }
    }
}

pub(super) fn cloud_unavailable(e: anyhow::Error, message: &str) -> ApiError {
    tracing::warn!(error = %format!("{e:#}"), "Quark Cloud didn't remove the secret");
    ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", message)
}

/// Keep `input` as the Project's secret `id` (a new one when `old` is
/// none): its value where its mode keeps it, then its record.
async fn save(
    state: &AppState,
    project: &str,
    id: &str,
    input: SetProjectSecret,
    old: Option<ProjectSecretRow>,
    audit: Option<super::audit::AuditCall>,
) -> Result<ProjectSecret, ApiError> {
    let credentials = state.accounts.credentials();
    let service = ps::service(project, id);
    if let Some(cloud) = ps::cloud() {
        // Moving to the worker: off the edge first, so its value stops going out.
        if old.as_ref().is_some_and(|o| o.mode == "edge") && input.mode == "value" {
            cloud.remove(project, id).await.map_err(|e| {
                cloud_unavailable(e, "Quark Cloud didn't remove the secret; try again")
            })?;
        }
        let mut body = serde_json::json!({
            "mode": input.mode, "hosts": input.hosts, "header": input.header, "prefix": input.prefix,
        });
        if input.mode == "edge" {
            if let Some(v) = &input.value {
                body["value"] = serde_json::json!(v);
            }
        }
        cloud.put(project, id, body).await.map_err(refused)?;
    }
    if input.mode == "value" {
        if let Some(v) = &input.value {
            credentials
                .secrets()
                .set(&service, v)
                .await
                .map_err(store_failed)?;
        }
    } else if old.as_ref().is_some_and(|o| o.mode == "value") {
        if let Err(e) = credentials.secrets().delete(&service).await {
            tracing::warn!(%project, secret = %id, error = %e, "could not forget a secret's old value");
        }
    }
    let hint = match &input.value {
        Some(v) => {
            let chars: Vec<char> = v.chars().collect();
            chars[chars.len().saturating_sub(4)..].iter().collect()
        }
        None => old.as_ref().map(|o| o.hint.clone()).unwrap_or_default(),
    };
    // A new value was never given to a worker: clear the old value's
    // stamp, so the row doesn't claim the new value was already used.
    // An edit without a value keeps it.
    let (set_at, last_used) = match (&input.value, &old) {
        (Some(_), _) => (crate::now_rfc3339(), None),
        (None, Some(o)) => (o.set_at.clone(), o.last_used.clone()),
        (None, None) => (crate::now_rfc3339(), None),
    };
    let hosts_changed = old.as_ref().is_some_and(|o| input.hosts != o.hosts);
    let row = ProjectSecretRow {
        id: id.to_string(),
        project_id: project.to_string(),
        name: input.name,
        env: input.env,
        hosts: input.hosts,
        header: input.header,
        prefix: input.prefix,
        mode: input.mode,
        hint,
        set_at,
        last_used,
    };
    let kept = row.clone();
    let replacing = input.value.is_some();
    if replacing {
        // A new value: its stamp starts empty (see above).
        db(state, move |s| s.put_project_secret(&kept)).await?;
    } else {
        // No new value: keep whatever stamp the database holds now, in
        // case a worker received the secret while this edit ran.
        db(state, move |s| s.put_project_secret_keep_last_used(&kept)).await?;
    }
    // Record after the metadata is committed: the value has already
    // been written to the external store or the cloud, so an audit
    // failure must not roll the metadata back or report failure.
    if let Some(audit) = audit {
        let action = match (&old, &input.value) {
            (None, _) => "created",
            (Some(_), Some(_)) => "replaced",
            (Some(_), None) if hosts_changed => "hosts_changed",
            (Some(_), None) => "changed",
        };
        audit
            .record_after(
                state,
                audit.record(
                    "project_secret",
                    action,
                    id.to_string(),
                    Some(project.to_string()),
                ),
            )
            .await;
    }
    if row.mode == "edge" {
        ps::ensure_host(project);
    }
    tracing::info!(%project, secret = %row.id, env = %row.env, mode = %row.mode, "kept a project secret");
    Ok(ProjectSecret::new(row, state))
}

/// Add a secret to the Project.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/secrets",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SetProjectSecret,
    responses(
        (status = 200, body = ProjectSecret),
        (status = 403, body = ErrorBody, description = "`policy`: the org's policy doesn't allow it"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`exists`: the variable is taken; `clash`: same header and host"),
        (status = 422, body = ErrorBody)
    )
)]
pub async fn add_secret(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Path(id): Path<String>,
    Json(input): Json<SetProjectSecret>,
) -> Result<Json<ProjectSecret>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let pid = id.clone();
    let others = db(&state, move |s| {
        s.get_project(&pid)?;
        s.project_secrets(&pid)
    })
    .await?;
    let (rules, edge) = rules().await?;
    let input = checked(input, &rules, edge, None, &others)?;
    let secret_id = ps::new_id();
    Ok(Json(
        save(&state, &id, &secret_id, input, None, Some(audit)).await?,
    ))
}

/// Change one of the Project's secrets; no value keeps the one it has.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/secrets/{secret}",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), ("secret" = String, Path, description = "Secret id")),
    request_body = SetProjectSecret,
    responses(
        (status = 200, body = ProjectSecret),
        (status = 403, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 422, body = ErrorBody)
    )
)]
pub async fn change_secret(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Path((id, secret)): Path<(String, String)>,
    Json(input): Json<SetProjectSecret>,
) -> Result<Json<ProjectSecret>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    if !ps::id_ok(&secret) {
        return Err(ApiError::not_found());
    }
    let (pid, sid) = (id.clone(), secret.clone());
    let (old, others) = db(&state, move |s| {
        s.get_project(&pid)?;
        Ok((s.project_secret(&pid, &sid)?, s.project_secrets(&pid)?))
    })
    .await?;
    let old = old.ok_or_else(ApiError::not_found)?;
    let (rules, edge) = rules().await?;
    let input = checked(input, &rules, edge, Some(&old), &others)?;
    Ok(Json(
        save(&state, &id, &secret, input, Some(old), Some(audit)).await?,
    ))
}

/// Remove one of the Project's secrets, and its value. Always allowed.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/secrets/{secret}",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), ("secret" = String, Path, description = "Secret id")),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn remove_secret(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Path((id, secret)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    if !ps::id_ok(&secret) {
        return Err(ApiError::not_found());
    }
    let (pid, sid) = (id.clone(), secret.clone());
    let old = db(&state, move |s| {
        s.get_project(&pid)?;
        s.project_secret(&pid, &sid)
    })
    .await?
    .ok_or_else(ApiError::not_found)?;
    // A refusal leaves the secret in place: record delete_failed,
    // then return the error as before.
    if let Some(cloud) = ps::cloud() {
        if let Err(e) = cloud.remove(&id, &secret).await {
            audit
                .record_failed(&state, "project_secret", secret.clone(), Some(id.clone()))
                .await;
            return Err(cloud_unavailable(
                e,
                "Quark Cloud didn't remove the secret; try again",
            ));
        }
    }
    if old.mode == "value" {
        if let Err(e) = state
            .accounts
            .credentials()
            .secrets()
            .delete(&ps::service(&id, &secret))
            .await
        {
            audit
                .record_failed(&state, "project_secret", secret.clone(), Some(id.clone()))
                .await;
            return Err(store_failed(e));
        }
    }
    let (pid, sid) = (id.clone(), secret.clone());
    db(&state, move |s| s.delete_project_secret(&pid, &sid)).await?;
    // The value is already gone; record after the metadata commit,
    // so an audit failure cannot roll the removal back.
    audit
        .record_after(
            &state,
            audit.record(
                "project_secret",
                "deleted",
                secret.clone(),
                Some(id.clone()),
            ),
        )
        .await;
    tracing::info!(project = %id, %secret, "removed a project secret");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(get_secrets, add_secret, change_secret, remove_secret),
    components(schemas(ProjectSecrets, ProjectSecret, SetProjectSecret, Rules))
)]
pub(super) struct Api;

pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, put};
    axum::Router::new()
        .route(
            "/v1/projects/{id}/secrets",
            get(get_secrets).post(add_secret),
        )
        .route(
            "/v1/projects/{id}/secrets/{secret}",
            put(change_secret).delete(remove_secret),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(env: &str, mode: &str, hosts: &[&str], value: Option<&str>) -> SetProjectSecret {
        SetProjectSecret {
            name: "Hugging Face".into(),
            env: env.into(),
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
            header: "Authorization".into(),
            prefix: "Bearer ".into(),
            mode: mode.into(),
            value: value.map(Into::into),
        }
    }

    fn row(id: &str, env: &str, mode: &str, hosts: &[&str]) -> ProjectSecretRow {
        ProjectSecretRow {
            id: id.into(),
            project_id: "p1".into(),
            name: env.into(),
            env: env.into(),
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
            header: "Authorization".into(),
            prefix: "Bearer ".into(),
            mode: mode.into(),
            hint: "abcd".into(),
            set_at: String::new(),
            last_used: None,
        }
    }

    fn code(r: Result<SetProjectSecret, ApiError>) -> &'static str {
        r.map(|_| "ok").unwrap_or_else(|e| e.code())
    }

    #[test]
    fn each_boundary_of_a_secret() {
        let cloud = Rules {
            allowed: true,
            value_mode: false,
            hosts: None,
            blocked: vec![],
        };
        let hf = || input(" HF_TOKEN ", "edge", &["HuggingFace.co"], Some(" hf_abc "));
        let ok = checked(hf(), &cloud, true, None, &[]).unwrap();
        assert_eq!(
            (ok.env.as_str(), ok.hosts[0].as_str(), ok.value.as_deref()),
            ("HF_TOKEN", "huggingface.co", Some("hf_abc"))
        );
        // No edge here: only the value.
        assert_eq!(
            code(checked(hf(), &Rules::local(), false, None, &[])),
            "invalid"
        );
        assert_eq!(
            code(checked(
                input("HF_TOKEN", "value", &[], Some("v")),
                &Rules::local(),
                false,
                None,
                &[]
            )),
            "ok"
        );
        // The org's policy.
        assert_eq!(
            code(checked(
                input("HF_TOKEN", "value", &[], Some("v")),
                &cloud,
                true,
                None,
                &[]
            )),
            "policy"
        );
        let off = Rules {
            allowed: false,
            ..cloud.clone()
        };
        assert_eq!(code(checked(hf(), &off, true, None, &[])), "policy");
        let listed = Rules {
            hosts: Some(vec!["api.groq.com".into()]),
            ..cloud.clone()
        };
        assert_eq!(code(checked(hf(), &listed, true, None, &[])), "policy");
        // The secret itself.
        assert_eq!(
            code(checked(
                input("GH_TOKEN", "edge", &["huggingface.co"], Some("v")),
                &cloud,
                true,
                None,
                &[]
            )),
            "invalid"
        );
        assert_eq!(
            code(checked(
                input("HF_TOKEN", "edge", &[], Some("v")),
                &cloud,
                true,
                None,
                &[]
            )),
            "invalid"
        );
        assert_eq!(
            code(checked(
                input("HF_TOKEN", "edge", &["github.com"], Some("v")),
                &cloud,
                true,
                None,
                &[]
            )),
            "invalid"
        );
        assert_eq!(
            code(checked(
                input("HF_TOKEN", "edge", &["huggingface.co"], None),
                &cloud,
                true,
                None,
                &[]
            )),
            "invalid"
        );
        assert_eq!(
            code(checked(
                input("HF_TOKEN", "edge", &["huggingface.co"], Some("a\nb")),
                &cloud,
                true,
                None,
                &[]
            )),
            "invalid_request"
        );
        let mut host = hf();
        host.header = "Host".into();
        assert_eq!(code(checked(host, &cloud, true, None, &[])), "invalid");
        // Its neighbours.
        let taken = [row("sec_a00001", "HF_TOKEN", "edge", &["api.groq.com"])];
        assert_eq!(code(checked(hf(), &cloud, true, None, &taken)), "exists");
        let same_way = [row("sec_a00001", "HF_TOKEN_2", "edge", &["huggingface.co"])];
        assert_eq!(code(checked(hf(), &cloud, true, None, &same_way)), "clash");
        // A change keeps its value, unless it moves between the edge and the worker.
        let old = row("sec_a00001", "HF_TOKEN", "edge", &["huggingface.co"]);
        let keep = input(
            "HF_TOKEN",
            "edge",
            &["huggingface.co", "*.huggingface.co"],
            None,
        );
        assert_eq!(
            code(checked(
                keep,
                &cloud,
                true,
                Some(&old),
                std::slice::from_ref(&old)
            )),
            "ok"
        );
        let moved = input("HF_TOKEN", "value", &[], None);
        let both = Rules {
            value_mode: true,
            ..cloud
        };
        assert_eq!(
            code(checked(
                moved,
                &both,
                true,
                Some(&old),
                std::slice::from_ref(&old)
            )),
            "invalid"
        );
    }
}
