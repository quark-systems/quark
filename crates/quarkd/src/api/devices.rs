//! The iPhones and iPads this quarkd notifies itself (`docs/engine/push.md`).

use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{ErrorBody, NotifiedDevices, RegisterDevice, RegisteredDevice};

use super::{db, ApiError, AppState};
use crate::pairing::Access;

/// Notify this device from now on, or at its new token. Safe to repeat.
#[utoipa::path(
    post,
    path = "/v1/devices",
    tag = "daemon",
    request_body = RegisterDevice,
    responses(
        (status = 200, body = RegisteredDevice),
        (status = 400, body = ErrorBody)
    )
)]
pub async fn register(
    State(state): State<AppState>,
    access: Option<Extension<Access>>,
    Json(input): Json<RegisterDevice>,
) -> Result<Json<RegisteredDevice>, ApiError> {
    if !quark_apns::is_push_token(&input.push_token) {
        return Err(ApiError::invalid("push_token: Apple's device token in hex"));
    }
    if !quark_apns::is_public_key(&input.public_key) {
        return Err(ApiError::invalid(
            "public_key: an X25519 public key, base64url",
        ));
    }
    let id = if state.pushes {
        let paired = access.map(|Extension(a)| a.device);
        Some(
            db(&state, move |s| {
                s.register_device(&input, paired.as_deref())
            })
            .await?,
        )
    } else {
        None
    };
    Ok(Json(RegisteredDevice {
        notifications: id.is_some(),
        id,
    }))
}

/// The devices this quarkd notifies.
#[utoipa::path(
    get,
    path = "/v1/devices",
    tag = "daemon",
    responses((status = 200, body = NotifiedDevices))
)]
pub async fn list(State(state): State<AppState>) -> Result<Json<NotifiedDevices>, ApiError> {
    let devices = db(&state, |s| s.list_devices()).await?;
    Ok(Json(NotifiedDevices { devices }))
}

/// Send a device no more notifications, until its app registers again.
#[utoipa::path(
    delete,
    path = "/v1/devices/{id}",
    tag = "daemon",
    params(("id" = String, Path, description = "The device's id")),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn forget(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if db(&state, move |s| s.forget_device(&id)).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(register, list, forget))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{delete, post};
    axum::Router::new()
        .route("/v1/devices", post(register).get(list))
        .route("/v1/devices/{id}", delete(forget))
}
