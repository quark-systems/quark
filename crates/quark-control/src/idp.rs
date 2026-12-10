//! Identity providers: who a person is, from whoever they sign in with.
//!
//! GitHub sign-in is plain OAuth 2.0, not OpenID Connect (no ID token, no
//! discovery document), so each provider is an adapter that ends in the
//! same [`Identity`]. w3id (OIDC) is the next adapter.

use async_trait::async_trait;
use serde::Deserialize;

/// A person as their provider knows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Stable and never reused: GitHub's numeric user id, an OIDC `sub`.
    pub subject: String,
    /// A handle that may change, such as a GitHub login.
    pub login: Option<String>,
    pub name: String,
}

#[async_trait]
pub trait IdentityProvider: Send + Sync {
    /// Short name stored with identities: `github`.
    fn name(&self) -> &'static str;

    /// Where to send the browser. `callback` is the control plane's own
    /// callback URL.
    fn authorize_url(&self, state: &str, callback: &str) -> String;

    /// Trade the provider's code for the person it signed in.
    async fn identify(&self, code: &str, callback: &str) -> anyhow::Result<Identity>;

    /// Whether sign-in can start: `false` until the provider's app is set up.
    fn ready(&self) -> bool {
        true
    }
}

/// A provider whose app is not set up yet: the control plane serves
/// everything else (keys, registration, heartbeats) and refuses sign-in.
pub struct NotConfigured(pub &'static str);

#[async_trait]
impl IdentityProvider for NotConfigured {
    fn name(&self) -> &'static str {
        self.0
    }

    fn authorize_url(&self, _state: &str, _callback: &str) -> String {
        String::new()
    }

    async fn identify(&self, _code: &str, _callback: &str) -> anyhow::Result<Identity> {
        anyhow::bail!("{} sign-in is not configured", self.0)
    }

    fn ready(&self) -> bool {
        false
    }
}

/// GitHub OAuth app sign-in. Asks for no scopes: the public profile is all
/// the control plane needs.
pub struct GitHub {
    pub client_id: String,
    pub client_secret: String,
    http: reqwest::Client,
}

impl GitHub {
    pub fn new(client_id: String, client_secret: String) -> anyhow::Result<Self> {
        Ok(Self {
            client_id,
            client_secret,
            http: reqwest::Client::builder()
                .user_agent("quark-control")
                .timeout(std::time::Duration::from_secs(15))
                .build()?,
        })
    }
}

#[async_trait]
impl IdentityProvider for GitHub {
    fn name(&self) -> &'static str {
        "github"
    }

    fn authorize_url(&self, state: &str, callback: &str) -> String {
        let mut u = url::Url::parse("https://github.com/login/oauth/authorize").expect("valid");
        u.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", callback)
            .append_pair("state", state)
            .append_pair("allow_signup", "false");
        u.into()
    }

    async fn identify(&self, code: &str, callback: &str) -> anyhow::Result<Identity> {
        #[derive(Deserialize)]
        struct TokenAnswer {
            access_token: Option<String>,
            error: Option<String>,
        }
        let answer: TokenAnswer = self
            .http
            .post("https://github.com/login/oauth/access_token")
            .header("Accept", "application/json")
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("code", code),
                ("redirect_uri", callback),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let token = answer.access_token.ok_or_else(|| {
            anyhow::anyhow!(
                "GitHub refused the code: {}",
                answer.error.unwrap_or_default()
            )
        })?;

        #[derive(Deserialize)]
        struct User {
            id: u64,
            login: String,
            name: Option<String>,
        }
        let user: User = self
            .http
            .get("https://api.github.com/user")
            .bearer_auth(&token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(Identity {
            subject: user.id.to_string(),
            name: user
                .name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| user.login.clone()),
            login: Some(user.login),
        })
    }
}
