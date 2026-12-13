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

    /// Whether anyone may also sign in as a made-up test person ([`TestPeople`]).
    fn test_people(&self) -> bool {
        false
    }
}

/// The code a test person signs in with.
pub fn test_code(login: &str) -> String {
    format!("test:{login}")
}

/// Whether `login` may name a test person: letters, digits and `-`, as a GitHub login.
pub fn test_login_ok(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 39
        && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Another provider, plus made-up test people, so one person can try
/// invitations and a second developer on a Quark Cloud on this machine.
/// A test person's subject starts with `test-`, so it never collides with a
/// GitHub id. `quark-control` refuses it unless its URL is on this machine.
pub struct TestPeople(pub std::sync::Arc<dyn IdentityProvider>);

#[async_trait]
impl IdentityProvider for TestPeople {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn authorize_url(&self, state: &str, callback: &str) -> String {
        self.0.authorize_url(state, callback)
    }

    async fn identify(&self, code: &str, callback: &str) -> anyhow::Result<Identity> {
        match code.strip_prefix("test:") {
            Some(login) => {
                anyhow::ensure!(test_login_ok(login), "not a test person's name");
                Ok(Identity {
                    subject: format!("test-{login}"),
                    login: Some(login.to_string()),
                    name: format!("{login} (test)"),
                })
            }
            None => self.0.identify(code, callback).await,
        }
    }

    fn ready(&self) -> bool {
        true
    }

    fn test_people(&self) -> bool {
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

/// A fixed person, signed in without asking anyone: for a Quark Cloud on
/// this machine (a kind cluster, tests) before a GitHub OAuth app exists.
/// It answers to the `github` provider name so clients need no change, and
/// its subjects start with `dev-` so they never collide with a GitHub id.
/// `quark-control` refuses it unless its URL is on this machine.
pub struct Dev {
    pub login: String,
}

impl Dev {
    /// `login`: letters, digits and `-`, as a GitHub login.
    pub fn new(login: &str) -> anyhow::Result<Self> {
        let ok = !login.is_empty()
            && login.len() <= 39
            && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        anyhow::ensure!(ok, "the dev identity must look like a GitHub login");
        Ok(Self {
            login: login.to_string(),
        })
    }
}

#[async_trait]
impl IdentityProvider for Dev {
    fn name(&self) -> &'static str {
        "github"
    }

    /// Straight back to the control plane's own callback, as GitHub would.
    fn authorize_url(&self, state: &str, callback: &str) -> String {
        let mut u = url::Url::parse(callback).expect("the callback is a URL");
        u.query_pairs_mut()
            .append_pair("state", state)
            .append_pair("code", "dev");
        u.into()
    }

    async fn identify(&self, code: &str, _callback: &str) -> anyhow::Result<Identity> {
        anyhow::ensure!(code == "dev", "not a dev sign-in");
        Ok(Identity {
            subject: format!("dev-{}", self.login),
            login: Some(self.login.clone()),
            name: self.login.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dev_signs_in_one_fixed_person() {
        let d = Dev::new("matt").unwrap();
        let u = url::Url::parse(&d.authorize_url(
            "st_1",
            "http://quark.localhost:8091/v1/auth/github/callback",
        ))
        .unwrap();
        assert_eq!(u.host_str(), Some("quark.localhost"));
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["state"], "st_1");
        let who = d.identify(&q["code"], "").await.unwrap();
        assert_eq!(who.subject, "dev-matt");
        assert_eq!(who.login.as_deref(), Some("matt"));
        assert!(d.identify("gh-code", "").await.is_err());
    }

    #[test]
    fn dev_login_is_checked() {
        assert!(Dev::new("matt-s").is_ok());
        assert!(Dev::new("").is_err());
        assert!(Dev::new("a b").is_err());
    }

    #[tokio::test]
    async fn test_people_sign_in_beside_the_real_provider() {
        let t = TestPeople(std::sync::Arc::new(NotConfigured("github")));
        assert!(t.ready() && t.test_people());
        let who = t.identify(&test_code("dana"), "").await.unwrap();
        assert_eq!(who.subject, "test-dana");
        assert_eq!(who.login.as_deref(), Some("dana"));
        assert!(t.identify("test:a b", "").await.is_err());
        // Anything else is the real provider's.
        assert!(t.identify("gh-code", "").await.is_err());
        assert!(Dev::new("x/../y").is_err());
    }
}
