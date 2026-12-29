//! The dispatch classifier's key: save, replace and remove the value
//! behind a `keychain:<service>` credential, in the same secret store
//! as project secrets. The value goes in and never comes out; answers
//! say only whether one is saved, where it is kept, and the provider
//! and server it was saved for (its binding).

use std::sync::Arc;

use axum::extract::{Extension, Query, State};
use axum::http::StatusCode;
use axum::Json;
use quark_supervisor::Lookup;
use quark_systems::{ErrorBody, SecretPlace, SecretStorage};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ensure_secrets, ApiError, AppState};
use crate::runtime::DaemonRuntime;

/// The provider and server a saved classifier key was saved for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ClassifierBinding {
    pub provider: String,
    pub url: String,
}

/// Whether a classifier key is saved, without its value.
#[derive(Debug, Serialize, ToSchema)]
pub struct ClassifierKeyStatus {
    pub service: String,
    pub saved: bool,
    pub kept_in: Option<SecretPlace>,
    pub storage: SecretStorage,
    pub binding: Option<ClassifierBinding>,
}

/// A classifier key to save. `url` is the server as written in the
/// classifier block; absent means the provider's own.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetClassifierKey {
    pub service: String,
    pub provider: String,
    #[serde(default)]
    pub url: Option<String>,
    pub value: String,
}

fn invalid(m: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", m)
}

fn store_failed(e: String) -> ApiError {
    tracing::warn!(error = %e, "the secret store failed");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "secret_store", e)
}

fn checked_service(service: &str) -> Result<String, ApiError> {
    let service = service.trim().to_string();
    if let Some(e) = quark_dispatch::rules::classifier_credential_error(
        &format!("keychain:{service}"),
        cfg!(target_os = "macos"),
    ) {
        return Err(invalid(e));
    }
    Ok(service)
}

fn default_url(provider: &str) -> &'static str {
    if provider == quark_dispatch::rules::OLLAMA {
        quark_dispatch::rules::OLLAMA_URL
    } else {
        quark_dispatch::rules::SYSTEM1_URL
    }
}

/// The binding text for `provider` at `url` (the server as written).
pub fn binding_text(provider: &str, url: Option<&str>) -> Result<ClassifierBinding, ApiError> {
    if !matches!(provider, "system1" | "ollama") {
        return Err(invalid("provider must be system1 or ollama"));
    }
    let url = url.unwrap_or_else(|| default_url(provider));
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(invalid("url must start with http:// or https://"));
    }
    // The envelope's separators are positional: a `|` in either field
    // would move the key into the wrong slot.
    if provider.contains('|') || url.contains('|') {
        return Err(invalid("provider and url may not contain |"));
    }
    Ok(ClassifierBinding {
        provider: provider.into(),
        url: quark_dispatch::rules::endpoint(url),
    })
}

fn checked(input: SetClassifierKey) -> Result<(String, ClassifierBinding, String), ApiError> {
    let service = checked_service(&input.service)?;
    let binding = binding_text(&input.provider, input.url.as_deref())?;
    let value = input.value.trim().to_string();
    if value.is_empty() || value.len() > 8192 || value.contains(['\r', '\n', '\0']) {
        return Err(ApiError::invalid(
            "the value must be one line, at most 8 KiB",
        ));
    }
    Ok((service, binding, value))
}

async fn status(state: &AppState, service: &str) -> Result<ClassifierKeyStatus, ApiError> {
    let credentials = state.accounts.credentials();
    let secrets = credentials.secrets();
    // One value holds key and binding together, so one lookup answers
    // both: saved, and the provider and server it was saved for.
    let (saved, kept_in, binding) = match secrets.lookup(service).await {
        Lookup::Found(stored) => {
            // A damaged or newer envelope is not a plain key: fail
            // closed rather than report it as saved and unbound.
            if quark_dispatch::rules::classifier_key_damaged(&stored) {
                return Err(store_failed(format!(
                    "classifier credential for {service} is damaged or from a newer Quark; \
                     enter the key again"
                )));
            }
            (
                true,
                secrets.kept(service).map(|k| k.place),
                quark_dispatch::rules::decode_classifier_key(&stored).map(|(provider, url, _)| {
                    ClassifierBinding {
                        provider: provider.into(),
                        url: url.into(),
                    }
                }),
            )
        }
        Lookup::Absent => (false, None, None),
        Lookup::Failed(e) => return Err(store_failed(e)),
    };
    Ok(ClassifierKeyStatus {
        service: service.into(),
        saved,
        kept_in,
        storage: secrets.storage().await,
        binding,
    })
}

/// `scheme://host` (with port) of `url`, for logs: the path and any
/// credentials in the authority are never logged.
fn server_origin(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "unknown".into();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}://{host}")
}

/// The classifier key's status, without its value.
#[utoipa::path(
    get,
    path = "/v1/classifier-key",
    tag = "dispatch",
    params(("service" = Option<String>, Query, description = "The credential's service; `quark/classifier` when absent")),
    responses((status = 200, body = ClassifierKeyStatus), (status = 422, body = ErrorBody))
)]
pub async fn get_key(
    State(state): State<AppState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<ClassifierKeyStatus>, ApiError> {
    let service = checked_service(q.get("service").map_or("quark/classifier", String::as_str))?;
    Ok(Json(status(&state, &service).await?))
}

/// Save, or replace, the classifier key for `service`, bound to the
/// provider and server given. The value is never returned or logged.
#[utoipa::path(
    put,
    path = "/v1/classifier-key",
    tag = "dispatch",
    request_body = SetClassifierKey,
    responses(
        (status = 200, body = ClassifierKeyStatus),
        (status = 422, body = ErrorBody),
        (status = 501, body = ErrorBody, description = "`keychain_disabled`: this daemon keeps no secrets")
    )
)]
pub async fn put_key(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(input): Json<SetClassifierKey>,
) -> Result<Json<ClassifierKeyStatus>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let (service, binding, value) = checked(input)?;
    let credentials = state.accounts.credentials();
    let action = match status(&state, &service).await {
        Ok(s) if s.saved => "replaced",
        Ok(_) => "created",
        Err(_) => "set",
    };
    // Key and binding in one value, in one write: a crash or a failed
    // replace leaves either the old pair whole or the new pair whole,
    // never a key without its binding.
    credentials
        .secrets()
        .set(
            &service,
            &quark_dispatch::rules::encode_classifier_key(&binding.provider, &binding.url, &value),
        )
        .await
        .map_err(store_failed)?;
    audit
        .record_after(
            &state,
            audit.record("classifier_key", action, service.clone(), None),
        )
        .await;
    tracing::info!(
        %service,
        provider = %binding.provider,
        server = %server_origin(&binding.url),
        "saved a classifier key"
    );
    Ok(Json(status(&state, &service).await?))
}

/// Remove the classifier key for `service` (its binding rides in the
/// same value). Always allowed, like removing a project secret.
#[utoipa::path(
    delete,
    path = "/v1/classifier-key",
    tag = "dispatch",
    params(("service" = Option<String>, Query, description = "The credential's service; `quark/classifier` when absent")),
    responses((status = 204), (status = 422, body = ErrorBody))
)]
pub async fn delete_key(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<StatusCode, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let service = checked_service(q.get("service").map_or("quark/classifier", String::as_str))?;
    let saved = status(&state, &service).await.map(|s| s.saved);
    // The action follows from the deletion's own result, not from the
    // earlier check.
    let deleted = state
        .accounts
        .credentials()
        .secrets()
        .delete(&service)
        .await;
    if matches!(saved, Err(_) | Ok(true)) {
        audit
            .record_after(
                &state,
                audit.record(
                    "classifier_key",
                    if deleted.is_ok() {
                        "deleted"
                    } else {
                        "delete_failed"
                    },
                    service.clone(),
                    None,
                ),
            )
            .await;
    }
    deleted.map_err(store_failed)?;
    tracing::info!(%service, "removed a classifier key");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(get_key, put_key, delete_key),
    components(schemas(ClassifierKeyStatus, ClassifierBinding, SetClassifierKey))
)]
pub(super) struct Api;

pub(super) fn router() -> axum::Router<AppState> {
    axum::Router::new().route(
        "/v1/classifier-key",
        axum::routing::get(get_key).put(put_key).delete(delete_key),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(service: &str, provider: &str, url: Option<&str>, value: &str) -> SetClassifierKey {
        SetClassifierKey {
            service: service.into(),
            provider: provider.into(),
            url: url.map(Into::into),
            value: value.into(),
        }
    }

    #[test]
    fn checked_namespaces_and_binding() {
        let (service, binding, value) = checked(input(
            " quark/classifier/work ",
            "system1",
            Some("https://api.typesafe.ai/"),
            " sk-1 ",
        ))
        .unwrap();
        assert_eq!(service, "quark/classifier/work");
        assert_eq!(binding.url, "https://api.typesafe.ai/v1/systemone");
        assert_eq!(value, "sk-1");
        // No url means the provider's own.
        assert_eq!(
            checked(input("quark/classifier", "ollama", None, "k"))
                .unwrap()
                .1
                .url,
            "http://localhost:11434/v1/systemone"
        );
        for bad in [
            input("quark/accounts/x", "system1", None, "k"),
            input("quark/classifier/binding", "system1", None, "k"),
            input("quark/classifier", "llama", None, "k"),
            input("quark/classifier", "system1", Some("api.typesafe.ai"), "k"),
            input(
                "quark/classifier",
                "system1",
                Some("https://api.typesafe.ai/v1|systemone"),
                "k",
            ),
            input("quark/classifier", "system1", None, ""),
            input("quark/classifier", "system1", None, "a\nb"),
        ] {
            assert!(checked(bad).is_err());
        }
        #[cfg(not(target_os = "macos"))]
        assert!(checked(input("ai.typesafe_key", "system1", None, "k")).is_err());
    }

    #[test]
    fn logs_only_the_server_origin() {
        assert_eq!(
            server_origin("https://user:pass@api.typesafe.ai:8443/v1/systemone"),
            "https://api.typesafe.ai:8443"
        );
        assert_eq!(
            server_origin("http://localhost:11434/v1/systemone"),
            "http://localhost:11434"
        );
        assert_eq!(server_origin("https://host?token=secret"), "https://host");
        assert_eq!(
            server_origin("https://host#frag?token=secret"),
            "https://host"
        );
        assert_eq!(server_origin("not a url"), "unknown");
    }
}
