//! Notifications on a person's iPhone and iPad (`docs/engine/push.md`).
//!
//! The app registers its push token and a public key with the sign-in it
//! holds. A runtime reads its owner's devices, seals each notification to
//! one device's key and hands it here; this sends it to Apple with the
//! deployment's push key. Quark Cloud never sees what a notification says,
//! and Apple shows "Quark needs you" if the phone can't open it.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use quark_apns::{is_public_key, is_push_token, MAX_SEALED};
pub use quark_apns::{Apns, Device, Kind, Message, NotConfigured, Push, Sent};
use serde::Deserialize;
use serde_json::json;

use crate::api::{core_caller, session, ApiError, ApiResult};
use crate::{secret, App};

type St = State<std::sync::Arc<App>>;

const MAX_MESSAGES: usize = 100;

// ---- the person's devices -----------------------------------------------------

/// A phone asking for notifications.
#[derive(Deserialize)]
pub struct Register {
    /// The sign-in it holds: signing it out ends its notifications.
    refresh_token: String,
    push_token: String,
    #[serde(default)]
    sandbox: bool,
    public_key: String,
}

/// `POST /v1/me/devices`: this sign-in's device gets notifications, or gets
/// them at a new token.
pub async fn register(
    State(app): St,
    headers: HeaderMap,
    Json(r): Json<Register>,
) -> ApiResult<Json<serde_json::Value>> {
    let who = session(&app, &headers)?;
    if !is_push_token(&r.push_token) {
        return Err(ApiError::bad("push_token: Apple's device token in hex"));
    }
    if !is_public_key(&r.public_key) {
        return Err(ApiError::bad("public_key: an X25519 public key, base64url"));
    }
    let id = app
        .db
        .register_device(
            &who.sub,
            &secret::hash(&r.refresh_token),
            &r.push_token.to_ascii_lowercase(),
            r.sandbox,
            &r.public_key,
        )
        .await?
        .ok_or_else(|| ApiError::unauthorized("unknown or expired refresh token"))?;
    Ok(Json(json!({"id": id, "notifications": app.push.ready()})))
}

/// `DELETE /v1/me/devices/{id}`: no more notifications there; the sign-in stays.
pub async fn forget(
    State(app): St,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let who = session(&app, &headers)?;
    if app.db.forget_device(&who.sub, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("device"))
    }
}

// ---- the runtime --------------------------------------------------------------

/// The devices of a runtime's owner, while they are a member of its org.
async fn owners_devices(app: &App, headers: &HeaderMap, dp: &str) -> ApiResult<Vec<Device>> {
    let d = core_caller(app, headers, dp).await?;
    let Some(owner) = d.created_by.as_deref() else {
        return Ok(Vec::new());
    };
    if !app.push.ready() || app.db.role_in(&d.org_id, owner).await?.is_none() {
        return Ok(Vec::new());
    }
    Ok(app.db.devices_of(owner).await?)
}

/// `GET /v1/data-planes/{dp}/devices`: whom a runtime may seal notifications to.
pub async fn core_devices(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let devices: Vec<_> = owners_devices(&app, &headers, &dp)
        .await?
        .into_iter()
        .map(|d| json!({"id": d.id, "public_key": d.public_key}))
        .collect();
    Ok(Json(json!({"devices": devices})))
}

#[derive(Deserialize)]
pub struct Messages {
    messages: Vec<Message>,
}

/// `POST /v1/data-planes/{dp}/push`: sends sealed notifications, and says what
/// became of each, in order.
pub async fn core_push(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
    Json(b): Json<Messages>,
) -> ApiResult<Json<serde_json::Value>> {
    let devices = owners_devices(&app, &headers, &dp).await?;
    let id_ok =
        |c: &String| !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_graphic());
    let ok = |m: &Message| {
        !m.sealed.is_empty()
            && m.sealed.len() <= MAX_SEALED
            && m.sealed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && m.collapse.as_ref().is_none_or(id_ok)
    };
    if b.messages.len() > MAX_MESSAGES || !b.messages.iter().all(ok) {
        return Err(ApiError::bad(
            "messages: at most 100, each sealed to at most 3500 base64url characters",
        ));
    }
    let mut results = Vec::with_capacity(b.messages.len());
    for m in &b.messages {
        let Some(d) = devices.iter().find(|d| d.id == m.device) else {
            results.push(Sent::Gone);
            continue;
        };
        let sent = app.push.send(d, m).await;
        if sent == Sent::Gone {
            app.db.drop_device(&d.id, &d.push_token).await?;
        }
        results.push(sent);
    }
    Ok(Json(json!({"results": results})))
}
