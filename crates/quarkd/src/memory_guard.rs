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
//!   pass [`HOLD`] ([`MemoryGuard::room_for`]).
//!
//! Only hosted: on a person's own machine used memory is mostly other
//! programs and caches, and the OS pages rather than kills.

use std::sync::Arc;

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
pub struct MemoryGuard(Arc<dyn Fn() -> Option<Memory> + Send + Sync>);

impl MemoryGuard {
    /// This sandbox's memory.
    pub fn system() -> Self {
        Self::reading(|| parse(&std::fs::read_to_string("/proc/meminfo").ok()?))
    }

    pub fn reading(f: impl Fn() -> Option<Memory> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// `None` where it can't be read; nothing is held then.
    pub fn read(&self) -> Option<Memory> {
        (self.0)()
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
        let Some(m) = self.read() else { return Ok(()) };
        let needs = projects
            .saturating_mul(PER_PROJECT)
            .saturating_add(bundle.saturating_mul(UNPACKED));
        if m.used.saturating_add(needs) as f64 <= m.total as f64 * HOLD {
            return Ok(());
        }
        let what = if projects == 1 {
            "one more Project needs".to_string()
        } else {
            format!("{projects} more Projects need")
        };
        Err(ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "low_memory",
            format!(
                "Not enough memory: {} is in use, and {what} about {} GiB. \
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
    }
}
