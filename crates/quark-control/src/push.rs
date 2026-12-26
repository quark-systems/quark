//! Notifications on a person's iPhone and iPad (`docs/engine/push.md`).
//!
//! The app registers its push token and a public key with the sign-in it
//! holds. A runtime reads its owner's devices, seals each notification to
//! one device's key and hands it here; this sends it to Apple with the
//! deployment's push key. Quark Cloud never sees what a notification says,
//! and Apple shows "Quark needs you" if the phone can't open it.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use crate::api::{core_caller, session, ApiError, ApiResult};
use crate::{secret, App};

type St = State<std::sync::Arc<App>>;

/// Apple takes at most 4 KB a notification, all of it counted.
const MAX_SEALED: usize = 3500;
const MAX_MESSAGES: usize = 100;
/// Apple refuses provider tokens older than an hour, and new ones made more
/// often than every 20 minutes.
const TOKEN_FOR: Duration = Duration::from_secs(40 * 60);

/// A device as notifications reach it. No `Debug`: the token stays out of logs.
#[derive(Clone)]
pub struct Device {
    pub id: String,
    pub push_token: String,
    pub sandbox: bool,
    pub public_key: String,
}

/// One notification for one device, as its runtime sealed it.
#[derive(Clone, Deserialize)]
pub struct Message {
    /// The device's id.
    pub device: String,
    /// What the device opens, base64url.
    pub sealed: String,
    /// A later message with the same one replaces it on the device.
    #[serde(default)]
    pub collapse: Option<String>,
    #[serde(default)]
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Someone's answer is waited for: shown through Focus.
    Urgent,
    #[default]
    Normal,
    /// Shown without a sound.
    Quiet,
    /// Shows nothing: the app takes away what is no longer true.
    Background,
}

/// What became of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Sent {
    Sent,
    /// The device no longer takes notifications (the app was removed).
    Gone,
    /// Apple didn't take it this time.
    Failed,
}

#[async_trait]
pub trait Push: Send + Sync {
    /// Whether this deployment has a push key.
    fn ready(&self) -> bool;
    async fn send(&self, to: &Device, m: &Message) -> Sent;
}

/// No push key: Quark Cloud works and sends no notifications.
pub struct NotConfigured;

#[async_trait]
impl Push for NotConfigured {
    fn ready(&self) -> bool {
        false
    }
    async fn send(&self, _to: &Device, _m: &Message) -> Sent {
        Sent::Failed
    }
}

/// Apple's push service.
pub struct Apns {
    key: EcdsaKeyPair,
    key_id: String,
    team: String,
    /// The app's bundle id.
    topic: String,
    production: String,
    sandbox: String,
    http: reqwest::Client,
    token: Mutex<Option<(OffsetDateTime, String)>>,
}

impl Apns {
    /// `key` is the .p8 file's text.
    pub fn new(key: &str, key_id: &str, team: &str, topic: &str) -> anyhow::Result<Self> {
        let der: String = key
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("-----"))
            .collect();
        // Neither error names the key's text.
        let der = STANDARD
            .decode(der)
            .map_err(|_| anyhow::anyhow!("the push key is not a .p8 file"))?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der)
            .map_err(|_| anyhow::anyhow!("the push key is not a P-256 private key"))?;
        Ok(Self {
            key,
            key_id: key_id.into(),
            team: team.into(),
            topic: topic.into(),
            production: "https://api.push.apple.com".into(),
            sandbox: "https://api.sandbox.push.apple.com".into(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()?,
            token: Mutex::new(None),
        })
    }

    /// Both of Apple's hosts, for tests.
    pub fn at(mut self, url: &str) -> Self {
        self.production = url.into();
        self.sandbox = url.into();
        self
    }

    fn provider_token(&self, now: OffsetDateTime) -> anyhow::Result<String> {
        let mut held = self.token.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((made, t)) = &*held {
            if now - *made < TOKEN_FOR {
                return Ok(t.clone());
            }
        }
        let part = |v: serde_json::Value| B64.encode(v.to_string());
        let body = format!(
            "{}.{}",
            part(json!({"alg": "ES256", "kid": self.key_id})),
            part(json!({"iss": self.team, "iat": now.unix_timestamp()}))
        );
        let sig = self
            .key
            .sign(&SystemRandom::new(), body.as_bytes())
            .map_err(|_| anyhow::anyhow!("signing for Apple failed"))?;
        let t = format!("{body}.{}", B64.encode(sig.as_ref()));
        *held = Some((now, t.clone()));
        Ok(t)
    }
}

/// What Apple gets: nothing of the notification but how loud it is.
fn payload(m: &Message) -> serde_json::Value {
    if m.kind == Kind::Background {
        return json!({"aps": {"content-available": 1}, "quark": m.sealed});
    }
    let level = match m.kind {
        Kind::Urgent => "time-sensitive",
        Kind::Quiet => "passive",
        _ => "active",
    };
    let mut aps = json!({
        "alert": {"title": "Quark", "body": "Quark needs you"},
        "mutable-content": 1,
        "interruption-level": level,
    });
    if m.kind == Kind::Quiet {
        aps["alert"]["body"] = json!("There is news in Quark");
    } else {
        aps["sound"] = json!("default");
    }
    json!({"aps": aps, "quark": m.sealed})
}

#[async_trait]
impl Push for Apns {
    fn ready(&self) -> bool {
        true
    }

    async fn send(&self, to: &Device, m: &Message) -> Sent {
        let token = match self.provider_token(OffsetDateTime::now_utc()) {
            Ok(t) => t,
            Err(e) => {
                tracing::error!(error = %e, "no notification sent");
                return Sent::Failed;
            }
        };
        let host = if to.sandbox {
            &self.sandbox
        } else {
            &self.production
        };
        let (push_type, priority) = match m.kind {
            Kind::Background => ("background", "5"),
            Kind::Quiet => ("alert", "5"),
            _ => ("alert", "10"),
        };
        // An hour for what is only current now; a day for a question.
        let keep = if m.kind == Kind::Background {
            3600
        } else {
            24 * 3600
        };
        let mut r = self
            .http
            .post(format!("{host}/3/device/{}", to.push_token))
            .bearer_auth(token)
            .header("apns-topic", &self.topic)
            .header("apns-push-type", push_type)
            .header("apns-priority", priority)
            .header(
                "apns-expiration",
                OffsetDateTime::now_utc().unix_timestamp() + keep,
            )
            .json(&payload(m));
        if let Some(c) = &m.collapse {
            r = r.header("apns-collapse-id", c);
        }
        let res = match r.send().await {
            Ok(res) => res,
            Err(e) => {
                // The URL holds the device's token.
                tracing::warn!(device = %to.id, error = %e.without_url(), "Apple's push service didn't answer");
                return Sent::Failed;
            }
        };
        let status = res.status();
        if status.is_success() {
            return Sent::Sent;
        }
        let reason = res
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v["reason"].as_str().map(str::to_string))
            .unwrap_or_default();
        tracing::warn!(device = %to.id, status = status.as_u16(), reason, "Apple refused a notification");
        if status == StatusCode::GONE || reason == "BadDeviceToken" {
            return Sent::Gone;
        }
        if reason == "ExpiredProviderToken" {
            *self.token.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        Sent::Failed
    }
}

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
    let hex = |t: &str| (32..=200).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit());
    if !hex(&r.push_token) {
        return Err(ApiError::bad("push_token: Apple's device token in hex"));
    }
    if B64.decode(&r.public_key).map_or(0, |k| k.len()) != 32 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::signature::{KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
    use axum::routing::post;
    use std::sync::Arc;

    fn key() -> (String, Vec<u8>) {
        let k = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let der = k.to_pkcs8v1().unwrap();
        let _ = k.public_key().as_der();
        (
            format!(
                "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
                STANDARD.encode(der.as_ref())
            ),
            k.public_key().as_ref().to_vec(),
        )
    }

    fn message(kind: Kind) -> Message {
        Message {
            device: "dev_1".into(),
            sealed: "c2VhbGVk".into(),
            collapse: Some("dec_1".into()),
            kind,
        }
    }

    #[test]
    fn apple_learns_only_how_loud_a_notification_is() {
        let p = payload(&message(Kind::Urgent));
        assert_eq!(p["aps"]["interruption-level"], "time-sensitive");
        assert_eq!(p["aps"]["mutable-content"], 1);
        assert_eq!(p["quark"], "c2VhbGVk");
        assert!(payload(&message(Kind::Quiet))["aps"]["sound"].is_null());
        let b = payload(&message(Kind::Background));
        assert_eq!(b["aps"], json!({"content-available": 1}));
    }

    #[test]
    fn a_wrong_key_is_refused_without_quoting_it() {
        let e = Apns::new("hunter2hunter2", "K", "T", "a.b").err().unwrap();
        assert!(!format!("{e:?}").contains("hunter2"));
    }

    #[tokio::test]
    async fn a_notification_goes_to_apple_signed_and_a_removed_app_is_gone() {
        type Seen = Arc<Mutex<Vec<(String, HeaderMap)>>>;
        let seen: Seen = Default::default();
        let s = seen.clone();
        let app = axum::Router::new().route(
            "/3/device/{token}",
            post(move |Path(token): Path<String>, headers: HeaderMap| {
                let s = s.clone();
                async move {
                    s.lock().unwrap().push((token.clone(), headers));
                    match token.as_str() {
                        "aa" => (StatusCode::OK, Json(json!({}))),
                        "bb" => (StatusCode::GONE, Json(json!({"reason": "Unregistered"}))),
                        _ => (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"reason": "TooManyRequests"})),
                        ),
                    }
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let (pem, public) = key();
        let a = Apns::new(&pem, "KEY1", "TEAM1", "systems.quark.ios")
            .unwrap()
            .at(&url);
        let to = |t: &str| Device {
            id: "dev_1".into(),
            push_token: t.into(),
            sandbox: false,
            public_key: String::new(),
        };
        assert_eq!(a.send(&to("aa"), &message(Kind::Urgent)).await, Sent::Sent);
        assert_eq!(a.send(&to("bb"), &message(Kind::Quiet)).await, Sent::Gone);
        assert_eq!(
            a.send(&to("cc"), &message(Kind::Normal)).await,
            Sent::Failed
        );

        let seen = seen.lock().unwrap();
        let h = &seen[0].1;
        assert_eq!(h["apns-topic"], "systems.quark.ios");
        assert_eq!(h["apns-push-type"], "alert");
        assert_eq!(h["apns-priority"], "10");
        assert_eq!(seen[1].1["apns-priority"], "5");
        assert_eq!(h["apns-collapse-id"], "dec_1");
        let jwt = h["authorization"]
            .to_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        // One provider token serves them all: Apple refuses many new ones.
        assert_eq!(seen[1].1["authorization"], h["authorization"]);
        let (body, sig) = jwt.rsplit_once('.').unwrap();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public)
            .verify(body.as_bytes(), &B64.decode(sig).unwrap())
            .unwrap();
    }
}
