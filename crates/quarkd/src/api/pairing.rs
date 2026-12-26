//! `/v1/paired-devices`: the devices signed in to this Quark over a network, and
//! the codes new ones sign in with ([`crate::pairing`]).

use std::sync::Arc;

use axum::extract::{Extension, Path};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_systems::{
    DeviceCode, DeviceKind, DeviceSignIn, ErrorBody, PairDevice, PairedDevice, QrCode,
};

use super::{ApiError, AppState};
use crate::pairing::{pair_link, set_cookie, Access, PairError, Pairing};
use crate::runtime::DaemonRuntime;
use crate::store::pairing::DeviceRow;

const NAME_MAX: usize = 80;

impl From<PairError> for ApiError {
    fn from(e: PairError) -> Self {
        match e {
            PairError::WrongCode => ApiError::new(
                StatusCode::BAD_REQUEST,
                "wrong_code",
                "that code doesn't work: it was used, ran out, or was mistyped",
            ),
            PairError::TooMany => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_codes",
                "too many wrong codes; wait a minute and try again",
            ),
            PairError::Internal(m) => {
                tracing::error!(error = %m, "device store");
                ApiError::internal("internal store error")
            }
        }
    }
}

fn pairing(rt: &DaemonRuntime) -> Result<&Arc<Pairing>, ApiError> {
    rt.pairing.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "pairing_off",
            "devices don't sign in to this Quark with a code: it has no hosted listener, or \
             something else checks who calls it",
        )
    })
}

fn kind_name(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Phone => "phone",
        DeviceKind::Tablet => "tablet",
        DeviceKind::Desktop => "desktop",
        DeviceKind::Cli => "cli",
        DeviceKind::Browser => "browser",
    }
}

fn view(d: DeviceRow, current: Option<&str>) -> PairedDevice {
    PairedDevice {
        current: current == Some(d.id.as_str()),
        kind: match d.kind.as_str() {
            "phone" => DeviceKind::Phone,
            "tablet" => DeviceKind::Tablet,
            "desktop" => DeviceKind::Desktop,
            "cli" => DeviceKind::Cli,
            _ => DeviceKind::Browser,
        },
        id: d.id,
        name: d.name,
        paired_at: d.paired_at,
        last_seen_at: d.last_seen_at,
    }
}

/// Every device signed in to this Quark, the latest used first.
#[utoipa::path(
    get,
    path = "/v1/paired-devices",
    tag = "paired-devices",
    responses(
        (status = 200, body = Vec<PairedDevice>),
        (status = 409, description = "Devices don't sign in to this Quark with a code", body = ErrorBody)
    )
)]
pub async fn list(
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    access: Option<Extension<Access>>,
) -> Result<Json<Vec<PairedDevice>>, ApiError> {
    let current = access.as_ref().map(|a| a.device.as_str());
    let rows = pairing(&rt)?.devices().await?;
    Ok(Json(rows.into_iter().map(|d| view(d, current)).collect()))
}

/// A new code, good once for ten minutes, for one more device to sign in.
#[utoipa::path(
    post,
    path = "/v1/paired-devices/codes",
    tag = "paired-devices",
    responses(
        (status = 201, body = DeviceCode),
        (status = 409, description = "Devices don't sign in to this Quark with a code", body = ErrorBody)
    )
)]
pub async fn new_code(Extension(rt): Extension<Arc<DaemonRuntime>>) -> Result<Response, ApiError> {
    let pairing = pairing(&rt)?;
    let address = pairing.address().await;
    let (code, expires_at) = pairing.new_code().await?;
    let link = address.as_deref().map(|a| pair_link(a, &code));
    let answer = DeviceCode {
        qr: link.as_deref().and_then(qr),
        code,
        expires_at,
        address,
        link,
    };
    Ok(no_store((StatusCode::CREATED, Json(answer))))
}

/// Sign this device in with a code. The one call that needs no sign-in.
///
/// The answer holds the device's token, except for a `browser`, which gets
/// it as a cookie its page can't read.
#[utoipa::path(
    post,
    path = "/v1/paired-devices/pair",
    tag = "paired-devices",
    request_body = PairDevice,
    responses(
        (status = 201, body = DeviceSignIn),
        (status = 400, description = "`wrong_code`: the code is unknown, used or out of time", body = ErrorBody),
        (status = 409, description = "Devices don't sign in to this Quark with a code", body = ErrorBody),
        (status = 429, description = "Too many wrong codes lately", body = ErrorBody)
    )
)]
pub async fn pair(
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    headers: HeaderMap,
    Json(input): Json<PairDevice>,
) -> Result<Response, ApiError> {
    let pairing = pairing(&rt)?;
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(ApiError::invalid(format!(
            "name must be 1 to {NAME_MAX} characters"
        )));
    }
    let (row, token) = pairing
        .pair(&input.code, name, kind_name(input.kind))
        .await?;
    let browser = input.kind == DeviceKind::Browser;
    let cookie = browser.then(|| set_cookie(pairing, Some(&token), is_https(&headers)));
    let id = row.id.clone();
    let mut res = no_store((
        StatusCode::CREATED,
        Json(DeviceSignIn {
            device: view(row, Some(&id)),
            token: (!browser).then_some(token),
        }),
    ));
    if let Some(c) = cookie {
        res.headers_mut().insert(header::SET_COOKIE, c);
    }
    Ok(res)
}

/// End a device's sign-in, by its id or `current` for the one asking. What
/// it holds open closes, and its next call is refused.
#[utoipa::path(
    delete,
    path = "/v1/paired-devices/{id}",
    tag = "paired-devices",
    params(("id" = String, Path, description = "Device id, or `current`")),
    responses(
        (status = 204, description = "Ended"),
        (status = 404, body = ErrorBody),
        (status = 409, description = "Devices don't sign in to this Quark with a code", body = ErrorBody)
    )
)]
pub async fn end(
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    access: Option<Extension<Access>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let pairing = pairing(&rt)?;
    let current = access.map(|Extension(a)| a.device);
    let id = match (id.as_str(), &current) {
        ("current", Some(c)) => c.clone(),
        _ => id,
    };
    if !pairing.end(&id).await? {
        return Err(ApiError::not_found());
    }
    let mut res = StatusCode::NO_CONTENT.into_response();
    if current == Some(id) {
        res.headers_mut().insert(
            header::SET_COOKIE,
            set_cookie(pairing, None, is_https(&headers)),
        );
    }
    Ok(res)
}

/// Whether the browser reached this over https, as the proxy that ended it
/// (such as `tailscale serve`) says. Wrong only marks the caller's own cookie.
fn is_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"https"))
}

fn no_store(res: impl IntoResponse) -> Response {
    let mut res = res.into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// `text` as a QR code's dark squares, one run of them per subpath.
fn qr(text: &str) -> Option<QrCode> {
    let code = qrcode::QrCode::new(text).ok()?;
    let size = code.width();
    let mut path = String::new();
    for (y, row) in code.to_colors().chunks(size).enumerate() {
        let mut x = 0;
        while x < size {
            let run = row[x..]
                .iter()
                .take_while(|c| **c == qrcode::Color::Dark)
                .count();
            if run > 0 {
                path.push_str(&format!("M{x} {y}h{run}v1h-{run}z"));
            }
            x += run.max(1);
        }
    }
    Some(QrCode {
        size: size as u32,
        path,
    })
}

/// This module's endpoints, merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(list, new_code, pair, end))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{delete, get, post};
    axum::Router::new()
        .route("/v1/paired-devices", get(list))
        .route("/v1/paired-devices/codes", post(new_code))
        .route("/v1/paired-devices/pair", post(pair))
        .route("/v1/paired-devices/{id}", delete(end))
}
