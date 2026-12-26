//! Secrets a worker launches with that must never be written down.
//!
//! An assignment's environment is recorded in the event log, so a secret
//! such as an account's API key travels as a reference instead:
//! `QUARK_SECRET_<VAR>=keychain:<service>`. The supervisor resolves it into
//! `<VAR>` only for the session it starts ([`resolve`]).
//!
//! A reference that applies only when the session starts on a worker host,
//! such as an account's token for hosts, is `QUARK_HOST_SECRET_<VAR>`: a
//! host launch turns it into an ordinary reference
//! ([`crate::hosts::host_env`]) and a launch on this machine drops it.

use std::collections::BTreeMap;

use async_trait::async_trait;

/// The prefix of a variable holding a secret reference.
pub const PREFIX: &str = "QUARK_SECRET_";
/// The prefix of a reference that applies only on a worker host.
pub const HOST_PREFIX: &str = "QUARK_HOST_SECRET_";
/// The scheme of a Keychain reference.
pub const KEYCHAIN: &str = "keychain:";

/// The outcome of looking a secret up: found, certainly absent, or the
/// store could not say. Callers that must fail closed (a classifier's
/// binding) use [`Secrets::lookup`], never `get`'s error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Found(String),
    Absent,
    Failed(String),
}

/// Reads a secret by its Keychain service name.
#[async_trait]
pub trait Secrets: Send + Sync {
    async fn get(&self, service: &str) -> Result<String, String>;

    /// Like [`Secrets::get`], but tells an absent entry from a failed
    /// lookup. The default knows only found or failed, so a caller that
    /// must distinguish them is safe with any store that does not
    /// override this.
    async fn lookup(&self, service: &str) -> Lookup {
        match self.get(service).await {
            Ok(v) => Lookup::Found(v),
            Err(e) => Lookup::Failed(e),
        }
    }
}

/// The reference variable for `var`'s secret in `service`.
pub fn reference(var: &str, service: &str) -> (String, String) {
    (format!("{PREFIX}{var}"), format!("{KEYCHAIN}{service}"))
}

/// The worker-host-only reference variable for `var`'s secret in `service`.
pub fn host_reference(var: &str, service: &str) -> (String, String) {
    (
        format!("{HOST_PREFIX}{var}"),
        format!("{KEYCHAIN}{service}"),
    )
}

/// `env` with every secret reference replaced by its secret. References
/// left for worker hosts only are dropped.
pub async fn resolve(
    env: BTreeMap<String, String>,
    secrets: Option<&dyn Secrets>,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let mut refs = Vec::new();
    for (k, v) in env {
        if k.starts_with(HOST_PREFIX) {
            continue;
        }
        match k.strip_prefix(PREFIX) {
            Some(var) if !var.is_empty() => refs.push((var.to_string(), v)),
            _ => {
                out.insert(k, v);
            }
        }
    }
    for (var, v) in refs {
        let service = v
            .strip_prefix(KEYCHAIN)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{PREFIX}{var} is not a keychain reference"))?;
        let secrets = secrets.ok_or_else(|| format!("no secret store to read {var} from"))?;
        let secret = secrets
            .get(service)
            .await
            .map_err(|e| format!("reading {var}: {e}"))?;
        out.insert(var, secret);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct One;

    #[async_trait]
    impl Secrets for One {
        async fn get(&self, service: &str) -> Result<String, String> {
            match service {
                "quark/acc_1" => Ok("sk-1".into()),
                _ => Err("no such item".into()),
            }
        }
    }

    #[tokio::test]
    async fn references_become_the_secret_only_at_launch() {
        let (k, v) = reference("BOB_API_KEY", "quark/acc_1");
        let env = BTreeMap::from([(k, v), ("A".to_string(), "1".to_string())]);
        let out = resolve(env.clone(), Some(&One)).await.unwrap();
        assert_eq!(
            out,
            BTreeMap::from([
                ("A".to_string(), "1".to_string()),
                ("BOB_API_KEY".to_string(), "sk-1".to_string()),
            ])
        );
        assert!(resolve(env, None).await.is_err());
        // A host-only reference never reaches a launch here.
        let env = BTreeMap::from([host_reference("TOKEN", "quark/acc_1")]);
        assert!(resolve(env, None).await.unwrap().is_empty());
        let missing = BTreeMap::from([reference("K", "quark/acc_2")]);
        assert!(resolve(missing, Some(&One))
            .await
            .unwrap_err()
            .contains("no such item"));
    }
}
