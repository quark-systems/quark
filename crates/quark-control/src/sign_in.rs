//! Who may sign in to this Quark Cloud.
//!
//! Open by default: anyone the identity provider vouches for. Under the
//! allowlist rule only GitHub accounts on the allowlist
//! may (by numeric id, which a rename can't change), plus its deployment
//! admins (`QUARK_CONTROL_ADMINS`, GitHub ids) who manage the list in the
//! console, plus anyone a pending org invitation names: signing in puts them
//! on the list. Taking someone off ends their sign-ins at once; their
//! access tokens run out within minutes. Dev and test identities, which
//! exist only on a Quark Cloud on this machine, are never limited.
//!
//! The rule is an instance setting its admins change in the console.
//! `QUARK_CONTROL_SIGN_IN` only seeds it the first time Quark Cloud starts.

use std::sync::Arc;

use crate::App;

/// The identity provider whose subjects the allowlist holds.
pub const GITHUB: &str = "github";

/// Finds a GitHub account's numeric id and login from a login as typed.
#[async_trait::async_trait]
pub trait Lookup: Send + Sync {
    /// `(id, login)`; `None` when there is no such account.
    async fn github_user(&self, login: &str) -> anyhow::Result<Option<(String, String)>>;
}

/// GitHub's public users API.
pub struct GitHubLookup {
    http: reqwest::Client,
}

impl GitHubLookup {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .user_agent("quark-control")
                .timeout(std::time::Duration::from_secs(10))
                .build()?,
        })
    }
}

#[async_trait::async_trait]
impl Lookup for GitHubLookup {
    async fn github_user(&self, login: &str) -> anyhow::Result<Option<(String, String)>> {
        let r = self
            .http
            .get(format!("https://api.github.com/users/{login}"))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let v: serde_json::Value = r.error_for_status()?.json().await?;
        Ok(match (v["id"].as_u64(), v["login"].as_str()) {
            (Some(id), Some(l)) if v["type"] == "User" => Some((id.to_string(), l.to_string())),
            _ => None,
        })
    }
}

/// The instance setting that holds the sign-in rule.
pub const RULE: &str = "sign_in";

/// This Quark Cloud's sign-in config.
#[derive(Clone)]
pub struct Policy {
    /// The rule the deployment seeds: only the allowlist (and admins, and
    /// people invited) may sign in. The stored rule, once there, wins.
    pub allowlist: bool,
    /// Deployment admins' GitHub ids: always allowed; they manage the list.
    pub admins: Vec<String>,
    pub lookup: Arc<dyn Lookup>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            allowlist: false,
            admins: Vec::new(),
            lookup: Arc::new(NoLookup),
        }
    }
}

struct NoLookup;

#[async_trait::async_trait]
impl Lookup for NoLookup {
    async fn github_user(&self, _login: &str) -> anyhow::Result<Option<(String, String)>> {
        Ok(None)
    }
}

impl Policy {
    /// From `QUARK_CONTROL_SIGN_IN` (`open` or `allowlist`) and
    /// `QUARK_CONTROL_ADMINS` (GitHub ids, comma or space separated).
    pub fn parse(mode: &str, admins: &str, lookup: Arc<dyn Lookup>) -> anyhow::Result<Self> {
        let allowlist = match mode.trim() {
            "" | "open" => false,
            "allowlist" => true,
            other => anyhow::bail!("QUARK_CONTROL_SIGN_IN is open or allowlist, not {other:?}"),
        };
        let admins: Vec<String> = admins
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if let Some(bad) = admins
            .iter()
            .find(|a| !a.bytes().all(|b| b.is_ascii_digit()))
        {
            anyhow::bail!("QUARK_CONTROL_ADMINS holds GitHub user ids (numbers), not {bad:?}");
        }
        if allowlist && admins.is_empty() {
            anyhow::bail!("QUARK_CONTROL_SIGN_IN=allowlist needs QUARK_CONTROL_ADMINS, or nobody could add anyone");
        }
        Ok(Self {
            allowlist,
            admins,
            lookup,
        })
    }

    pub fn mode(&self) -> &'static str {
        if self.allowlist {
            "allowlist"
        } else {
            "open"
        }
    }

    fn is_admin(&self, github_id: &str) -> bool {
        self.admins.iter().any(|a| a == github_id)
    }
}

/// Stores the deployment's rule as the instance setting, unless one is
/// stored already. Called once at start.
pub async fn seed(app: &App) -> anyhow::Result<()> {
    app.db.seed_instance_setting(RULE, app.sign_in.mode()).await
}

/// Whether only the allowlist may sign in now: the stored rule, else the
/// deployment's. Without admins nobody could manage a list, so it's open.
pub async fn allowlist(app: &App) -> anyhow::Result<bool> {
    if app.sign_in.admins.is_empty() {
        return Ok(false);
    }
    Ok(match app.db.instance_setting(RULE).await?.as_deref() {
        Some("allowlist") => true,
        Some(_) => false,
        None => app.sign_in.allowlist,
    })
}

/// The rule now, `open` or `allowlist`.
pub async fn mode(app: &App) -> anyhow::Result<&'static str> {
    Ok(if allowlist(app).await? {
        "allowlist"
    } else {
        "open"
    })
}

/// Whether someone the identity provider vouched for may sign in. A pending
/// invitation naming their login puts them on the allowlist.
pub async fn may_sign_in(
    app: &App,
    provider: &str,
    subject: &str,
    login: Option<&str>,
) -> anyhow::Result<bool> {
    let p = &app.sign_in;
    if provider != GITHUB || p.is_admin(subject) || !allowlist(app).await? {
        return Ok(true);
    }
    if app.db.sign_in_allowed(subject).await? {
        return Ok(true);
    }
    if let Some(login) = login {
        if !app.db.invitations_for_login(login).await?.is_empty() {
            app.db
                .allow_sign_in(subject, Some(login), "invitation", None)
                .await?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a signed-in person may still get tokens.
pub async fn user_may(app: &App, user_id: &str) -> anyhow::Result<bool> {
    if !allowlist(app).await? {
        return Ok(true);
    }
    match app.db.identity_of(user_id, GITHUB).await? {
        Some((subject, login)) => may_sign_in(app, GITHUB, &subject, login.as_deref()).await,
        None => Ok(true),
    }
}

/// Whether the person is one of this deployment's admins.
pub async fn is_admin(app: &App, user_id: &str) -> anyhow::Result<bool> {
    if app.sign_in.admins.is_empty() {
        return Ok(false);
    }
    Ok(app
        .db
        .identity_of(user_id, GITHUB)
        .await?
        .is_some_and(|(s, _)| app.sign_in.is_admin(&s)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_rule() {
        let l: Arc<dyn Lookup> = Arc::new(NoLookup);
        let p = Policy::parse("", "", l.clone()).unwrap();
        assert!(!p.allowlist);
        let p = Policy::parse("allowlist", "123, 456", l.clone()).unwrap();
        assert!(p.allowlist);
        assert_eq!(p.admins, ["123", "456"]);
        assert!(p.is_admin("456") && !p.is_admin("4567"));
        assert!(
            Policy::parse("allowlist", "", l.clone()).is_err(),
            "no admins"
        );
        assert!(
            Policy::parse("allowlist", "mattsanchez", l.clone()).is_err(),
            "logins aren't ids"
        );
        assert!(Policy::parse("closed", "1", l).is_err());
    }
}
