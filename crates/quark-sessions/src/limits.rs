//! The open-file limit quarkd and the PTY supervisor run with.
//!
//! A program launchd starts (QuarkBar, and so a quarkd it launches) gets a
//! soft limit of 256 open files. The PTY supervisor holds a few descriptors
//! for every session and every viewer, and every worker it starts inherits
//! its limit, so 256 runs out with a handful of busy workers. Terminals raise
//! it; this does the same for a daemon started any other way.

use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};

/// The soft limit asked for, within the hard limit.
const WANT: u64 = 65_536;
/// macOS's `OPEN_MAX`, which a soft limit can always be raised to.
const FALLBACK: u64 = 10_240;

/// Raises the soft open-file limit toward [`WANT`], never above the hard
/// limit and never lowering it. Returns the limit before and after.
pub fn raise_open_file_limit() -> (Option<u64>, Option<u64>) {
    let old = getrlimit(Resource::Nofile);
    let before = old.current;
    for want in [WANT, FALLBACK] {
        let want = old.maximum.map_or(want, |max| want.min(max));
        if before.is_some_and(|cur| cur >= want) {
            return (before, before);
        }
        let new = Rlimit {
            current: Some(want),
            maximum: old.maximum,
        };
        // macOS refuses a soft limit above kern.maxfilesperproc: try lower.
        if setrlimit(Resource::Nofile, new).is_ok() {
            return (before, Some(want));
        }
    }
    (before, before)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raises_a_low_soft_limit_and_never_lowers_it() {
        let (_, raised) = raise_open_file_limit();
        let raised = raised.expect("a finite soft limit");
        assert!(raised >= 256);
        // A second call keeps what the first set.
        assert_eq!(raise_open_file_limit(), (Some(raised), Some(raised)));
    }
}
