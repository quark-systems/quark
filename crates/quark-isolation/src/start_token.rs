//! A start token: proof, between a supervisor and the command it
//! started, of whether that command's program ran.
//!
//! A wrapped start can end in the wrapper itself (bubblewrap),
//! before the program runs, when the machine's mounts change at
//! that moment. Retrying then is safe only if the program provably
//! did not run. An exit code and a line on the screen are not
//! proof: the program itself can print `bwrap:` and exit 1.
//!
//! The token is a file. The supervisor creates it (a new one for
//! every try, in the generation's own private directory, mode
//! 0600), and wraps the program's command, before any isolation
//! wraps it, in [`with_start_token`]: the inner shell removes the
//! file and execs the program only if it removed it. The
//! supervisor's [`claim_start_token`] removes the same file.
//!
//! Promise: removing the file succeeds for exactly one of the two
//! — the filesystem guarantees one `rm`/`remove_file` wins and
//! every other fails. Claimed by the supervisor: that try can
//! never run the program, now or later, so another try is safe.
//! Claimed by the inner shell: the program ran (or is about to
//! exec), and it must never be tried again. No exit code, no
//! screen line and no time decides this; only the one removal.
//! Nothing in here depends on bubblewrap, so the Sandbox mode
//! can use the same token and the same retry loop.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How many tries a start gets in all before it falls back
/// unwrapped. The same bound applies to the availability check.
pub const MAX_START_TRIES: usize = 3;

/// The wait before the next try, after `tries_used` tries have
/// ended before the program ran: a short burst first, then a
/// longer one, because a burst of mounts lasts longer than a
/// moment. Shared by the supervisor's start loop and the
/// check's retries, so both pause alike.
pub fn start_retry_pause(tries_used: usize) -> Duration {
    if tries_used <= 1 {
        Duration::from_millis(200)
    } else {
        Duration::from_secs(1)
    }
}

/// Create a fresh start-token file in `dir` and return its path.
/// `create_new` means an existing file is never replaced, and a
/// unique name means a token left by an earlier try is never
/// read as this one's. Mode 0600: only the owner can claim it.
pub fn create_start_token(dir: &Path) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("start-token-{}-{n}-{nanos}", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let _file = opts.open(&path)?;
    Ok(path)
}

/// The three answers a claim can give. There is no fourth:
/// anything that is not a removal or a missing file is unknown,
/// and unknown must never be read as "did not run".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// This call removed the file. The agent did not run from
    /// this try, now or later; another try is safe.
    Claimed,
    /// The file was already gone: the agent's shell removed it
    /// and ran. Never try again.
    AgentRan,
    /// The removal failed for a reason other than the file being
    /// gone (for example, it is now a directory). Nothing is
    /// known: end the session, start nothing more, and fail the
    /// launch with a plain reason.
    Unknown,
}

/// Claim the token at `path`: remove it. Exactly one of the two
/// callers, supervisor or inner shell, gets [`Claim::Claimed`].
pub fn claim_start_token(path: &Path) -> Claim {
    match std::fs::remove_file(path) {
        Ok(()) => Claim::Claimed,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Claim::AgentRan,
        Err(_) => Claim::Unknown,
    }
}

/// Wrap `cmd` so it runs only if the start token at `token` is
/// still there. The wrapper shell removes the token with `rm`
/// (no `-f`, so it fails when the file is already gone) and
/// execs `cmd` only when the removal succeeded; otherwise it
/// prints one plain line and exits 1 without running `cmd`. It
/// never waits for an answer on the terminal. Wrap this before
/// any isolation wraps `cmd`, so a wrapper that ends before the
/// program runs leaves the token for the supervisor to claim.
pub fn with_start_token(cmd: Vec<String>, token: &Path) -> Vec<String> {
    let mut a = vec![
        "sh".to_string(),
        "-c".to_string(),
        "if rm -- \"$1\" 2>/dev/null; then shift; exec \"$@\"; else echo 'start token already claimed; the agent is not started again' >&2; exit 1; fi"
            .to_string(),
        "sh".to_string(),
        token.display().to_string(),
    ];
    a.extend(cmd);
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_wrapped(token: &Path, out: &Path) -> std::process::Output {
        let argv = with_start_token(
            vec![
                "sh".into(),
                "-c".into(),
                format!("echo ran >> {}", out.display()),
            ],
            token,
        );
        std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap()
    }

    #[test]
    fn token_runs_the_program_once_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let token = create_start_token(dir.path()).unwrap();
        assert!(token.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                token.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let out = dir.path().join("out");
        assert!(run_wrapped(&token, &out).status.success());
        assert!(!token.exists(), "the inner shell claimed the token");
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "ran\n");
        // The same token, run again (a second create of the same
        // command): the program does not run, and a plain line
        // says why.
        let again = run_wrapped(&token, &out);
        assert_eq!(again.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&again.stderr).contains("not started again"));
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "ran\n");
    }

    #[test]
    fn a_claimed_token_never_runs_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let token = create_start_token(dir.path()).unwrap();
        assert_eq!(claim_start_token(&token), Claim::Claimed);
        assert_eq!(
            claim_start_token(&token),
            Claim::AgentRan,
            "only one claim wins"
        );
        let out = dir.path().join("out");
        assert_eq!(run_wrapped(&token, &out).status.code(), Some(1));
        assert!(!out.exists());
    }

    #[test]
    fn a_token_replaced_by_a_directory_is_unknown_not_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let token = create_start_token(dir.path()).unwrap();
        std::fs::remove_file(&token).unwrap();
        std::fs::create_dir(&token).unwrap();
        assert_eq!(claim_start_token(&token), Claim::Unknown);
        assert!(token.is_dir(), "product code never removes a directory");
    }

    #[test]
    fn two_claims_at_once_have_exactly_one_winner() {
        for _ in 0..50 {
            let dir = tempfile::tempdir().unwrap();
            let token = create_start_token(dir.path()).unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let mut handles = Vec::new();
            for _ in 0..2 {
                let token = token.clone();
                let barrier = barrier.clone();
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    claim_start_token(&token)
                }));
            }
            let wins = handles
                .into_iter()
                .filter_map(|h| h.join().ok())
                .filter(|claim| *claim == Claim::Claimed)
                .count();
            assert_eq!(wins, 1);
        }
    }

    #[test]
    fn retry_pauses_grow() {
        assert_eq!(start_retry_pause(1), Duration::from_millis(200));
        assert_eq!(start_retry_pause(2), Duration::from_secs(1));
        assert_eq!(start_retry_pause(3), Duration::from_secs(1));
    }
}
