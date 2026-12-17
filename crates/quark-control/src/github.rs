//! The Quark GitHub App: short-lived installation tokens for data-plane
//! cores (`docs/engine/remote-github.md`).
//!
//! The App's private key stays here. One key can mint a token for every
//! installation of the App, so it never goes to a core: an org links one
//! installation, and its cores ask for a token for that installation only.

use async_trait::async_trait;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

/// Where the App is installed: a GitHub user or organization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installation {
    pub id: i64,
    /// The user or organization login.
    pub account: String,
    /// `User` or `Organization`.
    pub kind: String,
}

/// Who wants to link an installation: their GitHub identity.
#[derive(Debug, Clone)]
pub struct GitHubPerson {
    /// GitHub's numeric user id.
    pub id: String,
    pub login: String,
}

/// An installation token and when it stops working.
#[derive(Debug, Clone)]
pub struct InstallationToken {
    pub token: String,
    pub expires_at: OffsetDateTime,
}

/// The git identity commits made with the App's tokens carry: its bot
/// user, so GitHub shows them as the App's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bot {
    /// `<slug>[bot]`.
    pub name: String,
    /// `<bot user id>+<slug>[bot]@users.noreply.github.com`.
    pub email: String,
}

impl Bot {
    pub fn new(slug: &str, user_id: i64) -> Self {
        let name = format!("{slug}[bot]");
        Self {
            email: format!("{user_id}+{name}@users.noreply.github.com"),
            name,
        }
    }
}

#[async_trait]
pub trait GitHubApp: Send + Sync {
    /// Whether the App's id and key are set.
    fn ready(&self) -> bool;

    /// Where a person installs the App.
    async fn install_url(&self) -> anyhow::Result<Option<String>>;

    /// The installations `person` may link to an org: on their own
    /// account, or on a GitHub organization they administer. Linking hands
    /// the installation's access to the org's agents, so a member who
    /// isn't an owner may not.
    async fn linkable(&self, person: &GitHubPerson) -> anyhow::Result<Vec<Installation>>;

    /// A token for one installation, with every permission the App has.
    async fn token(&self, installation: i64) -> anyhow::Result<InstallationToken>;

    /// The App's bot identity, for commits. `None` when it is not known.
    async fn bot(&self) -> anyhow::Result<Option<Bot>> {
        Ok(None)
    }

    /// How many repositories an installation can reach. `None` when it is
    /// not known.
    async fn repository_count(&self, _installation: i64) -> anyhow::Result<Option<i64>> {
        Ok(None)
    }

    /// What the App can do in `repo` (`owner/name`), and what GitHub
    /// user `login` may do there. `None` when it can't be told.
    async fn repo_reach(
        &self,
        _repo: &str,
        _login: Option<&str>,
    ) -> anyhow::Result<Option<RepoReach>> {
        Ok(None)
    }
}

/// What the App can do in one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoReach {
    /// Not installed on the repository's owner, or its installation there
    /// leaves the repository out: none of the App's tokens reach it, so
    /// none can push to it.
    NotInstalled,
    Installed {
        /// The account the installation is on.
        account: String,
        /// The installation's Contents permission: `read`, `write`, or
        /// `None` without one.
        contents: Option<String>,
        /// The person's own permission on the repository (`admin`,
        /// `maintain`, `write`, `triage`, `read` or `none`), when asked
        /// and readable. A user token can't do more than they can.
        person: Option<String>,
    },
}

/// No App configured: nothing to link, no tokens.
pub struct NotConfigured;

#[async_trait]
impl GitHubApp for NotConfigured {
    fn ready(&self) -> bool {
        false
    }
    async fn install_url(&self) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    async fn linkable(&self, _person: &GitHubPerson) -> anyhow::Result<Vec<Installation>> {
        Ok(Vec::new())
    }
    async fn token(&self, _installation: i64) -> anyhow::Result<InstallationToken> {
        anyhow::bail!("the GitHub App is not configured")
    }
}

/// The App on github.com.
pub struct App {
    id: String,
    key: RsaKeyPair,
    api: String,
    http: reqwest::Client,
    slug: tokio::sync::OnceCell<String>,
    bot: tokio::sync::OnceCell<Bot>,
}

const MAX_PAGES: usize = 10;

impl App {
    /// `key_pem` is the private key GitHub generates for the App
    /// (`BEGIN RSA PRIVATE KEY`), or the same key as PKCS #8.
    pub fn new(id: String, key_pem: &str) -> anyhow::Result<Self> {
        Ok(Self {
            id,
            key: rsa_key(key_pem)?,
            api: "https://api.github.com".into(),
            http: reqwest::Client::builder()
                .user_agent("quark-control")
                .timeout(std::time::Duration::from_secs(15))
                .build()?,
            slug: tokio::sync::OnceCell::new(),
            bot: tokio::sync::OnceCell::new(),
        })
    }

    /// The App's own JWT (RS256, ten minutes at most, `iat` a minute back
    /// for clock drift).
    fn jwt(&self) -> anyhow::Result<String> {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let head = B64.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let body = B64.encode(
            json!({"iat": now - 60, "exp": now + 540, "iss": self.id})
                .to_string()
                .as_bytes(),
        );
        let signing = format!("{head}.{body}");
        let mut sig = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signing.as_bytes(),
                &mut sig,
            )
            .map_err(|_| anyhow::anyhow!("signing the App's JWT"))?;
        Ok(format!("{signing}.{}", B64.encode(sig)))
    }

    fn get(&self, path: &str, bearer: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}{path}", self.api))
            .bearer_auth(bearer)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    /// Whether `login` owns the GitHub organization `org`, asked with that
    /// organization's own installation (the App needs Members: read).
    async fn administers(&self, installation: i64, org: &str, login: &str) -> bool {
        #[derive(Deserialize)]
        struct Membership {
            state: String,
            role: String,
        }
        let t = match self.token(installation).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(installation, %org, error = %format!("{e:#}"), "no token to check org ownership");
                return false;
            }
        };
        let res = match self
            .get(&format!("/orgs/{org}/memberships/{login}"), &t.token)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(installation, %org, error = %e, "checking org ownership failed");
                return false;
            }
        };
        let status = res.status();
        if !status.is_success() {
            // 403: the App lacks Organization > Members: read; 404: not a member.
            tracing::info!(installation, %org, %login, %status, "not linkable: membership not readable");
            return false;
        }
        match res.json::<Membership>().await {
            Ok(m) if m.state == "active" && m.role == "admin" => true,
            Ok(m) => {
                tracing::info!(installation, %org, %login, state = %m.state, role = %m.role, "not linkable: not an active owner");
                false
            }
            Err(e) => {
                tracing::warn!(installation, %org, error = %e, "reading org membership failed");
                false
            }
        }
    }
}

#[async_trait]
impl GitHubApp for App {
    fn ready(&self) -> bool {
        true
    }

    async fn install_url(&self) -> anyhow::Result<Option<String>> {
        let slug = self.slug().await?;
        Ok(Some(format!(
            "https://github.com/apps/{slug}/installations/new"
        )))
    }

    async fn bot(&self) -> anyhow::Result<Option<Bot>> {
        let bot = self
            .bot
            .get_or_try_init(|| async {
                #[derive(Deserialize)]
                struct User {
                    id: i64,
                }
                let slug = self.slug().await?;
                // The bot user is public; a JWT is not a user token, so ask
                // without one.
                let u: User = self
                    .http
                    .get(format!("{}/users/{slug}%5Bbot%5D", self.api))
                    .header("Accept", "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28")
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                anyhow::Ok(Bot::new(&slug, u.id))
            })
            .await?;
        Ok(Some(bot.clone()))
    }

    async fn linkable(&self, person: &GitHubPerson) -> anyhow::Result<Vec<Installation>> {
        // Users are matched by their numeric id, which never changes hands.
        let all = self.installations_with_ids().await?;
        tracing::info!(installations = all.len(), person = %person.login, "listing linkable installations");
        let mut out = Vec::new();
        for (account_id, i) in all {
            let mine = match i.kind.as_str() {
                "User" => account_id.to_string() == person.id,
                "Organization" => self.administers(i.id, &i.account, &person.login).await,
                _ => false,
            };
            if mine {
                out.push(i);
            }
        }
        Ok(out)
    }

    async fn repository_count(&self, installation: i64) -> anyhow::Result<Option<i64>> {
        #[derive(Deserialize)]
        struct Page {
            total_count: i64,
        }
        let t = self.token(installation).await?;
        let p: Page = self
            .get("/installation/repositories?per_page=1", &t.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(Some(p.total_count))
    }

    async fn repo_reach(
        &self,
        repo: &str,
        login: Option<&str>,
    ) -> anyhow::Result<Option<RepoReach>> {
        #[derive(Deserialize)]
        struct Account {
            login: String,
        }
        #[derive(Deserialize, Default)]
        struct Permissions {
            contents: Option<String>,
        }
        #[derive(Deserialize)]
        struct Found {
            id: i64,
            account: Account,
            #[serde(default)]
            permissions: Permissions,
        }
        #[derive(Deserialize)]
        struct Person {
            permission: String,
        }
        let res = self
            .get(&format!("/repos/{repo}/installation"), &self.jwt()?)
            .send()
            .await?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Some(RepoReach::NotInstalled));
        }
        let found: Found = res.error_for_status()?.json().await?;
        let person = match login {
            None => None,
            Some(login) => {
                let t = self.token(found.id).await?;
                let res = self
                    .get(
                        &format!("/repos/{repo}/collaborators/{login}/permission"),
                        &t.token,
                    )
                    .send()
                    .await?;
                if res.status().is_success() {
                    res.json::<Person>().await.ok().map(|p| p.permission)
                } else {
                    tracing::info!(%repo, %login, status = %res.status(), "a person's permission is not readable");
                    None
                }
            }
        };
        Ok(Some(RepoReach::Installed {
            account: found.account.login,
            contents: found.permissions.contents,
            person,
        }))
    }

    async fn token(&self, installation: i64) -> anyhow::Result<InstallationToken> {
        #[derive(Deserialize)]
        struct Answer {
            token: String,
            #[serde(with = "time::serde::rfc3339")]
            expires_at: OffsetDateTime,
        }
        let a: Answer = self
            .http
            .post(format!(
                "{}/app/installations/{installation}/access_tokens",
                self.api
            ))
            .bearer_auth(self.jwt()?)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(InstallationToken {
            token: a.token,
            expires_at: a.expires_at,
        })
    }
}

impl App {
    /// The App's slug, from GitHub once.
    async fn slug(&self) -> anyhow::Result<String> {
        self.slug
            .get_or_try_init(|| async {
                #[derive(Deserialize)]
                struct Me {
                    slug: String,
                }
                let me: Me = self
                    .get("/app", &self.jwt()?)
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                anyhow::Ok(me.slug)
            })
            .await
            .cloned()
    }

    async fn installations_with_ids(&self) -> anyhow::Result<Vec<(i64, Installation)>> {
        #[derive(Deserialize)]
        struct Account {
            login: String,
            #[serde(rename = "type")]
            kind: String,
            id: i64,
        }
        #[derive(Deserialize)]
        struct Raw {
            id: i64,
            account: Account,
        }
        let jwt = self.jwt()?;
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let batch: Vec<Raw> = self
                .get(
                    &format!("/app/installations?per_page=100&page={page}"),
                    &jwt,
                )
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let n = batch.len();
            all.extend(batch.into_iter().map(|r| {
                (
                    r.account.id,
                    Installation {
                        id: r.id,
                        account: r.account.login,
                        kind: r.account.kind,
                    },
                )
            }));
            if n < 100 {
                break;
            }
        }
        Ok(all)
    }
}

/// An RSA private key from PEM: PKCS #1, as GitHub hands it out, or
/// PKCS #8.
fn rsa_key(pem: &str) -> anyhow::Result<RsaKeyPair> {
    let pkcs1 = pem.contains("BEGIN RSA PRIVATE KEY");
    let b64: String = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    let der = STANDARD
        .decode(b64)
        .map_err(|_| anyhow::anyhow!("the GitHub App key is not PEM"))?;
    let key = if pkcs1 {
        RsaKeyPair::from_der(&der)
    } else {
        RsaKeyPair::from_pkcs8(&der)
    };
    key.map_err(|e| anyhow::anyhow!("the GitHub App key is not an RSA private key: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bot_identity_is_githubs_noreply_address() {
        let b = Bot::new("quark-dev", 123);
        assert_eq!(b.name, "quark-dev[bot]");
        assert_eq!(b.email, "123+quark-dev[bot]@users.noreply.github.com");
    }

    #[test]
    fn a_pem_that_is_not_a_key_is_refused() {
        assert!(
            rsa_key("-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----")
                .is_err()
        );
        assert!(rsa_key("not pem at all").is_err());
    }
}
