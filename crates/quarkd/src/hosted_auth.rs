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
    pub fn apply(
        &self,
        router: Router,
        pairing: Option<Arc<Pairing>>,
        store: Option<Arc<crate::store::Store>>,
    ) -> Router {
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
                let verifier = Arc::new(OidcVerifier::with_store(
                    config.clone(),
                    crate::audit_signin::AuditTracker::with_clock(
                        store,
                        Arc::new(crate::audit_signin::SystemClock),
                    ),
                ));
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
        // A first page load (a GET for a non-/v1 path) is sent on to
        // the sign-in page; it gets its own refusal kind.
        let kind = if req.method() == axum::http::Method::GET
            && !(req.uri().path() == "/v1" || req.uri().path().starts_with("/v1/"))
        {
            crate::audit_signin::REFUSAL_OIDC_PAGE
        } else {
            crate::audit_signin::REFUSAL_OIDC_MISSING
        };
        verifier.audit.refuse(kind);
        return unauthorized("token_missing", "a signed-in ID token is required");
    }
    match verifier.verify_inner(token).await {
        Ok(person) => {
            if let Some(person) = person.clone() {
                verifier.audit.observe_person(&person);
            }
            req.headers_mut().remove(&name);
            if let Some(person) = person {
                req.extensions_mut().insert(person);
            }
            next.run(req).await
        }
        Err(VerifyFailure::NotAllowed(reason)) => {
            verifier
                .audit
                .refuse(crate::audit_signin::REFUSAL_OIDC_NOT_ALLOWED);
            let why = match reason {
                NotAllowedReason::NoEmail => "token has no email",
                NotAllowedReason::Unverified => "token email is not verified",
                NotAllowedReason::NotListed => "token email is not on the list",
            };
            tracing::warn!(path = %req.uri().path(), why, "rejected hosted request: email may not use this workspace");
            unauthorized("token_invalid", "the ID token was not accepted")
        }
        Err(VerifyFailure::KeysUnavailable(error)) => {
            verifier
                .audit
                .refuse(crate::audit_signin::REFUSAL_OIDC_KEYS_UNAVAILABLE);
            match error {
                Some(e) => {
                    tracing::warn!(error = %format!("{e:#}"), path = %req.uri().path(), "rejected hosted request: issuer keys unavailable")
                }
                None => {
                    tracing::warn!(path = %req.uri().path(), "rejected hosted request: issuer keys unavailable (last fetch failed)")
                }
            }
            unauthorized("token_invalid", "the ID token was not accepted")
        }
        Err(VerifyFailure::Other(e)) => {
            verifier
                .audit
                .refuse(crate::audit_signin::REFUSAL_OIDC_INVALID);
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
    iss: Option<String>,
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
}

struct Keys {
    set: JwkSet,
    fetched: Option<Instant>,
    /// The last fetch that was really tried failed. While true, an
    /// unknown key means the sign-in service is down, not a bad
    /// token; the throttle keeps one failed fetch from hammering it.
    fetch_failed: bool,
}

/// Checks ID tokens against an issuer's published keys, fetched lazily and
/// again (at most once a minute) when a token names a key not seen yet.
pub struct OidcVerifier {
    config: OidcConfig,
    http: reqwest::Client,
    keys: RwLock<Keys>,
    audit: Arc<crate::audit_signin::AuditTracker>,
}

/// Why [`OidcVerifier::verify_inner`] refused a token, typed so the
/// gate can count a not-allowed email and unavailable keys apart from
/// an invalid proof.
/// Why a verified OIDC token may not use this workspace. Fixed
/// reasons only: never the email itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotAllowedReason {
    NoEmail,
    Unverified,
    NotListed,
}

pub enum VerifyFailure {
    /// The token verified, but its email may not use this workspace.
    NotAllowed(NotAllowedReason),
    /// The issuer's keys could not be fetched, so it was not checked.
    /// The error is `Some` when a fetch was really tried, `None`
    /// when the throttle remembered the last failure.
    KeysUnavailable(Option<anyhow::Error>),
    /// Anything else: malformed, wrong signature, issuer, audience,
    /// expired, and so on.
    Other(anyhow::Error),
}

impl OidcVerifier {
    pub fn new(config: OidcConfig) -> Self {
        Self::with_store(config, crate::audit_signin::AuditTracker::without_store())
    }

    pub fn with_store(config: OidcConfig, audit: Arc<crate::audit_signin::AuditTracker>) -> Self {
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("reqwest client"),
            keys: RwLock::new(Keys {
                set: JwkSet { keys: Vec::new() },
                fetched: None,
                fetch_failed: false,
            }),
            audit,
        }
    }

    /// Accepts the token, or says why not. On success, the verified
    /// person, or `None` when the token carries no `sub`: a token
    /// without one still gets in, as before, but names no one. Only
    /// verified claims are used, never a header.
    pub async fn verify(&self, token: &str) -> Result<Option<crate::person::Person>> {
        match self.verify_inner(token).await {
            Ok(person) => Ok(person),
            Err(VerifyFailure::NotAllowed(_)) => {
                bail!("token email may not use this workspace")
            }
            Err(VerifyFailure::KeysUnavailable(_)) => {
                bail!("issuer keys unavailable")
            }
            Err(VerifyFailure::Other(e)) => Err(e),
        }
    }

    /// [`verify`](Self::verify) with a typed refusal, so the gate can
    /// tell a not-allowed email and unavailable keys from an invalid
    /// proof without reading error text.
    pub async fn verify_inner(
        &self,
        token: &str,
    ) -> std::result::Result<Option<crate::person::Person>, VerifyFailure> {
        let head = match decode_header(token) {
            Ok(head) => head,
            Err(e) => {
                return Err(VerifyFailure::Other(
                    anyhow::Error::new(e).context("not a JWT"),
                ))
            }
        };
        let kid = head
            .kid
            .clone()
            .ok_or_else(|| VerifyFailure::Other(anyhow::anyhow!("token names no key (kid)")))?;
        let key = match self.key(&kid).await {
            Some(key) => key,
            None => match self.refresh().await {
                Err(e) => return Err(VerifyFailure::KeysUnavailable(Some(e))),
                Ok(()) => {
                    // A throttled refresh returns Ok without fetching;
                    // remember whether the last real fetch failed.
                    if self.keys.read().await.fetch_failed {
                        return Err(VerifyFailure::KeysUnavailable(None));
                    }
                    self.key(&kid).await.ok_or_else(|| {
                        VerifyFailure::Other(anyhow::anyhow!("unknown signing key"))
                    })?
                }
            },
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
            return Err(VerifyFailure::Other(anyhow::anyhow!(
                "algorithm {:?} not accepted",
                head.alg
            )));
        }
        let mut v = Validation::new(head.alg);
        v.leeway = LEEWAY_SECS;
        v.validate_nbf = true;
        v.set_issuer(&[self.config.issuer.as_str()]);
        v.set_audience(&self.config.audience);
        v.set_required_spec_claims(&["exp", "iss", "aud"]);
        let claims = decode::<IdClaims>(token, &key, &v)
            .map_err(|e| VerifyFailure::Other(anyhow::Error::new(e).context("token rejected")))?
            .claims;
        if !self.config.emails.is_empty() {
            let Some(email) = claims.email.as_deref().map(str::to_ascii_lowercase) else {
                return Err(VerifyFailure::NotAllowed(NotAllowedReason::NoEmail));
            };
            if claims.email_verified == Some(false) {
                return Err(VerifyFailure::NotAllowed(NotAllowedReason::Unverified));
            }
            if !self.config.emails.contains(&email) {
                return Err(VerifyFailure::NotAllowed(NotAllowedReason::NotListed));
            }
        }
        // Record the email only when it would pass today's own email
        // check: present, verified, and (when an allowlist is set) on it.
        let email = claims
            .email
            .clone()
            .filter(|_| claims.email_verified != Some(false))
            .filter(|e| {
                self.config.emails.is_empty()
                    || self.config.emails.contains(&e.to_ascii_lowercase())
            });
        // The issuer is the verified token's `iss` (already checked
        // against the configured issuer), exactly as written.
        Ok(match claims.sub {
            Some(sub) => crate::person::Person::from_oidc(
                claims.iss.unwrap_or_else(|| self.config.issuer.clone()),
                sub,
                claims.name.clone(),
                email,
            ),
            None => None,
        })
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
        let fetched: Result<JwkSet> = async {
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
            Ok(set)
        }
        .await;
        match fetched {
            Ok(set) => {
                keys.fetch_failed = false;
                let kids: BTreeSet<_> = set
                    .keys
                    .iter()
                    .filter_map(|k| k.common.key_id.clone())
                    .collect();
                tracing::debug!(?kids, "fetched hosted OIDC keys");
                keys.set = set;
                Ok(())
            }
            Err(e) => {
                keys.fetch_failed = true;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{
        EcdsaKeyPair, Ed25519KeyPair, KeyPair as _, ECDSA_P256_SHA256_FIXED_SIGNING,
        ECDSA_P384_SHA384_FIXED_SIGNING,
    };
    use base64::Engine as _;
    use jsonwebtoken::{encode, Algorithm as Alg, EncodingKey, Header};
    use serde_json::{json, Value};
    use std::time::{SystemTime, UNIX_EPOCH};

    const ISSUER: &str = "https://id.example";
    const AUDIENCE: &str = "quark-proxy";

    fn now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    fn claims(exp: i64) -> Value {
        json!({"iss": ISSUER, "aud": AUDIENCE, "exp": exp})
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    fn test_config() -> OidcConfig {
        OidcConfig {
            issuer: ISSUER.into(),
            audience: vec![AUDIENCE.into()],
            header: "authorization".into(),
            emails: vec![],
        }
    }

    /// A verifier whose key set is seeded directly, so no issuer is fetched.
    async fn verifier_with(keys: Value) -> OidcVerifier {
        let verifier = OidcVerifier::new(test_config());
        let mut keys_guard = verifier.keys.write().await;
        keys_guard.set = serde_json::from_value(keys).unwrap();
        keys_guard.fetched = Some(Instant::now());
        drop(keys_guard);
        verifier
    }

    /// A throwaway signing key: either a jsonwebtoken encoding key, or an
    /// RSA key pair kept whole (jsonwebtoken's aws-lc signer takes a PKCS#1
    /// DER, not the PKCS#8 one aws-lc-rs exports, so RSA tokens are signed
    /// by hand below).
    enum TestKey {
        Encoding(EncodingKey),
        Rsa(aws_lc_rs::signature::RsaKeyPair),
    }

    fn sign(alg: Alg, key: &TestKey, claims: &Value) -> String {
        let mut header = Header::new(alg);
        header.kid = Some("k1".into());
        match key {
            TestKey::Encoding(key) => encode(&header, claims, key).unwrap(),
            TestKey::Rsa(pair) => {
                let signing = match alg {
                    Alg::RS256 => &aws_lc_rs::signature::RSA_PKCS1_SHA256,
                    Alg::RS384 => &aws_lc_rs::signature::RSA_PKCS1_SHA384,
                    Alg::RS512 => &aws_lc_rs::signature::RSA_PKCS1_SHA512,
                    Alg::PS256 => &aws_lc_rs::signature::RSA_PSS_SHA256,
                    Alg::PS384 => &aws_lc_rs::signature::RSA_PSS_SHA384,
                    Alg::PS512 => &aws_lc_rs::signature::RSA_PSS_SHA512,
                    _ => panic!("RSA key for {alg:?}"),
                };
                let input = format!(
                    "{}.{}",
                    b64(serde_json::to_string(&header).unwrap().as_bytes()),
                    b64(serde_json::to_string(claims).unwrap().as_bytes())
                );
                let mut sig = vec![0u8; pair.public_modulus_len()];
                pair.sign(signing, &SystemRandom::new(), input.as_bytes(), &mut sig)
                    .unwrap();
                format!("{input}.{}", b64(&sig))
            }
        }
    }

    /// One RSA 2048 key, its public JWK, and a signing key for RS/PS.
    fn rsa_key() -> (TestKey, Value) {
        let pair = aws_lc_rs::signature::RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let pubkey = pair.public_key();
        let jwk = json!({"keys": [{
            "kty": "RSA", "kid": "k1", "use": "sig",
            "n": b64(pubkey.modulus().big_endian_without_leading_zero()),
            "e": b64(pubkey.exponent().big_endian_without_leading_zero()),
        }]});
        (TestKey::Rsa(pair), jwk)
    }

    fn ec_key(
        alg: &'static aws_lc_rs::signature::EcdsaSigningAlgorithm,
        crv: &str,
    ) -> (TestKey, Value) {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &SystemRandom::new()).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref()).unwrap();
        let pubkey: &[u8] = pair.public_key().as_ref();
        let half = (pubkey.len() - 1) / 2;
        let jwk = json!({"keys": [{
            "kty": "EC", "crv": crv, "kid": "k1", "use": "sig",
            "x": b64(&pubkey[1..1 + half]),
            "y": b64(&pubkey[1 + half..]),
        }]});
        (
            TestKey::Encoding(EncodingKey::from_ec_der(pkcs8.as_ref())),
            jwk,
        )
    }

    fn ed_key() -> (TestKey, Value) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let jwk = json!({"keys": [{
            "kty": "OKP", "crv": "Ed25519", "kid": "k1", "use": "sig",
            "x": b64(pair.public_key().as_ref()),
        }]});
        (
            TestKey::Encoding(EncodingKey::from_ed_der(pkcs8.as_ref())),
            jwk,
        )
    }

    fn run_openssl(args: &[&str]) -> Vec<u8> {
        let out = std::process::Command::new("openssl")
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("openssl {args:?}: {e}"));
        assert!(
            out.status.success(),
            "openssl {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }

    /// A 1024-bit RSA key (PEM) and its public JWK. aws-lc-rs refuses to
    /// load keys under 2048 bits, so the key is made and read back with the
    /// `openssl` CLI (present on GitHub runners) instead of bringing the
    /// `rsa` crate back as a dev-dependency.
    fn rsa_1024() -> (tempfile::TempDir, Value) {
        let dir = tempfile::tempdir().unwrap();
        let pem = dir.path().join("key.pem");
        run_openssl(&[
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:1024",
            "-out",
            pem.to_str().unwrap(),
        ]);
        let modulus_hex = String::from_utf8(run_openssl(&[
            "rsa",
            "-in",
            pem.to_str().unwrap(),
            "-modulus",
            "-noout",
        ]))
        .unwrap();
        let modulus_hex = modulus_hex
            .strip_prefix("Modulus=")
            .unwrap()
            .trim()
            .trim_start_matches("00");
        let mut n = Vec::with_capacity(modulus_hex.len() / 2);
        for i in (0..modulus_hex.len()).step_by(2) {
            n.push(u8::from_str_radix(&modulus_hex[i..i + 2], 16).unwrap());
        }
        assert_eq!(n.len(), 128, "1024-bit modulus");
        let text = String::from_utf8(run_openssl(&[
            "rsa",
            "-in",
            pem.to_str().unwrap(),
            "-text",
            "-noout",
        ]))
        .unwrap();
        let exponent: u32 = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("publicExponent: "))
            .and_then(|e| e.split(' ').next())
            .unwrap()
            .parse()
            .unwrap();
        let mut e = Vec::new();
        let mut v = exponent;
        while v > 0 {
            e.push((v & 0xff) as u8);
            v >>= 8;
        }
        e.reverse();
        (
            dir,
            json!({"keys": [{
                "kty": "RSA", "kid": "k1", "use": "sig",
                "n": b64(&n), "e": b64(&e),
            }]}),
        )
    }

    #[tokio::test]
    async fn refuses_an_rsa_key_smaller_than_2048_bits() {
        // The old rust_crypto backend (the `rsa` crate) accepted any modulus
        // up to 4096 bits, so a correctly signed 1024-bit token was accepted.
        // aws-lc-rs only verifies 2048 to 8192 bits, so it is refused now.
        let (dir, jwk) = rsa_1024();
        let verifier = verifier_with(jwk).await;
        let input = format!(
            "{}.{}",
            b64(br#"{"alg":"RS256","typ":"JWT","kid":"k1"}"#),
            b64(serde_json::to_string(&claims(now() + 300))
                .unwrap()
                .as_bytes())
        );
        let sig = {
            use std::io::Write as _;
            use std::process::{Command, Stdio};
            let mut child = Command::new("openssl")
                .args([
                    "dgst",
                    "-sha256",
                    "-sign",
                    dir.path().join("key.pem").to_str().unwrap(),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            out.stdout
        };
        let token = format!("{input}.{}", b64(&sig));
        assert!(verifier.verify(&token).await.is_err());
    }

    #[tokio::test]
    async fn accepts_correctly_signed_tokens_for_each_accepted_family() {
        let good = claims(now() + 300);
        let rsa = rsa_key();
        let verifier = verifier_with(rsa.1.clone()).await;
        for alg in [
            Alg::RS256,
            Alg::RS384,
            Alg::RS512,
            Alg::PS256,
            Alg::PS384,
            Alg::PS512,
        ] {
            assert!(
                verifier.verify(&sign(alg, &rsa.0, &good)).await.is_ok(),
                "{alg:?}"
            );
        }
        let es256 = ec_key(&ECDSA_P256_SHA256_FIXED_SIGNING, "P-256");
        verifier_with(es256.1)
            .await
            .verify(&sign(Alg::ES256, &es256.0, &good))
            .await
            .unwrap();
        let es384 = ec_key(&ECDSA_P384_SHA384_FIXED_SIGNING, "P-384");
        verifier_with(es384.1)
            .await
            .verify(&sign(Alg::ES384, &es384.0, &good))
            .await
            .unwrap();
        let ed = ed_key();
        verifier_with(ed.1)
            .await
            .verify(&sign(Alg::EdDSA, &ed.0, &good))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn refuses_changed_signature_wrong_issuer_audience_and_expired() {
        let rsa = rsa_key();
        let verifier = verifier_with(rsa.1).await;
        let good = claims(now() + 300);
        // Signed by a different RSA key, but naming the published kid.
        let other = rsa_key();
        assert!(verifier
            .verify(&sign(Alg::RS256, &other.0, &good))
            .await
            .is_err());
        // Signature segment altered after signing.
        let mut token = sign(Alg::RS256, &rsa.0, &good);
        let sig_start = token.rfind('.').unwrap() + 1;
        token.replace_range(
            sig_start..sig_start + 1,
            if token.as_bytes()[sig_start] == b'A' {
                "B"
            } else {
                "A"
            },
        );
        assert!(verifier.verify(&token).await.is_err());
        for bad in [
            claims(now() + 300).modify(|c| c["iss"] = json!("https://other.example")),
            claims(now() + 300).modify(|c| c["aud"] = json!("someone-else")),
            claims(now() - 600),
        ] {
            assert!(verifier
                .verify(&sign(Alg::RS256, &rsa.0, &bad))
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn refuses_hs256_and_none() {
        let rsa = rsa_key();
        let verifier = verifier_with(rsa.1).await;
        let good = claims(now() + 300);
        let hs = sign(
            Alg::HS256,
            &TestKey::Encoding(EncodingKey::from_secret(b"secret")),
            &good,
        );
        assert!(verifier.verify(&hs).await.is_err());
        let none = format!(
            "{}.{}.",
            b64(br#"{"alg":"none","typ":"JWT","kid":"k1"}"#),
            b64(serde_json::to_string(&good).unwrap().as_bytes())
        );
        assert!(verifier.verify(&none).await.is_err());
    }

    trait Modify {
        fn modify(self, f: impl FnOnce(&mut Value)) -> Value;
    }
    impl Modify for Value {
        fn modify(mut self, f: impl FnOnce(&mut Value)) -> Value {
            f(&mut self);
            self
        }
    }

    #[tokio::test]
    async fn verify_reports_the_verified_person_and_no_one_without_sub() {
        let rsa = rsa_key();
        let verifier = verifier_with(rsa.1.clone()).await;
        let with_sub = claims(now() + 300).modify(|c| {
            c["sub"] = json!("user_42");
            c["name"] = json!("Ada Lovelace");
            c["email"] = json!("ada@example.com");
        });
        let person = verifier
            .verify(&sign(Alg::RS256, &rsa.0, &with_sub))
            .await
            .unwrap()
            .expect("a token with sub names a person");
        assert_eq!(person.issuer, ISSUER);
        assert_eq!(person.subject, "user_42");
        assert_eq!(person.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(person.email.as_deref(), Some("ada@example.com"));
        assert_eq!(person.proof, crate::person::Proof::Oidc);
        // No sub: still gets in, but names no one.
        assert!(verifier
            .verify(&sign(Alg::RS256, &rsa.0, &claims(now() + 300)))
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn verify_drops_an_unverified_or_unlisted_email() {
        let rsa = rsa_key();
        let mut config = test_config();
        config.emails = vec!["ada@example.com".into()];
        let verifier = OidcVerifier::new(config);
        let mut keys_guard = verifier.keys.write().await;
        keys_guard.set = serde_json::from_value(rsa.1.clone()).unwrap();
        keys_guard.fetched = Some(Instant::now());
        drop(keys_guard);
        let bad = claims(now() + 300).modify(|c| {
            c["sub"] = json!("user_42");
            c["email"] = json!("ada@example.com");
            c["email_verified"] = json!(false);
        });
        assert!(verifier
            .verify(&sign(Alg::RS256, &rsa.0, &bad))
            .await
            .is_err());
        // With no allowlist, an unverified email is not recorded.
        let verifier = verifier_with(rsa.1).await;
        let unverified = claims(now() + 300).modify(|c| {
            c["sub"] = json!("user_42");
            c["email"] = json!("ada@example.com");
            c["email_verified"] = json!(false);
        });
        let person = verifier
            .verify(&sign(Alg::RS256, &rsa.0, &unverified))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(person.email, None);
    }

    #[tokio::test]
    async fn check_puts_the_verified_person_on_the_request_and_ignores_identity_headers() {
        use axum::http::StatusCode;
        use axum::routing::put;
        use std::sync::Arc;
        let rsa = rsa_key();
        let verifier = Arc::new(verifier_with(rsa.1.clone()).await);
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let record =
            async move |axum::extract::State(store): axum::extract::State<
                Arc<crate::store::Store>,
            >,
                        person: Option<axum::Extension<crate::person::Person>>| {
                let Some(axum::Extension(person)) = person else {
                    return StatusCode::UNAUTHORIZED;
                };
                let mut entry = crate::store::AuditEntry::new(
                    "credential.create",
                    "project_credential",
                    "github-token",
                )
                .by_person(person, None);
                entry.project_id = Some("p1".into());
                store.record_audit(&entry).unwrap();
                StatusCode::OK
            };
        let app = axum::Router::new()
            .route("/v1/projects/p1/github-token", put(record))
            .layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let verifier = verifier.clone();
                    async move { check(req, next, &verifier).await }
                },
            ))
            .with_state(store.clone());
        let claims_value = claims(now() + 300).modify(|c| {
            c["sub"] = json!("user_42");
            c["name"] = json!("Ada Lovelace");
            c["email"] = json!("ada@example.com");
        });
        let token = sign(Alg::RS256, &rsa.0, &claims_value);
        let req = axum::http::Request::builder()
            .method("PUT")
            .uri("/v1/projects/p1/github-token")
            .header("authorization", format!("Bearer {token}"))
            .header("x-quark-person", "mallory@evil.example")
            .header("x-forwarded-user", "mallory")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].issuer.as_deref(), Some(ISSUER));
        assert_eq!(rows[0].subject.as_deref(), Some("user_42"));
        assert_eq!(rows[0].email.as_deref(), Some("ada@example.com"));
        assert!(!format!("{rows:?}").contains("mallory"));
        // Identity headers alone, without a token, get nothing in.
        let req = axum::http::Request::builder()
            .method("PUT")
            .uri("/v1/projects/p1/github-token")
            .header("x-quark-person", "mallory@evil.example")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 1);
    }

    // ---- gate-level audit tests -------------------------------------------

    async fn store_verifier(
        config: OidcConfig,
        keys: Value,
    ) -> (Arc<OidcVerifier>, Arc<crate::store::Store>) {
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let tracker = crate::audit_signin::AuditTracker::with_clock(
            Some(store.clone()),
            Arc::new(crate::audit_signin::SystemClock),
        );
        let verifier = OidcVerifier::with_store(config, tracker);
        {
            let mut guard = verifier.keys.write().await;
            guard.set = serde_json::from_value(keys).unwrap();
            guard.fetched = Some(Instant::now());
        }
        (Arc::new(verifier), store)
    }

    fn gate_app(verifier: Arc<OidcVerifier>) -> axum::Router {
        axum::Router::new()
            .route("/v1/ping", axum::routing::get(|| async { "ok" }))
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let verifier = verifier.clone();
                    async move { check(req, next, &verifier).await }
                },
            ))
    }

    async fn body_text(res: axum::response::Response) -> String {
        String::from_utf8(
            axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    }

    fn ping(uri: &str, token: Option<&str>) -> axum::http::Request<axum::body::Body> {
        let mut builder = axum::http::Request::builder().method("GET").uri(uri);
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        builder.body(axum::body::Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn gate_records_missing_invalid_page_and_accepted() {
        use axum::http::StatusCode;
        use tower::ServiceExt as _;
        let rsa = rsa_key();
        let (verifier, store) = store_verifier(test_config(), rsa.1.clone()).await;
        let app = gate_app(verifier.clone());
        let res = app.clone().oneshot(ping("/v1/ping", None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(body_text(res).await.contains("token_missing"));
        verifier.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "auth.refuse");
        assert_eq!(rows[0].target_id, "oidc_missing");
        // A first page load is its own kind.
        let res = app.clone().oneshot(ping("/", None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        verifier.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].target_id, "oidc_page");
        // A token from another key is invalid.
        let other = rsa_key();
        let bad = sign(
            Alg::RS256,
            &other.0,
            &claims(now() + 300).modify(|c| c["sub"] = json!("user_42")),
        );
        let res = app
            .clone()
            .oneshot(ping("/v1/ping", Some(&bad)))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(body_text(res).await.contains("token_invalid"));
        verifier.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].target_id, "oidc_invalid");
        assert_eq!(rows[2].actor_kind, "unknown");
        // An accepted token records a sign-in and gets through.
        let good = sign(
            Alg::RS256,
            &rsa.0,
            &claims(now() + 300).modify(|c| c["sub"] = json!("user_42")),
        );
        let res = app.oneshot(ping("/v1/ping", Some(&good))).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        verifier.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3].action, "auth.sign_in");
        assert_eq!(rows[3].subject.as_deref(), Some("user_42"));
    }

    #[tokio::test]
    async fn gate_counts_not_allowed_emails_and_unavailable_keys_apart() {
        use axum::http::StatusCode;
        use tower::ServiceExt as _;
        let rsa = rsa_key();
        let mut config = test_config();
        config.emails = vec!["ada@example.com".into()];
        let (verifier, store) = store_verifier(config, rsa.1.clone()).await;
        let app = gate_app(verifier.clone());
        let token = sign(
            Alg::RS256,
            &rsa.0,
            &claims(now() + 300).modify(|c| {
                c["sub"] = json!("user_42");
                c["email"] = json!("mallory@other.example");
            }),
        );
        let res = app.oneshot(ping("/v1/ping", Some(&token))).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(body_text(res).await.contains("token_invalid"));
        verifier.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target_id, "oidc_not_allowed");
        assert_eq!(rows[0].actor_kind, "unknown");
        assert_eq!(rows[0].subject, None);
        // Keys that cannot be fetched: the answer is the same 401,
        // but the kind says the sign-in service was down.
        let mut config = test_config();
        config.issuer = "http://127.0.0.1:1".into();
        let store2 = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let tracker = crate::audit_signin::AuditTracker::with_clock(
            Some(store2.clone()),
            Arc::new(crate::audit_signin::SystemClock),
        );
        let verifier2 = Arc::new(OidcVerifier::with_store(config, tracker));
        let app2 = gate_app(verifier2.clone());
        let token = sign(
            Alg::RS256,
            &rsa.0,
            &claims(now() + 300).modify(|c| c["iss"] = json!("http://127.0.0.1:1")),
        );
        let res = app2.oneshot(ping("/v1/ping", Some(&token))).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(body_text(res).await.contains("token_invalid"));
        verifier2.audit.wait_idle().await;
        let rows = store2.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target_id, "oidc_keys_unavailable");
    }

    #[tokio::test]
    async fn gate_outage_counts_every_request_as_keys_unavailable_until_keys_return() {
        use axum::http::StatusCode;
        use tower::ServiceExt as _;
        let rsa = rsa_key();
        let mut config = test_config();
        config.issuer = "http://127.0.0.1:1".into();
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let tracker = crate::audit_signin::AuditTracker::with_clock(
            Some(store.clone()),
            Arc::new(crate::audit_signin::SystemClock),
        );
        let verifier = Arc::new(OidcVerifier::with_store(config, tracker));
        let app = gate_app(verifier.clone());
        let token = sign(
            Alg::RS256,
            &rsa.0,
            &claims(now() + 300).modify(|c| {
                c["iss"] = json!("http://127.0.0.1:1");
                c["sub"] = json!("user_42");
            }),
        );
        // First request really tries to fetch and fails; the next
        // ones are throttled, but the remembered failure still
        // counts them as an outage, not as attacks.
        for _ in 0..3 {
            let res = app
                .clone()
                .oneshot(ping("/v1/ping", Some(&token)))
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        }
        verifier.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1, "one hourly entry: {rows:?}");
        assert_eq!(rows[0].target_id, "oidc_keys_unavailable");
        // Keys return: an unknown key is an invalid proof again.
        {
            let mut guard = verifier.keys.write().await;
            guard.set = serde_json::from_value(rsa.1.clone()).unwrap();
            guard.fetched = Some(Instant::now());
            guard.fetch_failed = false;
        }
        let other = rsa_key();
        let bad = sign(
            Alg::RS256,
            &other.0,
            &claims(now() + 300).modify(|c| {
                c["iss"] = json!("http://127.0.0.1:1");
                c["sub"] = json!("user_42");
            }),
        );
        let res = app.oneshot(ping("/v1/ping", Some(&bad))).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        verifier.audit.wait_idle().await;
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].target_id, "oidc_invalid");
    }

    struct Capture(Arc<std::sync::Mutex<String>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    struct CaptureWriter(Arc<std::sync::Mutex<String>>);
    impl tracing_subscriber::fmt::MakeWriter<'_> for CaptureWriter {
        type Writer = Capture;
        fn make_writer(&self) -> Capture {
            Capture(self.0.clone())
        }
    }

    #[tokio::test]
    async fn gate_claimed_text_and_tokens_never_reach_logs_or_rows() {
        use axum::http::StatusCode;
        use tower::ServiceExt as _;
        use tracing_subscriber::util::SubscriberInitExt as _;
        let rsa = rsa_key();
        let (verifier, store) = store_verifier(test_config(), rsa.1.clone()).await;
        let app = gate_app(verifier.clone());
        let buf = Arc::new(std::sync::Mutex::new(String::new()));
        let _guard = tracing_subscriber::fmt()
            .with_writer(CaptureWriter(buf.clone()))
            .with_ansi(false)
            .set_default();
        let other = rsa_key();
        let bad = sign(
            Alg::RS256,
            &other.0,
            &claims(now() + 300).modify(|c| {
                c["sub"] = json!("claimed_sub_9");
                c["name"] = json!("Claimed Mallory");
                c["email"] = json!("mallory@evil.example");
            }),
        );
        let req = axum::http::Request::builder()
            .method("GET")
            .uri("/v1/ping")
            .header("authorization", format!("Bearer {bad}"))
            .header("x-quark-person", "mallory@evil.example")
            .header("x-forwarded-user", "mallory")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let good = sign(
            Alg::RS256,
            &rsa.0,
            &claims(now() + 300).modify(|c| c["sub"] = json!("user_42")),
        );
        let res = app.oneshot(ping("/v1/ping", Some(&good))).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        verifier.audit.wait_idle().await;
        drop(_guard);
        let logs = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(!logs.contains(&bad), "bad token in logs: {logs}");
        assert!(!logs.contains(&good), "good token in logs: {logs}");
        assert!(!logs.contains("mallory"), "claimed name in logs: {logs}");
        let debug = format!("{:?}", store.audit_log_rows_for_tests().unwrap());
        assert!(!debug.contains(&bad));
        assert!(!debug.contains(&good));
        assert!(!debug.contains("mallory"));
        assert!(!debug.contains("claimed_sub_9"));
        let seen = format!(
            "{:?}",
            store
                .audit_last_seen_rows("2000-01-01T00:00:00Z", crate::audit_signin::MAX_SEEN)
                .unwrap()
        );
        assert!(!seen.contains(&good));
        assert!(!seen.contains("mallory"));
    }

    #[tokio::test]
    async fn gate_answers_usually_when_the_audit_write_fails() {
        use axum::http::StatusCode;
        use tower::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        let store = Arc::new(crate::store::Store::open(&path).unwrap());
        let rsa = rsa_key();
        let tracker = crate::audit_signin::AuditTracker::with_clock(
            Some(store.clone()),
            Arc::new(crate::audit_signin::SystemClock),
        );
        let verifier = OidcVerifier::with_store(test_config(), tracker);
        {
            let mut guard = verifier.keys.write().await;
            guard.set = serde_json::from_value(rsa.1.clone()).unwrap();
            guard.fetched = Some(Instant::now());
        }
        let verifier = Arc::new(verifier);
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute("DROP TABLE audit_log", []).unwrap();
        }
        let app = gate_app(verifier.clone());
        let res = app.clone().oneshot(ping("/v1/ping", None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let good = sign(
            Alg::RS256,
            &rsa.0,
            &claims(now() + 300).modify(|c| c["sub"] = json!("user_42")),
        );
        let res = app.oneshot(ping("/v1/ping", Some(&good))).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        verifier.audit.wait_idle().await;
    }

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
