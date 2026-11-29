//! Quark's routine cleanup on top of treehouse's pool.
//!
//! treehouse keeps every returned slot on disk for the next task, with the
//! ignored build output it accumulated (`node_modules`, `target`), up to
//! `max_trees` per repo, and only prunes when asked. Across many repos that
//! grows without bound. Quark sweeps its pools instead ([`Pool::sweep`]):
//! a disposable slot (see [`super::cleanup`]: unleased, idle, clean, landed)
//! stays only while it is among the [`Retention::keep_idle`] most recently
//! returned of its pool and was returned within [`Retention::max_idle`].
//! Everything else that is disposable is removed; nothing that holds work,
//! a lease or a running process ever is.
//!
//! With [`NativePool::in_home`] the pools live in Quark's home and the old
//! ones under `~/.treehouse` are drained: swept keeping nothing warm, and
//! each slot removed as soon as it is returned and disposable. Their leased
//! slots keep working where they are until then; nothing is moved.
//!
//! [`Pool::sweep`]: crate::treehouse::Pool::sweep

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use quark_core::Result;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::config::{self, Config};
use super::state::{self, Entry};
use super::{DestroyOptions, NativePool};
use crate::treehouse::{Cleanup, Kept};

/// When a slot was last returned, kept in the slot's state entry (treehouse
/// carries fields it does not know).
pub const RETURNED_AT: &str = "quark_returned_at";

/// `QUARK_WORKTREE_KEEP_IDLE`: returned slots kept warm per pool.
pub const KEEP_IDLE_ENV: &str = "QUARK_WORKTREE_KEEP_IDLE";
/// `QUARK_WORKTREE_IDLE_DAYS`: how long a returned slot stays warm.
pub const IDLE_DAYS_ENV: &str = "QUARK_WORKTREE_IDLE_DAYS";

/// How many returned slots a pool keeps for reuse, and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub keep_idle: usize,
    pub max_idle: Duration,
}

impl Default for Retention {
    /// Two slots per pool, returned in the last three days.
    fn default() -> Self {
        Self {
            keep_idle: 2,
            max_idle: Duration::from_secs(3 * 24 * 60 * 60),
        }
    }
}

impl Retention {
    /// Keep nothing: every disposable slot goes.
    pub const DRAIN: Retention = Retention {
        keep_idle: 0,
        max_idle: Duration::ZERO,
    };

    /// The default, with [`KEEP_IDLE_ENV`] and [`IDLE_DAYS_ENV`] applied.
    pub fn from_env() -> Self {
        Self::parse(
            std::env::var(KEEP_IDLE_ENV).ok().as_deref(),
            std::env::var(IDLE_DAYS_ENV).ok().as_deref(),
        )
    }

    pub fn parse(keep_idle: Option<&str>, idle_days: Option<&str>) -> Self {
        let mut r = Self::default();
        if let Some(n) = keep_idle.and_then(|v| v.trim().parse().ok()) {
            r.keep_idle = n;
        }
        if let Some(d) = idle_days.and_then(|v| v.trim().parse::<f64>().ok()) {
            if d.is_finite() && d >= 0.0 {
                r.max_idle = Duration::from_secs_f64(d * 24.0 * 60.0 * 60.0);
            }
        }
        r
    }

    /// Of the slots `planned` for removal, the ones kept warm: the most
    /// recently returned, within [`Self::max_idle`] of `now`. A slot with
    /// no return time (returned before Quark recorded one) is not kept.
    pub(super) fn warm(
        &self,
        entries: &[Entry],
        planned: &BTreeMap<PathBuf, u64>,
        now: OffsetDateTime,
    ) -> Vec<PathBuf> {
        let mut recent: Vec<(OffsetDateTime, &PathBuf)> = entries
            .iter()
            .filter(|e| planned.contains_key(&e.path))
            .filter_map(|e| returned_at(e).map(|t| (t, &e.path)))
            .filter(|(t, _)| now - *t <= self.max_idle && *t <= now + time::Duration::minutes(5))
            .collect();
        recent.sort_by_key(|r| std::cmp::Reverse(r.0));
        recent
            .into_iter()
            .take(self.keep_idle)
            .map(|(_, p)| p.clone())
            .collect()
    }
}

/// Record that `wt` was just returned.
pub(super) fn mark_returned(wt: &mut Entry) {
    wt.extra
        .insert(RETURNED_AT.into(), serde_json::Value::String(state::now()));
}

fn returned_at(e: &Entry) -> Option<OffsetDateTime> {
    let v = e.extra.get(RETURNED_AT)?.as_str()?;
    OffsetDateTime::parse(v, &Rfc3339).ok()
}

impl NativePool {
    /// The pools root this pool hands out from, and the old `~/.treehouse`
    /// one it drains when [`NativePool::in_home`] moved it.
    fn roots(&self) -> Result<(PathBuf, Option<PathBuf>)> {
        let pools = self.pools.as_deref();
        // No repo: the user's config alone decides an explicit root.
        let base = pools.unwrap_or(Path::new("/"));
        let cfg = Config::load(base)?;
        let current = config::pool_root(base, self.root.as_deref(), &cfg, pools)?;
        let legacy = config::pool_root(base, self.root.as_deref(), &cfg, None)?;
        Ok((current.clone(), Some(legacy).filter(|l| l != &current)))
    }

    /// A slot just returned to an old pool goes now when it is disposable;
    /// no task is handed a slot from there again.
    pub(super) fn drain_returned(&self, repo: &Path, path: &Path) {
        let (Ok(ctx), Ok(pool)) = (self.ctx(repo), self.pool_of(repo, path)) else {
            return;
        };
        if pool == ctx.pool || self.pools.is_none() {
            return;
        }
        match self.destroy_blocking(repo, path, DestroyOptions::default(), false) {
            Ok(c) => {
                for r in &c.removed {
                    tracing::info!(path = %r.path.display(), bytes = r.bytes, "removed a returned worktree from the old pool");
                }
                for k in &c.kept {
                    tracing::info!(path = %k.path.display(), reason = %k.reason, "kept a returned worktree in the old pool");
                }
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "could not remove a returned worktree from the old pool")
            }
        }
    }

    /// [`Pool::sweep`](crate::treehouse::Pool::sweep): prune every pool
    /// under this pool's root with its [`Retention`], and every pool under
    /// the old `~/.treehouse` root keeping nothing. A pool that fails is
    /// reported in [`Cleanup::kept`] and the rest still run. Only a pool
    /// made with [`NativePool::in_home`] sweeps; one on treehouse's layout
    /// leaves treehouse's pools to `prune`.
    pub fn sweep_blocking(&self, dry_run: bool) -> Result<Cleanup> {
        let mut out = Cleanup::default();
        if self.pools.is_none() {
            return Ok(out);
        }
        let (current, legacy) = self.roots()?;
        let mut roots = vec![(current, self.retention)];
        roots.extend(legacy.map(|l| (l, Retention::DRAIN)));
        for (root, retention) in roots {
            for pool in pool_dirs(&root) {
                let hooks = Config::load(&pool)
                    .map(|c| c.hooks.pre_destroy)
                    .unwrap_or_default();
                match self.prune_pool(&pool, &hooks, dry_run, Some(&retention)) {
                    Ok(c) => out.extend(c),
                    Err(e) => out.kept.push(Kept {
                        path: pool,
                        reason: format!("sweep failed: {e}"),
                    }),
                }
            }
        }
        Ok(out)
    }
}

/// The pool directories directly under `root`, sorted.
fn pool_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && state::is_pool_dir(p))
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, returned: Option<OffsetDateTime>) -> Entry {
        let mut e: Entry = serde_json::from_value(serde_json::json!({
            "name": path, "path": path,
        }))
        .unwrap();
        if let Some(t) = returned {
            e.extra.insert(
                RETURNED_AT.into(),
                serde_json::Value::String(t.format(&Rfc3339).unwrap()),
            );
        }
        e
    }

    #[test]
    fn keeps_the_most_recent_within_the_window() {
        let now = OffsetDateTime::now_utc();
        let h = time::Duration::hours(1);
        let entries = vec![
            entry("/p/1/r", Some(now - h)),
            entry("/p/2/r", Some(now - 5 * h)),
            entry("/p/3/r", Some(now - 2 * h)),
            entry("/p/4/r", None),
            entry("/p/5/r", Some(now - time::Duration::days(4))),
            entry("/p/6/r", Some(now)),
        ];
        // 6 is leased, say: not a removal candidate.
        let planned: BTreeMap<PathBuf, u64> = ["/p/1/r", "/p/2/r", "/p/3/r", "/p/4/r", "/p/5/r"]
            .iter()
            .map(|p| (PathBuf::from(p), 1))
            .collect();
        let warm = Retention::default().warm(&entries, &planned, now);
        assert_eq!(warm, vec![PathBuf::from("/p/1/r"), PathBuf::from("/p/3/r")]);
        assert!(Retention::DRAIN.warm(&entries, &planned, now).is_empty());
    }

    #[test]
    fn parses_the_environment() {
        assert_eq!(Retention::parse(None, None), Retention::default());
        let r = Retention::parse(Some("0"), Some("0.5"));
        assert_eq!(r.keep_idle, 0);
        assert_eq!(r.max_idle, Duration::from_secs(12 * 60 * 60));
        assert_eq!(
            Retention::parse(Some("x"), Some("-1")),
            Retention::default()
        );
    }
}
