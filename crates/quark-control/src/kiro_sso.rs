//! Kiro signed in with a person's AWS Builder ID, on Quark Cloud.
//!
//! Kiro CLI signs in to a Builder ID through AWS's own device sign-in (AWS
//! SSO OIDC: register a public client, start a device authorization, then
//! poll for the token). Quark Cloud runs the same sign-in for the person
//! (their You page shows the code, they enter it at AWS), hands what it got
//! to the Quark Cluster's edge as their `kiro-sso` sign-in, and forgets it.
//! The edge puts the access token on Kiro's requests from every runtime the
//! person owns and refreshes it with the client Quark Cloud registered; a
//! runtime's Kiro holds only a placeholder login.
//!
//! Nothing here is kept between the start and the finish: the pending
//! sign-in (the public client and the device code) goes to the person's
//! own page, which hands it back to finish. It can only ever sign that
//! person in, to the account they approve at AWS.

use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// Builder ID's start URL (Kiro CLI's own, for `--license free`).
pub const BUILDER_ID_START_URL: &str = "https://view.awsapps.com/start";

/// Where Builder ID lives.
pub const BUILDER_ID_REGION: &str = "us-east-1";

/// The scopes Kiro CLI registers its client with.
pub const SCOPES: &[&str] = &[
    "codewhisperer:completions",
    "codewhisperer:analysis",
    "codewhisperer:conversations",
];

/// A device sign-in under way: the person opens `verification_uri` and
/// approves `user_code`. `pending` finishes it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceCode {
    pub user_code: String,
    pub verification_uri: String,
    /// Seconds between polls.
    pub interval: u64,
    /// The sign-in to finish, opaque to the page: [`Pending`] as base64
    /// JSON.
    pub pending: String,
}

/// What finishing a sign-in takes: the public client registered for it and
/// the device code. Only the person who started it holds it.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pending {
    pub region: String,
    pub start_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub device_code: String,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pending { .. }")
    }
}

impl Pending {
    pub fn encode(&self) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(self).unwrap_or_default())
    }

    pub fn decode(s: &str) -> Option<Self> {
        if s.is_empty() || s.len() > 16 << 10 {
            return None;
        }
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(s.trim())
            .ok()?;
        let p: Self = serde_json::from_slice(&raw).ok()?;
        (region_ok(&p.region) && p.start_url == BUILDER_ID_START_URL).then_some(p)
    }
}

/// Whether `r` looks like an AWS region (`us-east-1`): it goes in a host name.
pub fn region_ok(r: &str) -> bool {
    !r.is_empty()
        && r.len() <= 30
        && r.split('-').count() >= 3
        && r.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// What a finished sign-in gave: never logged, never kept here.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: Option<i64>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens { .. }")
    }
}

/// AWS's device sign-in for Kiro.
#[async_trait::async_trait]
pub trait KiroAuth: Send + Sync {
    /// Starts a Builder ID sign-in.
    async fn start(&self) -> anyhow::Result<DeviceCode>;
    /// Finishes it once the person has approved it: `None` while they
    /// haven't yet.
    async fn finish(&self, pending: &Pending) -> anyhow::Result<Option<Tokens>>;
}

/// AWS SSO OIDC (`https://oidc.<region>.amazonaws.com`), or `base` in tests.
pub struct AwsOidc {
    base: Option<String>,
    http: reqwest::Client,
}

impl AwsOidc {
    pub fn new(base: Option<&str>) -> anyhow::Result<Self> {
        Ok(Self {
            base: base.map(|b| b.trim_end_matches('/').to_string()),
            http: reqwest::Client::builder()
                .user_agent("quark-control")
                .timeout(std::time::Duration::from_secs(20))
                .build()?,
        })
    }

    fn url(&self, region: &str, path: &str) -> String {
        match &self.base {
            Some(b) => format!("{b}{path}"),
            None => format!("https://oidc.{region}.amazonaws.com{path}"),
        }
    }
}

#[async_trait::async_trait]
impl KiroAuth for AwsOidc {
    async fn start(&self) -> anyhow::Result<DeviceCode> {
        let region = BUILDER_ID_REGION;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Client {
            client_id: String,
            client_secret: String,
        }
        let res = self
            .http
            .post(self.url(region, "/client/register"))
            .json(&serde_json::json!({
                "clientName": "Quark Cloud for Kiro",
                "clientType": "public",
                "scopes": SCOPES,
                "grantTypes": ["urn:ietf:params:oauth:grant-type:device_code", "refresh_token"],
            }))
            .send()
            .await?;
        if !res.status().is_success() {
            anyhow::bail!("AWS answered {} to registering a client", res.status());
        }
        let c: Client = res.json().await?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Auth {
            device_code: String,
            user_code: String,
            verification_uri: String,
            #[serde(default)]
            verification_uri_complete: Option<String>,
            #[serde(default)]
            interval: Option<u64>,
        }
        let res = self
            .http
            .post(self.url(region, "/device_authorization"))
            .json(&serde_json::json!({
                "clientId": c.client_id,
                "clientSecret": c.client_secret,
                "startUrl": BUILDER_ID_START_URL,
            }))
            .send()
            .await?;
        if !res.status().is_success() {
            anyhow::bail!("AWS answered {} to a new sign-in", res.status());
        }
        let a: Auth = res.json().await?;
        let pending = Pending {
            region: region.into(),
            start_url: BUILDER_ID_START_URL.into(),
            client_id: c.client_id,
            client_secret: c.client_secret,
            device_code: a.device_code,
        };
        Ok(DeviceCode {
            user_code: a.user_code,
            verification_uri: a.verification_uri_complete.unwrap_or(a.verification_uri),
            interval: a.interval.unwrap_or(5).clamp(2, 30),
            pending: pending.encode(),
        })
    }

    async fn finish(&self, p: &Pending) -> anyhow::Result<Option<Tokens>> {
        let res = self
            .http
            .post(self.url(&p.region, "/token"))
            .json(&serde_json::json!({
                "clientId": p.client_id,
                "clientSecret": p.client_secret,
                "grantType": "urn:ietf:params:oauth:grant-type:device_code",
                "deviceCode": p.device_code,
            }))
            .send()
            .await?;
        let status = res.status();
        if status.as_u16() == 400 {
            #[derive(Deserialize)]
            struct E {
                #[serde(default)]
                error: String,
            }
            let e: E = res.json().await.unwrap_or(E {
                error: String::new(),
            });
            // Not approved yet.
            if matches!(e.error.as_str(), "authorization_pending" | "slow_down") {
                return Ok(None);
            }
            anyhow::bail!("AWS refused the sign-in ({})", e.error);
        }
        if !status.is_success() {
            // Never the body: it may carry tokens.
            anyhow::bail!("AWS answered {status} to the sign-in");
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct T {
            access_token: String,
            refresh_token: String,
            #[serde(default)]
            expires_in: Option<i64>,
        }
        let t: T = res.json().await?;
        Ok(Some(Tokens {
            access_token: t.access_token,
            refresh_token: t.refresh_token,
            expires_in: t.expires_in,
        }))
    }
}

/// The sign-in as the edge takes it (workspace-gateway's
/// `parseKiroSSOTokens`): one line of JSON, with the public client that
/// refreshes it.
pub fn edge_key(t: &Tokens, p: &Pending) -> String {
    let mut v = serde_json::json!({
        "access_token": t.access_token,
        "refresh_token": t.refresh_token,
        "client_id": p.client_id,
        "client_secret": p.client_secret,
        "region": p.region,
    });
    if let Some(e) = t.expires_in.filter(|e| *e > 0) {
        v["expires_in"] = e.into();
    }
    v.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending() -> Pending {
        Pending {
            region: "us-east-1".into(),
            start_url: BUILDER_ID_START_URL.into(),
            client_id: "cid".into(),
            client_secret: "csecret".into(),
            device_code: "dc".into(),
        }
    }

    #[test]
    fn a_pending_sign_in_goes_round_the_page() {
        let p = pending();
        assert_eq!(Pending::decode(&p.encode()), Some(p.clone()));
        assert_eq!(Pending::decode("not base64!"), None);
        // Only Builder ID, in a region that is a host name part.
        let mut other = p.clone();
        other.start_url = "https://evil.example/start".into();
        assert_eq!(Pending::decode(&other.encode()), None);
        let mut bad = p.clone();
        bad.region = "evil.com/x".into();
        assert_eq!(Pending::decode(&bad.encode()), None);
        assert_eq!(format!("{p:?}"), "Pending { .. }");
    }

    #[test]
    fn the_edge_gets_the_tokens_and_their_client() {
        let t = Tokens {
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_in: Some(3600),
        };
        let k = edge_key(&t, &pending());
        assert!(!k.contains('\n'));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&k).unwrap(),
            serde_json::json!({"access_token": "a", "refresh_token": "r", "client_id": "cid",
                "client_secret": "csecret", "region": "us-east-1", "expires_in": 3600})
        );
        assert_eq!(format!("{t:?}"), "Tokens { .. }");
    }

    #[test]
    fn regions_are_host_name_parts() {
        assert!(region_ok("us-east-1"));
        assert!(region_ok("eu-central-1"));
        assert!(!region_ok("us"));
        assert!(!region_ok("us-east-1.evil.com"));
    }
}
