//! The owner's own agent sign-ins on a project runtime (a Quark Cluster's
//! core).
//!
//! A person saves a Claude token (`claude setup-token`) or an Anthropic API
//! key, a Kiro key or Builder ID sign-in, an IBM Bob key, or an OpenAI API
//! key or ChatGPT sign-in for Codex once, on Quark Cloud's You page. The Quark Cluster keeps it sealed
//! at its edge and adds it to the requests of every runtime they own, so it
//! never enters a runtime. The core asks Quark Cloud whose it is and which
//! kinds they keep ([`crate::remote_core::Core::owner_agents`]) and keeps one
//! account per kind, owned by them, whose secret is a placeholder: the harness
//! starts signed in, sends the placeholder, and the edge swaps it. A runtime
//! is its owner's alone, so nobody else's work uses it.
//!
//! The org's agent policies still bind: a kind the org doesn't allow, or a
//! way of signing in it doesn't allow (a Claude token is a subscription, a
//! Kiro or Bob key an API key), gets no account.

use quark_systems::{AccountOwner, CreateAccount};

use crate::accounts::Accounts;
use crate::agent_policies::{AgentPolicy, Way};

/// The label an account this module keeps is stored under; others are never
/// touched. It is listed by its agent and owner instead
/// ([`crate::accounts::kept_label`]), and its `source` is `account`.
pub const LABEL: &str = "Your sign-in on Quark Cloud";

/// What the harness sends in place of the key. The Quark Cluster's edge
/// replaces it with the owner's own; anywhere else it signs in to nothing.
/// Shaped like a Claude token, in case the harness looks at its shape, and
/// ending in the owner's id: two accounts never hold the same secret.
pub const PLACEHOLDER: &str = "sk-ant-oat01-quark-person-agent-key-added-at-egress";

fn placeholder(owner: &str) -> String {
    format!("{PLACEHOLDER}-{owner}")
}

/// The owner a runtime's sign-ins are for, and the kinds they keep.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct OwnerAgents {
    pub owner: Option<OwnerRef>,
    pub agents: Vec<String>,
    /// The issue trackers the owner signed in to that the org has on.
    #[serde(default)]
    pub trackers: Vec<OwnerTracker>,
    /// The org's cloud accounts the owner may use.
    #[serde(default)]
    pub cloud_accounts: Vec<OwnerCloudAccount>,
    /// Codex signs in with the owner's ChatGPT plan, not a key: the account
    /// its placeholder login names.
    #[serde(default)]
    pub codex_chatgpt: Option<CodexChatGpt>,
    /// Claude signs in with the owner's Anthropic API key, not a
    /// subscription's token: a key account, whose placeholder the edge
    /// replaces in `x-api-key`.
    #[serde(default)]
    pub claude_api_key: bool,
    /// Kiro signs in with the owner's AWS Builder ID, not a key: where its
    /// placeholder login says it signed in.
    #[serde(default)]
    pub kiro_sso: Option<KiroSso>,
}

/// Where the owner's Kiro sign-in is from. Not secret: the edge adds the
/// token Kiro sends.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct KiroSso {
    pub start_url: String,
    pub region: String,
}

/// The owner's ChatGPT account for Codex. Not secret: Codex sends the id as
/// `chatgpt-account-id`, beside the token the edge adds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct CodexChatGpt {
    pub account_id: String,
    #[serde(default)]
    pub plan: Option<String>,
}

/// One of the org's cloud accounts the runtime's owner may use: a Project of
/// theirs may choose it, and its workers then get an hour's credentials.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct OwnerCloudAccount {
    pub id: String,
    pub name: String,
    /// The AWS account id.
    pub account: String,
    pub provider: String,
    /// The region agents use in it unless the Project chooses another.
    #[serde(default)]
    pub default_region: Option<String>,
    /// The roles agents may pass to AWS services with it. Credentials kept
    /// from before a change are asked for again ([`crate::cloud_credentials`]).
    #[serde(default)]
    pub pass_roles: Vec<String>,
}

static CLOUD_ACCOUNTS: std::sync::RwLock<Vec<OwnerCloudAccount>> =
    std::sync::RwLock::new(Vec::new());

/// Records the cloud accounts the owner may use, as Quark Cloud last said.
pub fn set_cloud_accounts(accounts: Vec<OwnerCloudAccount>) {
    *CLOUD_ACCOUNTS.write().unwrap_or_else(|e| e.into_inner()) = accounts;
}

/// The cloud accounts the owner may use.
pub fn cloud_accounts() -> Vec<OwnerCloudAccount> {
    CLOUD_ACCOUNTS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// An issue tracker the owner signed in to on Quark Cloud: the edge adds
/// their token to this runtime's requests to its host, so a Project using
/// it needs no token of its own.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct OwnerTracker {
    /// `jira` or `linear`.
    pub kind: String,
    /// Jira: the org's site, as `acme.atlassian.net`.
    #[serde(default)]
    pub site: Option<String>,
    /// Linear: the org's workspace.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Jira: the owner's Atlassian email.
    #[serde(default)]
    pub email: Option<String>,
}

/// What a Project sends as its Jira or Linear token when the edge adds the
/// owner's own: never a real token.
pub const TRACKER_PLACEHOLDER: &str = "quark-tracker-token-added-at-egress";

static EDGE_TRACKERS: std::sync::RwLock<Vec<OwnerTracker>> = std::sync::RwLock::new(Vec::new());

/// Records the trackers the edge signs this runtime in to, as Quark Cloud
/// last said.
pub fn set_edge_trackers(trackers: Vec<OwnerTracker>) {
    *EDGE_TRACKERS.write().unwrap_or_else(|e| e.into_inner()) = trackers;
}

/// The tracker of `kind` the edge signs this runtime in to, if any.
pub fn edge_tracker(kind: &str) -> Option<OwnerTracker> {
    EDGE_TRACKERS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|t| t.kind == kind)
        .cloned()
}

static EDGE_OWNER: std::sync::RwLock<Option<OwnerRef>> = std::sync::RwLock::new(None);

/// Records whose sign-ins the edge adds to this runtime's requests, as
/// Quark Cloud last said. `None` off a Quark Cluster.
pub fn set_edge_owner(owner: Option<OwnerRef>) {
    *EDGE_OWNER.write().unwrap_or_else(|e| e.into_inner()) = owner;
}

/// Whether Quark Cloud keeps this runtime's owner's sign-in for `harness`
/// with their account: one kept in the runtime itself is then refused
/// ([`KEPT_WITH_ACCOUNT`]).
pub fn kept_with_account(harness: &str) -> bool {
    kept_with(
        harness,
        EDGE_OWNER
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref(),
    )
}

fn kept_with(harness: &str, edge_owner: Option<&OwnerRef>) -> bool {
    kind_of(harness).is_some() && edge_owner.is_some()
}

/// The error code for a sign-in the runtime won't keep itself.
pub const KEPT_WITH_ACCOUNT: &str = "kept_with_account";

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct OwnerRef {
    pub id: String,
    pub name: String,
}

/// The harness that uses a sign-in of `kind` (quark-control
/// `PERSON_AGENT_KINDS`), and how it signs in.
pub fn harness_of(kind: &str) -> Option<(&'static str, Way)> {
    match kind {
        "claude" => Some(("claude-code", Way::Subscription)),
        "bob" => Some(("bob", Way::ApiKey)),
        "kiro" => Some(("kiro", Way::ApiKey)),
        "codex" => Some(("codex", Way::ApiKey)),
        _ => None,
    }
}

/// The kind of sign-in a harness uses: [`harness_of`] the other way round.
pub fn kind_of(harness: &str) -> Option<&'static str> {
    ["claude", "bob", "kiro", "codex"]
        .into_iter()
        .find(|k| harness_of(k).is_some_and(|(h, _)| h == harness))
}

/// Whether `a` is an account this module keeps: a placeholder key or
/// token, or Codex's or Kiro's placeholder login.
pub fn kept(a: &quark_systems::Account) -> bool {
    a.source == Some(quark_systems::AccountSource::Account)
        && !a.default
        && (a.api_key
            || a.token
            || a.config_dir.as_deref().is_some_and(|d| {
                let d = std::path::Path::new(d);
                is_chatgpt_dir(d) || is_kiro_sso_dir(d)
            }))
}

/// The harnesses `owner` keeps a sign-in for that the org allows.
pub fn wanted(kinds: &[String], policies: &[AgentPolicy]) -> Vec<(&'static str, Way)> {
    wanted_with(
        &OwnerAgents {
            agents: kinds.to_vec(),
            ..OwnerAgents::default()
        },
        policies,
    )
}

/// [`wanted`] for what Quark Cloud said: Codex signed in with a ChatGPT
/// plan, Claude with an Anthropic API key, or Kiro with a Builder ID, where
/// it says so.
fn wanted_with(agents: &OwnerAgents, policies: &[AgentPolicy]) -> Vec<(&'static str, Way)> {
    let chatgpt = agents.codex_chatgpt.is_some();
    let builder_id = agents.kiro_sso.is_some();
    agents
        .agents
        .iter()
        .filter_map(|k| harness_of(k))
        .map(|(h, way)| match h {
            "codex" if chatgpt => (h, Way::Subscription),
            "claude-code" if agents.claude_api_key => (h, Way::ApiKey),
            "kiro" if builder_id => (h, Way::Subscription),
            _ => (h, way),
        })
        .filter(|(h, way)| crate::agent_policies::check(policies, h, *way).is_ok())
        .collect()
}

/// How a kept account signs in: a key, or a token or login.
fn way_of(a: &quark_systems::Account) -> Way {
    if a.api_key {
        Way::ApiKey
    } else {
        Way::Subscription
    }
}

/// The variable a Codex launch carries its placeholder ChatGPT login in, as
/// base64 of its `auth.json`, for a worker host to write before it starts
/// (`quark_harness::prepare_folder`). Not secret: no token in it works.
pub const CODEX_LOGIN_ENV: &str = "QUARK_CODEX_CHATGPT_AUTH";

/// Where the owner's placeholder ChatGPT login for Codex lives on the core:
/// an account directory (`CODEX_HOME`) of its own.
pub fn chatgpt_dir(home: &std::path::Path, owner: &str) -> std::path::PathBuf {
    home.join("person-agents")
        .join(format!("codex-chatgpt-{owner}"))
}

/// Whether `dir` is one [`chatgpt_dir`] made.
pub fn is_chatgpt_dir(dir: &std::path::Path) -> bool {
    dir.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("codex-chatgpt-"))
        && dir
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == "person-agents")
}

/// Codex's `auth.json` for a ChatGPT login whose tokens are placeholders:
/// Codex starts signed in to `account`, sends the access token on
/// chatgpt.com, and the edge replaces it with the owner's own. The tokens
/// say they last ten years, so Codex never tries to refresh them itself.
pub fn placeholder_login(account: &CodexChatGpt, owner: &str) -> serde_json::Value {
    use base64::Engine as _;
    let b64 = |v: &serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
    };
    let now = time::OffsetDateTime::now_utc();
    let mut auth = serde_json::json!({"chatgpt_account_id": account.account_id});
    if let Some(plan) = &account.plan {
        auth["chatgpt_plan_type"] = plan.clone().into();
    }
    let claims = serde_json::json!({
        "exp": (now + time::Duration::days(3650)).unix_timestamp(),
        "https://api.openai.com/auth": auth,
    });
    let jwt = format!(
        "{}.{}.quark-placeholder",
        b64(&serde_json::json!({"alg": "none", "typ": "JWT"})),
        b64(&claims)
    );
    serde_json::json!({
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": jwt,
            "access_token": jwt,
            "refresh_token": format!("quark-placeholder-refresh-added-at-egress-{owner}"),
            "account_id": account.account_id,
        },
        "last_refresh": now
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    })
}

/// Writes the owner's placeholder login into its directory, made private.
fn write_placeholder(
    dir: &std::path::Path,
    account: &CodexChatGpt,
    owner: &str,
) -> std::io::Result<()> {
    write_private(dir, "auth.json", &placeholder_login(account, owner))
}

/// The variable a Kiro launch carries its placeholder Builder ID login in,
/// as base64 of [`kiro_login`], for `quark_harness::prepare_folder` to
/// write into Kiro's store wherever it starts: Kiro keeps one login per
/// home folder, so it has no account directory to point at. Not secret: no
/// token in it works.
pub const KIRO_LOGIN_ENV: &str = "QUARK_KIRO_SSO_LOGIN";

/// Where the owner's placeholder Kiro login lives on the core.
pub fn kiro_sso_dir(home: &std::path::Path, owner: &str) -> std::path::PathBuf {
    home.join("person-agents").join(format!("kiro-sso-{owner}"))
}

/// Whether `dir` is one [`kiro_sso_dir`] made.
pub fn is_kiro_sso_dir(dir: &std::path::Path) -> bool {
    dir.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("kiro-sso-"))
        && dir
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == "person-agents")
}

/// Kiro's Builder ID login with placeholder tokens and client: the rows
/// Kiro keeps (`kirocli:odic:token`, `kirocli:odic:device-registration`),
/// as `{"token", "registration"}`. Kiro starts signed in, sends the access
/// token to its service, and the edge replaces it with the owner's own.
/// `prepare_folder` dates them ten years out when it writes them, so Kiro
/// never refreshes them itself.
pub fn kiro_login(sso: &KiroSso, owner: &str) -> serde_json::Value {
    let scopes = [
        "codewhisperer:completions",
        "codewhisperer:analysis",
        "codewhisperer:conversations",
    ];
    serde_json::json!({
        "token": {
            "access_token": format!("quark-placeholder-access-added-at-egress-{owner}"),
            "refresh_token": format!("quark-placeholder-refresh-added-at-egress-{owner}"),
            "region": sso.region,
            "start_url": sso.start_url,
            "oauth_flow": "DeviceCode",
            "scopes": scopes,
        },
        "registration": {
            "client_id": "quark-placeholder-client",
            "client_secret": "quark-placeholder-client-secret",
            "region": sso.region,
            "oauth_flow": "DeviceCode",
            "scopes": scopes,
        },
    })
}

/// Writes `value` as `file` in `dir`, both private.
fn write_private(
    dir: &std::path::Path,
    file: &str,
    value: &serde_json::Value,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = dir.join(format!(".{file}.quark"));
    std::fs::write(&tmp, value.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, dir.join(file))
}

/// Whether account `a` is `owner`'s (a Quark Cloud person, by id): by
/// issuer and subject, never by id alone. `own_issuer` is this Quark's
/// own Quark Cloud address, when known.
fn account_is_owner(a: &quark_systems::Account, owner_id: &str, own_issuer: Option<&str>) -> bool {
    a.owner.as_ref().is_some_and(|w| {
        crate::person::records_match(
            &crate::person::StoredPerson {
                issuer: w.issuer.clone(),
                subject: w.user_id.clone(),
                proof: "quark_cloud".into(),
            },
            &crate::person::StoredPerson {
                issuer: own_issuer.unwrap_or_default().to_owned(),
                subject: owner_id.to_owned(),
                proof: "quark_cloud".into(),
            },
            own_issuer,
        )
    })
}

/// Makes the owner's accounts match `agents`: one placeholder account per
/// kind they keep, owned by them, with an installed harness; none for a kind
/// they no longer keep, the org no longer allows, or someone who no longer
/// owns the runtime. Returns the changes made, for the log.
pub async fn reconcile(
    accounts: &Accounts,
    agents: &OwnerAgents,
    policies: &[AgentPolicy],
) -> anyhow::Result<Vec<String>> {
    let have = accounts.list().await?;
    let owner = agents.owner.as_ref();
    let mut want: Vec<(&str, Way)> = Vec::new();
    if owner.is_some() {
        for (h, way) in wanted_with(agents, policies) {
            if accounts.installed(h).await {
                want.push((h, way));
            }
        }
    }
    let theirs = |a: &quark_systems::Account| {
        owner.is_some_and(|o| account_is_owner(a, &o.id, accounts.own_issuer().as_deref()))
    };
    let mut changes = Vec::new();
    let wanted_as =
        |a: &quark_systems::Account| want.iter().any(|(h, w)| *h == a.harness && *w == way_of(a));
    for a in have
        .iter()
        .filter(|a| kept(a) && !a.removing && !(theirs(a) && wanted_as(a)))
    {
        // Running work keeps it until it finishes.
        if accounts.remove_when_idle(&a.id).await?.0 {
            changes.push(format!("removed {} for {}", a.id, a.harness));
        } else {
            changes.push(format!("removing {} for {} once idle", a.id, a.harness));
        }
    }
    // Codex with a ChatGPT plan signs in with a placeholder login in a
    // directory of its own, kept current every round.
    let chatgpt = match (owner, &agents.codex_chatgpt) {
        (Some(o), Some(account)) if want.contains(&("codex", Way::Subscription)) => {
            let dir = chatgpt_dir(&accounts.home(), &o.id);
            match write_placeholder(&dir, account, &o.id) {
                Ok(()) => Some(dir),
                Err(e) => {
                    tracing::warn!(error = %e, "could not write Codex's placeholder ChatGPT login");
                    None
                }
            }
        }
        _ => None,
    };
    // Kiro with a Builder ID likewise, its login carried to every launch.
    let builder_id = match (owner, &agents.kiro_sso) {
        (Some(o), Some(sso)) if want.contains(&("kiro", Way::Subscription)) => {
            let dir = kiro_sso_dir(&accounts.home(), &o.id);
            match write_private(&dir, "login.json", &kiro_login(sso, &o.id)) {
                Ok(()) => Some(dir),
                Err(e) => {
                    tracing::warn!(error = %e, "could not write Kiro's placeholder login");
                    None
                }
            }
        }
        _ => None,
    };
    for (harness, way) in &want {
        if have.iter().any(|a| {
            kept(a) && !a.removing && a.harness == *harness && way_of(a) == *way && theirs(a)
        }) {
            continue;
        }
        let secret = owner.map(|o| placeholder(&o.id));
        let login_dir = match (*harness, *way) {
            ("codex", Way::Subscription) => Some(&chatgpt),
            ("kiro", Way::Subscription) => Some(&builder_id),
            _ => None,
        };
        let input = if let Some(dir) = login_dir {
            let Some(dir) = dir else { continue };
            CreateAccount {
                harness: (*harness).into(),
                label: Some(LABEL.into()),
                config_dir: dir.display().to_string(),
                ..CreateAccount::default()
            }
        } else {
            CreateAccount {
                harness: (*harness).into(),
                label: Some(LABEL.into()),
                api_key: (*way == Way::ApiKey).then(|| secret.clone()).flatten(),
                token: (*way == Way::Subscription).then_some(secret).flatten(),
                ..CreateAccount::default()
            }
        };
        match accounts.create(input).await {
            Ok(a) => {
                let o = owner.expect("wanted only with an owner");
                accounts
                    .set_owner(
                        &a.id,
                        AccountOwner {
                            user_id: o.id.clone(),
                            name: o.name.clone(),
                            // The own issuer at once, when known.
                            issuer: accounts.own_issuer().unwrap_or_default(),
                        },
                    )
                    .await?;
                changes.push(format!("added {} for {harness}", a.id));
            }
            // The harness takes no such account here.
            Err(crate::accounts::AccountError::Invalid(e)) => {
                tracing::debug!(harness, error = %e, "no account for the owner's sign-in");
            }
            // One still going once idle: next time.
            Err(crate::accounts::AccountError::Conflict(e)) => {
                tracing::debug!(harness, error = %e, "the owner's sign-in waits for an old account");
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(changes)
}

/// How Quark Cloud answered a sign-in handed to the owner's account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// It is now the owner's sign-in of that kind.
    Kept,
    /// The owner already keeps one of that kind; theirs stands.
    Exists,
    /// Not taken (the org doesn't allow it, the runtime has no owner on
    /// Quark Cloud, or an older Quark Cloud): the runtime keeps its copy.
    Refused,
}

/// Hands a sign-in to the owner's account on Quark Cloud
/// ([`crate::remote_core::Core::move_owner_agent`]).
#[async_trait::async_trait]
pub trait MoveTo: Send + Sync {
    async fn move_owner_agent(&self, kind: &str, key: &str) -> anyhow::Result<Moved>;
}

/// Whether `a` is a sign-in `owner` kept in the runtime itself, from before
/// sign-ins lived with a person's account: a token or key account of theirs
/// for a harness Quark Cloud keeps sign-ins for.
pub fn runtime_kept(
    a: &quark_systems::Account,
    owner: &OwnerRef,
    own_issuer: Option<&str>,
) -> bool {
    !a.default
        && (a.api_key || a.token)
        && !kept(a)
        && a.team_id.is_none()
        && kind_of(&a.harness).is_some()
        && account_is_owner(a, &owner.id, own_issuer)
}

/// Moves the owner's runtime-kept sign-ins to their account on Quark Cloud.
///
/// A kind they don't keep there yet is handed to Quark Cloud. The account
/// then becomes their account's sign-in in place: its kept secret is
/// replaced with the placeholder the edge swaps, so the real one leaves the
/// runtime while its pools and the work running under it stay. Where the
/// account's sign-in for that agent is here already, the runtime's own is
/// removed instead (once its work finishes), its pools passed on. One Quark
/// Cloud won't take stays as it is.
///
/// Returns `agents` with the kinds now kept, for [`reconcile`], and the
/// changes made, for the log.
pub async fn move_kept(
    accounts: &Accounts,
    mut agents: OwnerAgents,
    to: &dyn MoveTo,
) -> anyhow::Result<(OwnerAgents, Vec<String>)> {
    let mut changes = Vec::new();
    let Some(owner) = agents.owner.clone() else {
        return Ok((agents, changes));
    };
    let theirs = |k: &quark_systems::Account, harness: &str| {
        kept(k)
            && !k.removing
            && k.harness == harness
            && account_is_owner(k, &owner.id, accounts.own_issuer().as_deref())
    };
    for a in accounts.list().await? {
        if !runtime_kept(&a, &owner, accounts.own_issuer().as_deref()) || a.removing {
            continue;
        }
        let Some(kind) = kind_of(&a.harness) else {
            continue;
        };
        if !agents.agents.iter().any(|k| k == kind) {
            let secret = match accounts.kept_secret(&a).await {
                Ok(Some(s)) if !s.starts_with(PLACEHOLDER) => s,
                Ok(_) => continue,
                Err(e) => {
                    tracing::warn!(account = %a.id, error = %e, "the runtime's sign-in stays: it could not be read");
                    continue;
                }
            };
            match to.move_owner_agent(kind, &secret).await {
                Ok(Moved::Kept) => {
                    changes.push(format!(
                        "handed {} for {} to the owner's account",
                        a.id, a.harness
                    ));
                }
                Ok(Moved::Exists) => {}
                Ok(Moved::Refused) => {
                    tracing::debug!(account = %a.id, kind, "Quark Cloud didn't take the runtime's sign-in");
                    continue;
                }
                Err(e) => {
                    tracing::warn!(account = %a.id, kind, error = %format!("{e:#}"), "moving the runtime's sign-in failed; next time");
                    continue;
                }
            }
            agents.agents.push(kind.into());
        }
        // Read again: an earlier account of this agent may just have become
        // the account's sign-in.
        let have = accounts.list().await?;
        match have.iter().find(|k| theirs(k, &a.harness)) {
            Some(k) => {
                let mut pools = k.pools.clone();
                for p in &a.pools {
                    if !pools.contains(p) {
                        pools.push(p.clone());
                    }
                }
                if pools != k.pools {
                    accounts
                        .update(
                            &k.id,
                            quark_systems::UpdateAccount {
                                label: None,
                                pools: Some(pools),
                            },
                        )
                        .await?;
                }
                if accounts.remove_when_idle(&a.id).await?.0 {
                    changes.push(format!(
                        "removed the runtime's own {} for {}",
                        a.id, a.harness
                    ));
                } else {
                    changes.push(format!(
                        "removing the runtime's own {} for {} once idle",
                        a.id, a.harness
                    ));
                }
            }
            None => {
                accounts
                    .keep_with_account(&a, &placeholder(&owner.id), LABEL)
                    .await?;
                changes.push(format!(
                    "{} for {} now signs in with the owner's account",
                    a.id, a.harness
                ));
            }
        }
    }
    Ok((agents, changes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_signs_in_its_own_way() {
        assert_eq!(
            harness_of("claude"),
            Some(("claude-code", Way::Subscription))
        );
        assert_eq!(harness_of("bob"), Some(("bob", Way::ApiKey)));
        assert_eq!(harness_of("kiro"), Some(("kiro", Way::ApiKey)));
        assert_eq!(harness_of("codex"), Some(("codex", Way::ApiKey)));
        assert_eq!(harness_of("anthropic"), None);
    }

    #[test]
    fn a_runtime_whose_owner_quark_cloud_knows_keeps_no_sign_in_of_its_own() {
        let owner = OwnerRef {
            id: "usr_1".into(),
            name: "Dana".into(),
        };
        for h in ["claude-code", "bob", "kiro", "codex"] {
            assert!(kept_with(h, Some(&owner)), "{h}");
            // Off a Quark Cluster, or before Quark Cloud has said whose it is.
            assert!(!kept_with(h, None), "{h}");
        }
        // Agents Quark Cloud keeps no sign-in for stay the runtime's own.
        assert!(!kept_with("gemini", Some(&owner)));
    }

    #[test]
    fn the_orgs_policies_still_bind() {
        let kinds = vec!["claude".to_string(), "bob".to_string(), "kiro".to_string()];
        let policy = |harness: &str, allowed, subscription, api_key| AgentPolicy {
            harness: harness.into(),
            allowed,
            subscription,
            api_key,
        };
        assert_eq!(wanted(&kinds, &[]).len(), 3);
        let p = vec![
            policy("claude-code", true, false, true), // no subscriptions
            policy("bob", false, true, true),         // not allowed
            policy("kiro", true, true, true),
        ];
        assert_eq!(wanted(&kinds, &p), vec![("kiro", Way::ApiKey)]);
        // Claude with an Anthropic API key is a key, which that org allows.
        let with_key = OwnerAgents {
            agents: kinds.clone(),
            claude_api_key: true,
            ..OwnerAgents::default()
        };
        assert_eq!(
            wanted_with(&with_key, &p),
            vec![("claude-code", Way::ApiKey), ("kiro", Way::ApiKey)]
        );
        // Quark Cloud says so in the owner's agents.
        let said: OwnerAgents = serde_json::from_str(
            r#"{"owner": null, "agents": ["claude"], "claude_api_key": true}"#,
        )
        .unwrap();
        assert!(said.claude_api_key);
        // Kiro with a Builder ID is a subscription.
        let builder_id = OwnerAgents {
            agents: kinds.clone(),
            kiro_sso: Some(KiroSso {
                start_url: "https://view.awsapps.com/start".into(),
                region: "us-east-1".into(),
            }),
            ..OwnerAgents::default()
        };
        assert!(wanted_with(&builder_id, &p).contains(&("kiro", Way::Subscription)));
        let said: OwnerAgents = serde_json::from_str(
            r#"{"owner": null, "agents": ["kiro"], "kiro_sso": {"start_url": "https://view.awsapps.com/start", "region": "us-east-1"}}"#,
        )
        .unwrap();
        assert_eq!(said.kiro_sso.unwrap().region, "us-east-1");
    }

    #[test]
    fn only_its_own_folder_is_a_kiro_login() {
        let home = std::path::Path::new("/q");
        assert!(is_kiro_sso_dir(&kiro_sso_dir(home, "usr_1")));
        assert!(!is_kiro_sso_dir(std::path::Path::new("/q/kiro-sso-usr_1")));
        assert!(!is_kiro_sso_dir(&chatgpt_dir(home, "usr_1")));
    }
}
