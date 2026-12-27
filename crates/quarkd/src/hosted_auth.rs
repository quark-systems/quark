//! Who may call the hosted listener (`--hosted-listen`).
//!
//! The hosted listener serves the web app and the browser `/v1` API on a
//! non-loopback address, so something must stand between it and the network.
//! A hosted quarkd says which of these that is:
//!
//! - **An OIDC check** (`--hosted-oidc-issuer` and `--hosted-oidc-audience`):
//!   every request must carry an ID token from that issuer, for that audience,
//!   usually forwarded by the sign-in proxy in front (oauth2-proxy's
//!   `pass_authorization_header` sends `Authorization: Bearer <id_token>`).
//!   quarkd checks the signature against the issuer's published keys, the
//!   issuer, the audience and the expiry, and with `--hosted-oidc-email` also
//!   that the token belongs to one of those people. The token header is
//!   removed before the request reaches the API.
//! - **A trusted gateway** (`--hosted-trust-gateway`): the operator states that
//!   a gateway already checks every caller and that nothing else can reach
//!   the listener (for example quark8s, whose gateway verifies the ID token
//!   and strips it, and whose network policy only lets the router in).
//!
//! With neither, each device signs in for itself with a code
//! ([`crate::pairing`]): the default, and what a person's own Quark uses.
//! `--hosted-allow-anyone-unsafe` is the explicit override that checks
//! nobody, with a warning at every start: whoever can reach the listener,
//! loopback included, then has the web app and the browser `/v1` API,
//! terminals too. A hosted core (`--role core`) uses none of these: its
//! hosted listener is behind the control plane's token gate.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use axum::extract::Request;
use axum::http::{header, HeaderName, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use quark_systems::{ErrorBody, ErrorDetail};
use serde::Deserialize;
use tokio::sync::RwLock;

use crate::pairing::Pairing;

/// How long an unknown `kid` waits before the keys are fetched again.
const REFETCH_AFTER: Duration = Duration::from_secs(60);
/// Clock skew allowed on `exp` and `nbf`.
const LEEWAY_SECS: u64 = 60;

/// How the hosted listener checks its callers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HostedAuth {
    /// Nothing configured: devices pair with a code ([`crate::pairing`]).
    #[default]
    Paired,
    /// `--hosted-allow-anyone-unsafe`: nobody is checked.
    Open,
    /// A gateway in front checks every caller (`--hosted-trust-gateway`).
    TrustGateway,
    /// quarkd checks an OIDC ID token on every request.
    Oidc(OidcConfig),
}

/// The ID tokens the hosted listener accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcConfig {
    /// `iss`, and where `/.well-known/openid-configuration` is found.
    pub issuer: String,
    /// Accepted `aud` values (the sign-in proxy's client id).
    pub audience: Vec<String>,
    /// The header carrying the token: `authorization` takes `Bearer <token>`,
    /// any other header the bare token.
    pub header: String,
    /// When set, the token's `email` must be one of these (case ignored).
    pub emails: Vec<String>,
}

impl HostedAuth {
    /// Builds the setting from the command line, refusing contradictions.
    pub fn from_args(
        trust_gateway: bool,
        issuer: Option<String>,
        audience: Vec<String>,
        header: Option<String>,
        emails: Vec<String>,
    ) -> Result<Self> {
        let issuer = issuer.map(|s| s.trim().trim_end_matches('/').to_owned());
        let audience: Vec<String> = audience
            .into_iter()
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty())
            .collect();
        let emails: Vec<String> = emails
            .into_iter()
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        match (trust_gateway, issuer.filter(|s| !s.is_empty())) {
            (true, Some(_)) => bail!(
                "--hosted-trust-gateway and --hosted-oidc-issuer contradict each other; pick one"
            ),
            (true, None) => {
                if !audience.is_empty() || !emails.is_empty() {
                    bail!(
                        "--hosted-oidc-audience and --hosted-oidc-email need --hosted-oidc-issuer"
                    );
                }
                Ok(Self::TrustGateway)
            }
            (false, Some(issuer)) => {
                if !issuer.starts_with("https://") && !issuer.starts_with("http://") {
                    bail!("--hosted-oidc-issuer must be an http(s) URL");
                }
                if audience.is_empty() {
                    bail!("--hosted-oidc-issuer needs --hosted-oidc-audience (the sign-in proxy's client id)");
                }
                let header = header
                    .map(|h| h.trim().to_ascii_lowercase())
                    .filter(|h| !h.is_empty())
                    .unwrap_or_else(|| "authorization".into());
                HeaderName::from_bytes(header.as_bytes()).with_context(|| {
                    format!("--hosted-oidc-header {header:?} is not a header name")
                })?;
                Ok(Self::Oidc(OidcConfig {
                    issuer,
                    audience,
                    header,
                    emails,
                }))
            }
            (false, None) => {
                if !audience.is_empty() || !emails.is_empty() || header.is_some() {
                    bail!("--hosted-oidc-audience, --hosted-oidc-header and --hosted-oidc-email need --hosted-oidc-issuer");
                }
                Ok(Self::Paired)
            }
        }
    }

    /// Checks nobody when `unsafe_open` (`--hosted-allow-anyone-unsafe`) is
    /// set and no other check was chosen: one that was stays in force.
    pub fn or_open(self, unsafe_open: bool) -> Self {
        match self {
            Self::Paired if unsafe_open => Self::Open,
            other => other,
        }
    }

    /// Wraps the hosted router with the check, logging what it is. `pairing`
    /// is what [`Self::Paired`] checks with; without it nobody gets in.
    pub fn apply(&self, router: Router, pairing: Option<Arc<Pairing>>) -> Router {
        match self {
            Self::Paired => {
                tracing::info!(
                    "each device signs in to the hosted listener with a code (quarkd pair)"
                );
                router.layer(middleware::from_fn(move |req: Request, next: Next| {
                    let pairing = pairing.clone();
                    async move {
                        match pairing {
                            Some(p) => crate::pairing::gate(p, req, next).await,
                            None => unauthorized("pairing_required", "pairing is not set up"),
                        }
                    }
                }))
            }
            Self::Open => {
                tracing::warn!(
                    "the hosted listener checks no caller (--hosted-allow-anyone-unsafe): \
                     anyone who can reach it can use the web app and the browser /v1 API, \
                     terminals included; secrets stay refused. Without the flag each \
                     device signs in with a code"
                );
                router
            }
            Self::TrustGateway => {
                tracing::info!("hosted listener trusts the gateway in front to check callers");
                router
            }
            Self::Oidc(config) => {
                tracing::info!(issuer = %config.issuer, header = %config.header, "hosted listener checks OIDC ID tokens");
                let verifier = Arc::new(OidcVerifier::new(config.clone()));
                router.layer(middleware::from_fn(move |req: Request, next: Next| {
                    let verifier = verifier.clone();
                    async move { check(req, next, &verifier).await }
                }))
            }
        }
    }
}

async fn check(mut req: Request, next: Next, verifier: &OidcVerifier) -> Response {
    // A tracker's webhook carries its own signature, not a sign-in.
    if req.method() == axum::http::Method::POST
        && req.uri().path().starts_with(crate::api::ISSUE_HOOK_PATH)
    {
        return next.run(req).await;
    }
    let name =
        HeaderName::from_bytes(verifier.config.header.as_bytes()).expect("checked when parsed");
    let raw = req
        .headers()
        .get(&name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    let token = if name == header::AUTHORIZATION {
        raw.strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .unwrap_or("")
            .trim()
    } else {
        raw
    };
    if token.is_empty() {
        return unauthorized("token_missing", "a signed-in ID token is required");
    }
    match verifier.verify(token).await {
        Ok(()) => {
            req.headers_mut().remove(&name);
            next.run(req).await
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), path = %req.uri().path(), "rejected hosted request");
            unauthorized("token_invalid", "the ID token was not accepted")
        }
    }
}

fn unauthorized(code: &str, message: &str) -> Response {
    let body = ErrorBody {
        error: ErrorDetail {
            code: code.into(),
            message: message.into(),
        },
    };
    (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response()
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}

#[derive(Deserialize)]
struct IdClaims {
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
}

struct Keys {
    set: JwkSet,
    fetched: Option<Instant>,
}

/// Checks ID tokens against an issuer's published keys, fetched lazily and
/// again (at most once a minute) when a token names a key not seen yet.
pub struct OidcVerifier {
    config: OidcConfig,
    http: reqwest::Client,
    keys: RwLock<Keys>,
}

impl OidcVerifier {
    pub fn new(config: OidcConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("reqwest client"),
            keys: RwLock::new(Keys {
                set: JwkSet { keys: Vec::new() },
                fetched: None,
            }),
        }
    }

    /// Accepts the token, or says why not.
    pub async fn verify(&self, token: &str) -> Result<()> {
        let head = decode_header(token).context("not a JWT")?;
        let kid = head.kid.clone().context("token names no key (kid)")?;
        let key = match self.key(&kid).await {
            Some(key) => key,
            None => {
                self.refresh().await?;
                self.key(&kid).await.context("unknown signing key")?
            }
        };
        if !matches!(
            head.alg,
            Algorithm::RS256
                | Algorithm::RS384
                | Algorithm::RS512
                | Algorithm::PS256
                | Algorithm::PS384
                | Algorithm::PS512
                | Algorithm::ES256
                | Algorithm::ES384
                | Algorithm::EdDSA
        ) {
            bail!("algorithm {:?} not accepted", head.alg);
        }
        let mut v = Validation::new(head.alg);
        v.leeway = LEEWAY_SECS;
        v.validate_nbf = true;
        v.set_issuer(&[self.config.issuer.as_str()]);
        v.set_audience(&self.config.audience);
        v.set_required_spec_claims(&["exp", "iss", "aud"]);
        let claims = decode::<IdClaims>(token, &key, &v)
            .context("token rejected")?
            .claims;
        if !self.config.emails.is_empty() {
            let email = claims
                .email
                .as_deref()
                .map(str::to_ascii_lowercase)
                .context("token has no email")?;
            if claims.email_verified == Some(false) {
                bail!("token email is not verified");
            }
            if !self.config.emails.contains(&email) {
                bail!("{email} may not use this workspace");
            }
        }
        Ok(())
    }

    async fn key(&self, kid: &str) -> Option<DecodingKey> {
        let keys = self.keys.read().await;
        let jwk = keys.set.find(kid)?;
        DecodingKey::from_jwk(jwk).ok()
    }

    async fn refresh(&self) -> Result<()> {
        let mut keys = self.keys.write().await;
        if keys.fetched.is_some_and(|at| at.elapsed() < REFETCH_AFTER) {
            return Ok(());
        }
        // Count a failed fetch too, so a broken issuer isn't hammered.
        keys.fetched = Some(Instant::now());
        let url = format!("{}/.well-known/openid-configuration", self.config.issuer);
        let discovery: Discovery = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("fetching {url}"))?
            .json()
            .await
            .with_context(|| format!("reading {url}"))?;
        if discovery.issuer.trim_end_matches('/') != self.config.issuer {
            bail!(
                "issuer {} publishes a different issuer ({})",
                self.config.issuer,
                discovery.issuer
            );
        }
        let set: JwkSet = self
            .http
            .get(&discovery.jwks_uri)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("fetching {}", discovery.jwks_uri))?
            .json()
            .await
            .with_context(|| format!("reading {}", discovery.jwks_uri))?;
        let kids: BTreeSet<_> = set
            .keys
            .iter()
            .filter_map(|k| k.common.key_id.clone())
            .collect();
        tracing::debug!(?kids, "fetched hosted OIDC keys");
        keys.set = set;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_override_opens_only_what_nothing_else_checks() {
        assert_eq!(HostedAuth::Paired.or_open(false), HostedAuth::Paired);
        assert_eq!(HostedAuth::Paired.or_open(true), HostedAuth::Open);
        assert_eq!(
            HostedAuth::TrustGateway.or_open(true),
            HostedAuth::TrustGateway
        );
    }

    #[test]
    fn settings_refuse_contradictions() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            HostedAuth::from_args(false, None, vec![], None, vec![]).unwrap(),
            HostedAuth::Paired
        );
        assert_eq!(
            HostedAuth::from_args(true, None, vec![], None, vec![]).unwrap(),
            HostedAuth::TrustGateway
        );
        assert!(HostedAuth::from_args(
            true,
            Some("https://id.example".into()),
            s(&["a"]),
            None,
            vec![]
        )
        .is_err());
        assert!(HostedAuth::from_args(
            false,
            Some("https://id.example".into()),
            vec![],
            None,
            vec![]
        )
        .is_err());
        assert!(HostedAuth::from_args(false, None, s(&["a"]), None, vec![]).is_err());
        assert!(
            HostedAuth::from_args(false, Some("id.example".into()), s(&["a"]), None, vec![])
                .is_err()
        );
        let HostedAuth::Oidc(c) = HostedAuth::from_args(
            false,
            Some("https://id.example/".into()),
            s(&["quark"]),
            Some("X-Forwarded-Id-Token".into()),
            s(&["Dana@Example.com"]),
        )
        .unwrap() else {
            panic!("expected oidc")
        };
        assert_eq!(c.issuer, "https://id.example");
        assert_eq!(c.header, "x-forwarded-id-token");
        assert_eq!(c.emails, ["dana@example.com"]);
    }
}
