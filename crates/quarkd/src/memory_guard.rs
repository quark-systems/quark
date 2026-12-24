//! Keeping a Quark Cluster runtime inside its memory.
//!
//! A runtime's sandbox is killed when it goes over its memory limit, and
//! everything since its last snapshot goes with it. Its files count too: its
//! home is a tmpfs. So a hosted quarkd watches how full it is:
//!
//! - from [`WARN`] system health says so ([`crate::system_health`]);
//! - from [`HOLD`] no new worker starts (tasks wait in line, see
//!   [`MemoryGuard::hold_reason`]), and no Project is made or taken in;
//! - a Project import or move is refused up front when what it brings would
//!   pass [`HOLD`] ([`MemoryGuard::room_for`]). While one comes in it holds a
//!   [`Claim`] on what it needs, so two at once can't both take the same room.
//!
//! Only hosted: on a person's own machine used memory is mostly other
//! programs and caches, and the OS pages rather than kills.

use std::sync::{Arc, Mutex, PoisonError};

use axum::http::StatusCode;

use crate::api::ApiError;

/// Share of its memory in use from which a runtime warns.
pub const WARN: f64 = 0.8;
/// Share of its memory in use from which a runtime takes on no new work.
pub const HOLD: f64 = 0.9;
/// What one more Project takes at rest: its coordinator, its issues
/// database and its repo clones.
pub const PER_PROJECT: u64 = 1 << 30;
/// A bundle is there packed and unpacked while it is imported.
const UNPACKED: u64 = 5;

/// How full a runtime is, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub used: u64,
    pub total: u64,
}

impl Memory {
    pub fn share(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        self.used as f64 / self.total as f64
    }

    /// "5.1 of 6.0 GiB".
    pub fn describe(&self) -> String {
        format!("{} of {} GiB", gib(self.used), gib(self.total))
    }
}

fn gib(b: u64) -> String {
    format!("{:.1}", b as f64 / (1u64 << 30) as f64)
}

/// `/proc/meminfo`'s total less what is available. In a gVisor sandbox the
/// total is the sandbox's limit, and tmpfs files count as used.
fn parse(meminfo: &str) -> Option<Memory> {
    let kb = |name: &str| {
        meminfo.lines().find_map(|l| {
            let rest = l.strip_prefix(name)?.strip_prefix(':')?;
            rest.split_whitespace().next()?.parse::<u64>().ok()
        })
    };
    let total = kb("MemTotal").filter(|t| *t > 0)? * 1024;
    let available = kb("MemAvailable")? * 1024;
    Some(Memory {
        used: total.saturating_sub(available),
        total,
    })
}

/// Reads the runtime's memory and says what still fits. Cheap to clone.
#[derive(Clone)]
pub struct MemoryGuard {
    reading: Arc<dyn Fn() -> Option<Memory> + Send + Sync>,
    /// What the imports going on have claimed, in bytes.
    claimed: Arc<Mutex<u64>>,
}

/// Room kept for one import until this is dropped.
#[derive(Debug)]
pub struct Claim {
    guard: MemoryGuard,
    bytes: u64,
}

impl Claim {
    /// Claims this instead of what it did, against memory as it is now;
    /// keeps the earlier claim when it does not fit.
    pub fn change(&mut self, projects: u64, bundle: u64) -> Result<(), ApiError> {
        let mut claimed = self.guard.claimed();
        let others = claimed.saturating_sub(self.bytes);
        let needs = self.guard.fits(others, projects, bundle)?;
        *claimed = others.saturating_add(needs);
        self.bytes = needs;
        Ok(())
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut claimed = self.guard.claimed();
        *claimed = claimed.saturating_sub(self.bytes);
    }
}

impl MemoryGuard {
    /// This sandbox's memory.
    pub fn system() -> Self {
        Self::reading(|| parse(&std::fs::read_to_string("/proc/meminfo").ok()?))
    }

    pub fn reading(f: impl Fn() -> Option<Memory> + Send + Sync + 'static) -> Self {
        Self {
            reading: Arc::new(f),
            claimed: Arc::default(),
        }
    }

    /// `None` where it can't be read; nothing is held then.
    pub fn read(&self) -> Option<Memory> {
        (self.reading)()
    }

    /// Why no new worker may start now. The same words each time: a held
    /// task records its reason again only when it changes.
    pub fn hold_reason(&self) -> Option<String> {
        (self.read()?.share() >= HOLD).then(|| {
            "Quark is almost out of memory; this starts on its own once there is room".to_string()
        })
    }

    /// Refuses `projects` more Projects and a bundle of `bundle` bytes when
    /// they would take the runtime past [`HOLD`].
    pub fn room_for(&self, projects: u64, bundle: u64) -> Result<(), ApiError> {
        let claimed = *self.claimed();
        self.fits(claimed, projects, bundle).map(|_| ())
    }

    /// Keeps that room, when there is, until the claim is dropped.
    pub fn claim(&self, projects: u64, bundle: u64) -> Result<Claim, ApiError> {
        let mut claim = Claim {
            guard: self.clone(),
            bytes: 0,
        };
        claim.change(projects, bundle)?;
        Ok(claim)
    }

    fn claimed(&self) -> std::sync::MutexGuard<'_, u64> {
        self.claimed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What they need, in bytes, when it fits beside the `others` claimed.
    fn fits(&self, others: u64, projects: u64, bundle: u64) -> Result<u64, ApiError> {
        let needs = projects
            .saturating_mul(PER_PROJECT)
            .saturating_add(bundle.saturating_mul(UNPACKED));
        let Some(m) = self.read() else {
            return Ok(needs);
        };
        let after = m.used.saturating_add(others).saturating_add(needs);
        // Finishing what is here already takes nothing more.
        if needs == 0 || after as f64 <= m.total as f64 * HOLD {
            return Ok(needs);
        }
        let what = match projects {
            0 => "this bundle needs".to_string(),
            1 => "one more Project needs".to_string(),
            n => format!("{n} more Projects need"),
        };
        let others = if others == 0 {
            String::new()
        } else {
            format!(", {} GiB is kept for imports going on", gib(others))
        };
        Err(ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "low_memory",
            format!(
                "Not enough memory: {} is in use{others}, and {what} about {} GiB. \
                 Archive Projects you don't use, or ask an admin to give it more memory.",
                m.describe(),
                gib(needs)
            ),
        ))
    }
}

impl std::fmt::Debug for MemoryGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MemoryGuard").field(&self.read()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn at(used: f64, total: u64) -> MemoryGuard {
        MemoryGuard::reading(move || {
            Some(Memory {
                used: (used * GIB as f64) as u64,
                total: total * GIB,
            })
        })
    }

    #[test]
    fn meminfo_is_total_less_available() {
        let m = parse("MemTotal:  6291456 kB\nMemFree: 1 kB\nMemAvailable:  1048576 kB\n").unwrap();
        assert_eq!((m.used, m.total), (5 * GIB, 6 * GIB));
        assert_eq!(m.describe(), "5.0 of 6.0 GiB");
        assert_eq!(parse("MemTotal: 0 kB\nMemAvailable: 0 kB\n"), None);
        assert_eq!(parse("MemFree: 12 kB\n"), None);
    }

    #[test]
    fn work_is_held_from_ninety_percent() {
        assert!(at(5.3, 6).hold_reason().is_none());
        assert!(at(5.4001, 6).hold_reason().is_some());
        assert!(MemoryGuard::reading(|| None).hold_reason().is_none());
    }

    #[test]
    fn a_move_that_would_not_fit_is_refused() {
        // The outage: 5.1 of 6 GiB in use, six more Projects moving in.
        let e = at(5.1, 6).room_for(6, 20 << 20).unwrap_err();
        assert_eq!(e.code(), "low_memory");
        assert!(e.message().contains("5.1 of 6.0 GiB"), "{}", e.message());
        assert!(e.message().contains("6 more Projects"), "{}", e.message());
        assert!(at(5.1, 24).room_for(6, 20 << 20).is_ok());
        assert!(at(5.1, 24).room_for(1, 4 * GIB).is_err());
        assert!(MemoryGuard::reading(|| None).room_for(99, 0).is_ok());
        // Finishing Projects already here is never refused.
        assert!(at(5.9, 6).room_for(0, 0).is_ok());
    }

    #[test]
    fn two_imports_do_not_share_the_same_room() {
        // 5.4 GiB is the most of 6: room for two more Projects.
        let g = at(3.0, 6);
        let mut one = g.claim(1, 0).unwrap();
        let two = g.claim(1, 0).unwrap();
        let e = g.claim(1, 0).unwrap_err();
        assert!(
            e.message().contains("2.0 GiB is kept for imports"),
            "{}",
            e.message()
        );
        // The first turns out to hold two Projects; its claim stays as it was.
        assert!(one.change(2, 0).is_err());
        assert!(g.room_for(1, 0).is_err());
        drop(two);
        one.change(2, 0).unwrap();
        assert!(g.room_for(1, 0).is_err());
        drop(one);
        assert!(g.room_for(2, 0).is_ok());
    }
}
