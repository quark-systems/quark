//! Who may call the hosted listener (`--hosted-listen`).
//!
//! The hosted listener serves the web app and the browser `/v1` API on a
//! non-loopback address, so something must stand between it and the network.
//! A hosted quarkd says which of two things that is:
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
//! With neither, quarkd refuses to start: the hosted listener would serve
//! the web app and the browser `/v1` API — terminals included — to anyone
//! who can reach it. `--hosted-allow-anyone-unsafe` is the explicit
//! override that starts as before, with a warning at every start. A
//! loopback bind is no exception: loopback is per-machine, not per-user,
//! so other users of the machine, and any reverse proxy, port-forward or
//! tunnel that reaches `127.0.0.1`, can call it just as well. A hosted
//! core (`--role core`) is exempt: its hosted listener is behind the
//! control plane's token gate, not this one.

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

/// How long an unknown `kid` waits before the keys are fetched again.
const REFETCH_AFTER: Duration = Duration::from_secs(60);
/// Clock skew allowed on `exp` and `nbf`.
const LEEWAY_SECS: u64 = 60;

/// How the hosted listener checks its callers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HostedAuth {
    /// Nothing configured: refused at start unless the explicit unsafe
    /// override is set, in which case `apply` warns on every start.
    #[default]
    Unset,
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
                Ok(Self::Unset)
            }
        }
    }

    /// Refuses a hosted listener with no caller check. Pure, so it can run
    /// before anything is opened, changed or recovered — the binary calls
    /// it before the gh wrapper, logging and `serve`, and `serve` calls it
    /// again first — and before any listener, database, migration or
    /// worker is touched. A refusal therefore leaves running workers (which
    /// live outside quarkd) and the home exactly as they were.
    ///
    /// `is_core` is `--role core`: a hosted core's listener is wrapped by
    /// the control plane's token gate (`remote_core::hosted_core_router`),
    /// so it has its own caller check. `allow_anyone_unsafe` is the
    /// explicit `--hosted-allow-anyone-unsafe` override; it does not
    /// switch on anything else, and a caller check set alongside it still
    /// stays in force (this function only refuses `Unset`).
    pub fn startup_check(
        &self,
        hosted_listen: Option<std::net::SocketAddr>,
        is_core: bool,
        allow_anyone_unsafe: bool,
    ) -> Result<()> {
        if hosted_listen.is_none() || is_core || allow_anyone_unsafe {
            return Ok(());
        }
        if matches!(self, Self::Unset) {
            bail!(
                "refusing to start: --hosted-listen {} checks no caller, so anyone who \
                 can reach it could use the web app and the browser /v1 API, terminals \
                 included (secrets stay refused). A loopback address does not help: \
                 other users of the machine and any reverse proxy or tunnel reaching \
                 127.0.0.1 can call it too. Start quarkd with \
                 --hosted-oidc-issuer/--hosted-oidc-audience to check an OIDC ID token, \
                 or with --hosted-trust-gateway only behind a gateway that checks \
                 every caller and that nothing else can reach, or with \
                 --hosted-allow-anyone-unsafe (QUARKD_HOSTED_ALLOW_ANYONE_UNSAFE) to \
                 start open anyway",
                hosted_listen.unwrap()
            );
        }
        Ok(())
    }

    /// Wraps the hosted router with the check, logging what it is.
    pub fn apply(&self, router: Router) -> Router {
        match self {
            Self::Unset => {
                // Only reachable with --hosted-allow-anyone-unsafe (startup_check
                // refuses Unset otherwise): warn at every start.
                tracing::warn!(
                    "the hosted listener checks no caller (--hosted-allow-anyone-unsafe): \
                     anyone who can reach it can use the web app and the browser /v1 API, \
                     terminals included; secrets stay refused. Add \
                     --hosted-oidc-issuer/--hosted-oidc-audience or \
                     --hosted-trust-gateway to check callers"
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
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    #[test]
    fn startup_check_refuses_unchecked_hosted_listen_any_address() {
        let unset = HostedAuth::Unset;
        // Non-loopback and loopback alike: loopback is per-machine, not
        // per-user, so it is not a caller check.
        for addr in [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 8080),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8082),
        ] {
            let err = unset.startup_check(Some(addr), false, false).unwrap_err();
            let msg = format!("{err:#}");
            assert!(msg.contains("refusing to start"), "{msg}");
            assert!(msg.contains("--hosted-oidc-issuer"), "{msg}");
            assert!(msg.contains("--hosted-trust-gateway"), "{msg}");
            assert!(msg.contains("--hosted-allow-anyone-unsafe"), "{msg}");
            assert!(msg.contains("terminals"), "{msg}");
            assert!(msg.contains("secrets stay refused"), "{msg}");
        }
    }

    #[test]
    fn startup_check_allows_checks_override_cores_and_no_listener() {
        let addr = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8082));
        // The unsafe override starts as before.
        assert!(HostedAuth::Unset.startup_check(addr, false, true).is_ok());
        // A caller check alongside the override still starts (and stays in force).
        assert!(HostedAuth::TrustGateway
            .startup_check(addr, false, true)
            .is_ok());
        assert!(HostedAuth::TrustGateway
            .startup_check(addr, false, false)
            .is_ok());
        // A hosted core's own token gate is its caller check.
        assert!(HostedAuth::Unset.startup_check(addr, true, false).is_ok());
        // No hosted listener, no gate.
        assert!(HostedAuth::Unset.startup_check(None, false, false).is_ok());
    }

    #[test]
    fn settings_refuse_contradictions() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            HostedAuth::from_args(false, None, vec![], None, vec![]).unwrap(),
            HostedAuth::Unset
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
