//! The org's agent policies on a Quark Cluster's core.
//!
//! An org admin chooses in Quark Cloud's console which agents the org's
//! people may use and the ways they may sign in to each: a subscription
//! (a login or a token from it) or their own API key. Everyone signs in as
//! themselves; the org holds no credential. The core asks Quark Cloud for
//! the policies ([`crate::remote_core::Core::agent_policies`]), keeps the
//! last answer here, and refuses an account the org doesn't allow.
//!
//! An agent with no policy is allowed either way, and so is every agent
//! before the first answer, off a Cluster, and when Quark Cloud is too old
//! to answer: a policy only ever takes something away.

use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// One agent's policy, as Quark Cloud gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentPolicy {
    /// The harness id, such as `claude-code`.
    pub harness: String,
    /// Whether the org's people may use it at all.
    pub allowed: bool,
    /// Whether they may sign in with a subscription.
    pub subscription: bool,
    /// Whether they may sign in with their own API key.
    pub api_key: bool,
}

/// A way of signing in to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Subscription,
    ApiKey,
}

static POLICIES: RwLock<Vec<AgentPolicy>> = RwLock::new(Vec::new());

/// Keep Quark Cloud's latest answer.
pub fn set(policies: Vec<AgentPolicy>) {
    *POLICIES.write().unwrap_or_else(|e| e.into_inner()) = policies;
}

/// The policies this core holds; none off a Cluster.
pub fn all() -> Vec<AgentPolicy> {
    POLICIES.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether the org lets its people use `harness` at all.
pub fn allowed(policies: &[AgentPolicy], harness: &str) -> bool {
    policies
        .iter()
        .find(|p| p.harness == harness)
        .is_none_or(|p| p.allowed)
}

/// Why an account for `harness` signed in `way` isn't allowed, or `Ok`.
pub fn check(policies: &[AgentPolicy], harness: &str, way: Way) -> Result<(), String> {
    let Some(p) = policies.iter().find(|p| p.harness == harness) else {
        return Ok(());
    };
    if !p.allowed {
        return Err(format!(
            "your org doesn't allow {harness}: an admin can allow it in Quark Cloud's console settings"
        ));
    }
    match way {
        Way::Subscription if !p.subscription => Err(format!(
            "your org doesn't allow signing in to {harness} with a subscription: use your own API key"
        )),
        Way::ApiKey if !p.api_key => Err(format!(
            "your org doesn't allow signing in to {harness} with an API key: use your subscription"
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(harness: &str, allowed: bool, subscription: bool, api_key: bool) -> AgentPolicy {
        AgentPolicy {
            harness: harness.into(),
            allowed,
            subscription,
            api_key,
        }
    }

    #[test]
    fn a_policy_only_takes_away() {
        let policies = [
            p("codex", false, false, false),
            p("claude-code", true, true, false),
        ];
        // No policy: either way.
        assert!(check(&policies, "bob", Way::ApiKey).is_ok());
        assert!(check(&[], "codex", Way::Subscription).is_ok());
        assert!(allowed(&policies, "bob"));
        // Not allowed at all.
        assert!(!allowed(&policies, "codex"));
        let e = check(&policies, "codex", Way::Subscription).unwrap_err();
        assert!(e.contains("doesn't allow codex"), "{e}");
        // Allowed, one way only.
        assert!(check(&policies, "claude-code", Way::Subscription).is_ok());
        let e = check(&policies, "claude-code", Way::ApiKey).unwrap_err();
        assert!(e.contains("with an API key"), "{e}");
    }
}
