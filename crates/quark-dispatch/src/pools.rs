//! Account pools: which of a harness's accounts a worker runs under.
//!
//! A profile naming a pool runs under one of the pool's accounts for its
//! harness; without a pool, under the harness's default account. The rules
//! are quarkd's (`accounts.rs`), as pure functions the native dispatcher
//! calls:
//!
//! - **Sticky:** a task keeps its account while that account is still
//!   launchable and, when a pool is named, in the pool.
//! - **Balanced:** otherwise the pool's ready account with the fewest
//!   running tasks wins, then the one with the most quota left, then the
//!   first listed.
//! - **Failover:** after a rate limit, the least busy ready account in the
//!   same pool other than the current one and any already tried.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// One account as pool selection sees it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolAccount {
    pub id: String,
    pub default: bool,
    pub pools: Vec<String>,
    /// The engine can start the harness under it.
    pub launchable: bool,
    /// The person disabled it for Quark: no new work starts under it.
    #[serde(default)]
    pub disabled: bool,
    /// Enabled, launchable, logged in, and its last quota reading has quota
    /// left.
    pub ready: bool,
    pub remaining_percent: Option<f64>,
    pub active_tasks: u32,
    /// It signs in with a kept token rather than a login of its own.
    #[serde(default)]
    pub token: bool,
    /// Its login is known to be signed in (not merely not known to be out).
    #[serde(default)]
    pub signed_in: bool,
    /// The sign-in of the person whose Project the work is for (on a Quark
    /// Cluster, where each person signs in as themselves).
    #[serde(default)]
    pub own: bool,
    /// What a worker under it is started with, such as its config
    /// directory variable.
    pub env: BTreeMap<String, String>,
}

impl PoolAccount {
    fn in_pool(&self, pool: Option<&str>) -> bool {
        pool.is_none_or(|p| self.pools.iter().any(|x| x == p))
    }
}

/// Why no account could be chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PoolError {
    /// The pool has no accounts of the harness.
    Empty { pool: String },
    /// Every account in the pool is logged out, out of quota, or not
    /// launchable.
    NoneReady { pool: String },
    /// Every account the profile could run under is disabled in Quark: the
    /// pool's, or with no pool the harness's default account.
    Disabled { pool: Option<String> },
}

impl std::fmt::Display for PoolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PoolError::Empty { pool } => write!(f, "pool `{pool}` has no accounts for this harness"),
            PoolError::NoneReady { pool } => write!(
                f,
                "no account in pool `{pool}` is ready: each is logged out, out of quota, or not launchable"
            ),
            PoolError::Disabled { pool: Some(pool) } => {
                write!(f, "every account in pool `{pool}` is disabled in Quark")
            }
            PoolError::Disabled { pool: None } => {
                write!(f, "the harness's default account is disabled in Quark")
            }
        }
    }
}

/// The account a task starts under. `accounts` are the harness's; `current`
/// is the task's account from an earlier generation. `Ok(None)` when no
/// pool is named and the harness has no default account listed.
pub fn choose<'a>(
    accounts: &'a [PoolAccount],
    pool: Option<&str>,
    current: Option<&str>,
) -> Result<Option<&'a PoolAccount>, PoolError> {
    if let Some(a) = current.and_then(|c| {
        accounts
            .iter()
            .find(|a| a.id == c && a.launchable && !a.disabled && a.in_pool(pool))
    }) {
        return Ok(Some(a));
    }
    let Some(pool) = pool else {
        // The work's owner signs in as themselves: their own ready sign-in
        // goes before any account the Cluster or machine has.
        if let Some(a) = least_busy(accounts.iter().filter(|a| a.own && a.ready && !a.disabled)) {
            return Ok(Some(a));
        }
        let default = accounts.iter().find(|a| a.default);
        // A token account is there to sign agents in: where the default
        // login isn't known to be signed in (a cloud core, where no one logs
        // in, lists none), a ready one goes first.
        if !default.is_some_and(|d| d.signed_in && !d.disabled) {
            if let Some(t) = least_busy(
                accounts
                    .iter()
                    .filter(|a| a.token && a.ready && !a.disabled),
            ) {
                return Ok(Some(t));
            }
        }
        return match default {
            Some(a) if a.disabled => Err(PoolError::Disabled { pool: None }),
            found => Ok(found),
        };
    };
    let members: Vec<&PoolAccount> = accounts.iter().filter(|a| a.in_pool(Some(pool))).collect();
    if members.is_empty() {
        return Err(PoolError::Empty { pool: pool.into() });
    }
    if members.iter().all(|a| a.disabled) {
        return Err(PoolError::Disabled {
            pool: Some(pool.into()),
        });
    }
    least_busy(members.into_iter().filter(|a| a.ready && !a.disabled))
        .map(Some)
        .ok_or_else(|| PoolError::NoneReady { pool: pool.into() })
}

/// The account a worker moves to after its own hit a rate limit: in `pool`,
/// or with none named in any pool `current` belongs to.
pub fn next<'a>(
    accounts: &'a [PoolAccount],
    pool: Option<&str>,
    current: &str,
    exclude: &[String],
) -> Option<&'a PoolAccount> {
    let pools: Vec<String> = match pool {
        Some(p) => vec![p.to_string()],
        None => accounts
            .iter()
            .find(|a| a.id == current)
            .map(|a| a.pools.clone())
            .unwrap_or_default(),
    };
    least_busy(accounts.iter().filter(|a| {
        a.id != current
            && !exclude.contains(&a.id)
            && a.pools.iter().any(|p| pools.contains(p))
            && !a.disabled
            && a.ready
    }))
}

fn least_busy<'a>(accounts: impl Iterator<Item = &'a PoolAccount>) -> Option<&'a PoolAccount> {
    accounts
        .enumerate()
        .min_by_key(|(i, a)| {
            let left = a.remaining_percent.map_or(-1, |p| (p * 100.0) as i64);
            (a.active_tasks, Reverse(left), *i)
        })
        .map(|(_, a)| a)
}

/// Where the dispatcher reads a harness's accounts.
#[async_trait]
pub trait Accounts: Send + Sync {
    /// The harness's accounts, default first. Empty for a harness without
    /// accounts.
    async fn accounts(&self, harness: &str) -> Result<Vec<PoolAccount>, String>;

    /// The harness's accounts that work in `project` may run under: on a
    /// Quark Cluster, the ones no one owns and the Project owner's own.
    async fn accounts_for(
        &self,
        harness: &str,
        _project: &str,
    ) -> Result<Vec<PoolAccount>, String> {
        self.accounts(harness).await
    }
}

/// No accounts anywhere: every worker runs under its harness's own
/// configuration.
#[derive(Debug, Default, Clone)]
pub struct NoAccounts;

#[async_trait]
impl Accounts for NoAccounts {
    async fn accounts(&self, _: &str) -> Result<Vec<PoolAccount>, String> {
        Ok(Vec::new())
    }
}

/// A fixed list per harness.
#[derive(Debug, Default, Clone)]
pub struct StaticAccounts(pub BTreeMap<String, Vec<PoolAccount>>);

#[async_trait]
impl Accounts for StaticAccounts {
    async fn accounts(&self, harness: &str) -> Result<Vec<PoolAccount>, String> {
        Ok(self.0.get(harness).cloned().unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acc(id: &str, pools: &[&str], ready: bool, active: u32, left: Option<f64>) -> PoolAccount {
        PoolAccount {
            id: id.into(),
            default: id == "default",
            pools: pools.iter().map(|p| p.to_string()).collect(),
            launchable: true,
            disabled: false,
            ready,
            remaining_percent: left,
            active_tasks: active,
            env: BTreeMap::new(),
            token: false,
            signed_in: true,
            own: false,
        }
    }

    #[test]
    fn with_no_pool_the_owners_own_ready_sign_in_goes_first() {
        let default = acc("default", &[], true, 0, None);
        let mut mine = acc("mine", &[], true, 3, None);
        mine.own = true;
        let pick = |list: &[PoolAccount]| choose(list, None, None).unwrap().unwrap().id.clone();
        assert_eq!(pick(&[default.clone(), mine.clone()]), "mine");
        // Not ready, or disabled: the default as before.
        mine.ready = false;
        assert_eq!(pick(&[default.clone(), mine.clone()]), "default");
        mine.ready = true;
        mine.disabled = true;
        assert_eq!(pick(&[default, mine]), "default");
    }

    #[test]
    fn with_no_pool_a_token_account_stands_in_for_a_default_not_signed_in() {
        let mut token = acc("tok", &[], true, 0, None);
        token.token = true;
        let mut default = acc("default", &[], true, 0, None);
        assert_eq!(
            choose(&[default.clone(), token.clone()], None, None)
                .unwrap()
                .unwrap()
                .id,
            "default"
        );
        default.signed_in = false;
        assert_eq!(
            choose(&[default, token.clone()], None, None)
                .unwrap()
                .unwrap()
                .id,
            "tok"
        );
        // A core lists no default at all.
        assert_eq!(choose(&[token], None, None).unwrap().unwrap().id, "tok");
    }

    #[test]
    fn balanced_then_sticky() {
        let a = vec![
            acc("default", &[], true, 0, None),
            acc("a", &["team"], true, 2, Some(90.0)),
            acc("b", &["team"], true, 1, Some(10.0)),
            acc("c", &["team"], true, 1, Some(50.0)),
            acc("d", &["team"], false, 0, Some(99.0)),
        ];
        assert_eq!(choose(&a, Some("team"), None).unwrap().unwrap().id, "c");
        assert_eq!(
            choose(&a, Some("team"), Some("a")).unwrap().unwrap().id,
            "a"
        );
        // Sticky only inside the pool.
        assert_eq!(
            choose(&a, Some("team"), Some("default"))
                .unwrap()
                .unwrap()
                .id,
            "c"
        );
        assert_eq!(choose(&a, None, None).unwrap().unwrap().id, "default");
        assert_eq!(
            choose(&a, Some("other"), None).unwrap_err(),
            PoolError::Empty {
                pool: "other".into()
            }
        );
        let tired = vec![acc("d", &["team"], false, 0, None)];
        assert!(matches!(
            choose(&tired, Some("team"), None),
            Err(PoolError::NoneReady { .. })
        ));
    }

    #[test]
    fn disabled_accounts_take_no_new_work() {
        let off = |mut a: PoolAccount| {
            a.disabled = true;
            a
        };
        let a = vec![
            off(acc("default", &[], true, 0, None)),
            off(acc("a", &["team"], true, 0, Some(90.0))),
            acc("b", &["team"], true, 3, Some(10.0)),
            off(acc("c", &["solo"], true, 0, Some(90.0))),
        ];
        // Not even a task's own account, once disabled.
        assert_eq!(
            choose(&a, Some("team"), Some("a")).unwrap().unwrap().id,
            "b"
        );
        assert_eq!(
            choose(&a, None, None).unwrap_err(),
            PoolError::Disabled { pool: None }
        );
        assert_eq!(
            choose(&a, Some("solo"), None).unwrap_err(),
            PoolError::Disabled {
                pool: Some("solo".into())
            }
        );
        assert!(next(&a, None, "b", &[]).is_none());
    }

    #[test]
    fn failover_stays_in_the_pool() {
        let a = vec![
            acc("a", &["team"], true, 0, Some(90.0)),
            acc("b", &["team"], true, 0, Some(20.0)),
            acc("x", &["other"], true, 0, Some(99.0)),
        ];
        assert_eq!(next(&a, None, "a", &[]).unwrap().id, "b");
        assert!(next(&a, None, "a", &["b".into()]).is_none());
        assert_eq!(next(&a, Some("other"), "a", &[]).unwrap().id, "x");
    }
}
