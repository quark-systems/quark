//! The owner's own agent sign-ins on a project runtime (a Quark Cluster's
//! core).
//!
//! A person saves a Claude token (`claude setup-token`), a Kiro key, an IBM
//! Bob key or an OpenAI API key for Codex once, on Quark Cloud's You page. The Quark Cluster keeps it sealed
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

/// Whether `a` is an account this module keeps.
pub fn kept(a: &quark_systems::Account) -> bool {
    a.source == Some(quark_systems::AccountSource::Account) && !a.default && (a.api_key || a.token)
}

/// The harnesses `owner` keeps a sign-in for that the org allows.
pub fn wanted(kinds: &[String], policies: &[AgentPolicy]) -> Vec<(&'static str, Way)> {
    kinds
        .iter()
        .filter_map(|k| harness_of(k))
        .filter(|(h, way)| crate::agent_policies::check(policies, h, *way).is_ok())
        .collect()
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
        for (h, way) in wanted(&agents.agents, policies) {
            if accounts.installed(h).await {
                want.push((h, way));
            }
        }
    }
    let theirs = |a: &quark_systems::Account| {
        owner.is_some_and(|o| a.owner.as_ref().is_some_and(|w| w.user_id == o.id))
    };
    let mut changes = Vec::new();
    for a in have.iter().filter(|a| {
        kept(a) && !a.removing && !(theirs(a) && want.iter().any(|(h, _)| *h == a.harness))
    }) {
        // Running work keeps it until it finishes.
        if accounts.remove_when_idle(&a.id).await? {
            changes.push(format!("removed {} for {}", a.id, a.harness));
        } else {
            changes.push(format!("removing {} for {} once idle", a.id, a.harness));
        }
    }
    for (harness, way) in &want {
        if have
            .iter()
            .any(|a| kept(a) && !a.removing && a.harness == *harness && theirs(a))
        {
            continue;
        }
        let secret = owner.map(|o| placeholder(&o.id));
        let input = CreateAccount {
            harness: (*harness).into(),
            label: Some(LABEL.into()),
            api_key: (*way == Way::ApiKey).then(|| secret.clone()).flatten(),
            token: (*way == Way::Subscription).then_some(secret).flatten(),
            ..CreateAccount::default()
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
pub fn runtime_kept(a: &quark_systems::Account, owner: &OwnerRef) -> bool {
    !a.default
        && (a.api_key || a.token)
        && !kept(a)
        && a.team_id.is_none()
        && kind_of(&a.harness).is_some()
        && a.owner.as_ref().is_some_and(|w| w.user_id == owner.id)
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
            && k.owner.as_ref().is_some_and(|w| w.user_id == owner.id)
    };
    for a in accounts.list().await? {
        if !runtime_kept(&a, &owner) || a.removing {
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
                if accounts.remove_when_idle(&a.id).await? {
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
    }
}
