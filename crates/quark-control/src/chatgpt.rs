//! Codex signed in with a person's ChatGPT plan, on Quark Cloud.
//!
//! Quark Cloud runs Codex's own device sign-in at auth.openai.com for the
//! person (their You page shows the code, they enter it at OpenAI), hands
//! the tokens it gets to the Quark Cluster's edge as their `chatgpt`
//! sign-in, and forgets them. The edge puts the access token on the
//! chatgpt.com requests of every runtime the person owns and refreshes it;
//! a runtime's Codex holds only a placeholder login. Quark Cloud keeps the
//! account's email (to tell sign-ins apart), its ChatGPT account id and its
//! plan, none of them secret: the runtime's placeholder login carries them.

use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// Codex's public OAuth client at auth.openai.com.
pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

/// Where the person enters the code.
pub const VERIFY_PATH: &str = "/codex/device";

/// A device sign-in under way: the person enters `user_code` at
/// `verification_uri`. `device_auth_id` and `user_code` together let the
/// holder finish it, so only the person who started it gets them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceCode {
    pub device_auth_id: String,
    pub user_code: String,
    pub verification_uri: String,
    /// Seconds between polls.
    pub interval: u64,
}

/// What a finished sign-in gave: never logged, never kept here.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    pub expires_in: Option<i64>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens { .. }")
    }
}

/// The ChatGPT account a sign-in is for, from its ID token's claims.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Account {
    pub email: Option<String>,
    /// The `chatgpt-account-id` Codex sends.
    pub account_id: String,
    /// `plus`, `pro`, `team`, ...
    pub plan: Option<String>,
}

/// Reads an ID token's claims without checking its signature: it came
/// straight from auth.openai.com over TLS, and only names the account.
pub fn account_of(id_token: &str) -> Option<Account> {
    let payload = id_token.split('.').nth(1)?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let c: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let auth = c.get("https://api.openai.com/auth")?;
    let text = |v: Option<&serde_json::Value>| {
        v.and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 200)
            .map(str::to_string)
    };
    Some(Account {
        email: text(c.get("email")),
        account_id: text(auth.get("chatgpt_account_id"))?,
        plan: text(auth.get("chatgpt_plan_type")),
    })
}

/// OpenAI's device sign-in for Codex.
#[async_trait::async_trait]
pub trait OpenAiAuth: Send + Sync {
    /// Starts a sign-in.
    async fn start(&self) -> anyhow::Result<DeviceCode>;
    /// Finishes it once the person has entered the code: `None` while they
    /// haven't yet.
    async fn finish(&self, device_auth_id: &str, user_code: &str)
        -> anyhow::Result<Option<Tokens>>;
}

/// auth.openai.com.
pub struct OpenAi {
    base: String,
    http: reqwest::Client,
}

impl OpenAi {
    pub fn new(base: &str) -> anyhow::Result<Self> {
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .user_agent("quark-control")
                .timeout(std::time::Duration::from_secs(20))
                .build()?,
        })
    }
}

#[async_trait::async_trait]
impl OpenAiAuth for OpenAi {
    async fn start(&self) -> anyhow::Result<DeviceCode> {
        #[derive(Deserialize)]
        struct R {
            device_auth_id: String,
            #[serde(alias = "usercode")]
            user_code: String,
            #[serde(default)]
            interval: serde_json::Value,
        }
        let res = self
            .http
            .post(format!("{}/api/accounts/deviceauth/usercode", self.base))
            .json(&serde_json::json!({"client_id": CLIENT_ID}))
            .send()
            .await?;
        if !res.status().is_success() {
            anyhow::bail!("auth.openai.com answered {} to a new sign-in", res.status());
        }
        let r: R = res.json().await?;
        // OpenAI sends the interval as a string or a number.
        let interval = match &r.interval {
            serde_json::Value::Number(n) => n.as_u64(),
            serde_json::Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
        .unwrap_or(5)
        .clamp(2, 30);
        Ok(DeviceCode {
            device_auth_id: r.device_auth_id,
            user_code: r.user_code,
            verification_uri: format!("{}{VERIFY_PATH}", self.base),
            interval,
        })
    }

    async fn finish(
        &self,
        device_auth_id: &str,
        user_code: &str,
    ) -> anyhow::Result<Option<Tokens>> {
        #[derive(Deserialize)]
        struct Code {
            authorization_code: String,
            code_verifier: String,
        }
        let res = self
            .http
            .post(format!("{}/api/accounts/deviceauth/token", self.base))
            .json(&serde_json::json!({"device_auth_id": device_auth_id, "user_code": user_code}))
            .send()
            .await?;
        // Not entered yet.
        if matches!(res.status().as_u16(), 403 | 404) {
            return Ok(None);
        }
        if !res.status().is_success() {
            anyhow::bail!("auth.openai.com answered {} to the sign-in", res.status());
        }
        let code: Code = res.json().await?;
        let res = self
            .http
            .post(format!("{}/oauth/token", self.base))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code.authorization_code.as_str()),
                (
                    "redirect_uri",
                    format!("{}/deviceauth/callback", self.base).as_str(),
                ),
                ("client_id", CLIENT_ID),
                ("code_verifier", code.code_verifier.as_str()),
            ])
            .send()
            .await?;
        if !res.status().is_success() {
            // Never the body: it may carry tokens.
            anyhow::bail!(
                "auth.openai.com answered {} to the code exchange",
                res.status()
            );
        }
        #[derive(Deserialize)]
        struct T {
            access_token: String,
            refresh_token: String,
            id_token: String,
            #[serde(default)]
            expires_in: Option<i64>,
        }
        let t: T = res.json().await?;
        Ok(Some(Tokens {
            access_token: t.access_token,
            refresh_token: t.refresh_token,
            id_token: t.id_token,
            expires_in: t.expires_in,
        }))
    }
}

/// The tokens as the edge takes them (workspace-gateway's
/// `parseChatGPTTokens`): one line of JSON.
pub fn edge_key(t: &Tokens) -> String {
    let mut v = serde_json::json!({
        "access_token": t.access_token,
        "refresh_token": t.refresh_token,
    });
    if let Some(e) = t.expires_in.filter(|e| *e > 0) {
        v["expires_in"] = e.into();
    }
    v.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(claims: serde_json::Value) -> String {
        let b = |v: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        format!("{}.{}.sig", b(b"{}"), b(claims.to_string().as_bytes()))
    }

    #[test]
    fn an_id_token_names_the_account() {
        let t = jwt(serde_json::json!({
            "email": "jane@example.com",
            "https://api.openai.com/auth": {"chatgpt_account_id": "acc-1", "chatgpt_plan_type": "pro"},
        }));
        assert_eq!(
            account_of(&t),
            Some(Account {
                email: Some("jane@example.com".into()),
                account_id: "acc-1".into(),
                plan: Some("pro".into()),
            })
        );
        // No ChatGPT account: not a Codex sign-in.
        assert_eq!(account_of(&jwt(serde_json::json!({"email": "x"}))), None);
        assert_eq!(account_of("not-a-jwt"), None);
    }

    #[test]
    fn the_edge_gets_one_line_without_the_id_token() {
        let t = Tokens {
            access_token: "a".into(),
            refresh_token: "r".into(),
            id_token: "i".into(),
            expires_in: Some(60),
        };
        let k = edge_key(&t);
        assert!(!k.contains('\n') && !k.contains("\"i\""));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&k).unwrap(),
            serde_json::json!({"access_token": "a", "refresh_token": "r", "expires_in": 60})
        );
        assert_eq!(format!("{t:?}"), "Tokens { .. }");
    }
}
