//! Org-provided agents on a Quark Cluster's core (spec K19).
//!
//! An org admin gives the org an agent key in Quark Cloud. The Quark
//! Cluster keeps the key at its edge and adds it to the core's requests to
//! that agent's service, so it never enters the Cluster. The core asks Quark
//! Cloud which agents its org provides ([`crate::remote_core::Core::org_agents`])
//! and keeps one key account per agent whose key is a placeholder: the
//! harness starts signed in, sends the placeholder, and the edge swaps it.
//! A member can use the org's agent without signing in to anything.
//!
//! Only harnesses whose extra accounts are API keys take one (IBM Bob, Kiro
//! CLI). Anthropic keys are kept at the edge too, for Claude Code once it
//! takes a key account.

use quark_systems::CreateAccount;

use crate::accounts::Accounts;

/// The label an account this module keeps is stored under; others are never
/// touched. It is listed by its agent ("IBM Bob · your org") instead, and
/// its `source` is `org`.
pub const LABEL: &str = "Provided by your org";

/// What the harness sends in place of the key. The Quark Cluster's edge
/// replaces it with the org's key; anywhere else it signs in to nothing.
pub const PLACEHOLDER: &str = "quark-org-agent-key-added-at-egress";

/// Whether `a` is an account this module keeps for the org's agent.
pub fn provided(a: &quark_systems::Account) -> bool {
    a.source == Some(quark_systems::AccountSource::Org) && a.api_key && !a.default
}

/// The harness that uses an org agent of `kind`, for the kinds Quark Cloud
/// names (quark-control `ORG_AGENT_KINDS`).
pub fn harness_of(kind: &str) -> Option<&'static str> {
    match kind {
        "bob" => Some("bob"),
        "kiro" => Some("kiro"),
        _ => None,
    }
}

/// Makes the org's accounts match `kinds`: one placeholder key account per
/// provided agent with an installed harness, none for an agent the org no
/// longer provides. Returns the changes made, for the log.
pub async fn reconcile(accounts: &Accounts, kinds: &[String]) -> anyhow::Result<Vec<String>> {
    let have = accounts.list().await?;
    // A core lists no default accounts, so ask the harnesses.
    let mut wanted: Vec<&str> = Vec::new();
    for h in kinds.iter().filter_map(|k| harness_of(k)) {
        if accounts.installed(h).await {
            wanted.push(h);
        }
    }
    let mut changes = Vec::new();
    let ours = |harness: &str| {
        have.iter()
            .find(|a| provided(a) && !a.removing && a.harness == harness)
    };
    for harness in &wanted {
        if ours(harness).is_some() {
            continue;
        }
        match accounts
            .create(CreateAccount {
                harness: (*harness).into(),
                label: Some(LABEL.into()),
                api_key: Some(PLACEHOLDER.into()),
                ..CreateAccount::default()
            })
            .await
        {
            Ok(a) => changes.push(format!("added {} for {harness}", a.id)),
            // The harness takes no key accounts here.
            Err(crate::accounts::AccountError::Invalid(e)) => {
                tracing::debug!(harness, error = %e, "no account for the org's agent");
            }
            Err(e) => return Err(e.into()),
        }
    }
    for a in have
        .iter()
        .filter(|a| provided(a) && !a.removing && !wanted.contains(&a.harness.as_str()))
    {
        // Running work keeps it until it finishes.
        if accounts.remove_when_idle(&a.id).await?.0 {
            changes.push(format!("removed {} for {}", a.id, a.harness));
        } else {
            changes.push(format!("removing {} for {} once idle", a.id, a.harness));
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_key_harnesses_take_an_org_agent() {
        assert_eq!(harness_of("bob"), Some("bob"));
        assert_eq!(harness_of("kiro"), Some("kiro"));
        assert_eq!(harness_of("anthropic"), None);
        assert_eq!(harness_of("nope"), None);
    }
}
