//! The supervisor: spawn, steer, control, watch and recover workers.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use quark_core::harness::HarnessManifest;
use quark_core::isolation::ProcessSpec;
use quark_core::session::Snapshot;
use quark_core::session::{SessionBackend, SessionId, SessionInfo, SessionSpec, TermSize};
use quark_core::worker::{Transport, WorkerEnvelope, WorkerMessage};
use quark_core::worktree::{ReturnOutcome, WorktreeRequest};
use quark_core::{
    replay, CoreError, EventLog, HostId, Isolation, NewEvent, ProjectId, Result, Seq, TaskEvent,
    TaskId, WorkerProtocol, WorktreeProvider,
};
use quark_eventlog::{TaskLedger, TaskRecord};
use quark_harness::ManifestRegistry;
use quark_systems::TaskState;
use quark_worker::{Recorder, StatusFile, WorkerIdentity};
use tokio::sync::OwnedMutexGuard;

use crate::events::{Assignment, Cause, SupervisorEvent};
use crate::fleet::{
    is_worker_message, Fleet, Generation, SteerStatus, WarningKind, Worker,
    FLEET_CHECK_NUDGE_PREFIX,
};
use crate::launch::{self, WorkerUrls};
use crate::prompt::{self, Prompt};
use crate::pull_requests::{self, Claimed, PullRequestLookup, TaskWork};
use crate::ready;
use crate::stall;

/// Events read per batch when replaying or handling worker messages.
const BATCH: usize = 512;
/// Most keys sent answering start-up questions in one launch, so a dialog
/// that never clears cannot be driven forever.
const MAX_DIALOG_KEYS: usize = 12;
/// How many times longer than `ready_timeout` an agent that is visibly still
/// starting is waited for.
const SLOW_START: u32 = 4;

/// Longest [`Supervisor::steer_now`] waits for an interrupted worker's
/// composer before typing the message anyway.
pub const STEER_NOW_WAIT: Duration = Duration::from_secs(10);

/// Between two interrupt keys, so an agent reads them as two presses.
const KEY_GAP: Duration = Duration::from_millis(150);
/// Longest a pass spends copying one file an `artifact` line names.
const KEEP_ARTIFACT_WAIT: Duration = Duration::from_secs(60);
/// Longest a new worker waits for the Project's memory before starting
/// without it.
const MEMORY_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a host that gave no answer to a warm-up ask is left
/// alone before being asked ahead again.
pub const WARM_BACKOFF: Duration = Duration::from_secs(5 * 60);

/// The worker signal an agent's start-up hook sends once its input is live.
const READY: &str = "ready";
/// How a message that answers a worker's question starts, up to the
/// question's key.
const ANSWER_PREFIX: &str = "Answer to [";

fn is_signal(m: &quark_core::WorkerMessage, name: &str) -> bool {
    matches!(m, quark_core::WorkerMessage::Signal { signal } if signal == name)
}

/// Whether a worker on a worker host ended because its worktree was not
/// there ([`crate::hosts::NO_WORKTREE`]).
fn lost_worktree(w: &Worker, code: Option<i32>) -> bool {
    w.assignment.host.is_some() && code == Some(crate::hosts::NO_WORKTREE)
}

/// Whether a worker ended because what it ran on went away, not because of
/// anything it did: its session is gone without an exit code (the host
/// crashed or restarted), or its worktree was not there.
fn lost(w: &Worker, code: Option<i32>) -> bool {
    code.is_none() || lost_worktree(w, code)
}

/// Whether a `done` summary says no pull request is meant: a report, an
/// investigation, or local-only work, rather than a change left unpushed.
/// Phrases match whole words only, so "no problems" or "no prior behaviour
/// changed" do not count as saying no pull request is meant.
fn says_no_pr_meant(summary: &str) -> bool {
    let words: Vec<String> = summary
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let phrases: &[&[&str]] = &[
        &["no", "pull", "request"],
        &["no", "pr"],
        &["no", "push"],
        &["none", "is", "meant"],
        &["local", "only"],
        &["local", "only"],
        &["report", "only"],
        &["no", "code", "change"],
        &["nothing", "to", "push"],
    ];
    // "local-only" splits into the same words as "local only".
    phrases.iter().any(|phrase| {
        words
            .windows(phrase.len())
            .any(|w| w.iter().zip(phrase.iter()).all(|(a, b)| a == b))
    })
}

/// Commits in `w`'s worktree that are on no remote: ahead of its
/// upstream when it has one, else ahead of the merge base with the
/// repository's default branch. `count` is `None` when git cannot say,
/// or when a worker host's check could not be made (a sleeping host,
/// an older relay, a lost link): the caller finishes the task and
/// says the check was not made, rather than reading "could not ask"
/// as "nothing there". A host is never woken only to ask. `missed`
/// carries why, the first time for the generation, so the caller can
/// say it in the task's done report.
struct UnpushedCheck {
    count: Option<u32>,
    missed: Option<String>,
}

async fn unpushed_commits(sup: &Supervisor, w: &Worker) -> UnpushedCheck {
    let Some(wt) = w.worktree.as_ref() else {
        return UnpushedCheck {
            count: None,
            missed: None,
        };
    };
    let Some(host) = &w.assignment.host else {
        return UnpushedCheck {
            count: quark_worktree::checks::unpushed_commits_in(&wt.path, Some(&wt.repo)).await,
            missed: None,
        };
    };
    let missed = |why: String| UnpushedCheck {
        count: None,
        missed: sup.check_missed(w, &why).then_some(why),
    };
    let Some(place) = sup.hosts.as_ref().and_then(|h| h.connected(host)) else {
        return missed("worker host is not connected".into());
    };
    match place.unpushed_commits(wt).await {
        Ok(crate::hosts::Unpushed::Known(n)) => UnpushedCheck {
            count: Some(n),
            missed: None,
        },
        Ok(crate::hosts::Unpushed::NotAsked) => missed("relay is too old to answer".into()),
        Ok(crate::hosts::Unpushed::Unknown) => missed("git could not tell on the host".into()),
        Err(e) => missed(format!("check did not run: {e}")),
    }
}

/// A local-work answer kept from a worker host, with whether the
/// worker's turn was over when it was asked (see
/// [`Supervisor::turn_over`]).
#[derive(Debug, Clone)]
struct KeptLocalWork {
    work: quark_worktree::checks::LocalWork,
    stopped: bool,
}

/// Cache key for a host answer: the query changes what "past the head"
/// means, so answers for different rebased-from sets or bases differ.
fn local_work_key(
    w: &Worker,
    head_sha: &str,
    query: &quark_worktree::checks::LocalWorkQuery,
) -> (ProjectId, TaskId, String) {
    (
        w.project.clone(),
        w.task.clone(),
        format!(
            "{head_sha}|{}|{}",
            query.rebased_from.join(","),
            query.base.as_deref().unwrap_or("")
        ),
    )
}

/// A worker's access token: `qkw_` plus 43 base64url characters of 32
/// random bytes, so its form alone marks it for redaction wherever it
/// appears bare. Only its hash is recorded. A failure of the random
/// source fails the launch rather than minting a weaker token.
fn new_worker_token() -> std::result::Result<String, LaunchError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        LaunchError::Failed(CoreError::Backend(format!(
            "worker token: the random source failed: {e}"
        )))
    })?;
    Ok(format!(
        "qkw_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    ))
}

/// How a [`Supervisor::launch`] failed. A failed `prepare` on a worker
/// host is its own case: the host is connected and the harness is not
/// ready to start there, so callers that would otherwise retry on the
/// next tick fail the task instead, while other errors (a host still
/// waking, a write that may land) keep their existing treatment.
enum LaunchError {
    /// The task ended or went into review while this launch was
    /// running, so no worker is needed for it any more. The
    /// session just created, if any, was ended by its own id and
    /// nothing was recorded.
    NotNeeded,
    Failed(CoreError),
    /// The worker's harness could not be set up on its worker host, with
    /// the cause, scrubbed of the launch's environment values.
    PrepareFailed(String),
    /// A resume's settle-cancel job for the same session was not
    /// finished when a supervision pass looked. Nothing was launched;
    /// the job keeps running and the next pass uses its result, so one
    /// slow host does not hold up the tick.
    SettlePending,
}

/// How long a launch waits for a resume's settle-cancel job: briefly
/// from a supervision pass (it defers and the job keeps running), or
/// up to the job's own bounds from a person's request, as before.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SettleWait {
    Short,
    Full,
}

/// How long a resume's settle-cancel job waits for the host cancel
/// and a local settle to stop, as before. The local restore runs
/// after it, on its own limits.
const RESUME_JOB_WAIT: Duration = Duration::from_secs(60);
/// A pass looks at a resume job for this long before deferring.
const GATE_SHORT: Duration = Duration::from_millis(100);
/// A person's request waits for the job this long in all.
const GATE_FULL: Duration = Duration::from_secs(90);

/// One background job per (host, session) that stops a settle and
/// restores a dummy model, so a launch never waits inside a pass for
/// a slow host or a slow restore, and a job is never started over
/// because a pass looked at it.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ResumeJobKey {
    host: Option<HostId>,
    session: String,
}

enum ResumeJobStatus {
    Running,
    Done(ResumeJobResult),
}

enum ResumeJobResult {
    /// Clear to resume; `true` when the session is on the dummy
    /// model with nothing remembered, so start fresh instead.
    Clear(bool),
    Failed(String),
}

struct ResumeJob {
    status: ResumeJobStatus,
    /// The task was cancelled or stopped while the job ran: no
    /// launch will use its result, so it is dropped when finished
    /// and the session is settled again instead.
    orphaned: bool,
    attempts: u32,
    next_try: Instant,
    /// When the job finished, if it has: a person's request
    /// retries a failure recorded before it started, and an
    /// unused clear result is swept after a while.
    finished_at: Option<Instant>,
}

/// How long a clear resume-job result nobody uses is kept before
/// the sweep drops it, releases the hold and queues the settle
/// again. A launch consuming it takes it at once; a gate polling
/// finishes well inside this.
const UNUSED_JOB_TTL: Duration = Duration::from_secs(2 * 60);

impl From<CoreError> for LaunchError {
    fn from(e: CoreError) -> Self {
        LaunchError::Failed(e)
    }
}

impl LaunchError {
    fn into_core(self) -> CoreError {
        match self {
            LaunchError::NotNeeded => CoreError::Backend("the task ended while its worker was being brought back".into()),
            LaunchError::Failed(e) => e,
            LaunchError::PrepareFailed(reason) => CoreError::Backend(reason),
            LaunchError::SettlePending => CoreError::Backend(
                "a settle of the same session was not clear yet; the resume retries on the next pass"
                    .into(),
            ),
        }
    }

    fn prepare_failed(&self) -> Option<&str> {
        match self {
            LaunchError::PrepareFailed(reason) => Some(reason),
            LaunchError::NotNeeded | LaunchError::Failed(_) | LaunchError::SettlePending => None,
        }
    }

    fn is_settle_pending(&self) -> bool {
        matches!(self, LaunchError::SettlePending)
    }
}

/// Tries at a passing local prepare error before the task fails with
/// the cause: a file busy for a moment passes, one that stays a
/// directory or a disk that stays full does not.
const MAX_PREPARE_RETRIES: u32 = 5;

/// Whether a local `prepare_folder` failure may pass on its own (a file
/// briefly busy or locked, a signal interrupting a write, a full disk
/// since freed, a path blocked by a directory another process made), so
/// a recovery or a wake should retry it instead of failing the task.
/// Every other failure is a fact about the harness's config on this
/// machine — a corrupt settings file, a bad login, a permission the
/// person must grant — and starting anyway would land the agent on a
/// prompt or without supervision.
fn prepare_is_transient(e: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        e.kind(),
        ErrorKind::WouldBlock
            | ErrorKind::Interrupted
            | ErrorKind::TimedOut
            | ErrorKind::ResourceBusy
            | ErrorKind::StorageFull
            | ErrorKind::IsADirectory
            | ErrorKind::NotADirectory
    )
}

/// `text` with the values of `env`'s secret references (`QUARK_SECRET_*`
/// and `QUARK_HOST_SECRET_*`) replaced by `[redacted]`. At prepare time
/// `env` is still unresolved: those values are `keychain:` references,
/// not the secrets themselves (resolved only for the session, in
/// `crate::secrets::resolve`), so only they can be worth hiding. Every
/// other value — a path, an id, `true` — stays: redacting it would hide
/// the cause, such as the path that could not be written.
fn scrub_secrets(text: &str, env: &BTreeMap<String, String>) -> String {
    let mut values: Vec<&str> = env
        .iter()
        .filter(|(k, _)| {
            k.starts_with(crate::secrets::PREFIX) || k.starts_with(crate::secrets::HOST_PREFIX)
        })
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        .collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut out = text.to_string();
    for v in values {
        out = out.replace(v, "[redacted]");
    }
    out
}

/// How a wrapped start's wait for its token ended.
enum StartWait {
    /// The token is gone: the agent claimed it and ran.
    Ran,
    /// The session ended with the token still there.
    Ended,
    /// 30 seconds passed with the token still there.
    Timeout,
}

/// Wait until a wrapped try's start token is gone (the agent
/// claimed it), its session has ended, or 30 seconds pass.
/// Only the token decides that the agent ran; no exit code,
/// screen line or time does.
async fn wait_for_start_token(
    sup: &Supervisor,
    token: &Path,
    session: &quark_core::session::SessionId,
) -> StartWait {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if !token.exists() {
            return StartWait::Ran;
        }
        let ended = sup
            .sessions
            .list()
            .await
            .map(|sessions| {
                sessions
                    .iter()
                    .find(|s| &s.id == session)
                    .is_none_or(|s| !s.alive)
            })
            .unwrap_or(true);
        if ended {
            // The agent claims the token before it exits; if it
            // claimed it after the check above, the token is
            // gone now and this was a run, not an end before it.
            if !token.exists() {
                return StartWait::Ran;
            }
            return StartWait::Ended;
        }
        if std::time::Instant::now() >= deadline {
            return StartWait::Timeout;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The last `lines` non-empty lines of a session's screen,
/// redacted and capped. The snapshot is taken before the
/// session is ended or removed.
async fn screen_last_lines(
    sup: &Supervisor,
    session: &quark_core::session::SessionId,
    lines: usize,
    cap: usize,
) -> Option<String> {
    let snap = sup.sessions.snapshot(session).await.ok()?;
    let last = quark_redact::screen_last_lines(
        &snap.bytes,
        snap.size.rows as usize,
        snap.size.cols as usize,
        lines,
        cap,
    );
    (!last.is_empty()).then_some(last)
}

/// The last non-empty line of a session's screen, redacted and
/// capped, for a launch warning naming bwrap's own last line.
async fn last_screen_line(
    sup: &Supervisor,
    session: &quark_core::session::SessionId,
) -> Option<String> {
    screen_last_lines(sup, session, 1, 200).await
}

/// The failure when the first brief could not be typed. When the
/// session's program has ended, the reason is built whole here,
/// from the session's own record and a snapshot: a service of
/// another build may answer with another text, and its text is
/// never passed on in that case. When the list cannot be read,
/// or the session is still alive, whether the program ended
/// cannot be told, so the service's error is passed on only
/// after redaction. The kind of the error stays as it was.
async fn early_exit_error(
    sup: &Supervisor,
    err: CoreError,
    session: &quark_core::session::SessionId,
) -> CoreError {
    let CoreError::Refused(inner) = err else {
        return err;
    };
    // Whether the program ended cannot be told: pass the service's
    // text on, redacted, without re-adding the kind's prefix.
    let redacted = || CoreError::Refused(quark_redact::redact(&inner).into_owned());
    let Some(info) = sup
        .sessions
        .list()
        .await
        .ok()
        .and_then(|sessions| sessions.into_iter().find(|s| &s.id == session))
    else {
        return redacted();
    };
    if info.alive {
        return redacted();
    }
    let mut reason = format!(
        "the program has exited (exit code {})",
        info.exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".into())
    );
    if let Some(tail) = screen_last_lines(sup, session, 5, 300).await {
        reason.push_str(&format!(": {tail}"));
    }
    CoreError::Refused(reason)
}

/// What a claim says about a wrapped try, for the launch loop.
enum TryOutcome {
    /// The supervisor claimed the token: the agent did not run
    /// from this try, now or later.
    Claimed,
    /// The agent claimed the token and ran.
    Ran,
    /// The claim was neither: nothing is known. End the session,
    /// start nothing more, and fail the launch.
    Unknown,
}

fn settle_token(token: &Path) -> TryOutcome {
    match quark_isolation::claim_start_token(token) {
        quark_isolation::Claim::Claimed => TryOutcome::Claimed,
        quark_isolation::Claim::AgentRan => TryOutcome::Ran,
        quark_isolation::Claim::Unknown => TryOutcome::Unknown,
    }
}

/// The launch warning for a worker started unwrapped after
/// wrapped tries were all claimed. `ended` says how the last
/// wait ended: the try ended (bwrap had ended before the agent
/// ran), or 30 seconds passed with the try still there (the
/// wrapper had not got ready; bwrap had not ended).
fn fallback_warning(ended: bool, last_line: Option<&str>) -> String {
    if ended {
        match last_line {
            Some(line) => format!(
                "process-only isolation could not start the wrapper after {} tries (bwrap ended before the agent ran: {line}); this worker started without it",
                quark_isolation::MAX_START_TRIES
            ),
            None => format!(
                "process-only isolation could not start the wrapper after {} tries (bwrap ended before the agent ran); this worker started without it",
                quark_isolation::MAX_START_TRIES
            ),
        }
    } else {
        match last_line {
            Some(line) => format!(
                "process-only isolation could not start the wrapper (the wrapper did not get ready within 30 seconds: {line}); this worker started without it"
            ),
            None => "process-only isolation could not start the wrapper (the wrapper did not get ready within 30 seconds); this worker started without it".to_string(),
        }
    }
}

/// A process-only fallback reason kept with the start: one line, at most
/// 300 characters, so the event log and the API carry a reason a person
/// can read, not a dump. Callers scrub secrets first.
fn cap_fallback_reason(reason: &str) -> String {
    let one_line: String = reason
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(300)
        .collect();
    one_line
}

/// The launch failure when a Sandbox start's wrapped tries are
/// used up, or after the wait without a claim. Unlike the
/// process-only fallback there is no unwrapped start after it:
/// the launch fails with the reason. `ended` says how the last
/// wait ended, as in [`fallback_warning`].
fn sandbox_failure_warning(ended: bool, last_line: Option<&str>) -> String {
    if ended {
        match last_line {
            Some(line) => format!(
                "sandbox isolation could not start the worker after {} tries (bwrap ended before the agent ran: {line})",
                quark_isolation::MAX_START_TRIES
            ),
            None => format!(
                "sandbox isolation could not start the worker after {} tries (bwrap ended before the agent ran)",
                quark_isolation::MAX_START_TRIES
            ),
        }
    } else {
        match last_line {
            Some(line) => format!(
                "sandbox isolation could not start the worker (the wrapper did not get ready within 30 seconds: {line})"
            ),
            None => "sandbox isolation could not start the worker (the wrapper did not get ready within 30 seconds)".to_string(),
        }
    }
}

/// A worker's worktree on a worker host ([`Supervisor::worktrees_on`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostWorktree {
    pub task: TaskId,
    pub path: PathBuf,
    /// When its worker's last turn ended, while it is not in one.
    pub rested_at: Option<SystemTime>,
    /// The harness its worker runs, or last ran.
    pub harness: String,
    /// When the task took the worktree.
    pub taken_at: Option<SystemTime>,
}

/// How a generation ended, for [`Supervisor::recover_worker`]: its exit
/// `code`, the screen it showed when it ended (`None` when the session
/// was already gone and no screen could be read), and the previous
/// generation's exit screen (`None` when there is none to compare
/// against).
#[derive(Clone)]
struct ExitInfo {
    code: Option<i32>,
    screen: Option<String>,
    previous_screen: Option<String>,
}

/// What the session check says about the previous conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumeState {
    Resume,
    Fresh,
    Unknown,
}

impl ResumeState {
    fn of(found: bool) -> Self {
        if found {
            Self::Resume
        } else {
            Self::Fresh
        }
    }
}

/// A decided launch: resume, or fresh — and whether fresh is because
/// the session check could not tell after being asked again.
struct ResumeDecision {
    resume: bool,
    unknown: bool,
    /// A person opened its terminal (now, or while it waited), so the
    /// note tells the worker to wait for their message.
    opened: bool,
}

/// Tunables. [`Config::new`] has the defaults.
#[derive(Debug, Clone)]
pub struct Config {
    /// This machine, stamped on every event.
    pub host: HostId,
    /// Where each generation's brief and status file live, outside the
    /// worktree so nothing of the supervisor's is ever committed.
    pub state_dir: PathBuf,
    /// Where workers reach the worker protocol over HTTP, if anywhere.
    pub worker_urls: Option<WorkerUrls>,
    pub size: TermSize,
    /// Longest to wait for a pasted-prompt harness to be ready before
    /// typing its brief anyway.
    pub ready_timeout: Duration,
    /// How long the screen must stay still to count as ready.
    pub ready_quiet: Duration,
    /// How long an idle pattern must stay on screen before the brief is
    /// typed. Kiro draws its composer a moment before it reads input, and
    /// a paste in that moment is dropped.
    pub ready_settle: Duration,
    /// How long to wait for a hook harness's `busy` signal after typing the
    /// brief before treating it as lost and sending it again.
    pub brief_confirm: Duration,
    /// No screen change or worker message for this long is reported stale.
    pub stale_after: Duration,
    /// How long a prompt waiting for a keypress (a permission request, a
    /// menu) must stay on a worker's screen before it is asked as the
    /// worker's question. Long enough for one the agent clears itself.
    pub prompt_after: Duration,
    /// How long a stalled worker's screen (a connection error at the bottom,
    /// or its idle prompt unchanged since the host slept or restarted) must
    /// stay still before it is asked to carry on. Each further attempt
    /// waits twice as long as the one before ([`crate::stall`]).
    pub stall_settle: Duration,
    /// Times a stalled worker is asked to carry on before it is marked
    /// unhealthy and its task blocked, which wakes the coordinator.
    pub stall_retries: u32,
    /// How often the wake-up watch looks at ended OpenCode sessions.
    pub wake_check_every: Duration,
    /// How long an ended OpenCode session tree must show no row
    /// movement before its worktree may go back.
    pub tree_quiet: Duration,
    /// Times in a row the supervisor relaunches a worker whose session
    /// ended unexpectedly before failing the task.
    pub max_recoveries: u32,
    /// Times in a row a worker is relaunched after its worker host was lost
    /// under it, before the task fails. Not the worker's fault, so far more
    /// than [`Config::max_recoveries`]; bounded, since a worker may be what
    /// brings its host down.
    pub max_host_losses: u32,
    /// A worker that exits non-zero within this of its launch is not
    /// recovered: it never got going, and relaunching it lands on the
    /// same start-up problem. The task fails with its last screen, so a
    /// person can see what it stopped on instead of watching it loop.
    pub fast_exit_after: Duration,
    /// How long clearing a task waits for its sleeping worker host to wake
    /// and connect. Shorter than the 60 s after which proxies in front of a
    /// Quark Cloud drop a silent request.
    pub reach_wait: Duration,
    /// How long a cancelled worker gets to exit before its session is
    /// killed.
    pub exit_grace: Duration,
    /// The home directory whose default agent config a worker uses when its
    /// account names none ([`quark_harness::prepare_folder`]).
    pub agent_home: Option<PathBuf>,
    /// The per-harness default models and efforts
    /// ([`quark_harness::defaults`]), read at each launch; `None` uses none.
    pub harness_defaults: Option<PathBuf>,
    /// The process-only setting file (`process-only.json` under
    /// Quark's home), read at each launch. `None` leaves every
    /// worker unwrapped, as before.
    pub process_only_file: Option<PathBuf>,
    /// The one-time agreements people gave ([`quark_harness::consents`]),
    /// read at each launch; `None` writes none.
    pub consents: Option<PathBuf>,
    /// How long a worker waits in review or on a decision with nothing to
    /// do (its screen unchanged, no message to or from it) before it is
    /// parked: stopped, its worktree kept, and woken with its conversation
    /// resumed when it is next sent a message. `None` never parks.
    pub park_after: Option<Duration>,
    /// Longest a worker in review or on a decision whose newest report
    /// is `working` after a `done` may stay idle while a background
    /// command may still be running (or whether one runs cannot be
    /// told) before the fleet check wakes the coordinator about it.
    /// A hanging command must not keep a worker running for ever.
    pub background_limit: Duration,
    /// How long a background-job answer is reused, so a tick does not
    /// ask a worker host on every pass. Tests set it to zero.
    pub background_cache: Duration,
    /// How long waking or recovering a worker waits, asking again on
    /// later ticks, when the session check cannot tell whether its
    /// conversation still exists, before starting a new conversation.
    pub session_check_window: Duration,
    /// How long between two asks while a session check cannot tell.
    pub session_check_interval: Duration,
    /// First wait before a failed background restart job (recovery, wake
    /// or a resumed spawn) is tried again; doubling per attempt.
    pub restart_retry_base: Duration,
    /// Most workers running at once in one Project. A message or relaunch
    /// that would start a finished task's worker again is refused while
    /// this many already run. `None` leaves the count to dispatch.
    pub max_workers: Option<usize>,
    /// OpenCode's database (`$XDG_DATA_HOME/opencode/opencode.db`, else
    /// `~/.local/share/opencode/opencode.db`), where a worker's
    /// suspended mark is read and its session settled. `None` leaves
    /// OpenCode sessions unsettled.
    pub opencode_db: Option<PathBuf>,
    /// How often a running OpenCode worker's `serve --stdio` child
    /// is checked, by time. `0` checks on every pass (tests).
    pub server_check_every: Duration,
    /// How long a "cannot tell" holds recovery before it is
    /// released.
    pub unknown_hold: Duration,
}

impl Config {
    pub fn new(host: HostId, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            host,
            state_dir: state_dir.into(),
            worker_urls: None,
            size: TermSize::default(),
            ready_timeout: Duration::from_secs(30),
            ready_quiet: Duration::from_millis(1500),
            ready_settle: Duration::from_millis(1000),
            brief_confirm: Duration::from_secs(10),
            stale_after: Duration::from_secs(15 * 60),
            prompt_after: Duration::from_secs(10),
            stall_settle: Duration::from_secs(60),
            stall_retries: 4,
            wake_check_every: Duration::from_secs(60),
            tree_quiet: TREE_QUIET,
            max_recoveries: 2,
            max_host_losses: 10,
            fast_exit_after: Duration::from_secs(10),
            reach_wait: Duration::from_secs(45),
            exit_grace: Duration::from_secs(3),
            agent_home: std::env::var_os("HOME").map(PathBuf::from),
            harness_defaults: None,
            process_only_file: None,
            consents: None,
            park_after: Some(PARK_AFTER),
            background_limit: BACKGROUND_LIMIT,
            background_cache: BACKGROUND_CACHE,
            session_check_window: Duration::from_secs(60),
            session_check_interval: Duration::from_secs(10),
            restart_retry_base: Duration::from_secs(30),
            max_workers: None,
            opencode_db: None,
            server_check_every: crate::opencode_watch::CHECK_EVERY,
            unknown_hold: crate::opencode_watch::UNKNOWN_HOLD,
        }
    }
}

/// How long a waiting worker idles before it is parked, by default.
pub const PARK_AFTER: Duration = Duration::from_secs(10 * 60);
/// How long a background job may keep a stopped-mid worker unparked
/// before the coordinator is told, by default.
pub const BACKGROUND_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);
/// How long a background-job answer is reused, so a tick does not ask
/// a worker host on every pass. [`Config::background_cache`] may
/// shorten it; tests set it to zero.
const BACKGROUND_CACHE: Duration = Duration::from_secs(5);
/// Longest `check_park` waits for a background-job answer; no answer
/// in time is "cannot tell", not a held-up pass for other tasks.
const BACKGROUND_ASK_TIMEOUT: Duration = Duration::from_secs(10);

/// Most session checks a "cannot tell" must be asked, spread over the
/// window with no long break, before a new conversation is started.
const MIN_SESSION_CHECKS: u32 = 3;

/// The per-Project limit on workers running at once, read by
/// [`Supervisor::check_restartable`] so a message or relaunch that would
/// start a finished task's worker again respects the same limit dispatch
/// enforces on new tasks. `None` means no limit is set for the Project.
#[async_trait::async_trait]
pub trait WorkerLimit: Send + Sync {
    async fn max_workers(&self, project: &ProjectId) -> Option<usize>;

    /// The most workers this machine runs at once, across every
    /// Project; `None` is no machine limit. A relaunch of a finished
    /// task's worker respects it like dispatch does.
    async fn machine_max_workers(&self) -> Option<usize> {
        None
    }
}

/// Settles one OpenCode session whose task has ended, so a server Quark
/// did not start cannot resume it. The production implementation
/// (`crate::opencode_settle::settle`) decides by the session's
/// suspended mark in OpenCode's database; tests substitute a fake.
#[async_trait::async_trait]
pub trait OpencodeSettle: Send + Sync {
    /// `claim_deadline` is when Quark's own run of the session ended;
    /// `None` when that end was never recorded. The implementation
    /// decides by the session's suspended mark and last claim.
    async fn settle(
        &self,
        session: &str,
        claim_deadline: Option<SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> crate::opencode_settle::SettleOutcome;

    /// Restore a remembered original if `session` was left on the
    /// settle dummy model by a killed settle, before a resume
    /// starts on it. `StartFresh` when the session is on the dummy
    /// model and cannot be confirmed restored (no remembered
    /// original, or the restore failed): the caller starts a new
    /// conversation instead of resuming on the dummy model.
    async fn restore_if_dummy(&self, _session: &str) -> DummyRestore {
        DummyRestore::NotDummy
    }
}

/// Settles one OpenCode session on a worker host, through its relay:
/// the host's own database is settled in the same way as this
/// machine's, from the same code. `None` from the relay (too old to
/// know the request) is not a failure: the caller treats it as
/// [`crate::opencode_settle::SettleOutcome::Skipped`], so it is not
/// retried. An `Err` (the host is not connected, the link ended, the
/// answer was unreadable) is retried with the same growing wait as a
/// local settle, so a host that comes back settles its sessions.
#[async_trait::async_trait]
pub trait HostOpencodeSettle: Send + Sync {
    async fn settle(
        &self,
        host: &HostId,
        session: &str,
        claim_deadline: Option<SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> crate::opencode_settle::SettleOutcome;
}

/// One queued settle: the session, when Quark's run of it ended, the
/// earliest next attempt, and how many attempts have been made.
struct SettleEntry {
    session: String,
    /// The worker host whose OpenCode database holds `session`, or
    /// `None` for this machine.
    host: Option<HostId>,
    claim_deadline: Option<SystemTime>,
    next_try: Instant,
    attempts: u32,
}

/// Releases a session's hold when a launch fails before the run is
/// recorded. A recorded launch keeps the hold until the run ends.
/// A hold that ends without a launch having used the session
/// queues the settle again, so a session the job cancelled is not
/// left for OpenCode to resume.
struct HeldGuard {
    state: Arc<SettleState>,
    session: String,
    armed: bool,
    settle: Option<Arc<dyn OpencodeSettle>>,
    host_settle: Option<Arc<dyn HostOpencodeSettle>>,
    host: Option<HostId>,
}

impl Drop for HeldGuard {
    fn drop(&mut self) {
        if self.armed {
            release_held(&self.state, &self.session);
            if self.settle.is_some() || self.host_settle.is_some() {
                queue_settle_state(
                    &self.state,
                    self.settle.clone(),
                    self.host_settle.clone(),
                    self.host.clone(),
                    &self.session,
                    Some(SystemTime::now()),
                );
            }
        }
    }
}

/// A session held against settling because it may be live in
/// another OpenCode server, and the generation that held it.
#[derive(Clone)]
struct LiveHold {
    generation: String,
    host: Option<HostId>,
    since: Instant,
    /// When the held generation's run ended, once recorded. The
    /// deadline a released hold settles with: a claim after it is
    /// another server's, not this run's.
    run_end: Option<SystemTime>,
}

/// The background settle queue's shared state, under one lock so
/// pending, active and running change together.
#[derive(Default)]
pub(crate) struct SettleState {
    inner: Mutex<SettleInner>,
}

#[derive(Default)]
struct SettleInner {
    pending: Vec<SettleEntry>,
    active: Option<(String, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    /// The host of the active settle, when it is a host one.
    active_host: Option<HostId>,
    running: bool,
    /// Sessions a resume is holding: queued and started settles
    /// refuse them until the run ends.
    held: std::collections::HashSet<String>,
    /// Sessions held because they may be live in another OpenCode
    /// server: settling one could clear the mark the other server
    /// relies on, so queued settles refuse them until recovery
    /// decides the session is not live.
    live_held: std::collections::HashMap<String, LiveHold>,
    /// A later claim deadline for a session whose settle is active,
    /// kept for its retry.
    deadline_updates: std::collections::HashMap<String, SystemTime>,
    /// Resume settle-cancel jobs, by (host, session).
    jobs: std::collections::HashMap<ResumeJobKey, ResumeJob>,
    /// Sessions whose last settle ended as `Live`: another server
    /// was running them, which is evidence in its own right.
    live_seen: std::collections::HashSet<String>,
}

/// Most attempts at settling one session before it is left marked.
const MAX_SETTLE_ATTEMPTS: u32 = 12;

/// How long to wait before retrying a settle that never reached its
/// host: it does not count towards `MAX_SETTLE_ATTEMPTS`, so a host
/// asleep for days is settled when it comes back. Milliseconds;
/// tests shorten it.
pub(crate) static OFFLINE_WAIT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(15 * 60 * 1000);

/// The wait before the next attempt after `attempts` failures:
/// growing, capped.
fn settle_retry_wait(attempts: u32) -> Duration {
    Duration::from_secs(30u64.saturating_mul(2u64.pow(attempts.min(5))))
        .min(Duration::from_secs(30 * 60))
}

/// The first wait before retrying a failed resume job, in
/// milliseconds. Tests shorten it, as with [`OFFLINE_WAIT_MS`].
pub static RESUME_RETRY_BASE_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(30 * 1000);

/// The wait before the next attempt of a resume job that has
/// already run `attempts` times: the base, doubling per attempt,
/// capped. One lost link holds a worker back for 30 s, not 2 minutes.
fn resume_retry_wait(attempts: u32) -> Duration {
    let base = RESUME_RETRY_BASE_MS.load(std::sync::atomic::Ordering::Relaxed);
    let factor = 2u64.pow(attempts.saturating_sub(1).min(5));
    Duration::from_millis(base.saturating_mul(factor)).min(Duration::from_secs(30 * 60))
}

/// The production [`OpencodeSettle`], over OpenCode's database.
/// Its remembered claims and original models are kept in
/// `state_file`, written atomically before a switch to the dummy
/// model, so a killed settle is restored by the next one (the
/// in-process state alone would be lost with the process).
pub struct ProductionSettle {
    pub db: Option<PathBuf>,
    pub state_file: Option<PathBuf>,
}

impl ProductionSettle {
    /// A missing state file is an empty state. A file that cannot
    /// be read or parsed is an error: going on would write a new
    /// file over the remembered originals.
    fn load_state(&self) -> Result<crate::opencode_settle::SettleState> {
        let Some(path) = &self.state_file else {
            return Ok(Default::default());
        };
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| CoreError::Backend(format!("reading the settle state: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(CoreError::Backend(format!(
                "reading the settle state {}: {e}",
                path.display()
            ))),
        }
    }

    /// Merge only `session`'s entries into the state file, under
    /// the shared short lock, so a concurrent save for another
    /// session cannot delete or resurrect entries.
    fn save_state(&self, session: &str, state: &crate::opencode_settle::SettleState) -> Result<()> {
        let Some(path) = &self.state_file else {
            return Ok(());
        };
        crate::opencode_settle::persist_session_state(path, session, state)
            .map_err(CoreError::Backend)
    }
}

#[async_trait::async_trait]
impl OpencodeSettle for ProductionSettle {
    async fn settle(
        &self,
        session: &str,
        claim_deadline: Option<SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> crate::opencode_settle::SettleOutcome {
        let Some(db) = &self.db else {
            return crate::opencode_settle::SettleOutcome::Skipped;
        };
        let mut state = match self.load_state() {
            Ok(state) => state,
            Err(e) => {
                tracing::warn!(session, error = %e, "not settling: cannot read the settle state");
                return crate::opencode_settle::SettleOutcome::Failed;
            }
        };
        // The persist error stops the settle before the switch:
        // nothing is switched when the original cannot be saved.
        let mut persist = |state: &crate::opencode_settle::SettleState| -> Result<(), String> {
            self.save_state(session, state).map_err(|e| e.to_string())
        };
        let outcome = crate::opencode_settle::settle_with_state(
            db,
            session,
            claim_deadline,
            cancel,
            &mut state,
            &mut persist,
        )
        .await;
        if let Err(e) = self.save_state(session, &state) {
            tracing::warn!(session, error = %e, "could not save the settle state after settling");
        }
        outcome
    }

    async fn restore_if_dummy(&self, session: &str) -> DummyRestore {
        let Some(db) = &self.db else {
            return DummyRestore::NotDummy;
        };
        let Some(current) = quark_harness::opencode::session_model(db, session) else {
            return DummyRestore::NotDummy;
        };
        if current.provider != crate::opencode_settle::DUMMY_PROVIDER {
            return DummyRestore::NotDummy;
        }
        let mut state = self.load_state().unwrap_or_default();
        let Some(original) = state.originals.get(session).cloned() else {
            return DummyRestore::StartFresh;
        };
        // A slow start of the private server can fail a restore
        // once; try again before dropping the conversation.
        if !crate::opencode_settle::restore_original(db, session, &original).await
            && !crate::opencode_settle::restore_original(db, session, &original).await
        {
            return DummyRestore::StartFresh;
        }
        state.originals.remove(session);
        let _ = self.save_state(session, &state);
        DummyRestore::Restored
    }
}

/// What [`OpencodeSettle::restore_if_dummy`] found for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DummyRestore {
    /// The session is not on the dummy model: resume as usual.
    NotDummy,
    /// A remembered original was switched back: resume as usual.
    Restored,
    /// The session is on the dummy model and cannot be confirmed
    /// restored: start a new conversation instead.
    StartFresh,
}

/// Whether a harness has a conversation to continue in a directory, read
/// from the harness's own session logs. With one, a worker the supervisor
/// recovers continues its conversation (the manifest's `launch.resume`)
/// instead of starting over.
pub trait Conversations: Send + Sync {
    /// `env` is the worker's extra environment, which may point the harness
    /// at an account's config directory. Only conversations written at or
    /// after `since`, when the task took the directory, count: a reused
    /// worktree slot still holds the conversations of tasks before it.
    fn exists(
        &self,
        manifest: &HarnessManifest,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        since: Option<SystemTime>,
    ) -> bool;

    /// Whether a conversation with exactly `session` still exists, for a
    /// harness that resumes by an id Quark chose (`launch.session_id`, such
    /// as OpenCode's `ses_…`). The id names one worker's conversation, so
    /// no worktree or time check applies, and a harness that cannot tell
    /// says no: `--session` would create a fresh one under that id.
    fn session_exists(&self, _manifest: &HarnessManifest, _session: &str) -> bool {
        false
    }

    /// [`Self::session_exists`] with "cannot tell" kept apart from
    /// "absent": waking and recovery ask again when it cannot be told,
    /// and start fresh at once only on [`quark_harness::opencode::SessionState::Absent`].
    fn session_state(
        &self,
        manifest: &HarnessManifest,
        session: &str,
    ) -> quark_harness::opencode::SessionState {
        use quark_harness::opencode::SessionState;
        if self.session_exists(manifest, session) {
            SessionState::Present
        } else {
            SessionState::Absent
        }
    }
}

/// A new task for the supervisor.
#[derive(Debug, Clone)]
pub struct SpawnRequest {
    pub project: ProjectId,
    pub task: TaskId,
    pub assignment: Assignment,
}

/// The harness, model and effort of a worker's next generation. `over` wins;
/// the rest comes from the current generation, then the assignment, but only
/// from one on the same harness: another harness's model or effort means
/// nothing on this one.
fn next_agent(w: &Worker, over: Option<&Relaunch>) -> (String, Option<String>, Option<String>) {
    let a = &w.assignment;
    let harness = over
        .and_then(|o| o.harness.clone())
        .or_else(|| w.current.as_ref().map(|g| g.harness.clone()))
        .unwrap_or_else(|| a.harness.clone());
    let current = w.current.as_ref().filter(|g| g.harness == harness);
    let assigned = Some(a).filter(|a| a.harness == harness);
    let model = over
        .and_then(|o| o.model.clone())
        .or_else(|| current.and_then(|g| g.model.clone()))
        .or_else(|| assigned.and_then(|a| a.model.clone()));
    let effort = over
        .and_then(|o| o.effort.clone())
        .or_else(|| current.and_then(|g| g.effort.clone()))
        .or_else(|| assigned.and_then(|a| a.effort.clone()));
    (harness, model, effort)
}

/// A caller-requested replacement of a task's worker.
#[derive(Debug, Clone, Default)]
pub struct Relaunch {
    /// Another harness, model or effort; `None` keeps the current one. On
    /// another harness, `None` leaves the model and effort to that harness.
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Told to the new worker before its brief.
    pub note: String,
    /// Replaces the assignment's extra environment, such as another
    /// account; `None` keeps it.
    pub env: Option<BTreeMap<String, String>>,
    /// Opaque id of the start record naming who asked for this
    /// relaunch, when the caller recorded one.
    pub start_id: Option<String>,
}

/// What the last [`Supervisor::tick`] did, for logs and tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tick {
    /// Worker messages turned into task transitions.
    pub transitions: usize,
    pub delivered: usize,
    pub exited: usize,
    pub recovered: usize,
    pub stale: usize,
    /// Prompts on workers' screens asked as their question, or closed
    /// because they went away.
    pub prompts: usize,
    /// Stalled workers asked to carry on, escalated, or recovered.
    pub stalls: usize,
    pub resumed_spawns: usize,
    /// Done tasks' worktrees given back to the pool.
    pub released: usize,
    /// Tasks whose worker was relaunched after an exit, in order.
    pub recovered_tasks: Vec<TaskId>,
    /// Idle waiting workers stopped ([`Config::park_after`]).
    pub parked: usize,
    /// Parked workers started again because they were needed.
    pub woken: usize,
}

/// Whether a background command may still be running for a worker:
/// a job still `running` in its harness's own record, no such job, or
/// cannot tell (no reliable signal for the harness, an older relay, a
/// database that could not be read). `Unknown` is never "nothing runs".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundState {
    Running,
    None,
    Unknown,
}

impl From<quark_harness::opencode::BackgroundJobs> for BackgroundState {
    fn from(j: quark_harness::opencode::BackgroundJobs) -> Self {
        use quark_harness::opencode::BackgroundJobs;
        match j {
            BackgroundJobs::Running => BackgroundState::Running,
            BackgroundJobs::None => BackgroundState::None,
            BackgroundJobs::Unknown => BackgroundState::Unknown,
        }
    }
}

/// A running worker and how long it has shown no screen change or worker
/// message, as of the last [`Supervisor::tick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quiet {
    pub project: ProjectId,
    pub task: TaskId,
    pub generation: String,
    pub idle: Duration,
    /// Its newest report is `working` after a `done` and its turn has
    /// ended: it stopped in the middle of a new round.
    pub stopped_mid: bool,
    /// A round is open in review: in a turn with `working` after a
    /// `done` as its newest report, or with a delivered message it
    /// never reacted to. A background command may still be running,
    /// so the fleet check's background gate applies.
    pub round_open: bool,
    /// A read message with no closing report since (turn end does
    /// not close it).
    pub read_round: bool,
    /// A fleet-check nudge was already recorded about that message.
    pub read_round_nudged: bool,
    /// Its turn has ended with a read message unclosed.
    pub stopped_read: bool,
    /// First line of the read-unanswered message, if any.
    pub read_message: Option<String>,
    /// Its newest report, when it has one (for the wake note).
    pub last_report: Option<crate::fleet::LastReport>,
    /// Its last worker signal, when one was recorded (`busy` while
    /// in a turn, `turn_end` after one).
    pub last_signal: Option<LastSignal>,
    /// Messages delivered to the current generation and not
    /// answered, oldest first, excluding the fleet check's own
    /// nudges (for the wake note).
    pub unanswered: Vec<UnansweredMsg>,
    /// When the worker last showed a sign of life in the log: a
    /// report, a turn signal, or a message it read or answered.
    /// A delivery alone is not one.
    pub last_sign_of_life: Option<SystemTime>,
    /// Whether a command is provably running, as the fleet check
    /// last asked; `None` until it has asked.
    pub background: Option<BackgroundState>,
    /// Fingerprint of the worker's screen at the last watch, for
    /// telling the same standstill from a new one after a restart.
    pub screen_hash: Option<u64>,
    /// When the screen last changed, as this quarkd has seen it
    /// (a sign of life the log cannot say).
    pub last_screen_change: Option<SystemTime>,
}

/// A wake the fleet check already made, read back from the log
/// after a restart: a `coordinator.requested` by the fleet check,
/// with the screen fingerprint it recorded, when it had one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetWakeRecord {
    pub project: ProjectId,
    pub task: TaskId,
    pub generation: String,
    pub at: SystemTime,
    pub screen: Option<String>,
    /// When the fleet check's own nudge was delivered to this
    /// generation, if one was; the real nudge time, not a guess.
    pub nudged_at: Option<SystemTime>,
}

/// A worker's last signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastSignal {
    pub name: String,
    pub at: SystemTime,
}

/// A delivered message the worker has not answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnansweredMsg {
    pub delivered_at: Option<SystemTime>,
    pub first_line: String,
}

/// The fields of [`Quiet`] both `quiet_workers` and
/// `background_waiting` compute from the same worker state:
/// its last signal, its unanswered messages and its last sign
/// of life. One helper, so the two lists cannot drift apart.
fn quiet_shared(
    w: &Worker,
    g: &Generation,
) -> (Option<LastSignal>, Vec<UnansweredMsg>, Option<SystemTime>) {
    let last_signal = g.last_turn_at.map(|at| LastSignal {
        name: if g.in_turn {
            "busy".into()
        } else {
            "turn_end".into()
        },
        at,
    });
    let mut unanswered: Vec<UnansweredMsg> = w
        .steers
        .iter()
        .filter(|s| {
            s.delivered_to.as_deref() == Some(g.id.as_str())
                && s.answered_at.is_none()
                && !s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
        })
        .map(|s| UnansweredMsg {
            delivered_at: s.delivered_at,
            // Redact first, then cut.
            first_line: quark_redact::redact(s.text.lines().next().unwrap_or("").trim())
                .chars()
                .take(120)
                .collect(),
        })
        .collect();
    unanswered.sort_by_key(|m| m.delivered_at);
    let mut last_sign_of_life = w.last_report().map(|r| r.at);
    if let Some(t) = g.last_turn_at {
        last_sign_of_life = Some(last_sign_of_life.map_or(t, |c: SystemTime| c.max(t)));
    }
    for s in &w.steers {
        for t in [s.read_at, s.answered_at].into_iter().flatten() {
            last_sign_of_life = Some(last_sign_of_life.map_or(t, |c: SystemTime| c.max(t)));
        }
    }
    (last_signal, unanswered, last_sign_of_life)
}

/// What [`Supervisor::nudge`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Nudge {
    /// The message was sent; the steering message's id.
    Sent(String),
    /// A dialog or menu is on screen, where typed text could pick an
    /// option, so nothing was typed. The visible screen.
    Dialog(String),
}

/// What the supervisor watches about one generation in memory. Lost on a
/// crash and rebuilt from scratch, which is safe: the status file is
/// re-read from the start (its events are idempotent) and staleness starts
/// counting again.
struct Watch {
    generation: String,
    status: StatusFile,
    screen: u64,
    active_at: Instant,
    /// Wall time of the last screen change this quarkd saw, if
    /// any: a sign of life for the no-sign-of-life field, which
    /// the log alone cannot say. `None` until the screen first
    /// changes after the watch starts; the first look only sets
    /// the hash, so the restart itself is not a sign of life.
    screen_changed_at: Option<SystemTime>,
    /// Whether this watch has seen a screen yet. The first look
    /// sets only the hash (and `active_at`), never
    /// `screen_changed_at`.
    seen_screen: bool,
    stale_reported: bool,
    /// The prompt on the worker's screen, while one is.
    prompt: Option<PromptSeen>,
    stall: stall::Stall,
}

/// The supervisor's view of time passing, to notice the host sleeping or
/// quarkd having been down ([`crate::stall`]).
#[derive(Default)]
struct Clock {
    /// The last pass, on both clocks.
    last: Option<(Instant, SystemTime)>,
    /// When a sleep or restart was last noticed.
    woke: Option<Instant>,
    /// When the heartbeat file was last written.
    beat: Option<Instant>,
}

/// How often the heartbeat file is written.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);
/// The heartbeat file in the state directory: the last pass's wall time.
const HEARTBEAT: &str = "heartbeat";

/// A prompt the supervisor sees on a worker's screen.
struct PromptSeen {
    prompt: Prompt,
    /// When it appeared.
    since: Instant,
    /// When it was last seen.
    seen_at: Instant,
    /// Whether it was asked as the worker's question.
    asked: bool,
}

/// A harness permission request asked as the worker's decision, as the
/// harness's plugin reported it. Lost on a crash: the decision stays open
/// in the ledger and is answered by number, and a fresh request reports
/// itself again.
#[derive(Clone)]
struct PermissionState {
    request_id: String,
    generation: String,
    prompt: prompt::PermissionPrompt,
}

/// Why typing into a session is held back, if it is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TypingBlock {
    /// An open harness form, by decision key.
    Form(String),
    Permission,
    /// A menu or prompt on the worker's screen.
    Screen,
    /// The screen could not be read: never type blindly.
    Unknown,
}

/// A harness form asked as a decision, as the plugin reported it.
#[derive(Clone)]
#[allow(dead_code)]
struct FormState {
    form_id: String,
    session_id: String,
    generation: String,
    title: String,
    fields: Vec<quark_core::worker::FormField>,
    nested: bool,
}

/// A prompt gone from the screen this long has been answered there (a
/// redraw can hide it for a pass).
const PROMPT_GONE: Duration = Duration::from_secs(4);
/// Most keys sent selecting one choice of a prompt.
const PROMPT_KEYS: usize = 16;

type Key = (ProjectId, TaskId);

/// Supervises workers: each one runs in its own isolated worktree, in a
/// session, on a harness described by a manifest, optionally sandboxed.
///
/// Every change is an event first. Task state goes through the
/// [`TaskLedger`]; everything else the supervisor must remember is a
/// `supervisor.*` event folded into the [`Fleet`]. A new supervisor on the
/// same log and session backend therefore picks up where a crashed one
/// stopped: [`Supervisor::recover`] adopts the sessions that survived and
/// [`Supervisor::tick`] relaunches the ones that did not.
/// Called with the tasks a supervision pass recovered.
pub type RecoveredHook = Arc<dyn Fn(&[TaskId]) + Send + Sync>;

/// Called with a generation's status file after a steering message has
/// been typed into its session and before its delivery is recorded, so a
/// test can write a line into the gap the delivery's mark must cover.
/// Production supervisors set none.
pub type BeforeDeliveredHook = Arc<dyn Fn(&Path) + Send + Sync>;

#[allow(clippy::type_complexity)]
type ServerWatches =
    tokio::sync::Mutex<HashMap<(ProjectId, TaskId, String), crate::opencode_watch::ServerWatch>>;
type ScanCache =
    tokio::sync::Mutex<Option<(std::time::Instant, Vec<quark_harness::opencode::ProcRow>)>>;
#[derive(Clone)]
#[allow(clippy::type_complexity)]
pub struct Supervisor {
    log: Arc<dyn EventLog>,
    ledger: TaskLedger,
    fleet: Fleet,
    manifests: Arc<ManifestRegistry>,
    worktrees: Arc<dyn WorktreeProvider>,
    sessions: Arc<dyn SessionBackend>,
    isolation: Arc<dyn Isolation>,
    recorder: Arc<Recorder>,
    config: Config,
    launch_grace: Duration,
    conversations: Option<Arc<dyn Conversations>>,
    launched: Option<Arc<dyn Launched>>,
    secrets: Option<Arc<dyn crate::Secrets>>,
    memory: Option<Arc<dyn quark_worker::ProjectMemory>>,
    artifacts: Option<Arc<dyn quark_worker::ArtifactSink>>,
    hosts: Option<Arc<dyn crate::hosts::WorkerHosts>>,
    worker_limit: Arc<Mutex<Option<Arc<dyn WorkerLimit>>>>,
    lookup: Option<Arc<dyn PullRequestLookup>>,
    locks: Arc<Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>>,
    /// Short per-task locks held only while recording a launch or
    /// applying a worker message's transitions, never over a host,
    /// forge or git call: they keep a late report and a recovery
    /// launch from recording past each other.
    transition_locks: Arc<Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>>,
    /// Harness permission requests asked as decisions, by task and
    /// request id: what the plugin reported, so an answer can be sent
    /// back for that request.
    permissions: Arc<Mutex<HashMap<(ProjectId, TaskId, String), PermissionState>>>,
    /// Permission requests already answered, whose `Ask` has not been
    /// recorded yet: a reply in the same pass as the request must not
    /// leave the question open behind it.
    answered_permissions: Arc<Mutex<HashSet<(ProjectId, TaskId, String)>>>,
    /// Harness forms asked as decisions, by task and form id: what the
    /// plugin reported, so an answer can be sent back for that form.
    forms: Arc<Mutex<HashMap<(ProjectId, TaskId, String), FormState>>>,
    /// Form ids already answered, whose `Ask` has not been recorded yet.
    answered_forms: Arc<Mutex<HashSet<(ProjectId, TaskId, String)>>>,
    /// When typing was first held back by a screen/unknown block per
    /// task and generation, and whether the coordinator has been told.
    blocked_since: Arc<Mutex<HashMap<(Key, String), Instant>>>,
    blocked_told: Arc<Mutex<HashSet<(Key, String)>>>,
    watches: Arc<Mutex<HashMap<Key, Watch>>>,
    /// Generations whose launch has made a watch but whose
    /// `Launched` record is not yet in the fleet, so a poll for
    /// the previous generation must not replace the new watch
    /// while the fleet still names the previous one.
    pending_watches: Arc<Mutex<HashSet<(ProjectId, TaskId, String)>>>,
    /// OpenCode workers' `serve --stdio` watch, by task and generation.
    server_watches: Arc<ServerWatches>,
    /// One local process-table scan, shared by every worker a pass
    /// checks, refreshed at most once a second.
    scan_cache: Arc<ScanCache>,
    /// Test-only replacement for the local process-table probe.
    server_probe: Option<Arc<dyn Fn(u32) -> quark_harness::opencode::ServerState + Send + Sync>>,
    clock: Arc<Mutex<Clock>>,
    /// When a done task's worktree was last offered back to the pool, so
    /// one kept for its work is retried every [`RETRY_KEPT`], not every tick.
    give_backs: Arc<Mutex<HashMap<Key, std::time::Instant>>>,
    /// Last look at an ended OpenCode session tree before giving its
    /// worktree back: newest row time seen, when, and whether the hold
    /// was already said once.
    tree_gate: Arc<Mutex<HashMap<Key, TreeGateState>>>,
    wake_watch: Arc<Mutex<Option<std::time::Instant>>>,
    /// Baseline newest row time per ended generation, taken once
    /// its settle has ended; a row newer than it is a wake-up.
    /// In memory only: a wake-up during a restart can be missed.
    #[allow(clippy::type_complexity)]
    wake_baselines: Arc<Mutex<HashMap<(ProjectId, TaskId, String), i64>>>,
    /// Generations already asked once to push and open a pull request
    /// before reporting done with unpushed commits.
    unpushed_nudged: Arc<Mutex<HashSet<(ProjectId, TaskId, String)>>>,
    /// Generations whose unpushed check was not made on a worker host,
    /// already said once.
    unpushed_check_missed: Arc<Mutex<HashSet<(ProjectId, TaskId, String)>>>,
    /// The last local-work answer a worker host gave, by
    /// `(project, task, head sha)`: a host that goes to sleep holds no
    /// new commits while it is away, so a merge check that finds it
    /// asleep uses the kept answer for the same head instead of
    /// holding for good. In memory only: after a restart there is no
    /// kept answer and the bounded host-unasked hold applies.
    host_local_work: Arc<Mutex<HashMap<(ProjectId, TaskId, String), KeptLocalWork>>>,
    /// When a warm-up ask gave no answer for a host, until when not
    /// to ask ahead for it again. The merge check itself still asks.
    warm_backoff: Arc<Mutex<HashMap<HostId, std::time::Instant>>>,
    /// [`WARM_BACKOFF`], unless set otherwise.
    warm_backoff_after: Duration,
    handling: Arc<tokio::sync::Mutex<Seq>>,
    /// Settles an OpenCode session, in the background, one at a time.
    settle: Option<Arc<dyn OpencodeSettle>>,
    /// Settles an OpenCode session on a worker host, through its relay.
    host_settle: Option<Arc<dyn HostOpencodeSettle>>,
    /// Shared queue state, so clones of the supervisor see one queue.
    settle_state: Arc<SettleState>,
    /// Background restart jobs (recovery, wake, resumed spawn) in
    /// flight or waiting out a growing retry wait, by task.
    restart_jobs: Arc<Mutex<HashMap<Key, RestartJobEntry>>>,
    /// Recoveries and wakes finished by background jobs since the last
    /// pass, for the next [`Tick`] to report: a job runs outside a
    /// pass, so its count cannot go into the pass that started it.
    pending_counts: Arc<Mutex<(Vec<TaskId>, usize)>>,
    /// Notified with the tasks a pass recovered, so the daemon can
    /// name them (e.g. in a kill notice).
    recovered_hook: Option<RecoveredHook>,
    before_delivered: Option<BeforeDeliveredHook>,
    /// Last background-job answer per task, reused for
    /// [`BACKGROUND_CACHE`]: a host is asked at most that often.
    background_cache: Arc<Mutex<HashMap<Key, (BackgroundState, Instant)>>>,
    /// When a worker last showed no sign of life, as decided by the
    /// fleet check (which alone asks about a running command), with
    /// the generation it was set for; the task API reads this.
    /// Dropped at the first sign of life, and a new generation
    /// never inherits it.
    no_sign_of_life: Arc<Mutex<HashMap<Key, (SystemTime, String)>>>,
}

/// How often a done task whose worktree was kept (it held work that had not
/// landed) offers it back again: the work may have landed since, or the
/// file that kept it gone.
pub const RETRY_KEPT: Duration = Duration::from_secs(30 * 60);

/// How long an ended OpenCode session tree must show no row movement
/// before its worktree may go back: a mark or a `running` job row can
/// stay for ever without anything running.
pub const TREE_QUIET: Duration = Duration::from_secs(10 * 60);

/// Last look at an ended OpenCode session tree (see `tree_gate`).
#[derive(Clone, Copy)]
struct TreeGateState {
    newest_ms: Option<i64>,
    seen_at: std::time::Instant,
    warned: bool,
}

/// Decide the worktree gate from the previous look and the tree's
/// current activity. Holds while rows move (an unmoved mark or a
/// stale job row is not movement), or while activity cannot be told;
/// frees once [`TREE_QUIET`] passes with no movement. A first look
/// with nothing moved since the end and no open turn frees at once.
/// An explicit discard refuses only real movement. Returns
/// `(hold, next state)`.
fn tree_gate_decision(
    previous: Option<TreeGateState>,
    activity: Option<quark_harness::opencode::TreeActivity>,
    now: std::time::Instant,
    end_ms: Option<i64>,
    discard: bool,
    tree_quiet: Duration,
) -> (bool, Option<TreeGateState>) {
    let moved_since_end = activity.is_some_and(|a| {
        a.any_open_turn && end_ms.is_none_or(|end| a.newest_ms.is_some_and(|n| n > end))
    });
    let Some(previous) = previous else {
        if discard {
            return (moved_since_end, None);
        }
        if activity.is_some() && !moved_since_end {
            return (false, None);
        }
        return (
            true,
            Some(TreeGateState {
                newest_ms: activity.and_then(|a| a.newest_ms),
                seen_at: now,
                warned: false,
            }),
        );
    };
    let moved = activity.is_some_and(|a| {
        a.newest_ms
            .is_some_and(|n| previous.newest_ms.is_none_or(|old| n > old))
    });
    if discard {
        return (moved, None);
    }
    if moved {
        return (
            true,
            Some(TreeGateState {
                newest_ms: activity.and_then(|a| a.newest_ms),
                seen_at: now,
                warned: previous.warned,
            }),
        );
    }
    if now.duration_since(previous.seen_at) >= tree_quiet {
        return (false, None);
    }
    (true, Some(previous))
}

/// Whether a report from an ended generation falls beyond the
/// status file as it stood at its end: status-file lines past it,
/// and any tool/hook report after it. A file line counts as
/// pre-end only when it is in the same file, from no later cut
/// epoch, and at or below the length recorded then — a short
/// line in a truncated or replaced file is new, however short.
fn past_watermark(
    via: quark_core::worker::Transport,
    file: Option<&quark_core::worker::StatusMark>,
    watermark: Option<&quark_core::worker::StatusMark>,
) -> bool {
    match (via, file, watermark) {
        (quark_core::worker::Transport::File, Some(mark), Some(wm)) => {
            !(mark.identity == wm.identity && mark.epoch <= wm.epoch && mark.len <= wm.len)
        }
        (quark_core::worker::Transport::File, _, _) => false,
        _ => true,
    }
}

/// Notified once a launch's session has started, with the launch's
/// pre-resolution environment (secret references, not values). Callers
/// use it to record that the worker received what its environment named;
/// it must never fail the launch.
pub trait Launched: Send + Sync {
    fn launched(&self, project: &ProjectId, env: &std::collections::BTreeMap<String, String>);
}

/// What a background restart job does, once it holds the task's lock.
#[derive(Clone)]
enum RestartJobKind {
    /// Replace a worker whose session ended (see [`Supervisor::recover_worker`]).
    Recover {
        exit: ExitInfo,
        /// The generation `exit` was read from; the job does nothing
        /// when a newer generation is current by the time it runs.
        generation: String,
    },
    /// Start a parked worker again (see [`Supervisor::wake_parked`]).
    Wake { opened: bool },
    /// Finish a spawn a crash interrupted (see [`Supervisor::start`]).
    Start,
}

struct RestartJobEntry {
    running: bool,
    attempts: u32,
    next_try: Instant,
    /// The task's host was not connected at the last failure, or
    /// has been seen away since: the wait is then cleared on the
    /// next pass that finds the host connected again, and only
    /// then. A connected host that keeps failing keeps its wait,
    /// so its attempts add up.
    host_away_since_failure: bool,
}

/// The wait before the next attempt of a restart job that has failed
/// `attempts` times: the configured base, doubling per attempt, capped
/// at about two minutes. Main tried again on every pass, so a long
/// wait would hide a host that is back; a person or coordinator
/// request clears the entry at once instead (see
/// [`Supervisor::clear_restart_job`]).
fn restart_retry_wait(base: Duration, attempts: u32) -> Duration {
    Duration::from_millis(
        base.as_millis()
            .saturating_mul(2u128.pow(attempts.saturating_sub(1).min(5)))
            .min(2 * 60 * 1000) as u64,
    )
}

/// One wrapped start try: the argv/env a session runs and the
/// start token that proves whether the agent ran.
struct PreparedTry {
    pair: (Vec<String>, std::collections::BTreeMap<String, String>),
    token: PathBuf,
}

/// How making one process-only wrapped try failed: the caller
/// starts unwrapped instead, with a warning unless it is `Bare`.
/// `setting` is what the last try read: `Some` only when a setting
/// file was read, so a launch without one records no guess.
enum ProcessOnlyTryError {
    /// Start unwrapped, no warning: the setting is off or not set up.
    Bare { setting: Option<bool> },
    /// Start unwrapped with this reason as a launch warning.
    Unwrapped {
        reason: String,
        setting: Option<bool>,
    },
}

/// What a local `Native` start ended as, for the `Launched`
/// record: the session, whether it was wrapped, whether the
/// setting was on, why it fell back, and any launch warnings.
struct ProcessOnlyStart {
    info: quark_core::session::SessionInfo,
    process_only: Option<bool>,
    process_only_setting: Option<bool>,
    process_only_fallback: Option<String>,
    warnings: Vec<(String, WarningKind)>,
}

/// The fallback reason stored with a start, from the warning
/// text: capped and scrubbed in one place.
fn stored_fallback(reason: &str, spec: &ProcessSpec) -> String {
    cap_fallback_reason(&scrub_secrets(reason, &spec.env))
}

/// The end of [`Supervisor::run_wrapped_tries`]. It knows neither
/// mode and never calls `isolation.wrap`; what follows each end
/// belongs to the caller.
enum WrappedStart<E> {
    /// The agent claimed the token and ran.
    Ran(quark_core::session::SessionInfo),
    /// The tries were used up, or the wait ran out, with the try
    /// claimed before the agent ran: `ended` says how the wait
    /// ended, `last_line` is bwrap's last screen line.
    UsedUp {
        ended: bool,
        last_line: Option<String>,
    },
    /// The token could not be claimed: nothing is known.
    Unknown { kill_failed: bool },
    /// A try could not be made; `E` is the caller's error.
    NotMade(E),
}

impl Supervisor {
    /// A supervisor recovered from `log`. Call [`Supervisor::recover`]
    /// next, then [`Supervisor::tick`] on a timer.
    pub async fn open(
        log: Arc<dyn EventLog>,
        manifests: Arc<ManifestRegistry>,
        worktrees: Arc<dyn WorktreeProvider>,
        sessions: Arc<dyn SessionBackend>,
        isolation: Arc<dyn Isolation>,
        config: Config,
    ) -> Result<Self> {
        let ledger = TaskLedger::open(log.clone(), config.host.clone()).await?;
        let fleet = Fleet::new(manifests.clone());
        replay(log.as_ref(), &fleet, BATCH).await?;
        let recorder = Arc::new(Recorder::new(
            log.clone(),
            Arc::new(fleet.clone()),
            config.host.clone(),
        ));
        let handled = fleet.handled_through();
        Ok(Self {
            log,
            ledger,
            fleet,
            manifests,
            worktrees,
            sessions,
            isolation,
            recorder,
            config,
            launch_grace: quark_worker::recorder::LAUNCH_GRACE,
            conversations: None,
            launched: None,
            secrets: None,
            memory: None,
            artifacts: None,
            hosts: None,
            worker_limit: Arc::default(),
            lookup: None,
            locks: Arc::default(),
            transition_locks: Arc::default(),
            permissions: Arc::default(),
            answered_permissions: Arc::default(),
            forms: Arc::default(),
            answered_forms: Arc::default(),
            blocked_since: Arc::default(),
            blocked_told: Arc::default(),
            watches: Arc::default(),
            pending_watches: Arc::default(),
            server_watches: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            scan_cache: Arc::new(tokio::sync::Mutex::new(None)),
            server_probe: None,
            clock: Arc::default(),
            give_backs: Arc::default(),
            tree_gate: Arc::default(),
            wake_watch: Arc::default(),
            wake_baselines: Arc::default(),
            unpushed_nudged: Arc::default(),
            unpushed_check_missed: Arc::default(),
            host_local_work: Arc::default(),
            warm_backoff: Arc::default(),
            warm_backoff_after: WARM_BACKOFF,
            handling: Arc::new(tokio::sync::Mutex::new(handled)),
            settle: None,
            host_settle: None,
            settle_state: Arc::default(),
            restart_jobs: Arc::default(),
            pending_counts: Arc::default(),
            recovered_hook: None,
            before_delivered: None,
            background_cache: Arc::default(),
            no_sign_of_life: Arc::default(),
        })
    }

    /// Test-only: answer the local `serve --stdio` probe from
    /// `probe` instead of the process table.
    pub fn with_server_probe(
        mut self,
        probe: Arc<dyn Fn(u32) -> quark_harness::opencode::ServerState + Send + Sync>,
    ) -> Self {
        self.server_probe = Some(probe);
        self
    }

    /// Use `settle` for OpenCode sessions that end. Without one,
    /// sessions are left marked (tests that do not care).
    pub fn with_settle(mut self, settle: Arc<dyn OpencodeSettle>) -> Self {
        self.settle = Some(settle);
        self
    }

    /// Use `settle` for OpenCode sessions that end on worker hosts.
    /// Without one, host sessions are left marked.
    pub fn with_host_settle(mut self, settle: Arc<dyn HostOpencodeSettle>) -> Self {
        self.host_settle = Some(settle);
        self
    }

    /// Queue `session` for settling in the background, one at a time,
    /// with `claim_deadline` when Quark's own run of it ended. Never
    /// waits for the settle itself, so a stop, cancel, relaunch or
    /// park is not held up. A session a live generation still holds
    /// is not queued.
    pub fn queue_settle(&self, session: &str, claim_deadline: Option<SystemTime>) {
        self.queue_settle_checked(session, claim_deadline, true);
    }

    /// Queue, skipping the live-generation check when the caller has
    /// already established the session is not running (at `recover`,
    /// the fleet still holds the generation as current).
    fn queue_settle_checked(
        &self,
        session: &str,
        claim_deadline: Option<SystemTime>,
        skip_live: bool,
    ) {
        if self.settle.is_none() {
            return;
        }
        if let Some(generation) = self.session_proven_live(session) {
            if let Some(w) = self.fleet.all().into_iter().find(|w| {
                w.current
                    .as_ref()
                    .is_some_and(|g| g.agent_session.as_deref() == Some(session))
            }) {
                self.mark_live_held(&w, session, &generation);
            }
            return;
        }
        if skip_live
            && self.fleet.all().iter().any(|w| {
                w.current.as_ref().is_some_and(|g| {
                    g.agent_session.as_deref() == Some(session) && g.exited.is_none()
                })
            })
        {
            return;
        }
        queue_settle_state(
            &self.settle_state,
            self.settle.clone(),
            self.host_settle.clone(),
            None,
            session,
            claim_deadline,
        );
    }

    /// Queue `session` on worker host `host` for settling in the
    /// background. The caller has established the run ended (its exit
    /// was recorded); the settle decides by the host's database.
    pub fn queue_host_settle(
        &self,
        host: &HostId,
        session: &str,
        claim_deadline: Option<SystemTime>,
    ) {
        if self.host_settle.is_none() {
            return;
        }
        if let Some(generation) = self.session_proven_live(session) {
            if let Some(w) = self.fleet.all().into_iter().find(|w| {
                w.current
                    .as_ref()
                    .is_some_and(|g| g.agent_session.as_deref() == Some(session))
            }) {
                self.mark_live_held(&w, session, &generation);
            }
            return;
        }
        queue_settle_state(
            &self.settle_state,
            self.settle.clone(),
            self.host_settle.clone(),
            Some(host.clone()),
            session,
            claim_deadline,
        );
    }

    /// Cancel a settle of `session`, whether queued or running, and
    /// wait until it has stopped cleanly (run interrupted, model
    /// switched back, server ended), so a resume never starts beside
    /// it. The settle is asked, not aborted, so its cleanup runs.
    /// Err when the settle did not stop in time: the caller must not
    /// resume the session beside it.
    pub async fn wait_or_cancel_settle(&self, session: &str) -> Result<()> {
        self.wait_or_cancel_settle_within(session, Duration::from_secs(60))
            .await
    }

    /// As [`Self::wait_or_cancel_settle`], for a session on worker
    /// host `host`: the cancel is also sent to the host, where it
    /// stops the relay's settle cleanly and waits until its lock is
    /// gone, so a resume never starts beside a settle still running
    /// there -- including one a lost link hid from this machine.
    /// `None` host is the local wait. An older relay never ran a
    /// settle, so it needs no wait.
    /// Returns whether the session is on the dummy model with
    /// nothing remembered: the caller starts fresh.
    pub async fn wait_or_cancel_settle_on(
        &self,
        host: Option<&HostId>,
        session: &str,
        within: Duration,
    ) -> Result<bool> {
        self.wait_or_cancel_settle_on_within(host, session, within)
            .await
    }

    /// As [`Self::wait_or_cancel_settle`], with a shorter bound for
    /// tests. On timeout the hold is released before returning Err:
    /// the settle may still be running, but leaving the session held
    /// would keep it from ever being settled again.
    pub async fn wait_or_cancel_settle_within(
        &self,
        session: &str,
        within: Duration,
    ) -> Result<()> {
        self.wait_or_cancel_settle_on_within(None, session, within)
            .await
            .map(|_| ())
    }

    async fn wait_or_cancel_settle_on_within(
        &self,
        host: Option<&HostId>,
        session: &str,
        within: Duration,
    ) -> Result<bool> {
        {
            let mut inner = self.settle_state.inner.lock().unwrap();
            inner.pending.retain(|e| e.session != session);
            // Held from the same lock section as the cancel: a scan
            // queueing in between cannot slip past the resume.
            inner.held.insert(session.to_string());
            if let Some((active, cancel)) = &inner.active {
                if active == session {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        // One deadline for the whole wait: the host cancel and the
        // local active check share it, so a slow host cannot hold
        // a resume (and the tick that launched it) for twice the
        // bound.
        let deadline = Instant::now() + within;
        let mut start_fresh = false;
        if let Some(host) = host {
            // A host settle may outlive the local attempt (a lost
            // link counts it over while the relay's process runs
            // on), so ask the host itself first: cancel it and wait,
            // bounded, until its lock is gone, before any local
            // active check can say "nothing running".
            let place = self.hosts.as_ref().and_then(|hosts| hosts.connected(host));
            match place {
                Some(place) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    match place.opencode_settle_cancel(session, remaining).await {
                        Ok(Some(crate::hosts::SettleCancel::Clear)) | Ok(None) => {}
                        Ok(Some(crate::hosts::SettleCancel::ClearStartFresh)) => {
                            start_fresh = true;
                        }
                        Ok(Some(crate::hosts::SettleCancel::NotClear)) | Err(_) => {
                            release_held(&self.settle_state, session);
                            return Err(CoreError::Backend(format!(
                                "settling {session} on {host} did not stop in time; refusing to resume beside it"
                            )));
                        }
                    }
                }
                None => {
                    release_held(&self.settle_state, session);
                    return Err(CoreError::Backend(format!(
                        "worker host {host} is not connected; refusing to resume beside a possible settle"
                    )));
                }
            }
        }
        while Instant::now() < deadline {
            if self
                .settle_state
                .inner
                .lock()
                .unwrap()
                .active
                .as_ref()
                .is_none_or(|(active, _)| *active != session)
            {
                return Ok(start_fresh);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The resume is refused, so no guard will release the hold:
        // release it here, or the session is never settled again.
        release_held(&self.settle_state, session);
        Err(CoreError::Backend(format!(
            "settling {session} did not stop in time; refusing to resume beside it"
        )))
    }

    /// Whether a resume settle-cancel job for `session` on `host`
    /// is running, or failed and still inside its growing wait: a
    /// pass that finds one defers before doing any other host work
    /// for the task.
    fn resume_job_blocking(&self, host: Option<&HostId>, session: &str) -> bool {
        self.settle_state
            .inner
            .lock()
            .unwrap()
            .jobs
            .get(&ResumeJobKey {
                host: host.cloned(),
                session: session.to_string(),
            })
            .is_some_and(|job| {
                matches!(job.status, ResumeJobStatus::Running)
                    || (matches!(
                        job.status,
                        ResumeJobStatus::Done(ResumeJobResult::Failed(_))
                    ) && Instant::now() < job.next_try)
            })
    }

    /// Start the settle-cancel job for `session` on `host`, if there
    /// is none usable. Claims the session synchronously (dropping
    /// any queued settle and asking a running one to stop) and holds
    /// it until the job is used or dropped, so no settle starts in
    /// between. A finished failure is restarted only when its growing
    /// wait has passed.
    fn start_resume_job_attempts(&self, host: Option<&HostId>, session: &str, attempts: u32) {
        let key = ResumeJobKey {
            host: host.cloned(),
            session: session.to_string(),
        };
        {
            let mut inner = self.settle_state.inner.lock().unwrap();
            inner.pending.retain(|e| e.session != session);
            inner.held.insert(session.to_string());
            if let Some((active, cancel)) = &inner.active {
                if active == session {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            inner.jobs.insert(
                key.clone(),
                ResumeJob {
                    status: ResumeJobStatus::Running,
                    orphaned: false,
                    attempts,
                    next_try: Instant::now(),
                    finished_at: None,
                },
            );
        }
        let state = self.settle_state.clone();
        let hosts = self.hosts.clone();
        let settle = self.settle.clone();
        let host_settle = self.host_settle.clone();
        tokio::spawn(run_resume_job(state, hosts, settle, host_settle, key));
    }

    /// Wait for the settle-cancel job for `session` on `host`, per
    /// `wait`: a pass looks briefly and defers while the job runs; a
    /// person's request waits for the job. On success the job is
    /// consumed (removed), and the hold stays for the launch that
    /// follows. A finished failure is logged by the job and, from a
    /// person, reported; from a pass, deferred to a later attempt.
    async fn resume_gate(
        &self,
        host: Option<&HostId>,
        session: &str,
        wait: SettleWait,
    ) -> Result<bool, LaunchError> {
        let key = ResumeJobKey {
            host: host.cloned(),
            session: session.to_string(),
        };
        let started = Instant::now();
        let deadline = started
            + match wait {
                SettleWait::Short => GATE_SHORT,
                SettleWait::Full => GATE_FULL,
            };
        loop {
            enum Gate {
                Running,
                /// Start a new attempt, keeping the count.
                Restart(u32),
            }
            let gate = {
                let mut inner = self.settle_state.inner.lock().unwrap();
                match inner.jobs.get(&key) {
                    Some(job) if matches!(job.status, ResumeJobStatus::Running) => Gate::Running,
                    Some(job) => match &job.status {
                        ResumeJobStatus::Done(ResumeJobResult::Clear(start_fresh)) => {
                            let start_fresh = *start_fresh;
                            inner.jobs.remove(&key);
                            return Ok(start_fresh);
                        }
                        ResumeJobStatus::Done(ResumeJobResult::Failed(why)) => {
                            // A failure recorded before this
                            // request started is not this
                            // request's failure: start a new
                            // try, whatever the growing wait
                            // says, and only report a try that
                            // this gate itself waited on.
                            let stale = matches!(wait, SettleWait::Full)
                                && job
                                    .finished_at
                                    .is_none_or(|finished_at| finished_at <= started);
                            if stale || Instant::now() >= job.next_try {
                                let attempts = job.attempts + 1;
                                inner.jobs.remove(&key);
                                Gate::Restart(attempts)
                            } else if matches!(wait, SettleWait::Full) {
                                // A failure from a try this gate
                                // waited on: report it.
                                return Err(LaunchError::Failed(CoreError::Backend(why.clone())));
                            } else {
                                // Growing wait after a failure:
                                // do not start another attempt yet.
                                Gate::Running
                            }
                        }
                        ResumeJobStatus::Running => unreachable!(),
                    },
                    None => Gate::Restart(1),
                }
            };
            match gate {
                Gate::Running => {}
                Gate::Restart(attempts) => {
                    self.start_resume_job_attempts(host, session, attempts);
                }
            }
            if Instant::now() >= deadline {
                return Err(LaunchError::SettlePending);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Drop clear resume-job results no launch used: after
    /// [`UNUSED_JOB_TTL`], or at once when no current generation
    /// references the session any more or its task was cancelled.
    /// The hold is released and the settle is queued again, so a
    /// session the job cancelled is settled instead of left for
    /// OpenCode to resume. A result a launch is about to consume is
    /// never swept: its session is live, or the job is younger
    /// than the TTL. The one place this happens is the start of
    /// a supervision pass.
    fn sweep_unused_resume_jobs(&self) {
        let expired: Vec<ResumeJobKey> = {
            let inner = self.settle_state.inner.lock().unwrap();
            inner
                .jobs
                .iter()
                .filter(|(_, job)| {
                    matches!(job.status, ResumeJobStatus::Done(ResumeJobResult::Clear(_)))
                })
                .filter_map(|(key, job)| {
                    let live = self.fleet.all().iter().any(|w| {
                        w.current.as_ref().is_some_and(|g| {
                            g.agent_session.as_deref() == Some(key.session.as_str())
                                && g.exited.is_none()
                        })
                    });
                    if live {
                        return None;
                    }
                    let stale = job
                        .finished_at
                        .is_none_or(|finished_at| finished_at.elapsed() >= UNUSED_JOB_TTL);
                    let gone = !self.fleet.all().iter().any(|w| {
                        w.current.as_ref().is_some_and(|g| {
                            g.agent_session.as_deref() == Some(key.session.as_str())
                        })
                    });
                    let cancelled = self.fleet.all().iter().any(|w| {
                        w.current.as_ref().is_some_and(|g| {
                            g.agent_session.as_deref() == Some(key.session.as_str())
                        }) && self.state(&w.project, &w.task) == TaskState::Cancelled
                    });
                    (stale || gone || cancelled).then(|| key.clone())
                })
                .collect()
        };
        for key in expired {
            let mut inner = self.settle_state.inner.lock().unwrap();
            if !matches!(
                inner.jobs.get(&key).map(|job| &job.status),
                Some(ResumeJobStatus::Done(ResumeJobResult::Clear(_)))
            ) {
                continue;
            }
            inner.jobs.remove(&key);
            inner.held.remove(&key.session);
            drop(inner);
            queue_settle_state(
                &self.settle_state,
                self.settle.clone(),
                self.host_settle.clone(),
                key.host.clone(),
                &key.session,
                Some(SystemTime::now()),
            );
        }
    }

    /// No launch will use the job for `session` on `host` any more
    /// (the task was stopped or cancelled): mark a running one to be
    /// dropped when it finishes, and drop a finished one at once.
    fn orphan_resume_job(&self, host: Option<&HostId>, session: &str) {
        let mut inner = self.settle_state.inner.lock().unwrap();
        let key = ResumeJobKey {
            host: host.cloned(),
            session: session.to_string(),
        };
        match inner.jobs.get_mut(&key) {
            Some(job) if matches!(job.status, ResumeJobStatus::Running) => {
                job.orphaned = true;
            }
            Some(_) => {
                inner.jobs.remove(&key);
                inner.held.remove(session);
            }
            None => {}
        }
    }

    /// Say once, per generation, that a worker host's unpushed check was
    /// not made: the task still finishes (a sleeping host or an older
    /// relay must never block it for good), but the check is not read
    /// as "nothing there". Whether this was the first time, so the
    /// caller can say it in the task's done report too.
    fn check_missed(&self, w: &Worker, why: &str) -> bool {
        let key = (
            w.project.clone(),
            w.task.clone(),
            w.current
                .as_ref()
                .map(|g| g.id.as_str().to_string())
                .unwrap_or_default(),
        );
        if self.unpushed_check_missed.lock().unwrap().insert(key) {
            tracing::warn!(task = %w.task, why, "unpushed-commits check was not made on its worker host; finishing without knowing");
            return true;
        }
        false
    }

    /// Record, once, in the task's own report, that its unpushed check
    /// was not made on its worker host: the coordinator reads the
    /// task's tail, and a bare log line reaches nobody.
    async fn note_check_missed(&self, env: &WorkerEnvelope, why: &str) {
        let envelope = WorkerEnvelope {
            task: env.task.clone(),
            generation: env.generation.clone(),
            via: Transport::File,
            message: WorkerMessage::Report {
                state: "working".into(),
                note: format!(
                    "Quark could not check for unpushed commits on this worker's host \
                     ({why}), so this done was accepted without knowing whether commits \
                     are unpushed."
                ),
                key: None,
                pull_requests: Vec::new(),
            },
            file: None,
        };
        if let Err(e) = self.recorder.receive(envelope).await {
            tracing::warn!(task = %env.task, error = %e, "could not record that the unpushed check was not made");
        }
    }

    /// Forget kept local-work answers for `task`: a steer, a new
    /// generation, or a released worktree may have changed the
    /// worktree since they were asked, so they must not be trusted.
    fn forget_host_local_work(&self, project: &ProjectId, task: &TaskId) {
        self.host_local_work
            .lock()
            .unwrap()
            .retain(|(p, t, _), _| p != project || t != task);
    }

    /// What a worker host's worktree holds past `head_sha`, asked of the
    /// host while it is connected, without waking it. A kept answer is
    /// used only when the host is not connected: a connected host that
    /// cannot be asked (old relay, lost link, git could not say) is
    /// `None`, so the bounded wait applies — the worker may have
    /// committed since the kept answer was asked. A kept clean answer
    /// is trusted only when the worker's turn was over when it was
    /// asked; a kept answer with commits always holds. `None` is
    /// never "nothing there".
    pub async fn local_work_on_host(
        &self,
        w: &Worker,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<Option<quark_worktree::checks::LocalWork>> {
        let (Some(host), Some(wt)) = (&w.assignment.host, &w.worktree) else {
            return Err(CoreError::Backend("worker is not on a worker host".into()));
        };
        let key = local_work_key(w, head_sha, query);
        let Some(place) = self.hosts.as_ref().and_then(|h| h.connected(host)) else {
            return Ok(
                match self.host_local_work.lock().unwrap().get(&key).cloned() {
                    Some(kept) if !kept.work.commits.is_empty() || kept.stopped => Some(kept.work),
                    _ => None,
                },
            );
        };
        self.ask_host_local_work(&place, w, wt, head_sha, query)
            .await
    }

    /// Ask a connected host about `head_sha` and keep the answer,
    /// trusted only if the turn was over both before the ask and on
    /// the worker as it is when storing: a steer arriving while the
    /// host was asked clears kept answers first, and must not have
    /// its old clean answer stored as trusted after it.
    async fn ask_host_local_work(
        &self,
        place: &Arc<dyn crate::hosts::HostPlace>,
        w: &Worker,
        wt: &quark_core::worktree::Worktree,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<Option<quark_worktree::checks::LocalWork>> {
        let before = self.turn_over(w);
        match place.local_work(wt, head_sha, query).await {
            Ok(Some(work)) if !work.unknown => {
                let after = self
                    .worker(&w.project, &w.task)
                    .map(|fresh| self.turn_over(&fresh))
                    .unwrap_or(false);
                self.host_local_work.lock().unwrap().insert(
                    local_work_key(w, head_sha, query),
                    KeptLocalWork {
                        work: work.clone(),
                        stopped: before && after,
                    },
                );
                Ok(Some(work))
            }
            _ => Ok(None),
        }
    }

    /// Ask a worker host about `head_sha` while it is connected and
    /// the worker's turn is over, keeping a trusted answer for when
    /// the host goes to sleep. Costs no call to the host when it is
    /// not connected, the turn is still running, or a trusted answer
    /// for this head is already kept. `Ok(None)` in all those cases.
    pub async fn warm_host_local_work(
        &self,
        w: &Worker,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<Option<quark_worktree::checks::LocalWork>> {
        let (Some(host), Some(wt)) = (&w.assignment.host, &w.worktree) else {
            return Err(CoreError::Backend("worker is not on a worker host".into()));
        };
        let Some(place) = self.hosts.as_ref().and_then(|h| h.connected(host)) else {
            return Ok(None);
        };
        if !self.turn_over(w) {
            return Ok(None);
        }
        let key = local_work_key(w, head_sha, query);
        if let Some(kept) = self.host_local_work.lock().unwrap().get(&key).cloned() {
            if kept.stopped {
                return Ok(Some(kept.work));
            }
        }
        if self
            .warm_backoff
            .lock()
            .unwrap()
            .get(host)
            .is_some_and(|until| std::time::Instant::now() < *until)
        {
            return Ok(None);
        }
        match self
            .ask_host_local_work(&place, w, wt, head_sha, query)
            .await
        {
            Ok(Some(work)) => {
                self.warm_backoff.lock().unwrap().remove(host);
                Ok(Some(work))
            }
            Ok(None) => {
                // The ask gave no answer (error, timeout, old relay,
                // or git could not say): do not ask ahead for this
                // host again for a while, so one hanging host does
                // not hold up every refresh. The merge check asks
                // regardless.
                self.warm_backoff.lock().unwrap().insert(
                    host.clone(),
                    std::time::Instant::now() + self.warm_backoff_after,
                );
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Ask ahead for a host again after this much no-answer time,
    /// instead of [`WARM_BACKOFF`].
    pub fn warm_backoff_after(mut self, after: Duration) -> Self {
        self.warm_backoff_after = after;
        self
    }

    /// Whether the worker's turn was over when asked: the task is done
    /// or in review, no generation is inside a turn, and no steer is
    /// still queued to start one.
    fn turn_over(&self, w: &Worker) -> bool {
        let state = self.state(&w.project, &w.task);
        (state == TaskState::Done || state == TaskState::InReview)
            && !w.current.as_ref().is_some_and(|g| g.in_turn)
            && !w.steers.iter().any(|s| s.status() == SteerStatus::Queued)
    }

    /// Where tasks assigned to a worker host launch: worker host `h`,
    /// woken and connected.
    async fn host_ready(&self, h: &HostId) -> Result<Arc<dyn crate::hosts::HostPlace>> {
        match &self.hosts {
            Some(w) => w.ready(h).await,
            None => Err(CoreError::Backend(format!(
                "worker host {h} is not connected"
            ))),
        }
    }

    pub fn with_hosts(mut self, hosts: Arc<dyn crate::hosts::WorkerHosts>) -> Self {
        self.hosts = Some(hosts);
        self
    }

    /// The per-Project worker limit, set once dispatch exists. It can be
    /// set after [`Supervisor::open`] because dispatch is built over the
    /// supervisor, not the other way round.
    pub fn with_worker_limit(&self, limit: Arc<dyn WorkerLimit>) {
        *self.worker_limit.lock().unwrap() = Some(limit);
    }

    /// Notified, once per pass, with the tasks whose workers a pass
    /// relaunched after an exit.
    pub fn with_recovered_hook(mut self, hook: RecoveredHook) -> Self {
        self.recovered_hook = Some(hook);
        self
    }

    /// Called with a status file after a steering message is typed and
    /// before its delivery is recorded. Tests use it to write a line into
    /// that gap; a supervisor in production leaves it unset.
    pub fn with_before_delivered_hook(mut self, hook: BeforeDeliveredHook) -> Self {
        self.before_delivered = Some(hook);
        self
    }

    /// Where pull requests workers give by number are looked up. Without it
    /// a number records nothing.
    pub fn with_pull_request_lookup(mut self, lookup: Arc<dyn PullRequestLookup>) -> Self {
        self.lookup = Some(lookup);
        self
    }

    /// Recovered workers continue their conversation when `conversations`
    /// finds one and the harness can resume.
    pub fn with_conversations(mut self, conversations: Arc<dyn Conversations>) -> Self {
        self.conversations = Some(conversations);
        self
    }

    /// Where workers read the Project's memory: an index in each new
    /// worker's brief, and the MCP `recall` tool.
    pub fn with_memory(mut self, memory: Arc<dyn quark_worker::ProjectMemory>) -> Self {
        self.memory = Some(memory);
        self.rebuild_recorder();
        self
    }

    /// Where workers' MCP `artifact` tool publishes.
    pub fn with_artifacts(mut self, artifacts: Arc<dyn quark_worker::ArtifactSink>) -> Self {
        self.artifacts = Some(artifacts);
        self.rebuild_recorder();
        self
    }

    /// How long a worker's call waits for its launch to be recorded. For tests.
    pub fn with_launch_grace(mut self, grace: Duration) -> Self {
        self.launch_grace = grace;
        self.rebuild_recorder();
        self
    }

    fn rebuild_recorder(&mut self) {
        let mut recorder = Recorder::new(
            self.log.clone(),
            Arc::new(self.fleet.clone()),
            self.config.host.clone(),
        )
        .with_launch_grace(self.launch_grace);
        if let Some(m) = &self.memory {
            recorder = recorder.with_memory(m.clone());
        }
        if let Some(a) = &self.artifacts {
            recorder = recorder.with_artifacts(a.clone());
        }
        self.recorder = Arc::new(recorder);
    }

    /// The memory section of a new worker's brief: the memories that bear
    /// most on `brief`, if the Project has any. A slow or failing read
    /// leaves it out rather than holding the launch.
    async fn memory_section(
        &self,
        project: &ProjectId,
        task: &TaskId,
        brief: &str,
    ) -> Option<String> {
        let memory = self.memory.as_ref()?;
        let read = async {
            let count = memory.memories(project).await?.len();
            let top = memory
                .for_brief(project, brief, quark_worker::memory::BRIEF_MEMORIES)
                .await?;
            let charter = memory.charter(project).await;
            Ok::<_, quark_core::CoreError>((count, top, charter))
        };
        match tokio::time::timeout(MEMORY_READ_TIMEOUT, read).await {
            Ok(Ok((count, top, charter))) => {
                let section = quark_worker::memory::brief_section(charter.as_deref(), &top, count)?;
                let primed = quark_worker::memory::MemoryEvent::Primed {
                    role: "worker".into(),
                    count,
                    shown: quark_worker::memory::shown(&section),
                    bytes: section.len(),
                };
                match NewEvent::typed(
                    self.config.host.clone(),
                    project.clone(),
                    Some(task.clone()),
                    quark_core::event::kinds::MEMORY_PRIMED,
                    &primed,
                ) {
                    Ok(e) => {
                        if let Err(e) = self.log.append(e).await {
                            tracing::warn!(%task, error = %e, "could not record the worker's memory");
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "could not record the worker's memory"),
                }
                Some(section)
            }
            Ok(Err(e)) => {
                tracing::warn!(%project, error = %e, "the worker starts without the Project's memory");
                None
            }
            Err(_) => {
                tracing::warn!(%project, "reading the Project's memory took too long; the worker starts without it");
                None
            }
        }
    }

    /// Notified after each launch's session starts ([`Launched`]).
    pub fn with_launched(mut self, launched: Arc<dyn Launched>) -> Self {
        self.launched = Some(launched);
        self
    }

    /// Where secret references in a worker's environment are read
    /// ([`crate::secrets`]).
    pub fn with_secrets(mut self, secrets: Arc<dyn crate::Secrets>) -> Self {
        self.secrets = Some(secrets);
        self
    }

    /// The worker protocol's recorder, bound to this supervisor's tasks, for
    /// `quark_worker::router` and the MCP server.
    pub fn recorder(&self) -> Arc<Recorder> {
        self.recorder.clone()
    }

    pub fn fleet(&self) -> &Fleet {
        &self.fleet
    }

    /// Whether any non-released worker is currently inside a turn.
    pub fn any_in_turn(&self) -> bool {
        self.fleet.any_in_turn()
    }

    /// Most recent worker turn activity across the fleet, if any.
    pub fn last_turn_at(&self) -> Option<SystemTime> {
        self.fleet.last_turn_at()
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The session backend workers run in, for viewers of their terminals.
    pub fn sessions(&self) -> &Arc<dyn SessionBackend> {
        &self.sessions
    }

    /// The task as the ledger and the fleet see it.
    pub fn task(&self, project: &ProjectId, task: &TaskId) -> Option<(TaskRecord, Worker)> {
        let record = self.ledger.states().get(project, task)?;
        Some((record, self.fleet.get(project, task)?))
    }

    /// Every task of `project` the supervisor has a worker for, caught up
    /// with the log first, ordered by task id.
    pub async fn tasks(&self, project: &ProjectId) -> Result<Vec<(TaskRecord, Worker)>> {
        self.refresh().await?;
        let states = self.ledger.states();
        let mut out: Vec<_> = self
            .fleet
            .all()
            .into_iter()
            .filter(|w| &w.project == project)
            .filter_map(|w| Some((states.get(project, &w.task)?, w)))
            .collect();
        out.sort_by(|a, b| a.1.task.cmp(&b.1.task));
        Ok(out)
    }

    /// Whether a worker on worker host `host` is at work (queued or
    /// running). One waiting in review or on a person is not: its host may
    /// sleep, and is woken when the worker is told something.
    pub fn busy_on(&self, host: &HostId) -> bool {
        let states = self.ledger.states();
        self.fleet.all().iter().any(|w| {
            w.assignment.host.as_ref() == Some(host)
                && !w.is_released()
                && matches!(
                    states.state(&w.project, &w.task),
                    TaskState::Queued | TaskState::Running
                )
        })
    }

    /// The worktrees of workers on worker host `host` that are still at
    /// work there (not released).
    pub fn worktrees_on(&self, host: &HostId) -> Vec<HostWorktree> {
        self.fleet
            .all()
            .iter()
            .filter(|w| w.assignment.host.as_ref() == Some(host) && !w.is_released())
            .filter_map(|w| {
                Some(HostWorktree {
                    task: w.task.clone(),
                    path: w.worktree.as_ref()?.path.clone(),
                    rested_at: w
                        .current
                        .as_ref()
                        .filter(|g| !g.in_turn)
                        .and_then(|g| g.last_turn_at),
                    harness: w
                        .current
                        .as_ref()
                        .map_or(&w.assignment.harness, |g| &g.harness)
                        .to_string(),
                    taken_at: w.worktree_at,
                })
            })
            .collect()
    }

    /// The workers placed on worker host `host` that still hold it, as
    /// `(project, task)`.
    pub fn workers_on(&self, host: &HostId) -> Vec<(ProjectId, TaskId)> {
        self.fleet
            .all()
            .iter()
            .filter(|w| w.assignment.host.as_ref() == Some(host) && !w.is_released())
            .map(|w| (w.project.clone(), w.task.clone()))
            .collect()
    }

    fn state(&self, project: &ProjectId, task: &TaskId) -> TaskState {
        self.ledger.states().state(project, task)
    }

    /// The task's real state, for callers deciding whether a worker can
    /// still answer a message.
    pub fn task_state(&self, project: &ProjectId, task: &TaskId) -> TaskState {
        self.state(project, task)
    }

    async fn refresh(&self) -> Result<()> {
        self.ledger.refresh().await?;
        replay(self.log.as_ref(), &self.fleet, BATCH).await?;
        Ok(())
    }

    async fn record(&self, project: &ProjectId, task: &TaskId, e: SupervisorEvent) -> Result<()> {
        let event = NewEvent::new(
            self.config.host.clone(),
            project.clone(),
            Some(task.clone()),
            e.kind(),
            serde_json::to_value(&e).map_err(|e| CoreError::Invalid(e.to_string()))?,
        );
        self.log.append(event).await?;
        replay(self.log.as_ref(), &self.fleet, BATCH).await?;
        Ok(())
    }

    async fn transition(&self, project: &ProjectId, task: &TaskId, e: TaskEvent) -> Result<()> {
        // An end is recorded only after the status file has been read
        // to its present length: that length, kept with the end, is
        // the line between a late report that still counts and one
        // that does not.
        if matches!(
            e,
            TaskEvent::Completed | TaskEvent::Failed { .. } | TaskEvent::Cancelled
        ) {
            self.record_end_watermark(project, task).await;
        }
        if matches!(e, TaskEvent::Started { .. } | TaskEvent::Resumed) {
            // The same generation may go on after a finished state
            // (a failed task whose worker still runs): its reports
            // count again, so its end watermark goes with it.
            if let Some(w) = self.fleet.get(project, task) {
                if let Some(g) = &w.current {
                    if w.end_watermarks.contains_key(&g.id) {
                        let _ = self
                            .record(
                                project,
                                task,
                                SupervisorEvent::EndWatermarkCleared {
                                    generation: g.id.clone(),
                                },
                            )
                            .await;
                    }
                }
            }
        }
        self.ledger
            .record(project.clone(), task.clone(), e)
            .await
            .map(drop)?;
        // The Fleet serves worker bindings from its own fold, so
        // bring it up to this transition at once: a cancel or a
        // landing must cut worker access before the slow stop that
        // follows, not at the next refresh. The transition is
        // already recorded, so a replay failure must not abort the
        // stop: the next refresh brings the Fleet up to date.
        if let Err(e) = replay(self.log.as_ref(), &self.fleet, BATCH).await {
            tracing::warn!(project = %project, task = %task, error = %e, "fleet did not catch up with the task transition");
        }
        Ok(())
    }

    /// Whether the generation's round is over at an exit: the task
    /// is in review AND this generation's last report is a `done`
    /// or `review`, it is not stopped mid-round, and every steer
    /// delivered to this generation is answered. Only then does an
    /// exit draw the end line; a crashed or lost worker whose task
    /// is still running must keep counting what it writes after the
    /// exit. Decided before `Exited` is recorded, while
    /// `stopped_mid()` still says "yes" for a mid-round stop.
    fn round_is_over(&self, project: &ProjectId, task: &TaskId, w: &Worker) -> bool {
        let Some(g) = w.current.as_ref() else {
            return false;
        };
        if w.stopped_mid() || w.has_unanswered() {
            return false;
        }
        // `last_report` is kept across a wake or recovery, so it
        // only counts when it is this generation's own report: a
        // woken generation that has reported nothing itself has no
        // round over, however its predecessor ended.
        self.state(project, task) == TaskState::InReview
            && w.last_report().is_some_and(|r| {
                r.generation == g.id && matches!(r.state.as_str(), "done" | "review")
            })
    }

    /// Read the current generation's status file to its present
    /// length and keep that length with its end. First read after a
    /// restart takes the same place when the end was recorded while
    /// quarkd was down (see `poll_status_file`).
    async fn record_end_watermark(&self, project: &ProjectId, task: &TaskId) {
        let Some(w) = self.fleet.get(project, task) else {
            return;
        };
        let Some(g) = w.current.clone() else {
            return;
        };
        if w.end_watermarks.contains_key(&g.id) {
            return;
        }
        let repo = w.worktree.as_ref().map(|t| t.repo.clone());
        // Bounded: a worker host's read is remote, and the pass must
        // not wait on it. On timeout or failure no watermark is kept,
        // so reports are judged as before and a real `done` written
        // before the end is not lost.
        let polled = tokio::time::timeout(
            Duration::from_secs(5),
            self.poll_status_file(
                &(project.clone(), task.clone()),
                &g,
                w.assignment.host.clone(),
                repo,
            ),
        )
        .await;
        // No read (timeout, host away, read failed): draw no line,
        // so a real done written before the end is not refused.
        if polled != Ok(true) {
            return;
        }
        let mark = self
            .status_mark(
                &(project.clone(), task.clone()),
                &g,
                w.assignment.host.clone(),
            )
            .await;
        let _ = self
            .record(
                project,
                task,
                SupervisorEvent::EndWatermark {
                    generation: g.id,
                    mark,
                },
            )
            .await;
    }

    async fn lock(&self, key: &Key) -> OwnedMutexGuard<()> {
        self.task_lock(key).lock_owned().await
    }

    fn task_lock(&self, key: &Key) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone()
    }

    fn transition_lock(&self, key: &Key) -> Arc<tokio::sync::Mutex<()>> {
        self.transition_locks
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone()
    }

    fn worker(&self, project: &ProjectId, task: &TaskId) -> Result<Worker> {
        self.fleet
            .get(project, task)
            .ok_or_else(|| CoreError::NotFound(format!("task {task} in {project}")))
    }

    /// Start a background job to bring `key`'s worker back, if none is
    /// running or waiting out a retry wait for it. The job holds the
    /// task's lock for its whole run, so a cancel, relaunch or message
    /// waits for it and then acts on what it made; a pass never waits
    /// on it. Returns whether a job was started.
    ///
    /// No worker-limit check: as before these jobs were inline, a
    /// recovery, wake or resumed spawn replaces a worker that already
    /// had a place, so refusing it for room would leave a crashed
    /// worker dead when a limit was lowered or several came back at
    /// once. Room is only asked for a worker with no place yet, in
    /// [`Supervisor::check_restartable`].
    async fn start_restart_job(&self, key: &Key, kind: RestartJobKind) -> bool {
        {
            let jobs = self.restart_jobs.lock().unwrap();
            if let Some(entry) = jobs.get(key) {
                if entry.running || Instant::now() < entry.next_try {
                    return false;
                }
            }
        }
        {
            let mut jobs = self.restart_jobs.lock().unwrap();
            let entry = jobs.entry(key.clone()).or_insert(RestartJobEntry {
                running: false,
                attempts: 0,
                next_try: Instant::now(),
                host_away_since_failure: false,
            });
            if entry.running || Instant::now() < entry.next_try {
                return false;
            }
            entry.running = true;
            entry.host_away_since_failure = false;
        }
        tokio::spawn(run_restart_job(self.clone(), key.clone(), kind));
        true
    }

    /// How many distinct tasks other than `exclude` already hold a
    /// worker slot: a live generation, or a restart job still
    /// running. A task whose job has launched but not finished is
    /// counted once, not once as a worker and once as a job, and
    /// only tasks of `project` count when one is given; with
    /// `machine_only`, only tasks on this machine (no worker host).
    /// The one place worker counts are made.
    fn occupied_slots(
        &self,
        project: Option<&ProjectId>,
        machine_only: bool,
        exclude: &Key,
    ) -> usize {
        let mut keys = HashSet::new();
        for o in self.fleet.all() {
            if (o.project.clone(), o.task.clone()) == *exclude
                || project.is_some_and(|p| p != &o.project)
                || machine_only && o.assignment.host.is_some()
                || o.current.as_ref().is_none_or(|g| g.exited.is_some())
            {
                continue;
            }
            keys.insert((o.project.clone(), o.task.clone()));
        }
        for (key, entry) in self.restart_jobs.lock().unwrap().iter() {
            if !entry.running
                || key == exclude
                || project.is_some_and(|p| p != &key.0)
                || machine_only
                    && self
                        .fleet
                        .get(&key.0, &key.1)
                        .is_none_or(|w| w.assignment.host.is_some())
            {
                continue;
            }
            keys.insert(key.clone());
        }
        keys.len()
    }

    /// Forget a retry wait for `key`, so the next pass tries at once.
    /// Only a waiting entry is cleared: a running job keeps its
    /// entry and clears itself when it finishes. Called on a
    /// person's or coordinator's request (message, open, relaunch,
    /// spawn), when the task's host is connected again, and when the
    /// task is finished, so old attempts do not count later and
    /// entries do not stay forever.
    fn clear_restart_job(&self, key: &Key) {
        let mut jobs = self.restart_jobs.lock().unwrap();
        if jobs.get(key).is_some_and(|entry| !entry.running) {
            jobs.remove(key);
        }
    }

    /// Wait for a restart job already running for `key` to finish.
    /// Used by a person's request, which waits for the job as it
    /// waits for a settle.
    async fn await_restart_job(&self, key: &Key) {
        while self
            .restart_jobs
            .lock()
            .unwrap()
            .get(key)
            .is_some_and(|entry| entry.running)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    // ---- spawn ---------------------------------------------------------

    /// Start the first worker on a new task: queue it, take an isolated
    /// worktree on a new branch, and launch its harness in a session. A
    /// task that fails to launch is marked failed and keeps its worktree.
    pub async fn spawn(&self, req: SpawnRequest) -> Result<Worker> {
        let SpawnRequest {
            project,
            task,
            assignment,
        } = req;
        if self.manifests.resolve(&assignment.harness).is_none() {
            return Err(CoreError::NotFound(format!(
                "harness {}",
                assignment.harness
            )));
        }
        if !self.isolation.modes().contains(&assignment.isolation) {
            // A bubblewrap Sandbox found (or lost) since start-up
            // is decided by a fresh probe, not the start-up list;
            // the launch probes afresh again before wrapping.
            if assignment.isolation == quark_core::IsolationMode::Sandbox
                && self.isolation.sandbox_backend() != quark_core::SandboxBackend::Seatbelt
            {
                match self.isolation.sandbox_exe().await {
                    Ok(_) => {}
                    Err(reason) => {
                        return Err(CoreError::Unsupported(format!(
                            "this host has no usable sandbox: {reason}"
                        )));
                    }
                }
            } else {
                return Err(CoreError::Unsupported(format!(
                    "isolation {:?} on this host",
                    assignment.isolation
                )));
            }
        }
        let key = (project.clone(), task.clone());
        self.await_restart_job(&key).await;
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        if self.state(&project, &task) != TaskState::Unknown {
            return Err(CoreError::Invalid(format!("task {task} already exists")));
        }
        self.transition(
            &project,
            &task,
            TaskEvent::Queued {
                title: assignment.title.clone(),
            },
        )
        .await?;
        self.record(&project, &task, SupervisorEvent::Assigned { assignment })
            .await?;
        self.start(&project, &task, None).await?;
        // A successful spawn supersedes any retry wait left behind.
        self.clear_restart_job(&key);
        self.worker(&project, &task)
    }

    /// Refuse to start in a recorded worktree while a session from
    /// an earlier task still runs in it, as long as this task has
    /// never launched a generation. A relaunch of a worker in its
    /// own folder has a current generation, so its own session
    /// does not block it.
    async fn refuse_live_session(&self, w: &Worker) -> Result<()> {
        if w.current.is_some() {
            return Ok(());
        }
        let Some(wt) = &w.worktree else {
            return Ok(());
        };
        if w.assignment.host.is_some()
            || !self
                .manifests
                .resolve(&w.assignment.harness)
                .is_some_and(|m| quark_harness::opencode::is_opencode(m))
        {
            return Ok(());
        }
        let Some(db) = &self.config.opencode_db else {
            return Ok(());
        };
        let since = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
            - 5 * 60 * 1000;
        if let Some(session) =
            quark_harness::opencode::live_session_for_directory(db, &wt.path, since)
        {
            return Err(CoreError::Backend(format!(
                "worktree {} still has a live OpenCode session ({session}) from an earlier task; not starting in it",
                wt.path.display()
            )));
        }
        Ok(())
    }

    /// Take the worktree if the task has none yet, then launch its first
    /// worker. Also finishes a spawn a crash interrupted.
    async fn start(
        &self,
        project: &ProjectId,
        task: &TaskId,
        start_id: Option<&str>,
    ) -> Result<()> {
        let w = self.worker(project, task)?;
        let result = async {
            if w.worktree.is_none() {
                let a = &w.assignment;
                // A sleeping worker host is woken before its clone.
                if let Some(h) = &a.host {
                    self.host_ready(h).await?;
                }
                let is_opencode = self
                    .manifests
                    .resolve(&a.harness)
                    .is_some_and(|m| quark_harness::opencode::is_opencode(m));
                // A worktree may be handed to a new task while a
                // session of an earlier task in that folder still
                // runs (given back, then resumed by another server).
                // Look again, right before the take: if a session
                // for this folder moved in the last five minutes,
                // give the worktree straight back and wait, bounded.
                let mut attempts = 0;
                let wt = loop {
                    let wt = self
                        .worktrees
                        .get(&WorktreeRequest {
                            project: project.clone(),
                            task: task.clone(),
                            repo: a.repo.clone(),
                            branch: a.branch.clone(),
                            base: a.base.clone(),
                            host: a.host.clone(),
                        })
                        .await?;
                    let live = if is_opencode && a.host.is_none() {
                        if let Some(db) = &self.config.opencode_db {
                            let since = SystemTime::now()
                                .duration_since(SystemTime::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0)
                                - 5 * 60 * 1000;
                            quark_harness::opencode::live_session_for_directory(
                                db,
                                &wt.path,
                                since,
                            )
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    match live {
                        Some(session) => {
                            // Only a worktree returned to the pool may
                            // lead to another try. A `Kept` answer or
                            // an error leaves the lease with this
                            // task, so record the worktree: without
                            // the record nobody can find it again,
                            // and a later start would take another.
                            match self.worktrees.return_worktree(&wt).await {
                                Ok(quark_core::worktree::ReturnOutcome::Returned)
                                    if attempts < 3 =>
                                {
                                    attempts += 1;
                                    tokio::time::sleep(Duration::from_secs(5)).await;
                                    continue;
                                }
                                Ok(quark_core::worktree::ReturnOutcome::Returned) => {
                                    return Err(CoreError::Backend(format!(
                                        "worktree {} still has a live OpenCode session ({session}) from an earlier task; not starting in it",
                                        wt.path.display()
                                    )));
                                }
                                Ok(quark_core::worktree::ReturnOutcome::Kept { .. })
                                | Err(_) => {
                                    self.record(
                                        project,
                                        task,
                                        SupervisorEvent::Worktree {
                                            worktree: wt.clone(),
                                        },
                                    )
                                    .await?;
                                    return Err(CoreError::Backend(format!(
                                        "worktree {} still has a live OpenCode session ({session}) from an earlier task; not starting in it",
                                        wt.path.display()
                                    )));
                                }
                            }
                        }
                        None => break wt,
                    }
                };
                self.record(project, task, SupervisorEvent::Worktree { worktree: wt })
                    .await?;
            } else {
                // A recorded worktree for a task that has never
                // launched: the session from an earlier task may
                // still run in it. A relaunch of a worker in its
                // own folder has a current generation and is not
                // checked here.
                self.refuse_live_session(&w).await?;
            }
            self.launch(
                project,
                task,
                Cause::Spawn,
                None,
                None,
                false,
                SettleWait::Short,
                start_id,
            )
            .await
            .map_err(LaunchError::into_core)
        }
        .await;
        if let Err(e) = &result {
            // Leave a record a person can act on; the worktree stays.
            let reason = format!("could not start a worker: {e}");
            if let Err(e2) = self
                .transition(project, task, TaskEvent::Failed { reason })
                .await
            {
                tracing::warn!(%task, error = %e2, "could not mark the task failed");
            }
        }
        result.map(drop)
    }

    /// Whether a recovery or wake launch is still needed: the
    /// generation it replaces is still the current one, and the
    /// task has not ended or gone into review meanwhile. A late
    /// report from the ended generation can move the task while
    /// the launch waits on its host; `handle_message` takes the
    /// same transition lock, so the check and the recording below
    /// exclude each other.
    fn launch_still_needed(
        &self,
        project: &ProjectId,
        task: &TaskId,
        cause: Cause,
        previous: Option<&str>,
    ) -> bool {
        let Some(previous) = previous else {
            return true;
        };
        let Some(w) = self.fleet.get(project, task) else {
            return false;
        };
        if w.current.as_ref().map(|g| g.id.as_str()) != Some(previous) {
            return false;
        }
        match cause {
            Cause::Recover => {
                matches!(
                    self.state(project, task),
                    TaskState::Running
                        | TaskState::NeedsDecision
                        | TaskState::Blocked
                        | TaskState::Paused
                ) || (self.state(project, task) == TaskState::InReview && w.round_open())
            }
            Cause::Wake => !self.state(project, task).is_finished(),
            _ => true,
        }
    }

    /// Record `Failed` only if this task still needs a worker from
    /// `previous`: the same generation is still current and the
    /// state is still one that needs this worker, asked under the
    /// transition lock shared with `handle_message` and `launch`,
    /// so a late report cannot be overwritten by a failure found
    /// after a slow host step. For a wake, `since` carries the
    /// state and the log position when the wake
    /// started: failing is kept when both are unchanged (a task
    /// already in review when the wake started fails as before),
    /// and skipped when a report of this task came in during the
    /// wake, handled or only logged. `last_report` cannot serve
    /// here: it only moves while the generation is live, and a
    /// parked generation is stopped. Returns whether the failure
    /// was recorded.
    async fn fail_if_still_needed(
        &self,
        project: &ProjectId,
        task: &TaskId,
        cause: Cause,
        previous: Option<&str>,
        since: Option<(TaskState, Seq)>,
        reason: String,
    ) -> Result<bool> {
        let key = (project.clone(), task.clone());
        let lock = self.transition_lock(&key);
        let _guard = lock.lock().await;
        let still = match since {
            Some((state_at_start, after)) => {
                let Some(previous) = previous else {
                    return Ok(false);
                };
                let mut after = after;
                let mut reported = false;
                loop {
                    let events = self.log.read(after, BATCH).await?;
                    let Some(last) = events.last().map(|e| e.seq) else {
                        break;
                    };
                    after = last;
                    reported |= events
                        .iter()
                        .any(|e| is_worker_message(e) && e.task.as_ref() == Some(task));
                }
                let still =
                    self.fleet.get(project, task).is_some_and(|w| {
                        w.current.as_ref().map(|g| g.id.as_str()) == Some(previous)
                    }) && self.state(project, task) == state_at_start
                        && !reported;
                still
            }
            None => self.launch_still_needed(project, task, cause, previous),
        };
        if !still {
            return Ok(false);
        }
        self.transition(project, task, TaskEvent::Failed { reason })
            .await?;
        Ok(true)
    }

    /// Run wrapped start tries through `make`, each with a fresh
    /// session from `create_session`. A try whose token the agent
    /// claimed ran: keep it, never try again. A try the supervisor
    /// claims ended before the agent ran: end its session and try
    /// again, at most `MAX_START_TRIES` in all. Returns only the
    /// four ends of [`WrappedStart`]; a session that cannot be
    /// created fails the launch at once.
    async fn run_wrapped_tries<E, M, C, MF, CF>(
        &self,
        make: M,
        create_session: C,
    ) -> Result<WrappedStart<E>, CoreError>
    where
        M: FnMut() -> MF,
        MF: std::future::Future<Output = Result<PreparedTry, E>>,
        C: FnMut(Vec<String>, std::collections::BTreeMap<String, String>) -> CF,
        CF: std::future::Future<Output = Result<quark_core::session::SessionInfo, CoreError>>,
    {
        let mut make = make;
        let mut create_session = create_session;
        for attempt in 1..=quark_isolation::MAX_START_TRIES {
            let PreparedTry { pair, token } = match make().await {
                Ok(prepared) => prepared,
                Err(e) => return Ok(WrappedStart::NotMade(e)),
            };
            let created = match create_session(pair.0, pair.1).await {
                Ok(created) => created,
                Err(e) => {
                    // The session never started, so the token was
                    // never claimed; remove it.
                    let _ = std::fs::remove_file(&token);
                    return Err(e);
                }
            };
            enum Next {
                Keep,
                Retry,
                UsedUp(bool),
                Unknown,
            }
            let next = match wait_for_start_token(self, &token, &created.id).await {
                StartWait::Ran => Next::Keep,
                StartWait::Timeout => match settle_token(&token) {
                    TryOutcome::Ran => Next::Keep,
                    TryOutcome::Claimed => Next::UsedUp(false),
                    TryOutcome::Unknown => Next::Unknown,
                },
                StartWait::Ended => match settle_token(&token) {
                    TryOutcome::Ran => Next::Keep,
                    TryOutcome::Claimed if attempt == quark_isolation::MAX_START_TRIES => {
                        Next::UsedUp(true)
                    }
                    TryOutcome::Claimed => Next::Retry,
                    TryOutcome::Unknown => Next::Unknown,
                },
            };
            // Snapshot before ending the session: after the kill
            // there is no screen to read.
            let used_up_line = if matches!(next, Next::UsedUp(_)) {
                last_screen_line(self, &created.id).await
            } else {
                None
            };
            // End every try that is not kept, a retry included:
            // its session must leave the list for this task.
            let mut kill_failed = false;
            if !matches!(next, Next::Keep) {
                if let Err(e) = self.sessions.kill(&created.id).await {
                    kill_failed = true;
                    tracing::warn!(
                        session = %created.id.0,
                        error = %e,
                        "ending a session for a wrapped try failed"
                    );
                }
            }
            match next {
                Next::Keep => return Ok(WrappedStart::Ran(created)),
                Next::Unknown => return Ok(WrappedStart::Unknown { kill_failed }),
                Next::UsedUp(ended) => {
                    return Ok(WrappedStart::UsedUp {
                        ended,
                        last_line: used_up_line,
                    })
                }
                Next::Retry => {
                    tokio::time::sleep(quark_isolation::start_retry_pause(attempt)).await;
                }
            }
        }
        // The loop returns on every try except a retry, and the
        // last try cannot retry: unreachable, but say so plainly.
        Ok(WrappedStart::UsedUp {
            ended: true,
            last_line: None,
        })
    }

    /// Start a local `Native` worker, in the process-only wrapper
    /// when the setting is on. This is the only caller that may
    /// turn a wrapped start's end into an unwrapped start: when
    /// the setting is off, unreadable, unusable, or the tries are
    /// used up, the worker starts as today and the reason is
    /// recorded as a launch warning — never silently. The last
    /// try decides what is recorded: the setting is read again
    /// on each try.
    async fn start_process_only<C, CF>(
        &self,
        spec: &ProcessSpec,
        dir: &Path,
        create_session: C,
    ) -> Result<ProcessOnlyStart, LaunchError>
    where
        C: FnMut(Vec<String>, std::collections::BTreeMap<String, String>) -> CF,
        CF: std::future::Future<Output = Result<quark_core::session::SessionInfo, CoreError>>,
    {
        if spec.mode != quark_core::IsolationMode::Native {
            return Err(LaunchError::Failed(CoreError::Unsupported(format!(
                "process-only start for isolation {:?}",
                spec.mode
            ))));
        }
        let mut create_session = create_session;
        let warnings = Vec::new();
        let outcome = self
            .run_wrapped_tries(|| self.process_only_try(spec, dir), &mut create_session)
            .await
            .map_err(LaunchError::Failed)?;
        let unwrapped = |info,
                         warning: Option<String>,
                         setting: Option<bool>,
                         mut warnings: Vec<(String, WarningKind)>| {
            let fallback = warning
                .as_deref()
                .map(|reason| stored_fallback(reason, spec));
            if let Some(reason) = warning {
                warnings.push((reason, WarningKind::Launch));
            }
            Ok(ProcessOnlyStart {
                info,
                process_only: Some(false),
                process_only_setting: setting,
                process_only_fallback: fallback,
                warnings,
            })
        };
        match outcome {
            WrappedStart::Ran(info) => Ok(ProcessOnlyStart {
                info,
                process_only: Some(true),
                process_only_setting: Some(true),
                process_only_fallback: None,
                warnings,
            }),
            WrappedStart::Unknown { kill_failed } => {
                let mut reason =
                    "could not tell whether the wrapped start ran its agent; the launch was not retried".to_string();
                if kill_failed {
                    reason.push_str("; the session could not be ended");
                }
                Err(LaunchError::Failed(CoreError::Backend(reason)))
            }
            WrappedStart::UsedUp { ended, last_line } => {
                let warning = fallback_warning(ended, last_line.as_deref());
                let (argv, env) = self
                    .isolation
                    .wrap(spec)
                    .await
                    .map_err(LaunchError::Failed)?;
                let info = create_session(argv, env)
                    .await
                    .map_err(LaunchError::Failed)?;
                unwrapped(info, Some(warning), Some(true), warnings)
            }
            WrappedStart::NotMade(ProcessOnlyTryError::Bare { setting }) => {
                let (argv, env) = self
                    .isolation
                    .wrap(spec)
                    .await
                    .map_err(LaunchError::Failed)?;
                let info = create_session(argv, env)
                    .await
                    .map_err(LaunchError::Failed)?;
                unwrapped(info, None, setting, warnings)
            }
            WrappedStart::NotMade(ProcessOnlyTryError::Unwrapped { reason, setting }) => {
                let (argv, env) = self
                    .isolation
                    .wrap(spec)
                    .await
                    .map_err(LaunchError::Failed)?;
                let info = create_session(argv, env)
                    .await
                    .map_err(LaunchError::Failed)?;
                unwrapped(info, Some(reason), setting, warnings)
            }
        }
    }

    /// The ordinary wrap and one create: no wrapper of this
    /// supervisor's own. `Container` takes it (and fails in
    /// `wrap`, as today); a Seatbelt `Sandbox` takes it too,
    /// since Seatbelt copies no mounts.
    async fn plain_wrap_start<C, CF>(
        &self,
        spec: &ProcessSpec,
        mut create_session: C,
    ) -> Result<quark_core::session::SessionInfo, LaunchError>
    where
        C: FnMut(Vec<String>, std::collections::BTreeMap<String, String>) -> CF,
        CF: std::future::Future<Output = Result<quark_core::session::SessionInfo, CoreError>>,
    {
        let (argv, env) = self
            .isolation
            .wrap(spec)
            .await
            .map_err(LaunchError::Failed)?;
        create_session(argv, env).await.map_err(LaunchError::Failed)
    }

    /// Start a local `Sandbox` worker with the `bwrap` at `exe`,
    /// already proved by a fresh probe. Every end but `Ran` is an
    /// error: there is no unwrapped start on this path.
    async fn start_sandboxed<C, CF>(
        &self,
        spec: &ProcessSpec,
        dir: &Path,
        exe: &Path,
        create_session: C,
    ) -> Result<quark_core::session::SessionInfo, LaunchError>
    where
        C: FnMut(Vec<String>, std::collections::BTreeMap<String, String>) -> CF,
        CF: std::future::Future<Output = Result<quark_core::session::SessionInfo, CoreError>>,
    {
        let outcome = self
            .run_wrapped_tries(|| self.sandbox_try(spec, dir, exe), create_session)
            .await
            .map_err(LaunchError::Failed)?;
        match outcome {
            WrappedStart::Ran(info) => Ok(info),
            WrappedStart::UsedUp { ended, last_line } => Err(LaunchError::Failed(
                CoreError::Backend(sandbox_failure_warning(ended, last_line.as_deref())),
            )),
            WrappedStart::Unknown { kill_failed } => {
                let mut reason =
                    "could not tell whether the wrapped start ran its agent; the launch was not retried".to_string();
                if kill_failed {
                    reason.push_str("; the session could not be ended");
                }
                Err(LaunchError::Failed(CoreError::Backend(reason)))
            }
            WrappedStart::NotMade(e) => Err(LaunchError::Failed(e)),
        }
    }

    /// Make one process-only wrapped try. Only a worker on this
    /// machine with a `Native` assignment is eligible: worker
    /// hosts and the coordinator are not wrapped, and a `Sandbox`
    /// assignment keeps its own wrapper. The setting is read
    /// fresh each launch, so a change affects the next generation
    /// only. When the setting is on but the mode cannot be used
    /// (or the wrap fails), this returns `ProcessOnlyTryError`
    /// with the reason instead of a try.
    ///
    /// A wrapped try gets a fresh start token in the generation's
    /// private `dir`: the agent's command is wrapped in the token
    /// claim before the wrapper wraps it, and the token path
    /// comes back so the loop can wait on it and claim it.
    async fn process_only_try(
        &self,
        spec: &ProcessSpec,
        dir: &Path,
    ) -> Result<PreparedTry, ProcessOnlyTryError> {
        let Some(file) = &self.config.process_only_file else {
            return Err(ProcessOnlyTryError::Bare { setting: None });
        };
        let enabled = match crate::process_only::read(file) {
            Ok(enabled) => enabled,
            Err(e) => {
                // A setting that cannot be read or parsed counts as
                // off, but the person must see it: an unwrapped
                // worker with no warning would look like the mode
                // being off on purpose.
                tracing::warn!(error = %e, "process-only setting unreadable; launching without the wrapper");
                return Err(ProcessOnlyTryError::Unwrapped {
                    reason: format!(
                        "the process-only setting could not be read ({e}); this worker started without the wrapper"
                    ),
                    setting: None,
                });
            }
        };
        if !enabled {
            return Err(ProcessOnlyTryError::Bare {
                setting: Some(false),
            });
        }
        // Check and wrap use the same fresh detection: the path
        // the check proved is the path the wrap runs, so a bwrap
        // that appears after start-up works without a restart.
        let exe = match self.isolation.process_only_exe().await {
            Ok(exe) => exe,
            Err(reason) => {
                return Err(ProcessOnlyTryError::Unwrapped {
                    reason: format!(
                        "process-only isolation is on but cannot be used here ({reason}); this worker started without it"
                    ),
                    setting: Some(true),
                });
            }
        };
        let token = match quark_isolation::create_start_token(dir) {
            Ok(token) => token,
            Err(e) => {
                return Err(ProcessOnlyTryError::Unwrapped {
                    reason: format!(
                        "process-only isolation is on but could not make a start token ({e}); this worker started without it"
                    ),
                    setting: Some(true),
                });
            }
        };
        let mut token_spec = spec.clone();
        token_spec.argv = quark_isolation::with_start_token(spec.argv.clone(), &token);
        match self.isolation.wrap_process_only_at(&token_spec, &exe).await {
            Ok(pair) => Ok(PreparedTry { pair, token }),
            Err(e) => {
                // The token was never handed to a session: do not
                // leave it behind.
                let _ = std::fs::remove_file(&token);
                Err(ProcessOnlyTryError::Unwrapped {
                    reason: format!(
                        "process-only isolation is on but wrapping failed ({e}); this worker started without it"
                    ),
                    setting: Some(true),
                })
            }
        }
    }

    /// Make one Sandbox wrapped try with the `bwrap` at `exe`,
    /// already proved by a fresh probe. Every failure is a plain
    /// error: the Sandbox assignment never starts unwrapped.
    async fn sandbox_try(
        &self,
        spec: &ProcessSpec,
        dir: &Path,
        exe: &Path,
    ) -> Result<PreparedTry, CoreError> {
        let token = match quark_isolation::create_start_token(dir) {
            Ok(token) => token,
            Err(e) => {
                return Err(CoreError::Backend(format!(
                    "sandbox isolation could not make a start token: {e}"
                )));
            }
        };
        let mut token_spec = spec.clone();
        token_spec.argv = quark_isolation::with_start_token(spec.argv.clone(), &token);
        match self
            .isolation
            .wrap_sandbox_at(&token_spec, exe, &token)
            .await
        {
            Ok(pair) => Ok(PreparedTry { pair, token }),
            Err(e) => {
                // The token was never handed to a session: do not
                // leave it behind.
                let _ = std::fs::remove_file(&token);
                Err(e)
            }
        }
    }

    /// Launch a new worker generation on the task's worktree. The caller
    /// holds the task's lock.
    #[allow(clippy::too_many_arguments)]
    async fn launch(
        &self,
        project: &ProjectId,
        task: &TaskId,
        cause: Cause,
        note: Option<&str>,
        over: Option<&Relaunch>,
        resume: bool,
        settle_wait: SettleWait,
        start_id: Option<&str>,
    ) -> std::result::Result<Generation, LaunchError> {
        self.forget_host_local_work(project, task);
        let w = self.worker(project, task)?;
        let previous_generation = w.current.as_ref().map(|g| g.id.clone());
        let a = &w.assignment;
        let (harness, model, effort) = next_agent(&w, over);
        let env = over
            .and_then(|o| o.env.clone())
            .unwrap_or_else(|| a.env.clone());
        let mut manifest = self
            .manifests
            .resolve(&harness)
            .ok_or_else(|| CoreError::NotFound(format!("harness {harness}")))?
            .clone();
        // One-time agreements a person gave are written on the worker's
        // machine before the harness starts there.
        if let Some(path) = &self.config.consents {
            if !manifest.launch.consents.is_empty() {
                quark_harness::consents::Consents::load(path).apply(Arc::make_mut(&mut manifest));
            }
        }
        let (model, effort) = self.fill_defaults(&manifest, model, effort);
        let worktree = w
            .worktree
            .clone()
            .ok_or_else(|| CoreError::Invalid(format!("task {task} has no worktree")))?;
        // A worker host's clone is its own repository, not a linked
        // worktree of this machine's checkout.
        if a.host.is_none() {
            assert_isolated(&worktree.path, &a.repo)?;
        }

        if let Some(model) = model.as_deref() {
            let catalog_env = catalog_env_for(&a.host, &env);
            match quark_harness::catalog::check(
                &manifest,
                model,
                quark_harness::catalog::TIMEOUT,
                &catalog_env,
            )
            .await
            {
                quark_harness::catalog::Listing::Listed => {}
                quark_harness::catalog::Listing::Unlisted(ids) => {
                    return Err(LaunchError::Failed(CoreError::Invalid(format!(
                        "{} does not list model {model} (it lists {}); it would start its default model instead",
                        manifest.name,
                        ids.join(", ")
                    ))));
                }
                quark_harness::catalog::Listing::Unreadable(why) => {
                    tracing::warn!(%task, harness = %manifest.id, %model, %why, "model catalog unreadable; launching with the model unchecked");
                }
            }
        }

        // A worker on a worker host keeps its files there and reaches
        // quarkd through that host's relay.
        let place = match &a.host {
            None => None,
            Some(h) => Some(self.host_ready(h).await?),
        };
        let generation = uuid::Uuid::new_v4().simple().to_string();
        // 256 bits of token, in the environment only. Only its hash is
        // recorded, so a restart can still check it without the log ever
        // holding the token.
        let token = new_worker_token()?;
        let token_hash = quark_worker::hash_token(&token);
        let dir = place
            .as_ref()
            .map_or_else(|| self.config.state_dir.clone(), |p| p.state_dir())
            .join(path_safe(project.as_str()))
            .join(path_safe(task.as_str()))
            .join(&generation);
        if place.is_none() {
            std::fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
            harden_dirs(&self.config.state_dir, &dir);
        }
        let urls = place.as_ref().map(|p| p.worker_urls());
        let steers: Vec<_> = w.undelivered().cloned().collect();
        // A resumed worker goes on with the conversation it already has, so
        // its id is carried over from the previous generation: a second
        // resume, and anything reading the conversation by that id, needs
        // it. A new conversation takes a fresh id. With no previous id
        // there is nothing exact to resume, so start fresh.
        let carried = w
            .current
            .as_ref()
            .filter(|g| g.harness == harness)
            .and_then(|g| g.agent_session.clone());
        let mut resume = resume;
        // A resume never races a settle of the same session: cancel
        // one in flight (asked, not aborted) or one that has not
        // started, and hold the session until the run ends.
        let mut held_guard = None;
        if resume {
            if let Some(session) = &carried {
                // The guard comes first: if this launch fails after
                // the gate, dropping it releases the hold the job
                // put on the session. On deferral the hold belongs
                // to the still-running job, so the guard is disarmed
                // before returning.
                held_guard = Some(HeldGuard {
                    state: self.settle_state.clone(),
                    session: session.clone(),
                    armed: true,
                    settle: self.settle.clone(),
                    host_settle: self.host_settle.clone(),
                    host: a.host.clone(),
                });
                // The settle-cancel job runs in the background and
                // is never cut off by this pass; the gate looks at
                // it briefly (a pass) or waits for it (a person).
                // Nothing is launched beside a settle.
                let dummy_start_fresh = match self
                    .resume_gate(a.host.as_ref(), session, settle_wait)
                    .await
                {
                    Ok(start_fresh) => start_fresh,
                    Err(e @ LaunchError::SettlePending) => {
                        if let Some(guard) = &mut held_guard {
                            guard.armed = false;
                        }
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                };
                if dummy_start_fresh {
                    // Recorded in the task's log, as for a session
                    // check that could not tell: the worker starts
                    // a new conversation instead of resuming on
                    // the settle dummy model.
                    let _ = self
                        .record(
                            project,
                            task,
                            SupervisorEvent::ResumeUnknown {
                                generation: w
                                    .current
                                    .as_ref()
                                    .map(|g| g.id.clone())
                                    .unwrap_or_default(),
                            },
                        )
                        .await;
                    resume = false;
                    held_guard = None;
                }
            }
        }
        if resume && manifest.launch.session_id.is_some() && carried.is_none() {
            tracing::warn!(%project, %task, harness = %manifest.id, "no conversation id to resume; starting a new conversation");
            resume = false;
        }
        // Messages a previous generation received but did not answer go
        // to this one, in the brief and as a fresh delivery, so only a
        // message from this generation after it answers them.
        let handed_over: Vec<_> = w.handed_over(resume);
        // A resumed conversation already has its brief, memory included.
        let memory = match resume {
            true => None,
            false => self.memory_section(project, task, &a.brief).await,
        };
        // A worker host's own environment is not known here: for OpenCode,
        // ask the host in a session made exactly as the worker's, so the
        // answer is what the worker inherits. Anything but a proven
        // answer (probe not run, link lost, unclear) leaves both
        // variables treated as the person's: the worker starts without
        // Quark's tools, and never fails to start for it.
        let (inherited, config_unknown) = match &place {
            Some(p) if quark_harness::opencode::is_opencode(&manifest) => {
                match p.opencode_config_set().await {
                    Ok(Some(presence)) => (presence.inherited(), false),
                    Ok(None) | Err(_) => (both_opencode_config(), true),
                }
            }
            Some(_) => (BTreeSet::new(), false),
            None => (
                std::env::vars_os()
                    .filter_map(|(name, _)| name.into_string().ok())
                    .collect(),
                false,
            ),
        };
        let agent_session = match resume {
            true if carried.is_some() => carried,
            true => None,
            false => manifest.launch.new_session_id(),
        };
        let mut plan = launch::plan(&launch::Inputs {
            manifest: &manifest,
            project,
            task,
            generation: &generation,
            dir: &dir,
            worktree: &worktree.path,
            brief: &a.brief,
            memory: memory.as_deref(),
            model: model.as_deref(),
            effort: effort.as_deref(),
            note,
            steers: &steers,
            handed_over: &handed_over,
            extra_env: &env,
            inherited: &inherited,
            config_unknown,
            on_host: place.is_some(),
            agent_session: agent_session.as_deref(),
            urls: urls.as_ref().or(self.config.worker_urls.as_ref()),
            token: Some(&token),
            resume,
        })?;
        if let Some(warning) = &plan.warning {
            tracing::warn!(%project, %task, harness = %manifest.id, "{warning}");
        }
        if let Some(p) = &place {
            crate::hosts::host_env(&mut plan.env, &manifest, p.env(project));
        }
        let brief = (dir.join(launch::BRIEF_FILE), plan.brief.clone());
        for (path, text) in std::iter::once(&brief).chain(&plan.files) {
            match &place {
                Some(p) => p.write_private(path, text.as_bytes()).await?,
                None => write_file(path, text).map_err(|e| io(path, e))?,
            }
        }

        // Claude Code opens a new worktree on its trust question, where the
        // brief's Enter means "No, exit". A brief is confirmed by the busy
        // hook only when that hook can reach quarkd; otherwise waiting for
        // it always times out.
        // Non-fatal launch warnings, recorded on the task once the worker
        // has started. A plan warning (OpenCode without Quark's tools) is
        // recorded for local and worker-host launches alike; local
        // launch_warnings follow it.
        let mut warnings: Vec<(String, WarningKind)> = Vec::new();
        if let Some(reason) = plan.warning.clone() {
            warnings.push((reason, plan.warning_kind));
        }
        let reach = match &place {
            Some(p) => match p.prepare(&manifest, &worktree.path, &plan.env).await {
                Ok(reach) => reach,
                // The host could not be reached at all: an ordinary
                // launch error, retried on a later tick like any other
                // unreachable host, never a reason to fail the task.
                // Everything else means the host answered and the
                // harness could not be set up there. An unprepared
                // harness starts on its trust and onboarding screens,
                // not on the brief, so start nothing: the caller fails
                // the launch (or, from recovery or a wake, the task)
                // with the cause, and a relaunch works once the host is
                // healthy. `Ok(Some(false))` above still launches: the
                // prepare succeeded, only its hooks may not reach quarkd.
                Err(e @ CoreError::Unreachable(_)) => return Err(LaunchError::Failed(e)),
                Err(e) => {
                    return Err(LaunchError::PrepareFailed(format!(
                        "could not prepare the worker's harness on its worker host: {}",
                        scrub_secrets(&e.to_string(), &plan.env)
                    )));
                }
            },
            None => {
                // Every `prepare_folder` step guards something the worker
                // cannot do without: Claude Code's trust, onboarding and
                // API-key answers, a Codex or Kiro placeholder login, or a
                // harness's hooks and reporting tools (Bob, Kiro, agy). A
                // failed prepare on this machine, as on a worker host, so
                // starts on a prompt nobody sees, or without supervision —
                // start nothing, and fail the launch with the cause. A
                // passing error (a busy or locked file) is different: it
                // is an ordinary launch error, retried on a later tick
                // from recovery or a wake like any other, never a failure
                // of the task.
                if let Err(e) = quark_harness::prepare_folder(
                    &manifest,
                    &worktree.path,
                    &plan.env,
                    self.config.agent_home.as_deref(),
                ) {
                    let cause = format!(
                        "could not prepare the worker's harness: {}",
                        scrub_secrets(&e.to_string(), &plan.env)
                    );
                    if prepare_is_transient(&e) {
                        // A passing error retries on a later tick, but not
                        // for ever: after MAX_PREPARE_RETRIES tries the
                        // task fails with the cause. Until then the task
                        // says it is trying again, and why.
                        let tries = w.prepare_retries;
                        if tries >= MAX_PREPARE_RETRIES {
                            return Err(LaunchError::PrepareFailed(format!(
                                "{cause} (after {MAX_PREPARE_RETRIES} tries)"
                            )));
                        }
                        let attempt = tries + 1;
                        if let Some(generation) = w.current.as_ref().map(|g| g.id.clone()) {
                            self.record(
                                project,
                                task,
                                SupervisorEvent::Warning {
                                    generation,
                                    reason: format!(
                                        "Trying again: {cause} (try {attempt} of {MAX_PREPARE_RETRIES})"
                                    ),
                                    attempt: Some(attempt),
                                    kind: WarningKind::Retry,
                                },
                            )
                            .await?;
                        }
                        return Err(LaunchError::Failed(CoreError::Backend(cause)));
                    }
                    return Err(LaunchError::PrepareFailed(cause));
                }
                let launch_warnings =
                    quark_harness::launch_warnings(&manifest, self.config.agent_home.as_deref());
                for warning in &launch_warnings {
                    tracing::warn!(%project, %task, harness = %manifest.id, "{warning}");
                }
                warnings.extend(
                    launch_warnings
                        .into_iter()
                        .map(|w| (w, WarningKind::Launch)),
                );
                quark_harness::hooks_reach_quark(
                    &manifest,
                    &plan.env,
                    self.config.agent_home.as_deref(),
                )
            }
        };
        let hooks_live = reach != Some(false);
        if reach != Some(true) {
            // Kiro exits on an agent it does not have: without Quark's (an
            // older relay does not write it), the worker runs as Kiro's
            // default one, with the status file.
            quark_harness::launch::drop_kiro_agent(&mut plan.argv);
        }
        let watch_ready = !plan.type_brief
            && plan.warning.is_none()
            && plan.env.contains_key(launch::env::HOOK_URL)
            && says_ready(&manifest);
        let mut policy = a.policy.clone();
        for p in [&worktree.path, &dir] {
            if !policy.writable.contains(p) {
                policy.writable.push(p.clone());
            }
        }
        let plan_env = crate::secrets::resolve(plan.env, self.secrets.as_deref())
            .await
            .map_err(CoreError::Invalid)?;
        // The pre-resolution environment, for the Launched hook below.
        let launch_env = env.clone();
        let mut process_only: Option<bool> = None;
        // Whether the setting was on at this start, when the launch
        // could tell; and the fallback's reason, kept with the start
        // so a fallback can be told from the setting being off after
        // a restart. Set by `start_process_only` from its last try;
        // a Sandbox start records neither.
        let mut process_only_setting: Option<bool> = None;
        let mut process_only_fallback: Option<String> = None;
        // A local launch tries the wrapped start itself, up to
        // MAX_START_TRIES, before the Launched record below, so
        // the record says how the agent really runs. Worker-host
        // launches keep the single create.
        type ArgvEnv = (Vec<String>, BTreeMap<String, String>);
        let (local_spec, host_pair): (Option<ProcessSpec>, Option<ArgvEnv>) = match &place {
            // Isolation is this machine's; a worker host is
            // the boundary. The environment goes in a private
            // file, not on tmux's command line.
            Some(p) => {
                let file = dir.join(crate::hosts::ENV_FILE);
                p.write_private(&file, crate::hosts::env_file(&plan_env)?.as_bytes())
                    .await?;
                (
                    None,
                    Some((
                        crate::hosts::sourced(&file, &worktree.path, plan.argv),
                        BTreeMap::new(),
                    )),
                )
            }
            None => (
                Some(ProcessSpec {
                    argv: plan.argv,
                    cwd: worktree.path.clone(),
                    env: plan_env,
                    mode: a.isolation,
                    policy,
                }),
                None,
            ),
        };
        // The task may have ended or gone into review while this
        // launch waited on its host: do not create a session for
        // a worker nobody needs.
        if matches!(cause, Cause::Recover | Cause::Wake)
            && !self.launch_still_needed(project, task, cause, previous_generation.as_deref())
        {
            return Err(LaunchError::NotNeeded);
        }
        // The agent's `ready` hook can fire as soon as it starts.
        let before_launch = self.log.head().await?;
        let create_session = |argv: Vec<String>, env: BTreeMap<String, String>| {
            let task = task.clone();
            let cwd = worktree.path.clone();
            let host = a.host.clone();
            let size = self.config.size;
            async move {
                let name = task.to_string();
                self.sessions
                    .create(&SessionSpec {
                        task: Some(task),
                        name,
                        cwd,
                        argv,
                        env,
                        size,
                        host,
                    })
                    .await
            }
        };
        let info = if let Some(spec) = &local_spec {
            // One arm per mode, so a new mode has to be decided
            // on here: only `Native` may go to the process-only
            // wrapper, and `Container` keeps the ordinary wrap.
            match spec.mode {
                quark_core::IsolationMode::Native => {
                    let start = self.start_process_only(spec, &dir, create_session).await?;
                    process_only = start.process_only;
                    process_only_setting = start.process_only_setting;
                    process_only_fallback = start.process_only_fallback;
                    warnings.extend(start.warnings);
                    start.info
                }
                quark_core::IsolationMode::Sandbox => {
                    if self.isolation.sandbox_backend() == quark_core::SandboxBackend::Seatbelt {
                        let info = self.plain_wrap_start(spec, create_session).await?;
                        process_only = Some(false);
                        info
                    } else {
                        // Fresh probe at the launch: a bwrap that
                        // appeared (or vanished) since start-up is
                        // found (or named) here, without a restart.
                        let exe = match self.isolation.sandbox_exe().await {
                            Ok(exe) => exe,
                            Err(reason) => {
                                return Err(LaunchError::Failed(CoreError::Unsupported(format!(
                                    "this host has no usable sandbox: {reason}"
                                ))));
                            }
                        };
                        let info = self
                            .start_sandboxed(spec, &dir, &exe, create_session)
                            .await?;
                        process_only = Some(false);
                        info
                    }
                }
                quark_core::IsolationMode::Container => {
                    let info = self.plain_wrap_start(spec, create_session).await?;
                    process_only = Some(false);
                    info
                }
            }
        } else {
            // Worker-host launch: one create, as before.
            let (argv, env) = host_pair.expect("host pair for a worker-host launch");
            match create_session(argv, env).await {
                Ok(info) => info,
                Err(e) => {
                    if let Some(p) = &place {
                        // The session never read its environment
                        // file; it holds keys.
                        let file = dir.join(crate::hosts::ENV_FILE);
                        if let Err(r) = p.remove(&file).await {
                            tracing::warn!(%project, %task, error = %r, "could not remove the worker's environment file on its host");
                        }
                    }
                    return Err(LaunchError::Failed(e));
                }
            }
        };
        // The worker started with this environment: let a caller record
        // what it received (spawn, relaunch, wake and recovery all reach
        // here). Best effort: a hook never fails a started launch.
        if let Some(launched) = &self.launched {
            launched.launched(project, &launch_env);
        }
        // The session exists now; the record must exclude a late
        // report from the previous generation applying its
        // transitions in between, so the check, the `Launched`
        // record and the `Started` transition share the
        // transition lock with `handle_message`. If the task
        // ended in the gap, end this session by its own id and
        // record no generation.
        let record_key = (project.clone(), task.clone());
        let record_lock = self.transition_lock(&record_key);
        let _record_guard = record_lock.lock().await;
        if matches!(cause, Cause::Recover | Cause::Wake)
            && !self.launch_still_needed(project, task, cause, previous_generation.as_deref())
        {
            // Decide under the lock, then end the session after
            // dropping it: a slow host must not block
            // `handle_messages` on the transition lock.
            drop(_record_guard);
            if let Err(e) = self.sessions.kill(&info.id).await {
                tracing::warn!(session = %info.id.0, error = %e, "ending a session created for a task that ended meanwhile failed");
            }
            return Err(LaunchError::NotNeeded);
        }
        let start_id = start_id.map(str::to_owned).or_else(|| match cause {
            Cause::Wake => w.undelivered().next().and_then(|s| s.start_id.clone()),
            _ => None,
        });
        // Make this generation's watch before the record, so there
        // is no moment at which a current, living generation has
        // none: an observer can see the fleet replay `Launched`
        // before a launch that inserts afterwards would run, on a
        // multi-threaded runtime. The pending mark keeps a poll
        // for the previous generation, which still sees it as
        // current until the record lands, from replacing the new
        // watch; a watch left for a generation the record then
        // fails to make is replaced by the next poll of the
        // current generation, and `quiet_workers` only reads a
        // watch of the current generation.
        {
            let mut watches = self.watches.lock().unwrap();
            if watches
                .get(&(project.clone(), task.clone()))
                .is_none_or(|w| w.generation != generation)
            {
                watches.insert(
                    (project.clone(), task.clone()),
                    Watch::new(task, &generation, &dir, Some(worktree.repo.as_path())),
                );
                self.pending_watches.lock().unwrap().insert((
                    project.clone(),
                    task.clone(),
                    generation.clone(),
                ));
            }
        }
        let recorded = self
            .record(
                project,
                task,
                SupervisorEvent::Launched {
                    generation: generation.clone(),
                    session: info.id.clone(),
                    backend: self.sessions.name().to_string(),
                    cause,
                    dir: dir.clone(),
                    harness: manifest.id.clone(),
                    model,
                    effort,
                    agent_session,
                    token_hash: Some(token_hash),
                    start_id,
                    process_only,
                    process_only_setting,
                    process_only_fallback,
                },
            )
            .await;
        // The record has landed (or failed): the fleet now names
        // this generation, or never will, so polls decide by it
        // alone again.
        self.pending_watches.lock().unwrap().remove(&(
            project.clone(),
            task.clone(),
            generation.clone(),
        ));
        recorded?;
        // The run is recorded: the hold lasts until its end.
        if let Some(guard) = &mut held_guard {
            guard.armed = false;
        }
        // Missed and handed-over steering go into the brief. Without a
        // warm-up turn, record them delivered now, before the brief is
        // typed or the agent can answer it: a worker that reports or
        // finishes as soon as it starts must answer them, not have its
        // answer undone by a delivery recorded after it. With a
        // warm-up turn, `type_brief` records them after the warm-up's
        // `turn_end` and before the paste, so that turn cannot answer
        // them before the worker has seen the brief. If typing then
        // fails, nothing is lost: queued messages stay queued and a
        // message delivered but not answered is handed over to the
        // next generation. Inside the transition lock, so a report
        // handled just after the lock is released already sees the
        // delivery it answers.
        let deliveries: Vec<String> = steers
            .into_iter()
            .chain(handed_over)
            .map(|s| s.id)
            .collect();
        if !(plan.type_brief && manifest.launch.warm_up.is_some()) {
            self.record_deliveries(project, task, &generation, &deliveries)
                .await?;
        }
        // A relaunch from an open decision keeps the task waiting on it:
        // the reference machine has no `Started` out of `NeedsDecision`, and
        // the new worker reads the answer when it is steered in. A parked
        // worker woken by a message keeps its task where it was, in review
        // or waiting, as a running one told the same would.
        // A recovery in review with a round open keeps the task in
        // review, like a wake: the round continues, it does not
        // start over as a running task.
        if cause != Cause::Wake
            && self.state(project, task) != TaskState::NeedsDecision
            && !(cause == Cause::Recover && self.state(project, task) == TaskState::InReview)
        {
            self.transition(
                project,
                task,
                TaskEvent::Started {
                    generation: generation.clone(),
                },
            )
            .await?;
        }
        drop(_record_guard);
        for (reason, kind) in warnings {
            self.record(
                project,
                task,
                SupervisorEvent::Warning {
                    generation: generation.clone(),
                    reason,
                    attempt: None,
                    kind,
                },
            )
            .await?;
        }
        if plan.type_brief {
            if let Err(e) = self
                .type_brief(
                    project,
                    task,
                    &generation,
                    &info.id,
                    &manifest,
                    &plan.brief,
                    hooks_live.then_some(before_launch),
                    &deliveries,
                )
                .await
            {
                return Err(early_exit_error(self, e, &info.id).await.into());
            }
        } else if watch_ready {
            // Nothing waits for the signal: the agent is at work already.
            let watch = ReadyWatch {
                log: self.log.clone(),
                sessions: self.sessions.clone(),
                place: place.clone(),
                task: task.clone(),
                generation: generation.clone(),
                session: info.id.clone(),
                harness: manifest.id.clone(),
                problem: dir
                    .join(launch::WORKER_DIR)
                    .join(quark_harness::opencode::PROBLEM_FILE),
            };
            tokio::spawn(watch.run(before_launch, self.config.ready_timeout));
        }
        if !plan.type_brief && !manifest.launch.dialogs.is_empty() {
            // A brief on the command line is never typed, so nothing waits
            // for the agent's start-up questions (agy's folder trust); answer
            // them in the background while the agent starts.
            let sessions = self.sessions.clone();
            let session = info.id.clone();
            let wait = self.config.ready_timeout;
            let manifest = manifest.clone();
            tokio::spawn(async move {
                answer_dialogs(sessions.as_ref(), &session, &manifest, wait).await;
            });
        }
        tracing::info!(%project, %task, %generation, harness = %manifest.id, ?cause, resume, "worker launched");
        Ok(self
            .worker(project, task)?
            .current
            .ok_or_else(|| CoreError::Backend("launched generation not recorded".into()))?)
    }

    /// Record `deliveries` as delivered to `generation`: in the brief
    /// of a new generation, its status file starts empty with it, so
    /// there is no earlier file state to guard against.
    async fn record_deliveries(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
        deliveries: &[String],
    ) -> Result<()> {
        for id in deliveries {
            self.record(
                project,
                task,
                SupervisorEvent::Delivered {
                    id: id.clone(),
                    generation: generation.to_string(),
                    mark: None,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Type the brief into a `paste`/`stdin` harness once it is ready. A
    /// harness that reports `busy` through hooks is watched for it: a brief
    /// pasted while the agent's input was not yet live is lost without a
    /// trace, so without the signal Enter is pressed (a paste left in the
    /// composer) and then the brief is pasted once more. Only when its hooks
    /// reach quarkd (`hooks_since`, the log head before the agent started):
    /// without them no signal ever comes, and
    /// the second paste lands in an agent already working on the first.
    #[allow(clippy::too_many_arguments)]
    async fn type_brief(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
        session: &SessionId,
        manifest: &HarnessManifest,
        brief: &str,
        hooks_since: Option<Seq>,
        deliveries: &[String],
    ) -> Result<()> {
        let hooked = hooks_since.is_some() && self.config.worker_urls.is_some();
        let confirm = manifest.turn_signals.busy == "hooks" && hooked;
        let wait_for_ready = hooked && says_ready(manifest);
        if wait_for_ready {
            let mut from = hooks_since.unwrap_or(Seq::ZERO);
            let wait = self.config.ready_timeout;
            if !self
                .heard(task, generation, &mut from, wait, |m| is_signal(m, READY))
                .await?
            {
                tracing::warn!(%task, %generation, harness = %manifest.id, "no ready signal from the agent; going by its screen");
            }
        }
        if manifest.launch.warm_up.is_some() {
            // The agent is on its warm-up message: once its start-up
            // questions are answered, that turn has to end before the brief,
            // or the brief would join it.
            self.wait_ready(session, manifest, self.config.ready_timeout)
                .await;
            if let Some(mut from) = hooks_since.filter(|_| hooked) {
                let wait = self.config.ready_timeout;
                if !self
                    .heard(task, generation, &mut from, wait, |m| {
                        is_signal(m, "turn_end")
                    })
                    .await?
                {
                    tracing::warn!(%task, %generation, harness = %manifest.id, "the warm-up turn did not end; going by the agent's screen");
                }
            }
        }
        // With a warm-up turn, record the brief's deliveries now: the
        // warm-up has ended, so its `turn_end` (which sends `busy`
        // first, like Antigravity's hooks) cannot answer them, and a
        // report from the paste answers them. Without a warm-up they
        // were recorded at launch.
        if manifest.launch.warm_up.is_some() {
            self.record_deliveries(project, task, generation, deliveries)
                .await?;
        }
        let mut after = if confirm {
            self.log.head().await?
        } else {
            Seq::ZERO
        };
        self.wait_ready(session, manifest, self.config.ready_timeout)
            .await;
        self.sessions.input(session, &launch::paste(brief)).await?;
        if let Some(ms) = manifest.launch.enter_again_ms {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            self.sessions.input(session, b"\r").await?;
        }
        if !confirm {
            return Ok(());
        }
        let wait = self.config.brief_confirm;
        if self.heard_from(task, generation, &mut after, wait).await? {
            return Ok(());
        }
        tracing::warn!(%task, %generation, harness = %manifest.id, "no busy signal after the brief; pressing Enter");
        if !self.screen_blocked(session).await {
            self.sessions.input(session, b"\r").await?;
        }
        if self.heard_from(task, generation, &mut after, wait).await? {
            return Ok(());
        }
        tracing::warn!(%task, %generation, harness = %manifest.id, "brief looks lost; typing it again");
        self.wait_ready(session, manifest, self.config.ready_timeout)
            .await;
        if self.screen_blocked(session).await {
            tracing::warn!(%task, %generation, "a question is on the screen; the brief is not typed again");
            return Ok(());
        }
        self.sessions.input(session, &launch::paste(brief)).await?;
        if !self.heard_from(task, generation, &mut after, wait).await? {
            tracing::warn!(%task, %generation, harness = %manifest.id, "still no busy signal after typing the brief again");
        }
        Ok(())
    }

    /// Whether the worker of `generation` sends any message but `ready`
    /// within `wait`, reading the log from `after` on.
    async fn heard_from(
        &self,
        task: &TaskId,
        generation: &str,
        after: &mut Seq,
        wait: Duration,
    ) -> Result<bool> {
        self.heard(task, generation, after, wait, |m| !is_signal(m, READY))
            .await
    }

    /// Whether the worker of `generation` sends a message `wanted` accepts
    /// within `wait`, reading the log from `after` on.
    async fn heard(
        &self,
        task: &TaskId,
        generation: &str,
        after: &mut Seq,
        wait: Duration,
        wanted: impl Fn(&quark_core::WorkerMessage) -> bool,
    ) -> Result<bool> {
        heard(self.log.as_ref(), task, generation, after, wait, wanted).await
    }

    /// Wait until the agent looks ready for input: an idle pattern has
    /// stayed on screen for `ready_settle`, or, for a harness with no idle
    /// pattern, the screen has something on it and has stopped changing. A
    /// harness with idle patterns waits for one: a still splash screen
    /// is not a live composer, and a brief pasted into it is lost.
    /// Start-up questions the manifest lists (`launch.dialogs`) are answered
    /// first, and the screen never counts as ready while one shows. While
    /// one shows or the screen is still blank (a worker host that just woke
    /// starts agents slowly), it waits up to [`SLOW_START`] times as long:
    /// the Enter after a brief would pick the question's default, which for
    /// Kiro is to exit.
    async fn wait_ready(&self, session: &SessionId, manifest: &HarnessManifest, wait: Duration) {
        let started = Instant::now();
        let mut last: Option<(u64, Instant)> = None;
        let mut idle_since: Option<Instant> = None;
        let mut keys = 0;
        let mut starting = false;
        while started.elapsed() < if starting { wait * SLOW_START } else { wait } {
            let Ok(snap) = self.sessions.snapshot(session).await else {
                return;
            };
            let text = String::from_utf8_lossy(&snap.bytes);
            let screen = ready::judge(manifest, &snap, &text);
            starting = match screen {
                ready::Screen::Idle => false,
                ready::Screen::Answer(_) => keys < MAX_DIALOG_KEYS,
                ready::Screen::Busy => true,
                ready::Screen::Unknown => !visible(&text),
            };
            if screen != ready::Screen::Idle {
                idle_since = None;
            }
            match screen {
                ready::Screen::Idle => {
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= self.config.ready_settle {
                        return;
                    }
                }
                ready::Screen::Answer(key) if keys < MAX_DIALOG_KEYS => {
                    keys += 1;
                    if let Err(e) = self.sessions.input(session, key).await {
                        tracing::warn!(session = %session.0, error = %e, "could not answer a start-up question");
                        return;
                    }
                    last = None;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    continue;
                }
                ready::Screen::Answer(_) | ready::Screen::Busy => {
                    last = None;
                }
                ready::Screen::Unknown if !manifest.turn_signals.idle_patterns.is_empty() => {
                    last = None;
                }
                ready::Screen::Unknown => {
                    let h = hash(&snap.bytes);
                    match last {
                        Some((prev, since)) if prev == h => {
                            if visible(&text) && since.elapsed() >= self.config.ready_quiet {
                                return;
                            }
                        }
                        _ => last = Some((h, Instant::now())),
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tracing::warn!(session = %session.0, "agent not ready in time; typing its brief anyway");
    }

    // ---- steer and control --------------------------------------------

    /// Send `text` to the task's worker. The message is recorded first and
    /// delivered now if the worker is running, otherwise to the next
    /// generation. A finished task whose worktree is still there gets its
    /// worker started again with the message (resumed when it can be,
    /// fresh with its brief otherwise); a finished task that cannot be
    /// started is refused at once, so a caller never sees "sent" for a
    /// message no worker will read. Returns the message id.
    pub async fn steer(
        &self,
        project: &ProjectId,
        task: &TaskId,
        text: &str,
        start_id: Option<&str>,
    ) -> Result<String> {
        if text.trim().is_empty() {
            return Err(CoreError::Invalid("message is empty".into()));
        }
        let key = (project.clone(), task.clone());
        self.await_restart_job(&key).await;
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        // A person's message is a reason to try now, not after a
        // retry wait left by earlier failures.
        self.clear_restart_job(&key);
        self.forget_host_local_work(project, task);
        let w = self.worker(project, task)?;
        if self.state(project, task).is_finished()
            && w.current.as_ref().is_none_or(|g| g.exited.is_some())
        {
            return self.steer_finished(project, task, text, start_id).await;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.record(
            project,
            task,
            SupervisorEvent::Steer {
                id: id.clone(),
                text: text.to_string(),
                start_id: start_id.map(str::to_owned),
            },
        )
        .await?;
        let delivered = self.deliver(project, task).await?;
        self.wake(project, task).await?;
        if delivered == 0 {
            // Waiting on a form, not lost: say which question holds it.
            // Other waits keep the plain id, as before.
            if let Some(k) = self.worker(project, task).ok().and_then(|w| {
                w.current
                    .as_ref()
                    .and_then(|g| self.open_form_key(project, task, &g.id))
            }) {
                return Ok(format!("{id} (waiting on {k})"));
            }
        }
        Ok(id)
    }

    /// Start a finished task's worker again for a message: resume its
    /// conversation when it can be resumed, else start fresh in the same
    /// worktree with its brief, the message and a note on the worktree.
    /// Refuses, recording nothing, when the task was cancelled or its
    /// work landed, its worktree is gone, or there is no room for a worker.
    async fn steer_finished(
        &self,
        project: &ProjectId,
        task: &TaskId,
        text: &str,
        start_id: Option<&str>,
    ) -> Result<String> {
        let state = self.state(project, task);
        let record = self.ledger.states().get(project, task);
        if state == TaskState::Cancelled {
            return Err(CoreError::Refused(format!(
                "task {task} is cancelled; start a new task for this work"
            )));
        }
        if state == TaskState::Done && record.as_ref().is_some_and(|r| !r.pull_requests.is_empty())
        {
            return Err(CoreError::Refused(format!(
                "task {task} is done and its work has landed; start a new task for this work"
            )));
        }
        let w = self.worker(project, task)?;
        self.check_restartable(project, task, &w).await?;
        let previous = w.current.as_ref().map(|g| g.id.clone());
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.record(
            project,
            task,
            SupervisorEvent::Steer {
                id: id.clone(),
                text: text.to_string(),
                start_id: start_id.map(str::to_owned),
            },
        )
        .await?;
        if let Err(e) = self
            .restart_finished(project, task, &w, None, start_id)
            .await
        {
            // The restart failed before a new generation took the
            // message: take it back, as a withdrawal does, so the
            // caller is not told a failed message was sent and a
            // retry does not deliver it twice.
            self.refresh().await.ok();
            let still_old = self
                .worker(project, task)
                .ok()
                .and_then(|w| w.current.map(|g| g.id))
                == previous;
            if still_old {
                let _ = self
                    .record(project, task, SupervisorEvent::Withdrawn { id: id.clone() })
                    .await;
            }
            return Err(e);
        }
        Ok(id)
    }

    /// Why a finished task cannot be started again, if it cannot: its
    /// worktree was given back or is gone, or no worker slot is free.
    async fn check_restartable(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
    ) -> Result<()> {
        if w.is_released() || w.worktree.is_none() {
            return Err(CoreError::Refused(format!(
                "task {task} has given its worktree back; start a new task for this work"
            )));
        }
        if w.assignment.host.is_none() && w.worktree.as_ref().is_some_and(|wt| !wt.path.exists()) {
            return Err(CoreError::Refused(format!(
                "task {task}'s worktree is gone; start a new task for this work"
            )));
        }
        if let Some(h) = &w.assignment.host {
            match &self.hosts {
                Some(hosts) if !hosts.may_restart(h) => {
                    return Err(CoreError::Refused(format!(
                        "no room on worker host {h} for task {task} yet; try again when a worker finishes"
                    )));
                }
                None => {
                    return Err(CoreError::Refused(format!(
                        "worker host {h} is not connected, so task {task} cannot be started"
                    )));
                }
                _ => {}
            }
        }
        let limit = self.worker_limit.lock().unwrap().clone();
        let max = match &limit {
            Some(limit) => limit.max_workers(project).await,
            None => self.config.max_workers,
        };
        if let Some(max) = max {
            let running =
                self.occupied_slots(Some(project), false, &(project.clone(), task.clone()));
            if running >= max {
                return Err(CoreError::Refused(format!(
                    "no room for another worker in this Project ({running} of {max} running); stop a worker or raise the limit, then try again"
                )));
            }
        }
        if let Some(limit) = &limit {
            if let Some(max) = limit.machine_max_workers().await {
                // This machine only: workers on worker hosts do not
                // count against the machine's cap.
                let running = self.occupied_slots(None, true, &(project.clone(), task.clone()));
                if running >= max {
                    return Err(CoreError::Refused(format!(
                        "no room for another worker on this machine ({running} of {max} running); stop a worker or raise the limit, then try again"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Launch a finished task's worker again in its worktree. The caller
    /// holds the task's lock and has checked it is restartable.
    async fn restart_finished(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
        over: Option<&Relaunch>,
        start_id: Option<&str>,
    ) -> Result<Generation> {
        if let Some(h) = &w.assignment.host {
            self.host_ready(h).await?;
        }
        // A relaunch can arrive after `done` was recorded but before
        // supervision stopped the session: never launch beside a live
        // generation.
        if let Some(g) = w.current.clone().filter(|g| g.exited.is_none()) {
            self.stop(project, task, &g).await?;
        }
        let on_host = self.retake_host_worktree(project, task, w).await?;
        self.bring_back_conversation(w).await;
        // Resuming continues the previous generation's conversation, so
        // it only fits the same harness and model: a replacement agent
        // starts fresh, as a relaunch onto another agent always has.
        let same_agent = over.is_none_or(|r| {
            let current = w.current.as_ref();
            r.harness
                .as_ref()
                .is_none_or(|h| current.is_some_and(|g| &g.harness == h))
                && r.model
                    .as_ref()
                    .is_none_or(|m| current.is_some_and(|g| g.model.as_deref() == Some(m)))
        });
        let resume = same_agent && self.resumable(w).await?;
        let note = match (resume, on_host) {
            (true, _) => "This resumes your conversation in the same worktree. ".to_string(),
            (false, false) => {
                "This is a new session in the same worktree, which still has all of your work: \
                 check `git status` and the log before carrying on. "
                    .to_string()
            }
            (false, true) => {
                "This is a new session. If your worker host restarted, your worktree was \
                 restored from Quark's last checkpoint of it, taken every few minutes, so the \
                 newest changes may be missing: check `git status` and the log before carrying on. "
                    .to_string()
            }
        };
        let mut note = Some(note.as_str()).filter(|n| !n.trim().is_empty());
        if let Some(r) = over {
            if !r.note.trim().is_empty() {
                note = Some(&r.note);
            }
        }
        self.launch(
            project,
            task,
            Cause::Relaunch,
            note,
            over,
            resume,
            SettleWait::Full,
            start_id,
        )
        .await
        .map_err(LaunchError::into_core)
    }

    /// Take back the message `id` while no worker has received it. One the
    /// worker already has is refused, and so is the answer to a question:
    /// the question is closed, so its worker must hear the answer.
    pub async fn withdraw(&self, project: &ProjectId, task: &TaskId, id: &str) -> Result<()> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let w = self.worker(project, task)?;
        let steer = w
            .steers
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| CoreError::NotFound(format!("message {id}")))?;
        if steer.delivered_to.is_some() {
            return Err(CoreError::Refused("the worker already has it".into()));
        }
        if steer.text.starts_with(ANSWER_PREFIX) {
            return Err(CoreError::Refused(
                "it answers a question that is now closed".into(),
            ));
        }
        self.record(
            project,
            task,
            SupervisorEvent::Withdrawn { id: id.to_string() },
        )
        .await?;
        Ok(())
    }

    /// Stop the worker's current turn and send `text` as its next prompt.
    ///
    /// A harness hands a message typed while it works to the agent only at
    /// a safe point (Claude Code and Codex at the next model call, Kiro CLI
    /// after the running tool finishes), so a steer can wait for minutes
    /// behind a long command. This presses the harness's interrupt keys
    /// first, which cancels that command, waits up to [`STEER_NOW_WAIT`]
    /// for the composer, then steers as usual. A worker with a prompt on
    /// its screen is not interrupted: the message waits for the prompt, as
    /// any steer does. Returns the message id.
    pub async fn steer_now(
        &self,
        project: &ProjectId,
        task: &TaskId,
        text: &str,
        start_id: Option<&str>,
    ) -> Result<String> {
        if text.trim().is_empty() {
            return Err(CoreError::Invalid("message is empty".into()));
        }
        let key = (project.clone(), task.clone());
        // Forms are open: cancel each by id through the harness API
        // (recorded as cancelled, never answered), then wait for
        // every one to close. A form that opens while waiting is
        // asked too, once per form, within the same 10 seconds.
        // If any is still open then, do not type.
        if let Ok(g) = self.live(project, task) {
            let mut asked: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let open = self.open_form_keys(project, task, &g.id);
                for key in &open {
                    let form_id = key.trim_start_matches(prompt::FORM_KEY_PREFIX).to_string();
                    if asked.insert(form_id.clone()) {
                        self.recorder.set_form_cancel(task, &g.id, &form_id);
                    }
                }
                if open.is_empty() || Instant::now() >= deadline {
                    if !open.is_empty() {
                        let names: Vec<String> = open
                            .iter()
                            .map(|k| k.trim_start_matches(prompt::FORM_KEY_PREFIX).to_string())
                            .collect();
                        return Err(CoreError::Refused(format!(
                            "form{} {} still open after cancel requests; nothing was typed",
                            if names.len() == 1 { "" } else { "s" },
                            names.join(", ")
                        )));
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        let ready = {
            let _guard = self.lock(&key).await;
            self.refresh().await?;
            self.forget_host_local_work(project, task);
            self.worker(project, task)?;
            match self.live(project, task) {
                Ok(g)
                    if !self.prompt_on_screen(&key, &g.id)
                        && !self.has_open_permission(project, task) =>
                {
                    match self.manifests.resolve(&g.harness) {
                        Some(m) => {
                            self.press_interrupt(&g.session, m).await?;
                            Some((g.session.clone(), m))
                        }
                        None => None,
                    }
                }
                _ => None,
            }
        };
        if let Some((session, manifest)) = ready {
            // Let the harness unwind the turn before the message is typed,
            // so it arrives as a prompt rather than as another steer.
            tokio::time::sleep(Duration::from_millis(300)).await;
            self.wait_ready(&session, manifest, STEER_NOW_WAIT).await;
        }
        self.steer(project, task, text, start_id).await
    }

    /// Answer the task's open decision `key` and tell the worker.
    pub async fn answer(
        &self,
        project: &ProjectId,
        task: &TaskId,
        key: &str,
        answer: &str,
        answered_by: &str,
        start_id: Option<&str>,
    ) -> Result<String> {
        if prompt::is_prompt_key(key) {
            return self.answer_prompt(project, task, key, answer).await;
        }
        if prompt::is_permission_key(key) {
            return self
                .answer_permission(project, task, key, answer, answered_by)
                .await;
        }
        if prompt::is_form_key(key) {
            return self.answer_form(project, task, key, answer).await;
        }
        self.refresh().await?;
        let record = self.ledger.states().get(project, task);
        if let Some(state) = record.as_ref().map(|r| r.state).filter(|s| s.is_finished()) {
            // An answer must never bring back a worker someone stopped or
            // one that finished: it would be read by the next generation.
            return Err(CoreError::Refused(format!(
                "task {task} is {}; its questions are closed",
                state.as_str()
            )));
        }
        let events = record
            .as_ref()
            .and_then(|r| crate::rules::answer_transitions(&r.open_decisions, key));
        let Some(events) = events else {
            return Err(CoreError::NotFound(format!(
                "open decision {key} on {task}"
            )));
        };
        for e in events {
            self.transition(project, task, e).await?;
        }
        self.steer(
            project,
            task,
            &format!("{ANSWER_PREFIX}{key}]: {answer}"),
            start_id,
        )
        .await
    }

    /// Paste every undelivered message into the live session. The caller
    /// holds the task's lock. Returns how many were delivered.
    async fn deliver(&self, project: &ProjectId, task: &TaskId) -> Result<usize> {
        let w = self.worker(project, task)?;
        let Some(g) = w.current.clone().filter(|g| g.exited.is_none()) else {
            return Ok(0);
        };
        let key = (project.clone(), task.clone());
        if w.undelivered().next().is_none() {
            // No message waits: a stale block must not make the next
            // one count as overdue at once.
            self.blocked_since
                .lock()
                .unwrap()
                .remove(&(key.clone(), g.id.clone()));
            self.blocked_told
                .lock()
                .unwrap()
                .remove(&(key.clone(), g.id.clone()));
            return Ok(0);
        }
        // Pasted text would answer the prompt; the message waits for it
        // to be answered. Any block (form, permission, screen menu or
        // an unreadable screen) waits across passes (never a sleep
        // while holding the task's lock). A form or permission already
        // wakes the coordinator as its own decision, so only a menu
        // on screen or an unreadable screen is recorded (and wakes
        // it), once per generation, after ready_timeout — without
        // changing the task's state, so review stays review.
        match self.typing_block(&key, &g).await {
            Some(TypingBlock::Form(_) | TypingBlock::Permission) => return Ok(0),
            Some(block) => {
                let bkey = (key.clone(), g.id.clone());
                let first = *self
                    .blocked_since
                    .lock()
                    .unwrap()
                    .entry(bkey.clone())
                    .or_insert_with(Instant::now);
                if first.elapsed() >= self.config.ready_timeout
                    && !self.blocked_told.lock().unwrap().contains(&bkey)
                {
                    self.blocked_told.lock().unwrap().insert(bkey.clone());
                    let screen = self
                        .sessions
                        .snapshot(&g.session)
                        .await
                        .map(|s| ready::viewport(&s))
                        .unwrap_or_default();
                    let why = match block {
                        TypingBlock::Screen => {
                            "a menu is on the worker's screen, so messages wait".to_string()
                        }
                        _ => "the worker's screen could not be read, so messages wait".to_string(),
                    };
                    let reason = format!(
                        "{why}; screen:\n{}",
                        screen.lines().take(15).collect::<Vec<_>>().join("\n")
                    );
                    tracing::warn!(%task, %reason, "telling the coordinator a message is held back");
                    let _ = self
                        .record(
                            project,
                            task,
                            SupervisorEvent::MessageHeldBack {
                                generation: g.id.clone(),
                                reason,
                            },
                        )
                        .await;
                }
                return Ok(0);
            }
            None => {
                self.blocked_since
                    .lock()
                    .unwrap()
                    .remove(&(key.clone(), g.id.clone()));
                self.blocked_told
                    .lock()
                    .unwrap()
                    .remove(&(key.clone(), g.id.clone()));
            }
        }
        // Record anything this worker wrote before this delivery first: a
        // status-file line is sequenced when it is polled, not when it is
        // written, so one written before the message but polled after it
        // would otherwise look like the worker reacting to it.
        let repo = w.worktree.as_ref().map(|t| t.repo.clone());
        self.poll_status_file(
            &(project.clone(), task.clone()),
            &g,
            w.assignment.host.clone(),
            repo,
        )
        .await;
        let mut n = 0;
        for s in w.undelivered() {
            // The message is already recorded; a session that just died
            // gets it through the next generation's brief instead.
            // Re-check right before typing: a form may have opened
            // since the gate above.
            match self
                .type_into_session(&key, &g, &launch::paste(&s.text), false)
                .await
            {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    tracing::info!(%task, error = %e, "steering message waits for the next worker");
                    break;
                }
            }
            // The mark is taken after typing, before the record: a line
            // already in the file then was there before the record, and
            // the fleet will not take it for a reaction to this message,
            // however late it is polled. A line written after typing but
            // before this mark is likewise held until a later line past
            // the mark (or a report through another transport) arrives.
            if let Some(hook) = &self.before_delivered {
                hook(&g.status_file());
            }
            let mark = self
                .status_mark(
                    &(project.clone(), task.clone()),
                    &g,
                    w.assignment.host.clone(),
                )
                .await;
            self.record(
                project,
                task,
                SupervisorEvent::Delivered {
                    id: s.id.clone(),
                    generation: g.id.clone(),
                    mark,
                },
            )
            .await?;
            n += 1;
        }
        // The same second Enter a brief gets at launch, for a harness that
        // can leave a pasted message unsent. It is sent after the lock is
        // released, so steering does not wait for it.
        if n > 0 {
            let again = self
                .manifests
                .resolve(&g.harness)
                .and_then(|m| m.launch.enter_again_ms);
            if let Some(ms) = again {
                let sup = self.clone();
                let g2 = g.clone();
                let key2 = (project.clone(), task.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    // Same gate as every other typing path: a form the
                    // plugin reported, a permission, a menu on screen,
                    // or an unreadable screen all hold the Enter.
                    if sup.typing_block(&key2, &g2).await.is_some() {
                        tracing::info!("second Enter held back: a question is open");
                        return;
                    }
                    if let Err(e) = sup.sessions.input(&g2.session, b"\r").await {
                        tracing::info!(error = %e, "second Enter after steering not sent");
                    }
                });
            }
        }
        Ok(n)
    }

    /// Interrupt the worker's current turn with its harness's interrupt
    /// keys. The worker keeps running.
    pub async fn interrupt(&self, project: &ProjectId, task: &TaskId) -> Result<()> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let g = self.live(project, task)?;
        let manifest = self
            .manifests
            .resolve(&g.harness)
            .ok_or_else(|| CoreError::NotFound(format!("harness {}", g.harness)))?;
        self.press_interrupt(&g.session, manifest).await?;
        // Interrupting drops any permission request the harness was
        // holding; its question closes with it.
        let _ = self.close_permissions(project, task).await;
        Ok(())
    }

    /// Press the harness's interrupt keys one at a time: two Escapes in one
    /// read are Alt+Escape to an agent, which OpenCode ignores.
    async fn press_interrupt(&self, session: &SessionId, m: &HarnessManifest) -> Result<()> {
        for (i, k) in m.keys.interrupt.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(KEY_GAP).await;
            }
            self.sessions.input(session, &launch::key_bytes(k)?).await?;
        }
        Ok(())
    }

    /// Keep that a person accepted the consent of `harness` that `screen`
    /// shows, if it shows one.
    fn record_consent(&self, harness: &str, screen: &str) {
        let (Some(path), Some(m)) = (&self.config.consents, self.manifests.resolve(harness)) else {
            return;
        };
        for c in m
            .launch
            .consents
            .iter()
            .filter(|c| quark_harness::consents::shows(c, screen))
        {
            match quark_harness::consents::give(path, &m.id, &c.id, None) {
                Ok(_) => {
                    tracing::info!(harness = %m.id, consent = %c.id, "consent accepted on a worker's screen; kept for every host")
                }
                Err(e) => {
                    tracing::warn!(harness = %m.id, consent = %c.id, error = %e, "could not keep an accepted consent")
                }
            }
        }
    }

    fn live(&self, project: &ProjectId, task: &TaskId) -> Result<Generation> {
        self.worker(project, task)?
            .current
            .filter(|g| g.exited.is_none())
            .ok_or_else(|| CoreError::Refused(format!("task {task} has no running worker")))
    }

    /// Stop the task: it is marked cancelled first (so it is not
    /// recovered), the worker is asked to exit, and its session is killed.
    /// The worktree and everything in it are kept. When the worker's host is
    /// out of reach (asleep, say), [`Supervisor::tick`] stops the worker
    /// once it connects.
    pub async fn cancel(&self, project: &ProjectId, task: &TaskId) -> Result<()> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let w = self.worker(project, task)?;
        // Cancelling also withdraws the worker's open questions.
        if !self.state(project, task).is_finished() {
            self.transition(project, task, TaskEvent::Cancelled).await?;
        }
        self.stop_or_later(project, task, &w).await?;
        // A parked worker's generation has already exited, so no
        // stop ran to queue its settle: a deferred wake may have
        // cancelled a running settle, and the session must be
        // settled again, not left for OpenCode to resume.
        if let Some(g) = w.current.as_ref().filter(|g| g.exited.is_some()) {
            if let Some(session) = &g.agent_session {
                if self
                    .manifests
                    .resolve(&g.harness)
                    .is_some_and(|m| quark_harness::opencode::is_opencode(m))
                {
                    let host = w.assignment.host.clone();
                    self.orphan_resume_job(host.as_ref(), session);
                    {
                        let inner = self.settle_state.inner.lock().unwrap();
                        if let Some((active, cancel)) = &inner.active {
                            if active == session {
                                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                    }
                    self.ensure_host_answer(&w, session).await;
                    let held = matches!(
                        self.pass_decision(&w, g, &(project.clone(), task.clone(), g.id.clone()))
                            .await,
                        quark_harness::opencode::Claimed::Live
                            | quark_harness::opencode::Claimed::Unknown
                    );
                    if held {
                        self.mark_live_held(&w, session, &g.id);
                    } else {
                        match host {
                            Some(host) => {
                                self.queue_host_settle(&host, session, Some(SystemTime::now()))
                            }
                            None => self.queue_settle(session, Some(SystemTime::now())),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Mark the task failed for `reason` and stop its worker, as when its
    /// pull requests were all closed without merging. A finished task is
    /// left as it is.
    pub async fn fail(&self, project: &ProjectId, task: &TaskId, reason: &str) -> Result<()> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let w = self.worker(project, task)?;
        if self.state(project, task).is_finished() {
            return Ok(());
        }
        self.transition(
            project,
            task,
            TaskEvent::Failed {
                reason: reason.to_string(),
            },
        )
        .await?;
        self.stop_or_later(project, task, &w).await
    }

    /// Stop the worker of a task just ended. One whose host is out of reach
    /// is left for [`Supervisor::tick`] (cancelled) or for giving its
    /// worktree back (done, cleared), which stop it once the host connects:
    /// ending the task never waits for its host.
    async fn stop_or_later(&self, project: &ProjectId, task: &TaskId, w: &Worker) -> Result<()> {
        let Some(g) = w.current.as_ref().filter(|g| g.exited.is_none()) else {
            return Ok(());
        };
        if let Some(h) = self.host_away(w) {
            tracing::info!(%project, %task, host = %h, "ended a task on a worker host out of reach; its worker is stopped once the host connects");
            return Ok(());
        }
        self.stop(project, task, g).await
    }

    /// The task's worker host, when it is not connected right now.
    fn host_away<'a>(&self, w: &'a Worker) -> Option<&'a HostId> {
        let h = w.assignment.host.as_ref()?;
        let hosts = self.hosts.as_ref()?;
        hosts.connected(h).is_none().then_some(h)
    }

    /// Ask the generation's agent to exit, then kill its session, and
    /// record that it ended.
    async fn stop(&self, project: &ProjectId, task: &TaskId, g: &Generation) -> Result<()> {
        // Interrupt a turn in progress before asking the agent to exit:
        // a clean end clears OpenCode's suspended mark, a kill mid-turn
        // leaves it for another server to resume. Settling below is the
        // backstop when the interrupt did not end the turn.
        let was_in_turn = g.in_turn;
        if was_in_turn {
            if let Some(m) = self.manifests.resolve(&g.harness) {
                if quark_harness::opencode::is_opencode(m) {
                    if let Err(e) = self.press_interrupt(&g.session, m).await {
                        tracing::warn!(session = %g.session.0, error = %e, "interrupting before stop failed");
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
        if let Some(m) = self.manifests.resolve(&g.harness) {
            let mut bytes = m.keys.exit.clone().into_bytes();
            bytes.push(b'\r');
            // Do not answer an open form with the exit text: kill
            // below ends the session instead.
            if self.open_form_key(project, task, &g.id).is_some() {
                tracing::info!(%task, "skipping exit text: a form is open");
            } else if self.sessions.input(&g.session, &bytes).await.is_ok() {
                let deadline = Instant::now() + self.config.exit_grace;
                while Instant::now() < deadline {
                    if !self.alive(&g.session).await {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        // Killing also frees an ended session: the backend keeps one (its
        // terminal and exit code) until it is killed.
        let code = match self.session_info(&g.session).await {
            Some(info) => {
                match self.sessions.kill(&g.session).await {
                    Ok(()) | Err(CoreError::NotFound(_)) => {}
                    Err(e) if info.alive => return Err(e),
                    Err(e) => {
                        tracing::warn!(session = %g.session.0, error = %e, "freeing an ended session failed")
                    }
                }
                info.exit_code.filter(|_| !info.alive)
            }
            None => None,
        };
        // Decide before `Exited` is recorded: the round tests
        // both look at a generation that has not exited yet.
        let draw_line = self
            .worker(project, task)
            .is_ok_and(|w| self.round_is_over(project, task, &w));
        self.record(
            project,
            task,
            SupervisorEvent::Exited {
                generation: g.id.clone(),
                code,
                // Stopped on purpose: no screen to compare a next
                // generation against, and none is recovered anyway.
                screen: None,
            },
        )
        .await?;
        // The generation's forms end with it: a relaunch must not
        // inherit an open form decision, and a waiting message must
        // reach the new worker instead of waiting on a dead form.
        let _ = self.close_forms(project, task).await;
        // The generation has ended: keep the status file's length
        // with the end, so lines written after it do not count,
        // when its round is over.
        if draw_line {
            self.record_end_watermark(project, task).await;
        }
        // The exit above may have left an OpenCode session marked
        // suspended. Queue it for settling in the background (the
        // settle decides by the mark itself, so an unmarked session
        // costs nothing). Worker hosts hold their own database, and
        // their sessions are separate work, not settled here.
        if let Some(session) = &g.agent_session {
            if self
                .manifests
                .resolve(&g.harness)
                .is_some_and(|m| quark_harness::opencode::is_opencode(m))
            {
                // A deferred wake may have cancelled a running
                // settle: the session must be settled again, not
                // left for OpenCode to resume. Orphan any resume
                // job so its result is dropped, then queue below;
                // the queue defers while a job still runs.
                let host = self
                    .worker(project, task)
                    .ok()
                    .and_then(|w| w.assignment.host.clone());
                self.orphan_resume_job(host.as_ref(), session);
                release_held(&self.settle_state, session);
                let w = self.worker(project, task).ok();
                if let Some(w) = &w {
                    self.ensure_host_answer(w, session).await;
                    let d = self
                        .pass_decision(w, g, &(project.clone(), task.clone(), g.id.clone()))
                        .await;
                    if matches!(
                        d,
                        quark_harness::opencode::Claimed::Live
                            | quark_harness::opencode::Claimed::Unknown
                    ) {
                        self.mark_live_held(w, session, &g.id);
                        return Ok(());
                    }
                }
                match host {
                    Some(host) => self.queue_host_settle(&host, session, Some(SystemTime::now())),
                    None => self.queue_settle(session, Some(SystemTime::now())),
                }
            }
        }
        Ok(())
    }

    async fn session_info(&self, id: &SessionId) -> Option<SessionInfo> {
        self.sessions
            .list()
            .await
            .ok()?
            .into_iter()
            .find(|s| &s.id == id)
    }

    async fn alive(&self, id: &SessionId) -> bool {
        self.session_info(id).await.is_some_and(|s| s.alive)
    }

    /// Fill a launch's unnamed model and effort from the per-harness
    /// defaults. An unreadable file is logged and ignored.
    fn fill_defaults(
        &self,
        manifest: &HarnessManifest,
        model: Option<String>,
        effort: Option<String>,
    ) -> (Option<String>, Option<String>) {
        if model.is_some() && effort.is_some() {
            return (model, effort);
        }
        let Some(file) = &self.config.harness_defaults else {
            return (model, effort);
        };
        match quark_harness::defaults::read(file) {
            Ok(defs) => quark_harness::defaults::fill(&defs, manifest, model, effort),
            Err(e) => {
                tracing::warn!(error = %e, "harness defaults unreadable; launching without them");
                (model, effort)
            }
        }
    }

    /// Replace the task's worker with a new generation in the same
    /// worktree, optionally on another harness, model or effort.
    pub async fn relaunch(
        &self,
        project: &ProjectId,
        task: &TaskId,
        relaunch: Relaunch,
    ) -> Result<Generation> {
        let key = (project.clone(), task.clone());
        self.await_restart_job(&key).await;
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        // A relaunch is a reason to try now, and a successful one
        // supersedes any retry wait left by earlier failures.
        self.clear_restart_job(&key);
        let w = self.worker(project, task)?;
        if w.is_released() {
            return Err(CoreError::Refused(format!(
                "task {task} has given its worktree back; start a new task for this work"
            )));
        }
        if self.state(project, task) == TaskState::Done {
            // A finished task restarts only while its worktree is still
            // there and its work has not landed; a merged task's worktree
            // is given back, and a landed one is a new task's work.
            let record = self.ledger.states().get(project, task);
            if record.as_ref().is_some_and(|r| !r.pull_requests.is_empty()) {
                return Err(CoreError::Refused(format!(
                    "task {task} is done and its work has landed; start a new task for this work"
                )));
            }
            self.check_restartable(project, task, &w).await?;
            return self
                .restart_finished(
                    project,
                    task,
                    &w,
                    Some(&relaunch),
                    relaunch.start_id.as_deref(),
                )
                .await;
        }
        // Refused here, not in the launch: by then the worker is stopped and
        // recovery brings it back on its old harness.
        let (harness, model, effort) = next_agent(&w, Some(&relaunch));
        let manifest = self
            .manifests
            .resolve(&harness)
            .ok_or_else(|| CoreError::NotFound(format!("harness {harness}")))?;
        let (model, effort) = self.fill_defaults(manifest, model, effort);
        launch::check_agent(manifest, model.as_deref(), effort.as_deref())?;
        // Its host is woken first: stopping the worker needs it too.
        if let Some(h) = self.host_away(&w) {
            self.host_ready(h).await?;
        }
        if let Some(g) = w.current.clone().filter(|g| g.exited.is_none()) {
            self.stop(project, task, &g).await?;
        }
        if w.worktree.is_none() {
            return self
                .start(project, task, relaunch.start_id.as_deref())
                .await
                .and_then(|()| self.live(project, task));
        }
        // A task that has never launched may hold a recorded
        // worktree another task's session still runs in.
        self.refuse_live_session(&w).await?;
        // Its host may have lost the worktree since, as it may have what the
        // task failed on: it comes back from its last checkpoint.
        self.retake_host_worktree(project, task, &w).await?;
        let note = Some(relaunch.note.as_str()).filter(|n| !n.trim().is_empty());
        self.launch(
            project,
            task,
            Cause::Relaunch,
            note,
            Some(&relaunch),
            false,
            SettleWait::Short,
            relaunch.start_id.as_deref(),
        )
        .await
        .map_err(LaunchError::into_core)
    }

    /// Mark the task's work landed (its pull request merged, its branch
    /// landed or its report delivered). The worker is stopped; the worktree
    /// waits for [`Supervisor::teardown`].
    pub async fn complete(&self, project: &ProjectId, task: &TaskId) -> Result<()> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let w = self.worker(project, task)?;
        self.transition(project, task, TaskEvent::Completed).await?;
        self.stop_or_later(project, task, &w).await
    }

    /// Record `url` as one of the task's pull requests, found by someone
    /// other than its worker (such as on the forge, by its branch). The
    /// task's state does not change. `false` when the task already has it,
    /// or has ended.
    pub async fn record_pull_request(
        &self,
        project: &ProjectId,
        task: &TaskId,
        url: &str,
    ) -> Result<bool> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let Some(record) = self.ledger.states().get(project, task) else {
            return Ok(false);
        };
        if record.state.is_finished()
            || record.pull_requests.iter().any(|p| p == url)
            || record.removed_pull_requests.contains(url)
        {
            return Ok(false);
        }
        self.transition(project, task, TaskEvent::PullRequest { url: url.into() })
            .await?;
        Ok(true)
    }

    /// Take `url` off the task's pull requests, for good: its worker naming
    /// it again, or the forge sweep, does not bring it back. A task in review
    /// with none left has nothing to land, so it completes, as a `done` that
    /// names none does. `false` when there is no such task.
    pub async fn remove_pull_request(
        &self,
        project: &ProjectId,
        task: &TaskId,
        url: &str,
    ) -> Result<bool> {
        let empty = {
            let key = (project.clone(), task.clone());
            let _guard = self.lock(&key).await;
            self.refresh().await?;
            let Some(record) = self.ledger.states().get(project, task) else {
                return Ok(false);
            };
            if !record.removed_pull_requests.contains(url) {
                self.transition(
                    project,
                    task,
                    TaskEvent::PullRequestRemoved { url: url.into() },
                )
                .await?;
            }
            // Read again, so a retry after a failed completion completes.
            self.ledger.states().get(project, task).is_some_and(|r| {
                r.state == TaskState::InReview
                    && r.pull_requests.is_empty()
                    && r.pull_request.is_none()
            })
        };
        if empty {
            self.complete(project, task).await?;
        }
        Ok(true)
    }

    /// Give a finished task's worktree back. Refused while the task is
    /// still open; a worktree with uncommitted or unpushed work is kept and
    /// reported, never discarded. A done task with a pull request landed
    /// it, so its unpushed commits (copies of a squashed pull request) do
    /// not keep its worktree; uncommitted changes still do.
    pub async fn teardown(&self, project: &ProjectId, task: &TaskId) -> Result<ReturnOutcome> {
        self.give_back(project, task, false).await
    }

    /// As [`Supervisor::teardown`], but throws away the worktree's
    /// uncommitted changes first (see
    /// [`WorktreeProvider::discard_worktree`]); its commits stay on the
    /// task's branch. Only for an explicit request to discard.
    pub async fn discard_teardown(
        &self,
        project: &ProjectId,
        task: &TaskId,
    ) -> Result<ReturnOutcome> {
        self.give_back(project, task, true).await
    }

    async fn give_back(
        &self,
        project: &ProjectId,
        task: &TaskId,
        discard: bool,
    ) -> Result<ReturnOutcome> {
        let key = (project.clone(), task.clone());
        // Waited for before the lock, so the task can be cancelled meanwhile.
        self.refresh().await?;
        let w = self.worker(project, task)?;
        let holds = w.worktree.is_some() || w.current.as_ref().is_some_and(|g| g.exited.is_none());
        if self.state(project, task).is_finished() && !w.is_released() && holds {
            if let Some(h) = self.host_away(&w) {
                let up = tokio::time::timeout(self.config.reach_wait, self.host_ready(h)).await;
                if !matches!(up, Ok(Ok(_))) {
                    if discard {
                        return self.let_go(project, task, h).await;
                    }
                    return Err(CoreError::Unreachable(format!(
                        "worker host {h} is not connected, so the worker's worktree could not be checked for work that has not landed"
                    )));
                }
            }
        }
        let _guard = self.lock(&key).await;
        self.give_back_locked(project, task, discard).await
    }

    /// Let go of a finished task whose worker host cannot be reached: its
    /// worktree counts as given back, though the clone stays on the host.
    /// A session left there is stopped if the host connects again.
    async fn let_go(
        &self,
        project: &ProjectId,
        task: &TaskId,
        host: &HostId,
    ) -> Result<ReturnOutcome> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let w = self.worker(project, task)?;
        let state = self.state(project, task);
        if !state.is_finished() {
            return Err(CoreError::Refused(format!(
                "task {task} is {}; cancel it or let it finish first",
                state.as_str()
            )));
        }
        if w.worktree.is_some() && !w.is_released() {
            tracing::warn!(%project, %task, %host, "let go of a worker on a host out of reach; its clone stays there");
            self.record(
                project,
                task,
                SupervisorEvent::Released {
                    outcome: ReturnOutcome::Returned,
                },
            )
            .await?;
        }
        self.watches.lock().unwrap().remove(&key);
        Ok(ReturnOutcome::Returned)
    }

    /// Whether a done task's worktree should be offered back now: always the
    /// first time, unless `later`, then once every [`RETRY_KEPT`].
    fn give_back_due(&self, key: &Key, first: bool, later: bool) -> bool {
        let now = std::time::Instant::now();
        // A worktree held for a still-active session tree is looked
        // at again after TREE_QUIET, not after RETRY_KEPT.
        let interval = if self.tree_gate.lock().unwrap().contains_key(key) {
            TREE_QUIET
        } else {
            RETRY_KEPT
        };
        let mut tried = self.give_backs.lock().unwrap();
        match tried.get(key) {
            Some(at) if (!first || later) && now.duration_since(*at) < interval => false,
            None if later => {
                tried.insert(key.clone(), now);
                false
            }
            _ => {
                tried.insert(key.clone(), now);
                true
            }
        }
    }

    /// Whether an ended OpenCode worker's worktree may go back yet:
    /// `Hold` while any session of its tree (parent and subagents)
    /// really runs - rows moving, or a turn open newer than the last
    /// look - or while that cannot be told (a worker host, an
    /// unreadable database). A mark or a stale `running` job row
    /// alone is not activity: once [`TREE_QUIET`] passes with no row
    /// movement it is `Free` again. Said once, in the task's log,
    /// when a hold starts.
    async fn tree_gate(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
        discard: bool,
    ) -> Result<bool> {
        let key = (project.clone(), task.clone());
        let Some(g) = w.current.as_ref() else {
            return Ok(false);
        };
        let Some(session) = g.agent_session.as_deref() else {
            return Ok(false);
        };
        let is_opencode = self
            .manifests
            .resolve(&g.harness)
            .is_some_and(|m| quark_harness::opencode::is_opencode(m));
        if !is_opencode {
            return Ok(false);
        }
        // A worker host (or a machine with no database configured)
        // cannot be told: do as before, no hold and no warning.
        // A database that is there but cannot be read just now
        // holds until it can be read, at most TREE_QUIET.
        let Some(db) = &self.config.opencode_db else {
            return Ok(false);
        };
        if w.assignment.host.is_some() {
            return Ok(false);
        }
        let activity = quark_harness::opencode::tree_activity(db, session);
        let now = std::time::Instant::now();
        let (hold, warn) = {
            let mut gate = self.tree_gate.lock().unwrap();
            let previous = gate.get(&key).copied();
            // The end line is the session's exit, not the cancel:
            // Quark's own stop and settle move rows after it.
            let end_ms = g.exited_at.and_then(|at| {
                at.duration_since(SystemTime::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_millis() as i64)
            });
            let (hold, next) = tree_gate_decision(
                previous,
                activity,
                now,
                end_ms,
                discard,
                self.config.tree_quiet,
            );
            match next {
                Some(state) => {
                    gate.insert(key.clone(), state);
                }
                None if hold => {
                    // A refused discard keeps no state of its own:
                    // keep an existing entry, so the quiet time of
                    // the normal path does not start again from
                    // nothing, and warn nothing here — the caller
                    // gets the refusal. Without an entry there is
                    // nothing to warn about either.
                }
                None => {
                    gate.remove(&key);
                }
            }
            if !hold {
                (false, false)
            } else if let Some(entry) = gate.get_mut(&key) {
                if entry.warned {
                    (true, false)
                } else {
                    entry.warned = true;
                    (true, true)
                }
            } else {
                (true, false)
            }
        };
        if !hold {
            return Ok(false);
        }
        if warn {
            self.record(
                project,
                task,
                SupervisorEvent::Warning {
                    generation: g.id.clone(),
                    reason: "an OpenCode session of this worker may still be running in its worktree; the worktree is kept until it is quiet".to_string(),
                    attempt: None,
                    kind: WarningKind::Launch,
                },
            )
            .await?;
        }
        Ok(true)
    }

    /// [`Self::give_back`] with the task's lock already held.
    async fn give_back_locked(
        &self,
        project: &ProjectId,
        task: &TaskId,
        discard: bool,
    ) -> Result<ReturnOutcome> {
        let key = (project.clone(), task.clone());
        self.refresh().await?;
        self.forget_host_local_work(project, task);
        let w = self.worker(project, task)?;
        let state = self.state(project, task);
        if !state.is_finished() {
            return Err(CoreError::Refused(format!(
                "task {task} is {}; cancel it or let it finish first",
                state.as_str()
            )));
        }
        if let Some(g) = w.current.clone().filter(|g| g.exited.is_none()) {
            self.stop(project, task, &g).await?;
        }
        if w.is_released() {
            return Ok(ReturnOutcome::Returned);
        }
        // Look again, right before handing the worktree to another
        // task: a session of this worker's tree may still run in it.
        if self.tree_gate(project, task, &w, discard).await? {
            if discard {
                return Err(CoreError::Refused(
                    "an OpenCode session is still running in its worktree".into(),
                ));
            }
            return Ok(ReturnOutcome::Kept {
                work: quark_core::worktree::LandedWork {
                    uncommitted: false,
                    unpushed_commits: 0,
                },
            });
        }
        let Some(wt) = w.worktree else {
            return Ok(ReturnOutcome::Returned);
        };
        let merged = state == TaskState::Done
            && self
                .ledger
                .states()
                .get(project, task)
                .is_some_and(|r| r.pull_request.is_some());
        let outcome = if discard {
            self.worktrees.discard_worktree(&wt).await
        } else if merged {
            self.worktrees.return_merged(&wt).await
        } else {
            self.worktrees.return_worktree(&wt).await
        };
        let outcome = match outcome {
            // Its lease is in no pool any more (someone returned it by
            // hand): there is nothing left to give back.
            Err(CoreError::NotFound(_)) => ReturnOutcome::Returned,
            other => other?,
        };
        if outcome != ReturnOutcome::Returned && w.released.as_ref() == Some(&outcome) {
            // Kept again, for the same work: nothing new to record.
            return Ok(outcome);
        }
        self.record(
            project,
            task,
            SupervisorEvent::Released {
                outcome: outcome.clone(),
            },
        )
        .await?;
        self.watches.lock().unwrap().remove(&key);
        Ok(outcome)
    }

    // ---- recovery and supervision ------------------------------------

    /// After a start: kill sessions no task owns any more (left by a crash
    /// between starting a session and recording it, or by a replaced
    /// generation). Sessions of current generations are adopted as they
    /// are; [`Supervisor::tick`] relaunches the ones that are gone.
    pub async fn recover(&self) -> Result<usize> {
        self.refresh().await?;
        let current: HashMap<SessionId, ()> = self
            .fleet
            .all()
            .into_iter()
            .filter_map(|w| w.current)
            .filter(|g| g.backend == self.sessions.name())
            .map(|g| (g.session, ()))
            .collect();
        let mut killed = 0;
        for s in self.sessions.list().await? {
            if s.task.is_none() || current.contains_key(&s.id) || !s.alive {
                continue;
            }
            tracing::warn!(session = %s.id.0, task = ?s.task, "killing a session no worker owns");
            match self.sessions.kill(&s.id).await {
                Ok(()) | Err(CoreError::NotFound(_)) => killed += 1,
                Err(e) => return Err(e),
            }
        }
        // Every OpenCode session Quark recorded for its local workers
        // (earlier runs of a task included) may still be marked
        // suspended after a crash, a kill or a reboot. Queue them for
        // settling in the background: the settle decides by the mark
        // itself, and a generation still running is left to its
        // supervisor. Starting must not wait for any of it.
        // Every task's host, as the fleet sees it now: a host session
        // is queued on its host (retried until the host is reachable
        // again), a local one here. A task moved since the generation
        // ran is queued on its current host; an absent id there is
        // unmarked and skipped, and the next exit queues it again.
        let hosts_by_task: HashMap<(ProjectId, TaskId), Option<HostId>> = self
            .fleet
            .all()
            .into_iter()
            .map(|w| ((w.project, w.task), w.assignment.host))
            .collect();

        let alive: HashSet<SessionId> = self
            .sessions
            .list()
            .await?
            .into_iter()
            .filter(|s| s.alive)
            .map(|s| s.id)
            .collect();
        // Sessions a live generation still holds, whatever older
        // Launched events for the same session say: a resumed worker
        // keeps its id, so an older dead terminal must not queue it.
        // "Live" is by terminal, not by the fleet's exited flag, which
        // a kill has not recorded yet.
        let live_sessions: HashSet<String> = self
            .fleet
            .all()
            .into_iter()
            .filter_map(|w| w.current)
            .filter(|g| alive.contains(&g.session))
            .filter_map(|g| g.agent_session)
            .collect();
        // The log scan runs in the background: starting must not wait
        // for it. `alive` was taken first, so a live generation's
        // session is left out whatever other (older) events say.
        let log = self.log.clone();
        let manifests = self.manifests.clone();
        let settle = self.settle.clone();
        let host_settle = self.host_settle.clone();
        let state = self.settle_state.clone();
        // Sessions proven live elsewhere survive a restart in the
        // event log: the sweep must not settle them.
        let proven_live: std::collections::HashSet<String> = self
            .fleet
            .all()
            .into_iter()
            .filter(|w| w.health().is_some_and(|u| u.reason == Self::LIVE_REASON))
            .filter_map(|w| w.current.as_ref().and_then(|g| g.agent_session.clone()))
            .collect();
        // Put a proven-live session under the hold at start too, so
        // `check_live_held` decides it like the others after a
        // restart: a task that is not recovered (in review, done or
        // cancelled) would otherwise keep its mark for good. Only
        // an ended generation: a still-running one is not held.
        for w in self.fleet.all() {
            if w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                if let Some(g) = &w.current {
                    if g.exited.is_some() {
                        if let Some(session) = &g.agent_session {
                            self.mark_live_held(&w, session, &g.id);
                        }
                    }
                }
            }
        }
        tokio::spawn(async move {
            let mut after = quark_core::Seq::ZERO;
            let mut by_generation: HashMap<String, (ProjectId, TaskId, String, SessionId, String)> =
                HashMap::new();
            let mut exits: HashMap<String, SystemTime> = HashMap::new();
            loop {
                let Ok(events) = log.read(after, BATCH).await else {
                    return;
                };
                if events.is_empty() {
                    break;
                }
                for event in &events {
                    after = event.seq;
                    let Some(task) = &event.task else {
                        continue;
                    };
                    match event.kind.0.as_str() {
                        "supervisor.launched" => {
                            if let Ok(SupervisorEvent::Launched {
                                generation,
                                agent_session: Some(session),
                                session: terminal,
                                harness,
                                ..
                            }) = event.decode::<SupervisorEvent>()
                            {
                                by_generation.insert(
                                    generation,
                                    (
                                        event.project.clone(),
                                        task.clone(),
                                        session,
                                        terminal,
                                        harness,
                                    ),
                                );
                            }
                        }
                        "supervisor.exited" => {
                            if let Ok(SupervisorEvent::Exited { generation, .. }) =
                                event.decode::<SupervisorEvent>()
                            {
                                exits
                                    .entry(generation)
                                    .and_modify(|at| *at = (*at).max(SystemTime::from(event.ts)))
                                    .or_insert_with(|| SystemTime::from(event.ts));
                            }
                        }
                        _ => {}
                    }
                }
                if events.len() < BATCH {
                    break;
                }
            }
            // Queue each recorded session once, with the end of its
            // last run as the claim deadline. Sessions of generations
            // with a live terminal are left out whatever older events
            // say (a resumed worker keeps its id).
            // The end of the last run of each session, across its
            // generations: the claim deadline for the settle.
            let mut last_exit: HashMap<String, SystemTime> = HashMap::new();
            for (generation, (_, _, session, _, _)) in &by_generation {
                if let Some(at) = exits.get(generation) {
                    last_exit
                        .entry(session.clone())
                        .and_modify(|prev| *prev = (*prev).max(*at))
                        .or_insert(*at);
                }
            }
            let mut queued: HashSet<String> = HashSet::new();
            for (_, (project, task, session, terminal, harness)) in by_generation {
                if live_sessions.contains(&session) || alive.contains(&terminal) {
                    continue;
                }
                if !manifests
                    .resolve(&harness)
                    .is_some_and(|m| quark_harness::opencode::is_opencode(m))
                {
                    continue;
                }
                if proven_live.contains(&session)
                    || state.inner.lock().unwrap().live_held.contains_key(&session)
                {
                    continue;
                }
                if queued.insert(session.clone()) {
                    // Queue on the task's current host; a task the
                    // fleet no longer knows has no host to queue on.
                    if let Some(host) = hosts_by_task.get(&(project, task)) {
                        queue_settle_state(
                            &state,
                            settle.clone(),
                            host_settle.clone(),
                            host.clone(),
                            &session,
                            last_exit.get(&session).copied(),
                        );
                    }
                }
            }
        });
        Ok(killed)
    }

    /// Watch ended generations' OpenCode sessions for a wake-up:
    /// one read-only query per database, at most once a minute.
    /// A row newer than the baseline taken once the settle has
    /// ended means the session ran again in a server Quark did
    /// not start, and is reported once through `opencode_woken`.
    async fn watch_ended_sessions(&self) {
        {
            let mut watch = self.wake_watch.lock().unwrap();
            if watch.is_some_and(|last| last.elapsed() < self.config.wake_check_every) {
                return;
            }
            *watch = Some(std::time::Instant::now());
        }
        let Some(db) = &self.config.opencode_db else {
            return;
        };
        let mut roots: Vec<(ProjectId, TaskId, String, String, Option<String>)> = Vec::new();
        for w in self.fleet.all() {
            let Some(g) = &w.current else { continue };
            if !self
                .manifests
                .resolve(&g.harness)
                .is_some_and(|m| quark_harness::opencode::is_opencode(m))
                || w.assignment.host.is_some()
                || g.exited.is_none()
            {
                continue;
            }
            let Some(session) = &g.agent_session else {
                continue;
            };
            if !w.end_watermarks.contains_key(&g.id) || w.woken_generations.contains(&g.id) {
                continue;
            }
            // Proven live in another server: PR 882 already told
            // the coordinator (`LIVE_REASON`). Do not report the
            // same case again here, and forget any baseline taken
            // before the hold, so the next one is taken only after
            // the mark has cleared and the settle has ended.
            if w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                self.wake_baselines.lock().unwrap().remove(&(
                    w.project.clone(),
                    w.task.clone(),
                    g.id.clone(),
                ));
                continue;
            }
            // A settle that ended as `Live` is evidence in its
            // own right: report at once, baseline or not. Only
            // the folded `woken_generations` (checked above)
            // dedupes: a failed record is tried again.
            if self.settle_live(session) {
                let _ = self
                    .record(
                        &w.project,
                        &w.task,
                        SupervisorEvent::OpencodeWoken {
                            generation: g.id.clone(),
                            session: session.clone(),
                            worktree: w
                                .worktree
                                .as_ref()
                                .map(|t| t.path.to_string_lossy().into_owned()),
                            since_ms: SystemTime::now()
                                .duration_since(SystemTime::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0),
                        },
                    )
                    .await;
                continue;
            }
            // Quark's own settle moves rows itself: baseline only
            // once no settle of this session is pending, active or
            // held. Forget a baseline taken earlier, so the next
            // one is taken after the settle has ended, whichever
            // way a settle comes back into the queue.
            if !self.settle_idle(session) {
                self.wake_baselines.lock().unwrap().remove(&(
                    w.project.clone(),
                    w.task.clone(),
                    g.id.clone(),
                ));
                continue;
            }
            roots.push((
                w.project.clone(),
                w.task.clone(),
                g.id.clone(),
                session.clone(),
                w.worktree
                    .as_ref()
                    .map(|t| t.path.to_string_lossy().into_owned()),
            ));
        }
        if roots.is_empty() {
            return;
        }
        let ids: Vec<String> = roots.iter().map(|r| r.3.clone()).collect();
        let db = db.clone();
        let Some(activities) = tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            quark_harness::opencode::tree_activity_many(&db, &refs)
        })
        .await
        .ok()
        .flatten() else {
            return;
        };
        for (root, activity) in activities {
            let Some((project, task, generation, _session, worktree)) =
                roots.iter().find(|r| r.3 == root).cloned()
            else {
                continue;
            };
            let Some(newest) = activity.newest_ms else {
                continue;
            };
            let key = (project.clone(), task.clone(), generation.clone());
            let over_baseline = {
                let baselines = self.wake_baselines.lock().unwrap();
                match baselines.get(&key).copied() {
                    None => false,
                    Some(base) => newest > base,
                }
            };
            if over_baseline {
                if self
                    .record(
                        &project,
                        &task,
                        SupervisorEvent::OpencodeWoken {
                            generation: generation.clone(),
                            session: root.clone(),
                            worktree,
                            since_ms: newest,
                        },
                    )
                    .await
                    .is_ok()
                {
                    self.wake_baselines.lock().unwrap().insert(key, newest);
                }
            } else {
                // No baseline yet: take one, report nothing.
                let mut baselines = self.wake_baselines.lock().unwrap();
                baselines.entry(key).or_insert(newest);
            }
        }
    }

    /// Whether a settle of `session` ended as `Live`.
    fn settle_live(&self, session: &str) -> bool {
        self.settle_state
            .inner
            .lock()
            .is_ok_and(|inner| inner.live_seen.contains(session))
    }

    /// Whether no settle of `session` is pending, active or held.
    /// A held session (`held` or `live_held`) is not settled yet:
    /// its settle is refused or dropped until the hold is
    /// released, and the settle queued then moves its rows.
    fn settle_idle(&self, session: &str) -> bool {
        let Ok(inner) = self.settle_state.inner.lock() else {
            return false;
        };
        !inner.pending.iter().any(|e| e.session == session)
            && inner
                .active
                .as_ref()
                .is_none_or(|(active, _)| active != session)
            && !inner.held.contains(session)
            && !inner.live_held.contains_key(session)
    }

    /// One supervision pass. Safe to call at any time and after a crash.
    ///
    /// 1. Read each live worker's status file into the log.
    /// 2. Turn new worker messages into task transitions.
    /// 3. Finish spawns a crash interrupted.
    /// 4. Notice ended sessions: relaunch an active task's worker (up to
    ///    [`Config::max_recoveries`] times in a row), else fail the task. A
    ///    non-zero exit within [`Config::fast_exit_after`] of launch, or
    ///    the same screen twice in a row, fails at once instead of
    ///    relaunching into the same start-up problem.
    /// 5. Deliver steering messages that are still waiting.
    /// 6. Ask stalled workers to carry on ([`crate::stall`]).
    /// 7. Report workers that have shown no activity for
    ///    [`Config::stale_after`].
    /// 8. Watch ended generations' OpenCode sessions once a minute,
    ///    with one read-only query per database. A row newer than the
    ///    baseline taken once the settle has ended or given up means
    ///    the session ran again in a server Quark did not start. It is
    ///    reported once per generation through the `opencode_woken`
    ///    event, which wakes the coordinator; nothing is stopped.
    ///    Host generations are not watched here (their relay has no
    ///    such query yet); the worktree gate keeps theirs.
    pub async fn tick(&self) -> Result<Tick> {
        let mut t = Tick::default();
        self.note_clock();
        self.refresh().await?;
        self.sweep_unused_resume_jobs();
        let sessions: HashMap<SessionId, SessionInfo> = self
            .sessions
            .list()
            .await?
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        self.poll_status_files().await;
        t.transitions = self.handle_messages().await?;

        self.free_ended(&sessions).await;

        for w in self.fleet.all() {
            let key = (w.project.clone(), w.task.clone());
            // A task someone is changing right now is looked at next time.
            let Ok(_guard) = self.task_lock(&key).try_lock_owned() else {
                continue;
            };
            if let Err(e) = self.supervise(&key, &sessions, &mut t).await {
                tracing::warn!(project = %key.0, task = %key.1, error = %e, "supervising task");
            }
        }
        // Sessions held against settling end here too, whatever the
        // task's state: a task that is not recovered would otherwise
        // hold its mark for ever.
        if let Err(e) = self.check_live_held().await {
            tracing::warn!(error = %e, "checking held OpenCode sessions");
        }
        // Background jobs finished since the last pass report here,
        // so a pass's counts mean what they meant before jobs ran:
        // a worker actually launched, not a job merely started.
        let (recovered, woken) = std::mem::take(&mut *self.pending_counts.lock().unwrap());
        t.recovered += recovered.len();
        t.recovered_tasks.extend(recovered);
        t.woken += woken;
        self.watch_ended_sessions().await;
        Ok(t)
    }

    /// Kill every ended worker session that no running generation still
    /// has to read its exit from. The backend keeps an ended session, with
    /// its terminal, until it is killed, so one left behind holds a
    /// pseudo-terminal open for as long as the backend runs.
    async fn free_ended(&self, sessions: &HashMap<SessionId, SessionInfo>) {
        let pending: HashSet<SessionId> = self
            .fleet
            .all()
            .into_iter()
            .filter_map(|w| w.current)
            .filter(|g| g.exited.is_none() && g.backend == self.sessions.name())
            .map(|g| g.session)
            .collect();
        for s in sessions.values() {
            if s.alive || s.task.is_none() || pending.contains(&s.id) {
                continue;
            }
            match self.sessions.kill(&s.id).await {
                Ok(()) | Err(CoreError::NotFound(_)) => {}
                Err(e) => {
                    tracing::warn!(session = %s.id.0, error = %e, "freeing an ended session failed")
                }
            }
        }
    }

    /// Run [`Supervisor::tick`] every `every` until the task is aborted.
    pub async fn run(self: Arc<Self>, every: Duration) {
        let mut timer = tokio::time::interval(every);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            timer.tick().await;
            match self.tick().await {
                Ok(t) => {
                    if !t.recovered_tasks.is_empty() {
                        if let Some(hook) = &self.recovered_hook {
                            hook(&t.recovered_tasks);
                        }
                    }
                    if t != Tick::default() {
                        tracing::debug!(?t, "supervision pass");
                    }
                }
                Err(e) => tracing::warn!(error = %e, "supervision pass failed"),
            }
        }
    }

    /// The fleet check's record of when a worker showed no sign of
    /// life, only while it is past the limit and still the same
    /// generation; `None` otherwise.
    pub fn no_sign_of_life(&self, project: &ProjectId, task: &TaskId) -> Option<SystemTime> {
        let generation = self
            .worker(project, task)
            .ok()
            .and_then(|w| w.current.map(|g| g.id))?;
        self.no_sign_of_life
            .lock()
            .unwrap()
            .get(&(project.clone(), task.clone()))
            .filter(|(_, g)| *g == generation)
            .map(|(at, _)| *at)
    }

    /// Record (or drop, with `None`) the fleet check's no-sign-of-life
    /// time for a task. The fleet check alone decides: it asks about
    /// a running command, the API read must not. A time already set
    /// is kept: the first one is the standstill's start, and
    /// recomputing it each sweep would write a task event for ever.
    pub fn set_no_sign_of_life(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
        since: Option<SystemTime>,
    ) {
        let mut map = self.no_sign_of_life.lock().unwrap();
        match since {
            Some(s) => {
                let key = (project.clone(), task.clone());
                // Keep the first value of this generation.
                if map.get(&key).is_none_or(|(_, g)| g != generation) {
                    map.insert(key, (s, generation.to_string()));
                }
            }
            None => {
                map.remove(&(project.clone(), task.clone()));
            }
        }
    }

    /// Drop the no-sign-of-life time at the first sign of life
    /// (a report, a signal, a screen change) or a new generation.
    fn drop_no_sign_of_life(&self, key: &Key) {
        self.no_sign_of_life.lock().unwrap().remove(key);
    }

    /// Test hook: pretend the worker has been quiet for `ago`,
    /// so fleet-check tests need no sleeps. Only moves the
    /// watch's activity clock; the screen hash is unchanged.
    #[doc(hidden)]
    pub fn backdate_watch_activity(&self, project: &ProjectId, task: &TaskId, ago: Duration) {
        if let Some(w) = self
            .watches
            .lock()
            .unwrap()
            .get_mut(&(project.clone(), task.clone()))
        {
            w.active_at = Instant::now() - ago;
        }
        // The working-steer branch caps idle at the steer's read
        // time, so backdate that (and the turn signal) too.
        self.fleet.backdate_read_times(project, task, ago);
    }

    /// Every running worker of a current generation with how long it has
    /// been quiet. A worker the supervisor has not watched yet (a daemon
    /// that just started) counts from when it first was.
    pub fn quiet_workers(&self) -> Vec<Quiet> {
        let states = self.ledger.states();
        let watches = self.watches.lock().unwrap();
        let mut out: Vec<Quiet> = self
            .fleet
            .all()
            .into_iter()
            .filter_map(|w| {
                let g = w.current.as_ref().filter(|g| g.exited.is_none())?;
                let record = states.get(&w.project, &w.task)?;
                // The one condition for a waiting worker to count
                // as quiet, shared with the screen refresh in
                // `note_working_screen` (quark-0zm): an in-review
                // or on-a-decision worker with nothing to do is
                // waiting, not quiet.
                if matches!(record.state, TaskState::InReview | TaskState::NeedsDecision)
                    && !w.review_quiet(record.state)
                {
                    return None;
                }
                // One working on a steer counts from its last
                // activity, as a running worker does, but never from
                // before the busy signal that started the turn. One in
                // a turn whose newest report is `working` after a
                // `done`, and one with a delivered message it never
                // reacted to, also count: both have a round open.
                // How long since `at`, when it can be told.
                let since = |at: Option<SystemTime>| {
                    at.and_then(|at| std::time::SystemTime::now().duration_since(at).ok())
                };
                let watch_idle = || {
                    watches
                        .get(&(w.project.clone(), w.task.clone()))
                        .filter(|x| x.generation == g.id)
                        .map(|x| x.active_at.elapsed())
                };
                let (last_signal, unanswered, last_sign_of_life) = quiet_shared(&w, g);
                let (idle, stopped_mid, round_open) = match record.state {
                    TaskState::Running => (watch_idle()?, false, false),
                    TaskState::InReview | TaskState::NeedsDecision => {
                        if w.stopped_mid() {
                            // Stopped in the middle of a new round: quiet
                            // from its last activity, like a running one.
                            (watch_idle()?, true, false)
                        } else if w.stopped_read() {
                            // Read a message, then ended its turn
                            // without a report: in NeedsDecision
                            // too, not only InReview, so the fleet
                            // check can nudge and wake it.
                            (watch_idle()?, false, true)
                        } else if record.state == TaskState::InReview
                            && g.in_turn
                            && w.working_after_done()
                        {
                            // The watch is refreshed when a
                            // message is handled, so a report
                            // just now is already activity.
                            (watch_idle()?, false, true)
                        } else if record.state == TaskState::InReview
                            && w.unanswered_unread().is_some()
                        {
                            // Count from the later of the last
                            // activity and the delivery: a woken
                            // worker sent a message it never
                            // started a turn on is quiet from
                            // the delivery. Through the
                            // background gate like the other
                            // open-round case.
                            let mut idle = watch_idle()?;
                            if let Some(since_delivery) =
                                since(w.unanswered_unread().and_then(|steer| steer.delivered_at))
                            {
                                idle = idle.min(since_delivery);
                            }
                            (idle, false, true)
                        } else if record.state == TaskState::InReview && w.working_steer().is_some()
                        {
                            let steer = w.working_steer()?;
                            let since_active = watch_idle()?;
                            let since_read = since(steer.read_at)?;
                            (since_active.min(since_read), false, false)
                        } else if record.state == TaskState::InReview && w.round_open() {
                            // Any open round in review no earlier
                            // branch took: a message from an
                            // earlier generation (a resumed
                            // worker, which keeps a steer it
                            // already read) whose turn ended or
                            // never started, or any other
                            // unanswered message. Without this
                            // the check_park gate would hold it
                            // for ever and nobody would be told.
                            // Quiet from its last activity.
                            (watch_idle()?, false, true)
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                };
                // The review texts (read round, nudged, stopped
                // read) apply only in review or on a decision:
                // a Running worker that read a message is working
                // on it, exactly as before this change.
                let review = matches!(record.state, TaskState::InReview | TaskState::NeedsDecision);
                Some(Quiet {
                    project: w.project.clone(),
                    task: w.task.clone(),
                    generation: g.id.clone(),
                    idle,
                    stopped_mid,
                    round_open,
                    read_round: review && w.read_unanswered_round(),
                    read_round_nudged: review && w.read_round_nudged(),
                    stopped_read: review && w.stopped_read(),
                    read_message: if review {
                        w.read_unanswered_steer()
                            .map(|s| s.text.lines().next().unwrap_or("").trim().to_string())
                    } else {
                        None
                    },
                    last_report: w.last_report().cloned(),
                    last_signal,
                    unanswered,
                    last_sign_of_life,
                    background: None,
                    screen_hash: watches
                        .get(&(w.project.clone(), w.task.clone()))
                        .filter(|x| x.generation == g.id && x.seen_screen)
                        .map(|x| x.screen),
                    last_screen_change: watches
                        .get(&(w.project.clone(), w.task.clone()))
                        .filter(|x| x.generation == g.id)
                        .and_then(|x| x.screen_changed_at),
                })
            })
            .collect();
        out.sort_by(|a, b| (&a.project, &a.task).cmp(&(&b.project, &b.task)));
        out
    }

    /// Live workers in review or on a decision with no open round
    /// that have been idle past `background_limit`: the fleet check
    /// asks whether a background command still runs for these, so a
    /// waiting worker is not parked silently with a command alive.
    /// `Quiet` with `stopped_mid` and `round_open` false; `idle` is
    /// the watch's, so callers compare it with the limit themselves.
    pub fn background_waiting(&self) -> Vec<Quiet> {
        let states = self.ledger.states();
        let watches = self.watches.lock().unwrap();
        let mut out: Vec<Quiet> = self
            .fleet
            .all()
            .into_iter()
            .filter_map(|w| {
                let g = w.current.as_ref().filter(|g| g.exited.is_none())?;
                let record = states.get(&w.project, &w.task)?;
                if !matches!(record.state, TaskState::InReview | TaskState::NeedsDecision)
                    || w.round_open()
                    || w.parked_since().is_some()
                {
                    return None;
                }
                let idle = watches
                    .get(&(w.project.clone(), w.task.clone()))
                    .filter(|x| x.generation == g.id)
                    .map(|x| x.active_at.elapsed())?;
                let (last_signal, unanswered, last_sign_of_life) = quiet_shared(&w, g);
                Some(Quiet {
                    project: w.project.clone(),
                    task: w.task.clone(),
                    generation: g.id.clone(),
                    idle,
                    stopped_mid: false,
                    round_open: false,
                    read_round: false,
                    read_round_nudged: false,
                    stopped_read: false,
                    read_message: None,
                    last_report: w.last_report().cloned(),
                    last_signal,
                    unanswered,
                    last_sign_of_life,
                    background: None,
                    screen_hash: watches
                        .get(&(w.project.clone(), w.task.clone()))
                        .filter(|x| x.generation == g.id && x.seen_screen)
                        .map(|x| x.screen),
                    last_screen_change: watches
                        .get(&(w.project.clone(), w.task.clone()))
                        .filter(|x| x.generation == g.id)
                        .and_then(|x| x.screen_changed_at),
                })
            })
            .collect();
        out.sort_by(|a, b| (&a.project, &a.task).cmp(&(&b.project, &b.task)));
        out
    }

    /// Whether a background command may still be running for the
    /// task's current generation. Only OpenCode has a reliable signal
    /// (its `job` table and, locally, a still-running foreground
    /// tool part, through the host's relay for jobs only: an older
    /// relay's `None` proves no background job, not that no
    /// foreground command runs, so a host answer of `None` is kept
    /// as-is and callers treat the gate as today's); every
    /// other harness is [`BackgroundState::Unknown`] — there is no
    /// signal to read, and a live child process is not proof the
    /// agent is waiting on a command rather than sitting at its
    /// prompt. An older relay, a missing database or an unreadable
    /// one is `Unknown` too: never "nothing runs".
    pub async fn background_state(&self, project: &ProjectId, task: &TaskId) -> BackgroundState {
        let key = (project.clone(), task.clone());
        {
            let cache = self.background_cache.lock().unwrap();
            if let Some((state, at)) = cache.get(&key) {
                if at.elapsed() < self.config.background_cache {
                    return *state;
                }
            }
        }
        let state = self.background_state_uncached(project, task).await;
        self.background_cache
            .lock()
            .unwrap()
            .insert(key, (state, Instant::now()));
        state
    }

    async fn background_state_uncached(
        &self,
        project: &ProjectId,
        task: &TaskId,
    ) -> BackgroundState {
        let Ok(w) = self.worker(project, task) else {
            return BackgroundState::Unknown;
        };
        let Some(g) = w.current.as_ref().filter(|g| g.exited.is_none()) else {
            return BackgroundState::None;
        };
        let Some(m) = self.manifests.resolve(&g.harness) else {
            return BackgroundState::Unknown;
        };
        if !quark_harness::opencode::is_opencode(m) {
            return BackgroundState::Unknown;
        }
        let Some(session) = g.agent_session.as_deref() else {
            return BackgroundState::Unknown;
        };
        let since_ms = g
            .started_at
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        match &w.assignment.host {
            None => match &self.config.opencode_db {
                Some(db) => {
                    // A foreground tool still running in a live turn
                    // counts the same as a background job. Only asked
                    // while in a turn: a part left over from a crashed
                    // generation is not proof of anything.
                    let jobs = quark_harness::opencode::running_jobs(db, session, since_ms);
                    if matches!(jobs, quark_harness::opencode::BackgroundJobs::Running) {
                        return BackgroundState::Running;
                    }
                    // A running part proves nothing once the
                    // generation's own server is known gone.
                    let server_gone = self
                        .watch_snapshot(&(project.clone(), task.clone(), session.to_string()))
                        .await
                        .is_some_and(|w| w.gone_since_ms.is_some());
                    // A tool waiting on a permission request is
                    // waiting on a person, not running a command:
                    // with one open (or a prompt on the screen),
                    // a running part does not count.
                    let prompt_open = self
                        .watches
                        .lock()
                        .unwrap()
                        .get(&(project.clone(), task.clone()))
                        .filter(|x| x.generation == g.id)
                        .is_some_and(|x| x.prompt.is_some());
                    if g.in_turn
                        && !server_gone
                        && !prompt_open
                        && !self.has_open_permission(project, task)
                    {
                        let fg =
                            quark_harness::opencode::foreground_tool_running(db, session, since_ms);
                        if matches!(fg, quark_harness::opencode::BackgroundJobs::Running) {
                            return BackgroundState::Running;
                        }
                        // A readable database with no job and no
                        // running tool part: nothing runs. An
                        // unreadable one stays Unknown.
                        if matches!(fg, quark_harness::opencode::BackgroundJobs::Unknown)
                            && matches!(jobs, quark_harness::opencode::BackgroundJobs::None)
                        {
                            return BackgroundState::Unknown;
                        }
                    }
                    jobs.into()
                }
                None => BackgroundState::Unknown,
            },
            Some(host) => match self.hosts.as_ref().and_then(|h| h.connected(host)) {
                Some(place) => match place.opencode_running_jobs(session, since_ms).await {
                    Ok(Some(jobs)) => jobs.into(),
                    // Older relay, or the check did not run: cannot tell.
                    _ => BackgroundState::Unknown,
                },
                None => BackgroundState::Unknown,
            },
        }
    }

    /// The running background command for the current generation,
    /// redacted and on one line, for telling a woken worker. Only
    /// OpenCode's local database can say; the raw command never
    /// reaches a log or an event.
    async fn background_job_text(&self, project: &ProjectId, task: &TaskId) -> Option<String> {
        let w = self.worker(project, task).ok()?;
        let g = w.current.as_ref().filter(|g| g.exited.is_none())?;
        if w.assignment.host.is_some() {
            return None;
        }
        let session = g.agent_session.as_deref()?;
        let since_ms = g
            .started_at
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let (kind, title) = quark_harness::opencode::running_job_detail(
            self.config.opencode_db.as_ref()?,
            session,
            since_ms,
        )?;
        let raw = title.filter(|t| !t.trim().is_empty()).unwrap_or(kind);
        let redacted: String = quark_redact::redact(&raw)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(120)
            .collect();
        (!redacted.is_empty()).then_some(redacted)
    }

    /// Record that the fleet check woke the coordinator about a worker
    /// that stopped in the middle of a new round: parking may go
    /// ahead once it has. Recorded, so a restart keeps the gate.
    pub async fn record_mid_round_woken(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
    ) -> Result<()> {
        self.record(
            project,
            task,
            SupervisorEvent::MidRoundWoken {
                generation: generation.to_string(),
            },
        )
        .await
    }

    /// The newest fleet-check wake per task that still covers the
    /// current generation: a `coordinator.requested` by the fleet
    /// check, naming the current generation, after which the worker
    /// showed no sign of life and no new message was delivered.
    /// Read by kind, so a long log costs one indexed scan. The
    /// fleet check seeds its once-per-standstill memory from
    /// this; older wakes and wakes followed by a sign of life do
    /// not silence a new standstill.
    pub async fn fleet_check_wakes(&self) -> Vec<FleetWakeRecord> {
        let mut newest: std::collections::HashMap<(ProjectId, TaskId), (Seq, FleetWakeRecord)> =
            std::collections::HashMap::new();
        let mut after = Seq::ZERO;
        loop {
            let Ok(events) = self
                .log
                .read_kind("coordinator.requested", after, BATCH)
                .await
            else {
                break;
            };
            if events.is_empty() {
                break;
            }
            for e in events {
                after = e.seq;
                let Some(task) = &e.task else { continue };
                if e.payload.get("by").and_then(serde_json::Value::as_str)
                    != Some("the fleet check")
                {
                    continue;
                }
                let Some(generation) = e
                    .payload
                    .get("generation")
                    .and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                let at = SystemTime::UNIX_EPOCH
                    + Duration::from_secs(e.ts.unix_timestamp().max(0) as u64)
                    + Duration::from_nanos(e.ts.nanosecond() as u64);
                newest.insert(
                    (e.project.clone(), task.clone()),
                    (
                        e.seq,
                        FleetWakeRecord {
                            project: e.project.clone(),
                            task: task.clone(),
                            generation: generation.to_string(),
                            at,
                            screen: e
                                .payload
                                .get("screen")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                            nudged_at: None,
                        },
                    ),
                );
            }
        }
        let mut out = Vec::new();
        for ((project, task), (_, wake)) in newest {
            let Ok(w) = self.worker(&project, &task) else {
                continue;
            };
            let Some(g) = w.current.as_ref().filter(|g| g.exited.is_none()) else {
                continue;
            };
            if g.id != wake.generation {
                continue;
            }
            let sign_of_life_after = |at: SystemTime| {
                w.last_report().is_some_and(|r| r.at > at)
                    || g.last_turn_at.is_some_and(|t| t > at)
                    || w.steers.iter().any(|s| {
                        s.read_at.is_some_and(|t| t > at) || s.answered_at.is_some_and(|t| t > at)
                    })
            };
            let delivered_after = w.steers.iter().any(|s| {
                !s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
                    && s.delivered_at.is_some_and(|t| t > wake.at)
            });
            if !sign_of_life_after(wake.at) && !delivered_after {
                let mut wake = wake;
                // The newest fleet-check nudge delivered to this
                // generation, so a seeded wake can name the real
                // nudge instead of claiming one that never happened.
                wake.nudged_at = w
                    .steers
                    .iter()
                    .filter(|s| {
                        s.delivered_to.as_deref() == Some(g.id.as_str())
                            && s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
                    })
                    .filter_map(|s| s.delivered_at)
                    .max();
                out.push(wake);
            }
        }
        out
    }

    /// Whether the task's worktree (on this machine) has uncommitted
    /// changes, when it can be told cheaply. `None` for a worker host,
    /// a missing worktree, or a git that does not answer.
    pub async fn worktree_uncommitted(&self, project: &ProjectId, task: &TaskId) -> Option<bool> {
        let w = self.worker(project, task).ok()?;
        let wt = w.worktree.as_ref()?;
        if w.assignment.host.is_some() {
            return None;
        }
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(&wt.path)
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        out.status.success().then_some(!out.stdout.is_empty())
    }

    /// The worker's visible screen as plain text.
    pub async fn screen(&self, project: &ProjectId, task: &TaskId) -> Result<String> {
        let g = self.live(project, task)?;
        let snap = self.sessions.snapshot(&g.session).await?;
        Ok(ready::viewport(&snap))
    }

    /// Steer a quiet worker with `text`, unless its screen shows a dialog
    /// or a numbered menu: there typed text and Enter could pick an option
    /// for it, so the caller gets the screen instead.
    pub async fn nudge(&self, project: &ProjectId, task: &TaskId, text: &str) -> Result<Nudge> {
        let g = self.live(project, task)?;
        let key = (project.clone(), task.clone());
        // A nudge is skipped, not waited on, when a question is open
        // or the screen cannot be read.
        if self.typing_block(&key, &g).await.is_some() {
            let screen = self
                .sessions
                .snapshot(&g.session)
                .await
                .map(|s| ready::viewport(&s))
                .unwrap_or_default();
            return Ok(Nudge::Dialog(screen));
        }
        let snap = self.sessions.snapshot(&g.session).await?;
        let screen = ready::viewport(&snap);
        let dialog = self.manifests.resolve(&g.harness).is_some_and(|m| {
            let raw = String::from_utf8_lossy(&snap.bytes);
            matches!(
                ready::judge(m, &snap, &raw),
                ready::Screen::Answer(_) | ready::Screen::Busy
            )
        });
        if dialog || ready::shows_menu(&screen) {
            return Ok(Nudge::Dialog(screen));
        }
        self.steer(project, task, text, None).await.map(Nudge::Sent)
    }

    // ---- health --------------------------------------------------------

    /// The task's worker cannot work until a person acts: its agent's
    /// sign-in was refused (`reason` says how). The worker is marked
    /// unhealthy, and a running or paused task is blocked with the reason,
    /// which wakes the coordinator. An error the agent wrote (`written_at`) before the
    /// current worker started belongs to an earlier one and is ignored.
    /// Returns whether anything was recorded.
    pub async fn mark_unhealthy(
        &self,
        project: &ProjectId,
        task: &TaskId,
        reason: &str,
        written_at: Option<SystemTime>,
    ) -> Result<bool> {
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let w = self.worker(project, task)?;
        let Some(g) = w.current.clone().filter(|g| g.exited.is_none()) else {
            return Ok(false);
        };
        if let (Some(written), Some(started)) = (written_at, g.started_at) {
            if written < started {
                return Ok(false);
            }
        }
        if w.health().is_some_and(|u| u.reason == reason) {
            return Ok(false);
        }
        self.unhealthy_locked(project, task, &g, reason).await?;
        Ok(true)
    }

    /// Record the worker of `g` unhealthy for `reason` and block its task.
    /// The caller holds the task's lock.
    async fn unhealthy_locked(
        &self,
        project: &ProjectId,
        task: &TaskId,
        g: &Generation,
        reason: &str,
    ) -> Result<()> {
        self.record(
            project,
            task,
            SupervisorEvent::Unhealthy {
                generation: g.id.clone(),
                reason: reason.to_string(),
            },
        )
        .await?;
        let state = self.state(project, task);
        if state == TaskState::Paused {
            // A paused worker waits for something to clear by itself; this
            // will not, so it is blocked instead.
            self.transition(project, task, TaskEvent::Resumed).await?;
        }
        if matches!(
            state,
            TaskState::Running | TaskState::NeedsDecision | TaskState::Paused
        ) {
            self.transition(
                project,
                task,
                TaskEvent::Blocked {
                    reason: reason.to_string(),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// The task's unhealthy worker is working again (someone signed its
    /// agent in and it carried on): it is marked healthy, and a task its
    /// ill health blocked resumes. Returns whether anything was recorded.
    pub async fn mark_healthy(&self, project: &ProjectId, task: &TaskId) -> Result<bool> {
        // Most calls find nothing to do; skip the lock for those.
        if !self
            .fleet
            .get(project, task)
            .is_some_and(|w| w.health().is_some())
        {
            return Ok(false);
        }
        let key = (project.clone(), task.clone());
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        let w = self.worker(project, task)?;
        let Some(u) = w.health().cloned() else {
            return Ok(false);
        };
        self.healthy_locked(project, task, &u.generation).await?;
        Ok(true)
    }

    /// Record the worker of `generation` healthy again and resume a task
    /// its ill health blocked. The caller holds the task's lock.
    async fn healthy_locked(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
    ) -> Result<()> {
        self.record(
            project,
            task,
            SupervisorEvent::Healthy {
                generation: generation.to_string(),
            },
        )
        .await?;
        if self.state(project, task) == TaskState::Blocked {
            self.transition(project, task, TaskEvent::Resumed).await?;
        }
        Ok(())
    }

    async fn poll_status_files(&self) {
        let workers: Vec<(Key, Generation, Option<HostId>, Option<PathBuf>)> = self
            .fleet
            .all()
            .into_iter()
            .filter_map(|w| {
                let repo = w.worktree.as_ref().map(|t| t.repo.clone());
                Some(((w.project, w.task), w.current?, w.assignment.host, repo))
            })
            .collect();
        for (key, g, host, repo) in workers {
            self.poll_status_file(&key, &g, host, repo).await;
        }
    }

    /// The status file as it stands now, for a delivery's mark: this
    /// machine's file from the watch, a worker host's through its place.
    /// `None` when it cannot be read, which leaves the delivery to the
    /// sequence guard alone.
    async fn status_mark(
        &self,
        key: &Key,
        g: &Generation,
        host: Option<HostId>,
    ) -> Option<quark_core::worker::StatusMark> {
        match host {
            None => {
                let mut watches = self.watches.lock().unwrap();
                watches
                    .get_mut(key)
                    .filter(|w| w.generation == g.id)
                    .and_then(|w| w.status.mark())
            }
            Some(h) => {
                let place = self.hosts.as_ref().and_then(|w| w.connected(&h))?;
                let mut mark = place.file_mark(&g.status_file()).await.ok().flatten()?;
                // The host's mark carries no epoch of its own: base it
                // on the reader's, or lines from a file cut and polled
                // earlier look newer than the mark. A file shorter
                // than the cursor was cut before this mark: adopt it.
                // A file shorter than the cursor was cut before this
                // mark: adopt it through the reader, which counts a
                // cut only once. Otherwise the mark takes the
                // reader's epoch as it stands.
                let cut = self
                    .watches
                    .lock()
                    .unwrap()
                    .get(key)
                    .filter(|w| w.generation == g.id)
                    .map(|w| mark.len < w.status.offset())
                    .unwrap_or(false);
                if cut {
                    let mut watches = self.watches.lock().unwrap();
                    if let Some(w) = watches.get_mut(key).filter(|w| w.generation == g.id) {
                        mark.epoch = w.status.adopt_cut(mark.len);
                    }
                } else {
                    mark.epoch = self
                        .watches
                        .lock()
                        .unwrap()
                        .get(key)
                        .filter(|w| w.generation == g.id)
                        .map(|w| w.status.epoch())
                        .unwrap_or(0);
                }
                Some(mark)
            }
        }
    }

    /// Poll one worker's status file, recording every complete line past
    /// its cursor and remembering the new offset.
    /// Whether the status file was actually read: a host that is
    /// not connected or a read that failed returns `false`, so no
    /// end line is drawn from an old offset.
    async fn poll_status_file(
        &self,
        key: &Key,
        g: &Generation,
        host: Option<HostId>,
        repo: Option<PathBuf>,
    ) -> bool {
        // The current-generation check runs under the `watches` lock,
        // right before the entry is replaced: a launch recorded
        // between a check made outside the lock and the lock itself
        // (by a delivery running beside this pass) would let the old
        // record come back over the new generation's watch, losing
        // its idle clock, prompt and stall count. Lock order is
        // `watches`, then the fleet, as in `quiet_workers`.
        let mut status = {
            let mut watches = self.watches.lock().unwrap();
            let current = self
                .fleet
                .get(&key.0, &key.1)
                .and_then(|w| w.current)
                .is_some_and(|c| c.id == g.id);
            match watches.get_mut(key) {
                Some(w) if w.generation == g.id => w.status.clone(),
                Some(w)
                    if current
                        && !self.pending_watches.lock().unwrap().contains(&(
                            key.0.clone(),
                            key.1.clone(),
                            w.generation.clone(),
                        )) =>
                {
                    *w = Watch::new(&key.1, &g.id, &g.dir, repo.as_deref());
                    w.status.clone()
                }
                Some(_) => {
                    // Stale caller: read this generation's file into
                    // a throwaway reader, so a last line written
                    // after its last poll is still recorded as it
                    // was before, but the stored watch (the current
                    // generation's) is not put back.
                    fresh_status(&key.1, &g.id, &g.dir, repo.as_deref())
                }
                None if current => {
                    let watch = Watch::new(&key.1, &g.id, &g.dir, repo.as_deref());
                    let status = watch.status.clone();
                    watches.insert(key.clone(), watch);
                    status
                }
                None => fresh_status(&key.1, &g.id, &g.dir, repo.as_deref()),
            }
        };
        let before = status.offset();
        // A worker on a worker host writes its status file there.
        let polled = match &host {
            None => status.poll(&self.recorder).await,
            Some(h) => {
                let Some(place) = self.hosts.as_ref().and_then(|w| w.connected(h)) else {
                    return false;
                };
                match place.read_from_marked(status.path(), before).await {
                    Ok(read) => status.poll_read(read, &self.recorder).await,
                    Err(e) => Err(e),
                }
            }
        };
        let read = polled.is_ok();
        if !read {
            if let Err(e) = polled {
                tracing::warn!(task = %key.1, error = %e, "reading status file");
            }
        }
        if let Some(w) = self.watches.lock().unwrap().get_mut(key) {
            if w.generation == g.id {
                if status.offset() != before {
                    w.active_at = Instant::now();
                    w.stale_reported = false;
                    self.drop_no_sign_of_life(key);
                }
                w.status = status;
            }
        }
        // The end was recorded while quarkd was down: this first read
        // after its start is the read, and its length is the line.
        if read
            && self.state(&key.0, &key.1).is_finished()
            && self
                .fleet
                .get(&key.0, &key.1)
                .is_none_or(|w| !w.end_watermarks.contains_key(&g.id))
        {
            {
                let mark = self.status_mark(key, g, host).await;
                let _ = self
                    .record(
                        &key.0,
                        &key.1,
                        SupervisorEvent::EndWatermark {
                            generation: g.id.clone(),
                            mark,
                        },
                    )
                    .await;
            }
        }
        read
    }

    /// Turn worker messages logged since the last pass into task
    /// transitions, then record how far it got.
    async fn handle_messages(&self) -> Result<usize> {
        let mut at = self.handling.lock().await;
        *at = (*at).max(self.fleet.handled_through());
        let mut n = 0;
        let mut through = None;
        loop {
            let events = self.log.read(*at, BATCH).await?;
            let Some(last) = events.last().map(|e| e.seq) else {
                break;
            };
            for e in events.iter().filter(|e| is_worker_message(e)) {
                let Ok(env) = e.decode::<WorkerEnvelope>() else {
                    continue;
                };
                n += self.handle_message(&e.project, &env).await;
                through = Some(e.seq);
            }
            *at = last;
        }
        if let Some(through) = through {
            let event = NewEvent::new(
                self.config.host.clone(),
                ProjectId::engine(),
                None,
                SupervisorEvent::Handled { through }.kind(),
                serde_json::to_value(SupervisorEvent::Handled { through })
                    .map_err(|e| CoreError::Invalid(e.to_string()))?,
            );
            self.log.append(event).await?;
            replay(self.log.as_ref(), &self.fleet, BATCH).await?;
        }
        Ok(n)
    }

    /// Copies the file an `artifact` line names while the worktree is still
    /// the task's: a `done` right after it can give the worktree back in
    /// this same pass, before the line is published. A failure is only
    /// logged; publishing reads the file again and reports what is wrong.
    async fn keep_artifact(&self, w: &Worker, message: &quark_core::WorkerMessage) {
        let quark_core::WorkerMessage::Artifact { path, .. } = message else {
            return;
        };
        let (Some(sink), Some(wt)) = (&self.artifacts, &w.worktree) else {
            return;
        };
        if w.is_released() {
            return;
        }
        let host = w.assignment.host.as_ref();
        let keep = sink.keep(&w.project, &w.task, host, &wt.path, path);
        let err = match tokio::time::timeout(KEEP_ARTIFACT_WAIT, keep).await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(_) => "timed out".into(),
        };
        tracing::warn!(task = %w.task, %path, error = %err, "artifact file not kept");
    }

    /// `message` with the pull requests it gives by number added, once the
    /// forge confirms them: one from the task's own branch or commits, or
    /// any that exists when a `done` presents it as its result
    /// ([`pull_requests::claims_in`]). When none of a `done`'s holds up and
    /// the task has no pull request yet, its branches are asked about
    /// instead, so it does not finish with its pull request untracked.
    async fn confirm_pull_requests(
        &self,
        w: &Worker,
        record: &TaskRecord,
        message: &WorkerMessage,
    ) -> WorkerMessage {
        let (Some(lookup), Some(wt)) = (&self.lookup, &w.worktree) else {
            return message.clone();
        };
        let has_claim = |repo: &str| !pull_requests::claims_in(message, repo).1.is_empty();
        // git is only asked about the repo when there may be a number.
        let text = match message {
            WorkerMessage::Report { note, .. } | WorkerMessage::PullRequest { note, .. } => {
                note.contains(|c: char| c.is_ascii_digit())
            }
            WorkerMessage::Done { .. } => true,
            _ => false,
        };
        if !text || record.state.is_finished() {
            return message.clone();
        }
        let Some(repo) = origin_web_url(&wt.repo).filter(|r| has_claim(r)) else {
            return message.clone();
        };
        let (mut message, mut claims) = pull_requests::claims_in(message, &repo);
        let done = matches!(message, WorkerMessage::Done { .. });
        // Already the task's, or taken off it: nothing to look up.
        let settled = |url: &String| {
            record.pull_requests.contains(url) || record.removed_pull_requests.contains(url)
        };
        let all_new = !claims.iter().any(|c| settled(&c.url));
        claims.retain(|c| !settled(&c.url));
        claims.truncate(pull_requests::MAX_CLAIMS);
        let taken: HashSet<String> = self
            .ledger
            .states()
            .all()
            .into_iter()
            .filter(|r| r.project != w.project || r.task != w.task)
            .flat_map(|r| r.pull_requests)
            .collect();
        let work = TaskWork {
            repo,
            branch: wt.branch.clone(),
            worktree: w.assignment.host.is_none().then(|| wt.path.clone()),
            since: w.worktree_at,
        };
        let until = tokio::time::Instant::now() + pull_requests::LOOKUP_WAIT;
        let timed_out = || CoreError::Backend("timed out".into());
        let mut found = Vec::new();
        for c in &claims {
            let said = tokio::time::timeout_at(until, lookup.claimed(&work, &c.url))
                .await
                .unwrap_or_else(|_| Err(timed_out()));
            let ours = match said {
                Ok(Claimed::Own) => c.leads || !taken.contains(&c.url),
                Ok(Claimed::Other) => c.leads,
                Ok(Claimed::Missing) => false,
                Err(e) => {
                    // The PR center closes it if it turns out not to exist;
                    // dropped, the task would finish without it.
                    tracing::warn!(task = %w.task, pr = %c.url, error = %e, "a pull request given by number was not looked up");
                    c.leads
                }
            };
            if ours {
                found.push(c.url.clone());
            }
        }
        if done
            && all_new
            && found.is_empty()
            && record.pull_requests.is_empty()
            && message.pull_requests().is_empty()
        {
            match tokio::time::timeout_at(until, lookup.by_branch(&work))
                .await
                .unwrap_or_else(|_| Err(timed_out()))
            {
                Ok(urls) => found.extend(urls.into_iter().filter(|u| !taken.contains(u))),
                Err(e) => {
                    tracing::warn!(task = %w.task, error = %e, "the task's branches were not looked up")
                }
            }
        }
        pull_requests::with_pull_requests(&mut message, found);
        message
    }

    /// Whether typing into `g`'s session would land in a question. The
    /// screen is read fresh, so a form the hook has not reported yet
    /// still blocks when its menu is on screen. An unreadable screen
    /// blocks too; callers decide how long to wait on that.
    async fn typing_block(&self, key: &Key, g: &Generation) -> Option<TypingBlock> {
        if let Some(k) = self.open_form_key(&key.0, &key.1, &g.id) {
            return Some(TypingBlock::Form(k));
        }
        if self.has_open_permission(&key.0, &key.1) {
            return Some(TypingBlock::Permission);
        }
        if self.prompt_on_screen(key, &g.id) {
            return Some(TypingBlock::Screen);
        }
        let Ok(snap) = self.sessions.snapshot(&g.session).await else {
            return Some(TypingBlock::Unknown);
        };
        let screen = ready::viewport(&snap);
        if ready::shows_menu(&screen) || prompt::detect(&screen).is_some() {
            return Some(TypingBlock::Screen);
        }
        None
    }

    /// Whether a menu or prompt is on `session`'s screen right now.
    /// An unreadable screen counts as blocked.
    async fn screen_blocked(&self, session: &SessionId) -> bool {
        match self.sessions.snapshot(session).await {
            Ok(snap) => {
                let screen = ready::viewport(&snap);
                ready::shows_menu(&screen) || prompt::detect(&screen).is_some()
            }
            Err(_) => true,
        }
    }

    /// The one place typing into a live session goes: check the gate
    /// right before the bytes, and type nothing while a question is
    /// open. Returns whether the bytes were typed. The first brief to a
    /// new worker is not gated: it opens the session, it does not
    /// answer anything.
    async fn type_into_session(
        &self,
        key: &Key,
        g: &Generation,
        bytes: &[u8],
        first_brief: bool,
    ) -> Result<bool> {
        if !first_brief {
            if let Some(block) = self.typing_block(key, g).await {
                tracing::info!(task = %key.1, ?block, "typing waits: a question is open");
                return Ok(false);
            }
        }
        self.sessions.input(&g.session, bytes).await?;
        Ok(true)
    }

    /// The open form decision key for the current generation, if any.
    /// An in-memory form blocks even before its decision is recorded;
    /// after a restart the decision stays open in the ledger.
    fn open_form_key(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
    ) -> Option<String> {
        self.open_form_keys(project, task, generation)
            .into_iter()
            .next()
    }

    /// Every open form decision key for the current generation: the
    /// in-memory forms, plus any decision the ledger still holds
    /// after a restart. A second form beside the first is included.
    fn open_form_keys(&self, project: &ProjectId, task: &TaskId, generation: &str) -> Vec<String> {
        let mut keys: std::collections::BTreeSet<String> = self
            .forms
            .lock()
            .unwrap()
            .values()
            .filter(|f| f.generation == generation)
            .map(|f| prompt::form_key(&f.form_id))
            .collect();
        if let Some(r) = self.ledger.states().get(project, task) {
            keys.extend(
                r.open_decisions
                    .iter()
                    .filter(|k| prompt::is_form_key(k))
                    .cloned(),
            );
        }
        keys.into_iter().collect()
    }

    /// A harness form: ask it as the worker's question, in every
    /// non-finished state. The harness's words are shown truncated,
    /// never acted on.
    async fn form_asked(&self, project: &ProjectId, env: &WorkerEnvelope) -> usize {
        let WorkerMessage::FormAsked {
            form_id,
            session_id,
            title,
            fields,
            dropped,
            nested,
        } = &env.message
        else {
            return 0;
        };
        let Some(record) = self.ledger.states().get(project, &env.task) else {
            return 0;
        };
        if record.state.is_finished() {
            return 0;
        }
        if self.answered_forms.lock().unwrap().remove(&(
            project.clone(),
            env.task.clone(),
            form_id.clone(),
        )) {
            return 0;
        }
        let map_key = (project.clone(), env.task.clone(), form_id.clone());
        let first = {
            let mut forms = self.forms.lock().unwrap();
            match forms.entry(map_key) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(FormState {
                        form_id: form_id.clone(),
                        session_id: session_id.clone(),
                        generation: env.generation.clone(),
                        title: title.clone(),
                        fields: fields.clone(),
                        nested: *nested,
                    });
                    true
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            }
        };
        let key = prompt::form_key(form_id);
        if !first || record.open_decisions.contains(&key) {
            return 0;
        }
        let envelope = WorkerIdentity::new(env.task.clone(), env.generation.clone())
            .via_file()
            .envelope(
                Transport::Hook,
                WorkerMessage::Ask {
                    key: key.clone(),
                    question: prompt::form_question_with_dropped(title, fields, *nested, dropped),
                },
            );
        use quark_core::worker::WorkerProtocol as _;
        match self.recorder.receive(envelope).await {
            Ok(_) => 1,
            Err(e) => {
                tracing::warn!(task = %env.task, error = %e, "a harness form could not be asked");
                0
            }
        }
    }

    async fn form_replied(&self, project: &ProjectId, env: &WorkerEnvelope) -> usize {
        let WorkerMessage::FormReplied { form_id, .. } = &env.message else {
            return 0;
        };
        let key = prompt::form_key(form_id);
        let had_answer = self
            .recorder
            .form_answer(&env.task, &env.generation, form_id)
            .is_some();
        self.recorder
            .clear_form_answer(&env.task, &env.generation, form_id);
        self.forms
            .lock()
            .unwrap()
            .remove(&(project.clone(), env.task.clone(), form_id.clone()));
        let open = self
            .ledger
            .states()
            .get(project, &env.task)
            .is_some_and(|r| r.open_decisions.contains(&key));
        if !open {
            self.answered_forms.lock().unwrap().insert((
                project.clone(),
                env.task.clone(),
                form_id.clone(),
            ));
            return 0;
        }
        if !had_answer {
            tracing::info!(task = %env.task, %form_id, "a form was answered on the screen");
        }
        match self
            .transition(project, &env.task, TaskEvent::DecisionAnswered { key })
            .await
        {
            Ok(()) => 1,
            Err(e) => {
                tracing::info!(task = %env.task, error = %e, "a form reply changes nothing");
                0
            }
        }
    }

    async fn form_cancelled(&self, project: &ProjectId, env: &WorkerEnvelope) -> usize {
        let WorkerMessage::FormCancelled { form_id, .. } = &env.message else {
            return 0;
        };
        let key = prompt::form_key(form_id);
        self.recorder
            .clear_form_answer(&env.task, &env.generation, form_id);
        self.recorder
            .clear_form_cancel(&env.task, &env.generation, form_id);
        self.forms
            .lock()
            .unwrap()
            .remove(&(project.clone(), env.task.clone(), form_id.clone()));
        let open = self
            .ledger
            .states()
            .get(project, &env.task)
            .is_some_and(|r| r.open_decisions.contains(&key));
        if !open {
            self.answered_forms.lock().unwrap().insert((
                project.clone(),
                env.task.clone(),
                form_id.clone(),
            ));
            return 0;
        }
        // Cancelled is not answered: a distinct event, not a log line.
        tracing::info!(task = %env.task, %form_id, "a form was cancelled, not answered");
        match self
            .transition(project, &env.task, TaskEvent::DecisionCancelled { key })
            .await
        {
            Ok(()) => 1,
            Err(e) => {
                tracing::info!(task = %env.task, error = %e, "a form cancel changes nothing");
                0
            }
        }
    }

    /// Close every open form decision on the task: the worker ended,
    /// was replaced or cancelled, so its forms end with it.
    async fn close_forms(&self, project: &ProjectId, task: &TaskId) -> usize {
        let Some(keys): Option<Vec<String>> = self.ledger.states().get(project, task).map(|r| {
            r.open_decisions
                .iter()
                .filter(|k| prompt::is_form_key(k))
                .cloned()
                .collect()
        }) else {
            return 0;
        };
        {
            let mut forms = self.forms.lock().unwrap();
            let mut answered = self.answered_forms.lock().unwrap();
            for k in forms
                .keys()
                .filter(|(p, t, _)| p == project && t == task)
                .cloned()
                .collect::<Vec<_>>()
            {
                answered.insert(k.clone());
                forms.remove(&k);
            }
        }
        let mut n = 0;
        for k in keys {
            match self
                .transition(project, task, TaskEvent::DecisionCancelled { key: k })
                .await
            {
                Ok(()) => n += 1,
                Err(e) => {
                    tracing::info!(task = %task, error = %e, "a closed form changes nothing")
                }
            }
        }
        n
    }

    /// The recorded fields of a form, from memory or the event log
    /// (after a restart). `None` when the form is not known.
    async fn form_record(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
        form_id: &str,
    ) -> Option<FormState> {
        if let Some(s) = self
            .forms
            .lock()
            .unwrap()
            .get(&(project.clone(), task.clone(), form_id.to_string()))
            .filter(|s| s.generation == generation)
            .cloned()
        {
            return Some(s);
        }
        let mut after = Seq::ZERO;
        loop {
            let Ok(events) = self.log.read(after, BATCH).await else {
                return None;
            };
            let last = events.last().map(|e| e.seq)?;
            for e in &events {
                if e.task.as_ref().map(|t| t.as_str()) != Some(task.as_str()) {
                    continue;
                }
                let Ok(env) = e.decode::<WorkerEnvelope>() else {
                    continue;
                };
                if env.generation == generation
                    && matches!(&env.message, WorkerMessage::FormAsked { form_id: id, .. } if id == form_id)
                {
                    if let WorkerMessage::FormAsked {
                        form_id,
                        session_id,
                        title,
                        fields,
                        nested,
                        ..
                    } = &env.message
                    {
                        return Some(FormState {
                            form_id: form_id.clone(),
                            session_id: session_id.clone(),
                            generation: generation.to_string(),
                            title: title.clone(),
                            fields: fields.clone(),
                            nested: *nested,
                        });
                    }
                }
            }
            after = last;
        }
    }

    /// Answer a harness form: check the answer against the recorded
    /// fields and stash it for the plugin to reply through the harness
    /// API. The decision closes when the reply comes back, not here.
    async fn answer_form(
        &self,
        project: &ProjectId,
        task: &TaskId,
        key: &str,
        answer: &str,
    ) -> Result<String> {
        let form_id = key.trim_start_matches(prompt::FORM_KEY_PREFIX).to_string();
        let lock_key = (project.clone(), task.clone());
        let _guard = self.lock(&lock_key).await;
        self.refresh().await?;
        let open = self
            .ledger
            .states()
            .get(project, task)
            .is_some_and(|r| r.open_decisions.contains(key));
        if !open {
            return Err(CoreError::NotFound(format!(
                "open decision {key} on {task}; the form is gone"
            )));
        }
        let g = self.live(project, task)?;
        let Some(state) = self.form_record(project, task, &g.id, &form_id).await else {
            return Err(CoreError::NotFound(format!(
                "open decision {key} on {task}; the form's fields are not known"
            )));
        };
        let built = prompt::build_form_answer(&state.fields, answer).map_err(CoreError::Invalid)?;
        self.recorder.set_form_answer(task, &g.id, &form_id, built);
        Ok(format!(
            "sent to OpenCode for form {form_id}; the question closes when OpenCode replies"
        ))
    }

    /// A harness permission request: ask it as the worker's question, in
    /// the shape the app shows as buttons. The harness's words are shown
    /// truncated and never acted on.
    async fn permission_asked(&self, project: &ProjectId, env: &WorkerEnvelope) -> usize {
        let WorkerMessage::PermissionAsked {
            request_id,
            action,
            resources,
            save,
            ..
        } = &env.message
        else {
            return 0;
        };
        let Some(record) = self.ledger.states().get(project, &env.task) else {
            return 0;
        };
        if record.state.is_finished() {
            return 0;
        }
        // Answered before this request was asked (its reply beat the
        // synthetic `Ask` in the same pass): ask nothing.
        if self.answered_permissions.lock().unwrap().remove(&(
            project.clone(),
            env.task.clone(),
            request_id.clone(),
        )) {
            return 0;
        }
        let p = prompt::permission(request_id, !save.is_empty());
        let map_key = (project.clone(), env.task.clone(), request_id.clone());
        let first = {
            let mut perms = self.permissions.lock().unwrap();
            match perms.entry(map_key) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(PermissionState {
                        request_id: request_id.clone(),
                        generation: env.generation.clone(),
                        prompt: p.clone(),
                    });
                    true
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            }
        };
        if !first || record.open_decisions.contains(&p.key) {
            return 0;
        }
        let envelope = WorkerIdentity::new(env.task.clone(), env.generation.clone())
            .via_file()
            .envelope(
                Transport::Hook,
                WorkerMessage::Ask {
                    key: p.key.clone(),
                    question: p.question(action, resources),
                },
            );
        use quark_core::worker::WorkerProtocol as _;
        match self.recorder.receive(envelope).await {
            Ok(_) => 1,
            Err(e) => {
                tracing::warn!(task = %env.task, error = %e, "a permission request could not be asked");
                0
            }
        }
    }

    /// The harness answered a permission request (in its terminal, or
    /// through its plugin): close the decision, if one is open.
    async fn permission_replied(&self, project: &ProjectId, env: &WorkerEnvelope) -> usize {
        let WorkerMessage::PermissionReplied { request_id, .. } = &env.message else {
            return 0;
        };
        self.recorder
            .clear_permission_answer(&env.task, &env.generation, request_id);
        self.permissions.lock().unwrap().remove(&(
            project.clone(),
            env.task.clone(),
            request_id.clone(),
        ));
        let open = self
            .ledger
            .states()
            .get(project, &env.task)
            .is_some_and(|r| {
                r.open_decisions
                    .contains(&prompt::permission_key(request_id))
            });
        if !open {
            // The `Ask` for this request has not been recorded yet (the
            // reply arrived first): remember it, so asking it is skipped.
            self.answered_permissions.lock().unwrap().insert((
                project.clone(),
                env.task.clone(),
                request_id.clone(),
            ));
            return 0;
        }
        match self
            .transition(
                project,
                &env.task,
                TaskEvent::DecisionAnswered {
                    key: prompt::permission_key(request_id),
                },
            )
            .await
        {
            Ok(()) => 1,
            Err(e) => {
                tracing::info!(task = %env.task, error = %e, "a permission reply changes nothing");
                0
            }
        }
    }

    /// Close every open permission decision on the task: the turn ended,
    /// was interrupted, or the worker ended, so the harness dropped the
    /// request. Returns how many were closed.
    async fn close_permissions(&self, project: &ProjectId, task: &TaskId) -> usize {
        let Some(keys): Option<Vec<String>> = self.ledger.states().get(project, task).map(|r| {
            r.open_decisions
                .iter()
                .filter(|k| prompt::is_permission_key(k))
                .cloned()
                .collect()
        }) else {
            return 0;
        };
        {
            let mut perms = self.permissions.lock().unwrap();
            let mut answered = self.answered_permissions.lock().unwrap();
            let dropped: Vec<_> = perms
                .iter()
                .filter(|((p, t, _), _)| p == project && t == task)
                .map(|(k, _)| k.clone())
                .collect();
            for k in dropped {
                answered.insert(k.clone());
                perms.remove(&k);
            }
        }
        let mut n = 0;
        for k in keys {
            match self
                .transition(project, task, TaskEvent::DecisionAnswered { key: k })
                .await
            {
                Ok(()) => n += 1,
                Err(e) => {
                    tracing::info!(task = %task, error = %e, "a permission question changes nothing")
                }
            }
        }
        n
    }

    /// Whether a harness permission request is open on the task, so
    /// steering would land in the harness's prompt instead of the agent.
    fn has_open_permission(&self, project: &ProjectId, task: &TaskId) -> bool {
        self.ledger.states().get(project, task).is_some_and(|r| {
            r.open_decisions
                .iter()
                .any(|k| prompt::is_permission_key(k))
        })
    }

    /// Answer a harness permission request: stash the decision for the
    /// harness's plugin to pick up and reply to the harness with. The
    /// decision closes when the harness's reply comes back, not here, so
    /// a plugin that cannot reply leaves the question open for the
    /// terminal instead of pretending it was answered.
    async fn answer_permission(
        &self,
        project: &ProjectId,
        task: &TaskId,
        key: &str,
        answer: &str,
        answered_by: &str,
    ) -> Result<String> {
        let lock_key = (project.clone(), task.clone());
        let _guard = self.lock(&lock_key).await;
        self.refresh().await?;
        let open = self
            .ledger
            .states()
            .get(project, task)
            .is_some_and(|r| r.open_decisions.contains(key));
        if !open {
            return Err(CoreError::NotFound(format!(
                "open decision {key} on {task}"
            )));
        }
        let g = self.live(project, task)?;
        let request_id = key
            .trim_start_matches(prompt::PERMISSION_KEY_PREFIX)
            .to_string();
        let state = self
            .permissions
            .lock()
            .unwrap()
            .get(&(project.clone(), task.clone(), request_id.clone()))
            .filter(|s| s.generation == g.id)
            .cloned();
        let (request_id, prompt) = match state {
            Some(s) => (s.request_id.clone(), s.prompt),
            None => {
                // Restarted since the request was raised: recover whether
                // the harness offered `always` from the recorded request,
                // so `2` cannot mean `always` for a request that never
                // offered it. Without the record, offer no `always`.
                let has_save = self.permission_has_save(task, &g.id, &request_id).await;
                (
                    request_id.clone(),
                    prompt::permission(&request_id, has_save),
                )
            }
        };
        let decision = prompt.decision(answer).map_err(CoreError::Invalid)?;
        if decision == "always" && answered_by == "coordinator" {
            // `always` saves an approval for the project beyond this
            // session: only the user may choose it.
            return Err(CoreError::Refused(
                "`always` saves an approval for the project beyond this session, so only \
                 the user may choose it; put it to the user with ask_user instead of \
                 answering it yourself"
                    .into(),
            ));
        }
        self.recorder
            .set_permission_answer(task, &g.id, &request_id, decision);
        Ok(format!(
            "sent {decision:?} to OpenCode for request {request_id}; the question closes \
             when OpenCode replies"
        ))
    }

    /// Whether the recorded permission request `request_id` offered an
    /// `always` answer (its `save` patterns were non-empty), from the
    /// event log. `false` when no such request is found.
    async fn permission_has_save(&self, task: &TaskId, generation: &str, request_id: &str) -> bool {
        let mut after = Seq::ZERO;
        loop {
            let Ok(events) = self.log.read(after, BATCH).await else {
                return false;
            };
            let Some(last) = events.last().map(|e| e.seq) else {
                return false;
            };
            for e in &events {
                if e.task.as_ref().map(|t| t.as_str()) != Some(task.as_str()) {
                    continue;
                }
                let Ok(env) = e.decode::<WorkerEnvelope>() else {
                    continue;
                };
                if env.generation == generation
                    && matches!(
                        &env.message,
                        WorkerMessage::PermissionAsked { request_id: id, save, .. }
                            if id == request_id
                    )
                {
                    return matches!(&env.message, WorkerMessage::PermissionAsked { save, .. } if !save.is_empty());
                }
            }
            after = last;
        }
    }

    /// One worker message to transitions; returns how many were recorded.
    /// A message from a replaced generation changes nothing. A transition
    /// the machine refuses (a replayed message after a crash, a `done`
    /// while a decision is open) is logged and skipped.
    async fn handle_message(&self, project: &ProjectId, env: &WorkerEnvelope) -> usize {
        let key = (project.clone(), env.task.clone());
        let Some(w) = self.fleet.get(project, &env.task) else {
            return 0;
        };
        self.keep_artifact(&w, &env.message).await;
        if w.current.as_ref().map(|g| g.id.as_str()) != Some(env.generation.as_str()) {
            return 0;
        }
        // A report from a generation that has ended does not count:
        // status-file lines past the length recorded with its end,
        // and tool/hook reports after it, are refused. A line written
        // just before the exit and read just after it is at or below
        // that length and still counts.
        // A generation whose worker still runs may go on after a
        // finished state; its reports count again.
        let still_running = w.current.as_ref().is_some_and(|g| g.exited.is_none());
        if !still_running {
            if let Some(watermark) = w.end_watermarks.get(&env.generation) {
                if past_watermark(env.via, env.file.as_ref(), watermark.as_ref()) {
                    return 0;
                }
            }
        }
        if let Some(watch) = self.watches.lock().unwrap().get_mut(&key) {
            watch.active_at = Instant::now();
            watch.stale_reported = false;
            self.drop_no_sign_of_life(&key);
        }
        // A permission request or form answered before its synthetic
        // `Ask` was handled (its reply beat the synthetic message in
        // the same pass) is not asked at all.
        if let WorkerMessage::Ask { key, .. } = &env.message {
            if prompt::is_permission_key(key)
                && self.answered_permissions.lock().unwrap().remove(&(
                    project.clone(),
                    env.task.clone(),
                    key.trim_start_matches(prompt::PERMISSION_KEY_PREFIX)
                        .to_string(),
                ))
            {
                return 0;
            }
            if prompt::is_form_key(key)
                && self.answered_forms.lock().unwrap().remove(&(
                    project.clone(),
                    env.task.clone(),
                    key.trim_start_matches(prompt::FORM_KEY_PREFIX).to_string(),
                ))
            {
                return 0;
            }
        }
        // A harness permission request is raised as the worker's question
        // (and its reply closes it); a turn end drops any request left
        // open, as an interrupt does.
        match &env.message {
            WorkerMessage::PermissionAsked { .. } => {
                return self.permission_asked(project, env).await;
            }
            WorkerMessage::PermissionReplied { .. } => {
                return self.permission_replied(project, env).await;
            }
            WorkerMessage::FormAsked { .. } => {
                return self.form_asked(project, env).await;
            }
            WorkerMessage::FormReplied { .. } => {
                return self.form_replied(project, env).await;
            }
            WorkerMessage::FormCancelled { .. } => {
                return self.form_cancelled(project, env).await;
            }
            WorkerMessage::FormReplyFailed {
                form_id,
                error,
                answer_id,
                ..
            } => {
                // OpenCode refused this answer or cancel: drop only
                // that one (by id, so a newer answer is kept), keep
                // the form open, and record the refusal so the
                // coordinator hears it and can answer again.
                match answer_id {
                    Some(id) => {
                        self.recorder.clear_form_answer_by_id(
                            &env.task,
                            &env.generation,
                            form_id,
                            id,
                        );
                        self.recorder.clear_form_cancel_by_id(
                            &env.task,
                            &env.generation,
                            form_id,
                            id,
                        );
                    }
                    None => {
                        self.recorder
                            .clear_form_answer(&env.task, &env.generation, form_id);
                    }
                }
                let _ = self
                    .record(
                        project,
                        &env.task,
                        SupervisorEvent::FormRefused {
                            generation: env.generation.clone(),
                            form_id: form_id.clone(),
                            error: error.clone(),
                        },
                    )
                    .await;
                tracing::warn!(task = %env.task, %form_id, error = %error, "OpenCode refused a form answer; the question stays open");
                return 1;
            }
            _ if is_signal(&env.message, "turn_end") => {
                return self.close_permissions(project, &env.task).await;
            }
            _ => {}
        }
        let Some(record) = self.ledger.states().get(project, &env.task) else {
            return 0;
        };
        let review = env.task.is_review();
        let message = match review {
            true => env.message.clone(),
            false => self.confirm_pull_requests(&w, &record, &env.message).await,
        };
        // The forge may take seconds: the task may have been cancelled or
        // relaunched meanwhile, and a stale `done` would undo that.
        let current = self.fleet.get(project, &env.task).and_then(|w| w.current);
        if current.as_ref().map(|g| g.id.as_str()) != Some(env.generation.as_str()) {
            return 0;
        }
        let Some(record) = self.ledger.states().get(project, &env.task) else {
            return 0;
        };
        // A `done` with commits on no remote and no pull request has not
        // landed: ask once to push and open one (or say none is meant),
        // instead of marking the task done and closing its issue as if
        // the work had landed. A second `done` still unpushed fails the
        // task plainly. Tasks that never meant to change code say so, and
        // finish normally.
        if !review
            && !record.state.is_finished()
            && matches!(&message, WorkerMessage::Done { .. })
            && message.pull_requests().is_empty()
            && record.pull_requests.is_empty()
        {
            if let WorkerMessage::Done { summary, .. } = &message {
                if !says_no_pr_meant(summary) {
                    let check = unpushed_commits(self, &w).await;
                    if let Some(why) = &check.missed {
                        self.note_check_missed(env, why).await;
                    }
                    if let Some(n) = check.count {
                        if n > 0 {
                            let gen = env.generation.clone();
                            let nudged_key = (project.clone(), env.task.clone(), gen.clone());
                            let first = !self.unpushed_nudged.lock().unwrap().contains(&nudged_key);
                            if first {
                                self.unpushed_nudged.lock().unwrap().insert(nudged_key);
                                // Queue the nudge without waiting: `steer`
                                // would wait for a running restart job
                                // and take the task's lock, stopping the
                                // whole pass. The job or the next pass
                                // delivers it.
                                let _ = self
                                    .record(
                                        project,
                                        &env.task,
                                        SupervisorEvent::Steer {
                                            id: uuid::Uuid::new_v4().simple().to_string(),
                                            text: format!(
                                                "You reported done, but {n} commit{} on this branch \
                                                 are on no remote and no pull request is open. Push \
                                                 the branch and open a pull request, then report done \
                                                 again. If no pull request is meant, say so plainly \
                                                 (for example, that this was a report or an \
                                                 investigation with nothing to push) and report done again.",
                                                if n == 1 { "" } else { "s" }
                                            ),
                                            start_id: None,
                                        },
                                    )
                                    .await;
                                return 0;
                            }
                            return match self
                                .transition(
                                    project,
                                    &env.task,
                                    TaskEvent::Failed {
                                        reason: format!(
                                            "its work is not pushed: {n} commit{} are on no remote \
                                             and no pull request was opened",
                                            if n == 1 { "" } else { "s" }
                                        ),
                                    },
                                )
                                .await
                            {
                                Ok(()) => 1,
                                Err(_) => 0,
                            };
                        }
                    }
                }
            }
        }
        // Apply the transitions under the transition lock, against
        // a fresh read: a recovery launch records `Launched` and
        // `Started` under the same lock, so this report and that
        // launch cannot record past each other. A generation that
        // is no longer current (its replacement was recorded) is
        // dropped here, and the report counts as it does on main
        // when it is still current.
        let transition_key = (project.clone(), env.task.clone());
        let transition_lock = self.transition_lock(&transition_key);
        let _guard = transition_lock.lock().await;
        let Some(current) = self
            .fleet
            .get(project, &env.task)
            .and_then(|w| w.current)
            .filter(|g| g.id == env.generation)
        else {
            return 0;
        };
        let _ = current;
        let Some(record) = self.ledger.states().get(project, &env.task) else {
            return 0;
        };
        let events = if review {
            crate::rules::review_transitions(record.state, &message)
        } else {
            crate::rules::message_transitions(
                record.state,
                &record.open_decisions,
                &record.pull_requests,
                &record.removed_pull_requests,
                &message,
            )
        };
        let mut n = 0;
        for e in events {
            match self.transition(project, &env.task, e).await {
                Ok(()) => n += 1,
                Err(err) => {
                    let prs = message.mentioned_pull_requests();
                    if !prs.is_empty() {
                        let pr = prs.join(", ");
                        tracing::warn!(task = %env.task, %pr, error = %err, "a pull request the worker reported was not recorded");
                    } else {
                        tracing::info!(task = %env.task, error = %err, "worker message changes nothing");
                    }
                    break;
                }
            }
        }
        n
    }

    /// The reason a task is blocked while its session is live in
    /// another server. One unhealthy event, deduped by this text.
    pub const LIVE_REASON: &'static str =
        "its OpenCode session is live in another OpenCode server, so Quark is \
                          not starting a second worker in the same worktree until it stops there";

    /// The watch entry for `key`, dropping the lock before any
    /// await can see it.
    async fn watch_snapshot(
        &self,
        key: &(ProjectId, TaskId, String),
    ) -> Option<crate::opencode_watch::ServerWatch> {
        let watches = self.server_watches.lock().await;
        watches.get(key).cloned()
    }

    /// Whether `g`'s own OpenCode server is confirmed gone: if so,
    /// say so once when its session is live in another server, end
    /// only this worker's screen, and return `true` so the next pass
    /// records the exit through the usual path. Recovery re-decides
    /// the hold from the database, so nothing here is a set.
    async fn check_opencode_server(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
        g: &Generation,
        info: Option<&SessionInfo>,
    ) -> Result<bool> {
        let Some(manifest) = self.manifests.resolve(&g.harness) else {
            return Ok(false);
        };
        if !quark_harness::opencode::is_opencode(manifest)
            || g.agent_session.is_none()
            || !info.is_some_and(|i| i.alive)
        {
            return Ok(false);
        }
        let Some(pid) = info.and_then(|i| i.pid) else {
            return Ok(false);
        };
        let session = g.agent_session.clone().expect("checked above");
        let key = (project.clone(), task.clone(), g.id.clone());
        // Drop watches of generations that are no longer current.
        {
            let current: std::collections::HashSet<(ProjectId, TaskId, String)> = self
                .fleet
                .all()
                .into_iter()
                .filter_map(|w| {
                    w.current
                        .as_ref()
                        .map(|g| (w.project.clone(), w.task.clone(), g.id.clone()))
                })
                .collect();
            let mut watches = self.server_watches.lock().await;
            watches.retain(|k, _| current.contains(k));
            let watch = watches.entry(key.clone()).or_default();
            // A steer read by this generation proves its server ran,
            // so a restart that lost the Present poll still counts.
            if w.steers
                .iter()
                .any(|s| s.delivered_to.as_deref() == Some(g.id.as_str()) && s.read_at.is_some())
            {
                watch.proven = true;
            }
        }
        // A host is asked at most once per interval, in the
        // background, so a silent host never holds up the pass.
        let mut skip_observe = false;
        if let Some(host) = &w.assignment.host {
            let place = self.hosts.as_ref().and_then(|hosts| hosts.connected(host));
            let Some(place) = place else {
                // Host out of reach: asking is impossible.
                return Ok(false);
            };
            // A background answer already confirmed Gone: end the
            // screen now, on this pass, without a second observe.
            let confirmed = {
                let mut watches = self.server_watches.lock().await;
                watches
                    .entry(key.clone())
                    .or_default()
                    .gone_confirmed
                    .then(|| {
                        watches.get_mut(&key).expect("just entered").gone_confirmed = false;
                    })
                    .is_some()
            };
            if confirmed {
                skip_observe = true;
            }
            if !confirmed {
                let gone = {
                    let mut watches = self.server_watches.lock().await;
                    let watch = watches.entry(key.clone()).or_default();
                    if !watch.start_host_ask(Instant::now(), self.config.server_check_every) {
                        return Ok(false);
                    }
                    (watch.gone_since_ms, watch.last_present_ms)
                };
                let key2 = key.clone();
                let watches = self.server_watches.clone();
                tokio::spawn(async move {
                    let result = place
                        .opencode_server(pid, &session, gone.0, gone.1, false)
                        .await
                        .ok()
                        .flatten();
                    let mut watches = watches.lock().await;
                    if let Some(watch) = watches.get_mut(&key2) {
                        watch.host_pending = false;
                        if let Some(answer) = result {
                            watch.record_answer(answer, Instant::now());
                        }
                    }
                });
                return Ok(false);
            }
        }
        let (state, now_ms) = match &w.assignment.host {
            Some(_) => (
                // Confirmed by a background answer above.
                Some(quark_harness::opencode::ServerState::Gone),
                self.watch_snapshot(&key)
                    .await
                    .and_then(|w| w.gone_since_ms),
            ),
            None => (
                Some(self.local_server_state(pid).await),
                Some(
                    SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0),
                ),
            ),
        };
        let Some(state) = state else {
            return Ok(false);
        };
        let gone = if skip_observe {
            true
        } else {
            let mut watches = self.server_watches.lock().await;
            let watch = watches.entry(key.clone()).or_default();
            watch.observe(
                state,
                Instant::now(),
                now_ms.unwrap_or(0),
                self.config.server_check_every,
            )
        };
        if !gone {
            return Ok(false);
        }
        // First, the session must not be live in another server: if it
        // is, a second worker in this worktree would race it.
        // `recover_worker` re-checks in a job; this only says so, once,
        // and only when it is known, from the answer already in hand
        // so the pass never waits on a host.
        match self.pass_decision(w, g, &key).await {
            quark_harness::opencode::Claimed::Live => {
                self.mark_live_held(w, &session, &g.id);
                if !w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                    self.unhealthy_locked(project, task, g, Self::LIVE_REASON)
                        .await?;
                }
            }
            quark_harness::opencode::Claimed::Unknown => {
                self.mark_live_held(w, &session, &g.id);
            }
            quark_harness::opencode::Claimed::NotLive => {}
        }
        match self.sessions.kill(&g.session).await {
            Ok(()) | Err(CoreError::NotFound(_)) => {}
            Err(e) => {
                tracing::warn!(session = %g.session.0, error = %e, "ending a worker whose OpenCode server is gone failed");
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The local `serve --stdio` state of `pid`, from one process
    /// table scan shared by every worker this pass checks.
    async fn local_server_state(&self, pid: u32) -> quark_harness::opencode::ServerState {
        if let Some(probe) = &self.server_probe {
            return probe(pid);
        }
        let mut cache = self.scan_cache.lock().await;
        let fresh = cache
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(1));
        if !fresh {
            *cache = quark_harness::opencode::procs().map(|rows| (Instant::now(), rows));
        }
        match &*cache {
            Some((_, rows)) => quark_harness::opencode::server_state_from_procs(pid, rows),
            None => quark_harness::opencode::ServerState::Unknown,
        }
    }

    /// Ask a host once for its answer when none is in hand, so a
    /// stop or cancel can decide: an old relay or an unreachable
    /// host answers nothing and is not held on. Only called from
    /// stop and cancel, never from the pass.
    async fn ensure_host_answer(&self, w: &Worker, session: &str) {
        let Some(host) = &w.assignment.host else {
            return;
        };
        let Some(place) = self.hosts.as_ref().and_then(|hosts| hosts.connected(host)) else {
            return;
        };
        let key = (
            w.project.clone(),
            w.task.clone(),
            w.current.as_ref().map(|g| g.id.clone()).unwrap_or_default(),
        );
        {
            let watches = self.server_watches.lock().await;
            if watches.get(&key).is_some_and(|w| w.last_answer.is_some()) {
                return;
            }
        }
        let (gone_since_ms, last_present_ms) = {
            let watches = self.server_watches.lock().await;
            watches
                .get(&key)
                .map(|w| (w.gone_since_ms, w.last_present_ms))
                .unwrap_or((None, None))
        };
        match place
            .opencode_server(0, session, gone_since_ms, last_present_ms, false)
            .await
        {
            Ok(Some(answer)) => {
                let mut watches = self.server_watches.lock().await;
                // Create the entry when there is none (for example
                // after a restart): dropping the answer would
                // leave the next decision as "cannot tell".
                let watch = watches.entry(key).or_default();
                watch.host_answer_none = false;
                watch.last_answer = Some(answer);
                watch.last_answer_at = Some(Instant::now());
                if watch.gone_since_ms.is_none() {
                    watch.gone_since_ms = answer.now_ms;
                }
            }
            _ => {
                let mut watches = self.server_watches.lock().await;
                watches.entry(key).or_default().host_answer_none = true;
            }
        }
    }

    /// The live-elsewhere decision a supervision pass may make
    /// without waiting on a host: the background answer already
    /// in hand, or, locally, the database. A host with no answer
    /// yet is "cannot tell", never a fresh question.
    async fn pass_decision(
        &self,
        w: &Worker,
        g: &Generation,
        key: &(ProjectId, TaskId, String),
    ) -> quark_harness::opencode::Claimed {
        use quark_harness::opencode::Claimed;
        if w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
            return Claimed::Live;
        }
        let watch = self.watch_snapshot(key).await;
        match &w.assignment.host {
            Some(_) => {
                if watch
                    .as_ref()
                    .is_some_and(|w| w.host_answer_none && w.last_answer.is_none())
                {
                    return Claimed::NotLive;
                }
                watch
                    .as_ref()
                    .and_then(|w| w.last_answer)
                    .map(|a| a.claimed)
                    .unwrap_or(Claimed::Unknown)
            }
            None => {
                let Some(db) = &self.config.opencode_db else {
                    return Claimed::NotLive;
                };
                let gone_since = watch.as_ref().and_then(|w| w.gone_since_ms).or_else(|| {
                    g.exited_at.and_then(|t| {
                        t.duration_since(SystemTime::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_millis() as i64)
                    })
                });
                let last_turn_ms = g.last_turn_at.and_then(|t| {
                    t.duration_since(SystemTime::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_millis() as i64)
                });
                let session = g.agent_session.as_deref().unwrap_or("");
                quark_harness::opencode::claimed(db, session, gone_since, last_turn_ms).0
            }
        }
    }

    /// For a worker already proven live elsewhere: only whether
    /// the suspended mark is still set. A question that cannot be
    /// asked keeps it held, asked again after the interval.
    async fn mark_only_decision(
        &self,
        w: &Worker,
        g: &Generation,
        key: &(ProjectId, TaskId, String),
    ) -> quark_harness::opencode::Claimed {
        use quark_harness::opencode::Claimed;
        let session = g.agent_session.as_deref().unwrap_or("");
        match &w.assignment.host {
            Some(host) => {
                let due = {
                    let mut watches = self.server_watches.lock().await;
                    watches
                        .entry(key.clone())
                        .or_default()
                        .host_decision_at
                        .is_none_or(|at| at.elapsed() >= self.config.server_check_every)
                };
                if !due {
                    return Claimed::Live;
                }
                let mut watches = self.server_watches.lock().await;
                watches.entry(key.clone()).or_default().host_decision_at = Some(Instant::now());
                drop(watches);
                let Some(place) = self.hosts.as_ref().and_then(|hosts| hosts.connected(host))
                else {
                    return Claimed::Live;
                };
                match place.opencode_server(0, session, None, None, true).await {
                    Ok(Some(answer)) if answer.claimed == Claimed::NotLive => Claimed::NotLive,
                    _ => Claimed::Live,
                }
            }
            None => {
                let Some(db) = &self.config.opencode_db else {
                    return Claimed::Live;
                };
                match quark_harness::opencode::claimed_by_mark(db, session) {
                    Claimed::NotLive => Claimed::NotLive,
                    _ => Claimed::Live,
                }
            }
        }
    }

    /// Whether `session` is live in another server, decided by
    /// [`quark_harness::opencode::claimed`]. A question that cannot
    /// be asked at all (no database configured, a host out of
    /// reach, an old relay) is `NotLive`: do what main does. Only a
    /// database that is there but unreadable, or a missing anchor,
    /// is `Unknown`.
    async fn live_decision(
        &self,
        w: &Worker,
        g: &Generation,
        key: &(ProjectId, TaskId, String),
    ) -> quark_harness::opencode::Claimed {
        use quark_harness::opencode::Claimed;
        // Already proven live (the health is in the event log, so
        // it survives a restart): only whether the suspended mark
        // is still set matters. A question that cannot be asked
        // keeps it held, asked again after the interval.
        if w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
            return self.mark_only_decision(w, g, key).await;
        }
        let watch = self.watch_snapshot(key).await;
        let gone_since = watch.as_ref().and_then(|w| w.gone_since_ms).or_else(|| {
            // The recorded exit, in this machine's clock: an anchor
            // that survives a restart of quarkd. A worker host's
            // clock is the relay's, so this is local only.
            if w.assignment.host.is_none() {
                g.exited_at.and_then(|t| {
                    t.duration_since(SystemTime::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_millis() as i64)
                })
            } else {
                None
            }
        });
        let last_turn_ms = g.last_turn_at.and_then(|t| {
            t.duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as i64)
        });
        match &w.assignment.host {
            Some(host) => {
                // Ask the relay afresh for the recovery decision,
                // at most once per interval: a held worker must be
                // released when a later answer says not live.
                // `gone_since_ms` is only the first Gone; the
                // last-Present time (the host's own clock) is the
                // lower anchor, never quarkd's `last_turn_at`.
                let anchor = (gone_since, watch.as_ref().and_then(|w| w.last_present_ms));
                let due = {
                    let mut watches = self.server_watches.lock().await;
                    watches
                        .entry(key.clone())
                        .or_default()
                        .host_decision_at
                        .is_none_or(|at| at.elapsed() >= self.config.server_check_every)
                };
                if due {
                    let mut watches = self.server_watches.lock().await;
                    watches.entry(key.clone()).or_default().host_decision_at = Some(Instant::now());
                    drop(watches);
                    if let Some(place) = self.hosts.as_ref().and_then(|hosts| hosts.connected(host))
                    {
                        let session = g.agent_session.as_deref().unwrap_or("");
                        if let Ok(Some(answer)) = place
                            .opencode_server(0, session, anchor.0, anchor.1, false)
                            .await
                        {
                            let mut watches = self.server_watches.lock().await;
                            let watch = watches.entry(key.clone()).or_default();
                            watch.last_answer = Some(answer);
                            if answer.state == quark_harness::opencode::ServerState::Gone
                                && watch.gone_since_ms.is_none()
                            {
                                watch.gone_since_ms = answer.now_ms;
                            }
                            return answer.claimed;
                        }
                    }
                    // Out of reach or old relay: do what main does.
                    return Claimed::NotLive;
                }
                watch
                    .as_ref()
                    .and_then(|w| w.last_answer)
                    .map(|a| a.claimed)
                    .unwrap_or(Claimed::NotLive)
            }
            None => {
                let Some(db) = &self.config.opencode_db else {
                    return Claimed::NotLive;
                };
                let session = g.agent_session.as_deref().unwrap_or("");
                quark_harness::opencode::claimed(db, session, gone_since, last_turn_ms).0
            }
        }
    }

    /// Decide every session held against settling, without waiting
    /// on a host and without starting a worker. Only a proven-live
    /// session stays held; an `Unknown` hold expires after
    /// [`Config::unknown_hold`], and a `NotLive` decision releases
    /// and queues the settle with the exit as the deadline.
    async fn check_live_held(&self) -> Result<()> {
        use quark_harness::opencode::Claimed;
        let held: Vec<(String, LiveHold)> = self
            .settle_state
            .inner
            .lock()
            .unwrap()
            .live_held
            .iter()
            .map(|(session, hold)| (session.clone(), hold.clone()))
            .collect();
        for (session, hold) in held {
            let w = self.fleet.all().into_iter().find(|w| {
                w.current
                    .as_ref()
                    .is_some_and(|g| g.agent_session.as_deref() == Some(session.as_str()))
            });
            let Some(w) = w else {
                // No current generation holds the session any more
                // (a relaunch onto a fresh session): the settle
                // itself refuses a claim later than the end of the
                // old generation's run, and a session that is live,
                // so no decision and no host question are needed.
                // Release once `unknown_hold` has passed since the
                // hold started, with that end as the deadline.
                if Instant::now().duration_since(hold.since) >= self.config.unknown_hold {
                    self.release_live_hold_and_queue(&session, &hold.generation, hold.run_end);
                }
                continue;
            };
            let Some(g) = w.current.clone() else {
                self.drop_live_hold(&session);
                continue;
            };
            if g.exited.is_none() {
                // Running again on the same session: no hold.
                self.drop_live_hold(&session);
                continue;
            }
            let key = (w.project.clone(), w.task.clone());
            if self
                .restart_jobs
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|entry| entry.running)
            {
                // Recovery owns this generation's decision.
                continue;
            }
            let watch_key = (w.project.clone(), w.task.clone(), g.id.clone());
            if w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                // Proven live: only whether the mark is still set,
                // asked again every interval while held.
                match &w.assignment.host {
                    None => {
                        let Some(db) = &self.config.opencode_db else {
                            continue;
                        };
                        if matches!(
                            quark_harness::opencode::claimed_by_mark(db, &session),
                            Claimed::NotLive
                        ) {
                            self.healthy_locked(&w.project, &w.task, &g.id).await?;
                            self.release_live_hold_and_queue(&session, &g.id, g.exited_at);
                        }
                    }
                    Some(host) => {
                        let _ = self.start_held_ask(&watch_key, host, &session, true).await;
                        let mark = {
                            let watches = self.server_watches.lock().await;
                            watches.get(&watch_key).and_then(|w| w.last_mark_claimed)
                        };
                        if matches!(mark, Some(Claimed::NotLive)) {
                            self.healthy_locked(&w.project, &w.task, &g.id).await?;
                            self.release_live_hold_and_queue(&session, &g.id, g.exited_at);
                        }
                    }
                }
                continue;
            }
            match self.pass_decision(&w, &g, &watch_key).await {
                Claimed::Live => {
                    self.mark_live_held(&w, &session, &g.id);
                    if !w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                        // Proven live from a stored answer: record it,
                        // so the mark-only question takes over from
                        // the next pass instead of every pass reading
                        // the same stored answer. Drop any mark answer
                        // from before this moment first: it must not
                        // release the session at once.
                        {
                            let mut watches = self.server_watches.lock().await;
                            if let Some(watch) = watches.get_mut(&watch_key) {
                                watch.last_mark_claimed = None;
                            }
                        }
                        self.unhealthy_locked(&w.project, &w.task, &g, Self::LIVE_REASON)
                            .await?;
                    }
                }
                Claimed::NotLive => {
                    self.release_live_hold_and_queue(&session, &g.id, g.exited_at);
                }
                Claimed::Unknown => {
                    if w.assignment.host.is_some() {
                        // No answer in hand: ask in the background
                        // and keep holding until one lands or the
                        // hold runs out.
                        let no_answer = {
                            let watches = self.server_watches.lock().await;
                            watches
                                .get(&watch_key)
                                .is_none_or(|watch| watch.last_answer.is_none())
                        };
                        if no_answer {
                            if let Some(host) = &w.assignment.host {
                                let _ =
                                    self.start_held_ask(&watch_key, host, &session, false).await;
                            }
                            if Instant::now().duration_since(hold.since) >= self.config.unknown_hold
                            {
                                self.release_live_hold_and_queue(&session, &g.id, g.exited_at);
                            }
                            continue;
                        }
                    }
                    let now = Instant::now();
                    let (held, moved) = {
                        let mut watches = self.server_watches.lock().await;
                        let watch = watches.entry(watch_key.clone()).or_default();
                        if watch.unknown_since.is_none() {
                            watch.unknown_since = Some(now);
                            watch.unknown_claim = None;
                        }
                        let current = match &w.assignment.host {
                            Some(_) => watch.last_answer.and_then(|a| a.claim_ms),
                            None => self.config.opencode_db.as_deref().and_then(|db| {
                                quark_harness::opencode::session_claim_ms(db, &session)
                            }),
                        };
                        let moved = matches!((watch.unknown_claim, current), (Some(prev), Some(cur)) if prev != cur);
                        if watch.unknown_claim.is_none() {
                            watch.unknown_claim = current;
                        }
                        let stale = w.assignment.host.is_some()
                            && watch.last_answer_at.is_none_or(|at| {
                                watch.unknown_since.is_some_and(|since| at <= since)
                            });
                        let held = moved
                            || stale
                            || watch.unknown_since.is_some_and(|since| {
                                now.duration_since(since) < self.config.unknown_hold
                            });
                        (held, moved)
                    };
                    // Keep asking at the interval so a claim that
                    // moves, or a `Live` answer, is seen.
                    if let Some(host) = &w.assignment.host {
                        let _ = self.start_held_ask(&watch_key, host, &session, false).await;
                    }
                    if moved && !w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                        // As in the `Live` branch above: no mark
                        // answer from before this moment may
                        // release the session at once.
                        {
                            let mut watches = self.server_watches.lock().await;
                            if let Some(watch) = watches.get_mut(&watch_key) {
                                watch.last_mark_claimed = None;
                            }
                        }
                        self.unhealthy_locked(&w.project, &w.task, &g, Self::LIVE_REASON)
                            .await?;
                    }
                    if !held {
                        self.release_live_hold_and_queue(&session, &g.id, g.exited_at);
                    }
                }
            }
        }
        Ok(())
    }

    async fn supervise(
        &self,
        key: &Key,
        sessions: &HashMap<SessionId, SessionInfo>,
        t: &mut Tick,
    ) -> Result<()> {
        let (project, task) = key;
        let w = self.worker(project, task)?;
        let state = self.state(project, task);
        if state.is_finished() {
            // A finished task needs no retry wait left behind.
            self.clear_restart_job(key);
            self.drop_resume_check(project, task, &w).await?;
        }
        // A host that was away and is back is a reason to try now,
        // not after the rest of a retry wait. A host that stayed
        // connected keeps its wait: clearing on every pass would
        // try a host that fails at every attempt every 2 s, and
        // its attempts would never add up.
        if let (Some(h), Some(hosts)) = (&w.assignment.host, &self.hosts) {
            if hosts.connected(h).is_some() {
                if self
                    .restart_jobs
                    .lock()
                    .unwrap()
                    .get(key)
                    .is_some_and(|e| e.host_away_since_failure)
                {
                    self.clear_restart_job(key);
                }
            } else if let Some(entry) = self.restart_jobs.lock().unwrap().get_mut(key) {
                entry.host_away_since_failure = true;
            }
        }
        let active = matches!(
            state,
            TaskState::Running | TaskState::NeedsDecision | TaskState::Blocked | TaskState::Paused
        );

        if state == TaskState::Done && w.worktree.is_some() && !w.is_released() {
            // Done tasks are never relaunched, so their worktree goes back
            // to the pool. One with work that has not landed is kept, and
            // tried again every RETRY_KEPT; clearing the task asks at once.
            // A review's goes back only after that long: whoever asked for
            // it reads the files it shows, then clears it. One on a worker
            // host out of reach waits for the host, which is not woken for it.
            if self.host_away(&w).is_some() {
                return Ok(());
            }
            if !self.give_back_due(key, w.released.is_none(), task.is_review()) {
                return Ok(());
            }
            if let ReturnOutcome::Returned = self.give_back_locked(project, task, false).await? {
                t.released += 1;
            }
            return Ok(());
        }

        let Some(g) = w.current.clone() else {
            // Assigned but never launched: a crash interrupted the spawn.
            if state == TaskState::Queued
                && !w.is_released()
                && self.start_restart_job(key, RestartJobKind::Start).await
            {
                t.resumed_spawns += 1;
            }
            return Ok(());
        };
        if state == TaskState::Queued && g.exited.is_none() {
            // Launched, but the crash came before `Started` was recorded.
            self.transition(
                project,
                task,
                TaskEvent::Started {
                    generation: g.id.clone(),
                },
            )
            .await?;
        }

        if g.exited.is_none() {
            let mut info = (g.backend == self.sessions.name())
                .then(|| sessions.get(&g.session).cloned())
                .flatten();
            if info.is_none() && g.backend == self.sessions.name() {
                // The snapshot was taken before a background restart
                // job created this generation's session: re-list, or
                // a live worker would be recorded as ended. A failing
                // re-list says nothing about the session, so leave the
                // task alone until the next pass rather than recording
                // an exit on a guess.
                match self.sessions.list().await {
                    Ok(all) => {
                        info = all.into_iter().find(|i| i.id == g.session);
                    }
                    Err(e) => {
                        tracing::warn!(session = %g.session.0, error = %e, "re-listing sessions failed; leaving the task alone this pass");
                        return Ok(());
                    }
                }
            }
            // Its host is out of reach: the session may well be running, and
            // `info`, if any, is only what was last seen of it. A message for
            // it wakes the host (it may be asleep) and is delivered once it
            // connects.
            if self.sessions.unknown(&g.session) {
                if let (Some(h), Some(hosts)) = (&w.assignment.host, &self.hosts) {
                    if !state.is_finished() && w.undelivered().next().is_some() {
                        hosts.wake(h);
                    }
                }
                return Ok(());
            }
            // An OpenCode worker whose own `serve --stdio` child died
            // stays alive on a frozen screen; end that screen so the
            // exit below is recorded and recovery brings it back.
            if self
                .check_opencode_server(project, task, &w, &g, info.as_ref())
                .await?
            {
                return Ok(());
            }
            if !info.as_ref().is_some_and(|i| i.alive) {
                let code = info.as_ref().and_then(|i| i.exit_code);
                // The previous generation's screen, taken before recording
                // this exit below overwrites it in the fleet. Passed to
                // `recover_worker` explicitly so it does not have to rely
                // on this pre-record snapshot of `w`.
                let previous_screen = w.last_exit_screen.clone();
                // Read the last screen before the session is closed: it is
                // what a fast exit stopped on, and `recover_worker` compares
                // it with `previous_screen`. Trim and cap it here, so the
                // event log and the fleet do not keep a full viewport.
                let screen = match info {
                    Some(_) => self
                        .sessions
                        .snapshot(&g.session)
                        .await
                        .ok()
                        .map(|snap| truncate_screen(&ready::viewport(&snap)))
                        .filter(|s| !s.is_empty()),
                    None => None,
                };
                if info.is_some() {
                    // The program ended but its session is still listed (a
                    // tmux pane tmux has not closed). Close it, so the
                    // relaunch does not share its name.
                    match self.sessions.kill(&g.session).await {
                        Ok(()) | Err(CoreError::NotFound(_)) => {}
                        Err(e) => {
                            tracing::warn!(session = %g.session.0, error = %e, "closing an ended session failed")
                        }
                    }
                }
                // Decide before `Exited` is recorded: `w` is the
                // pre-exit worker, and the round tests both look
                // at a generation that has not exited yet.
                let draw_line = self.round_is_over(project, task, &w);
                self.record(
                    project,
                    task,
                    SupervisorEvent::Exited {
                        generation: g.id.clone(),
                        code,
                        screen: screen.clone(),
                    },
                )
                .await?;
                // The generation has ended: keep the status file's
                // length with the end, so lines written after it
                // do not count, when its round is over.
                if draw_line {
                    self.record_end_watermark(project, task).await;
                }
                // Queue the session wherever the end is recorded, not
                // only in `stop`: a worker that crashed and was then
                // relaunched fresh or given up never goes through it.
                if let Some(session) = &g.agent_session {
                    if self
                        .manifests
                        .resolve(&g.harness)
                        .is_some_and(|m| quark_harness::opencode::is_opencode(m))
                    {
                        self.orphan_resume_job(w.assignment.host.as_ref(), session);
                        release_held(&self.settle_state, session);
                        // While the session may be live in another
                        // server, settling it could clear the mark
                        // that server relies on: hold it against
                        // settling until recovery decides. The
                        // decision here uses only what is already
                        // in hand, so the pass never waits.
                        let key = (project.clone(), task.clone(), g.id.clone());
                        let d = self.pass_decision(&w, &g, &key).await;
                        if matches!(
                            d,
                            quark_harness::opencode::Claimed::Live
                                | quark_harness::opencode::Claimed::Unknown
                        ) {
                            self.mark_live_held(&w, session, &g.id);
                        } else {
                            match &w.assignment.host {
                                Some(host) => {
                                    self.queue_host_settle(host, session, Some(SystemTime::now()))
                                }
                                None => self.queue_settle(session, Some(SystemTime::now())),
                            }
                        }
                    }
                }
                t.exited += 1;
                // The worker ended while it was asking: its question
                // closes, it does not wait for a new generation.
                let _ = self.close_permissions(project, task).await;
                let _ = self.close_forms(project, task).await;
                if active || (state == TaskState::InReview && w.round_open()) {
                    // An active task, or one in review with a round
                    // open: start it again by itself, whatever the
                    // exit code (recover_worker handles quick exits
                    // and the limit), resuming its conversation and
                    // handing the unanswered message over again.
                    self.start_restart_job(
                        key,
                        RestartJobKind::Recover {
                            exit: ExitInfo {
                                code,
                                screen,
                                previous_screen,
                            },
                            generation: g.id.clone(),
                        },
                    )
                    .await;
                } else if !state.is_finished() {
                    self.park_ended(project, task, &g).await?;
                }
                return Ok(());
            }
            if state == TaskState::Cancelled || (state.is_finished() && w.is_released()) {
                // Cancelled or cleared while its host was out of reach.
                return self.stop(project, task, &g).await;
            }
            let snap = self.sessions.snapshot(&g.session).await.ok();
            if let Some(snap) = &snap {
                if matches!(
                    state,
                    TaskState::Running | TaskState::NeedsDecision | TaskState::InReview
                ) {
                    t.prompts += self.check_prompt(key, &g, snap).await?;
                }
            }
            if matches!(state, TaskState::Running | TaskState::Blocked) {
                if let Some(snap) = &snap {
                    t.stalls += self.check_stall(key, &g, &w, snap, state).await?;
                }
            }
            t.delivered += self.deliver(project, task).await?;
            if let Some(snap) = &snap {
                t.parked += self.check_park(key, &g, &w, snap, state).await?;
            }
            // Screen changes refresh the watch for a running worker via
            // the stale check, but an in-review worker is only reached
            // by the parking check, which is off when parking is. Keep
            // its activity current while it works on a steer, or while
            // it stopped in the middle of a new round (its turn has
            // ended, so there is no steer to work on), so the fleet
            // check counts quiet time from the last activity. This
            // runs after `check_park`, which compares the same screen
            // hash and returns early on a change: with parking on it
            // has already refreshed the watch and this is a no-op,
            // and with parking off the first look at a change still
            // refreshes `active_at` here instead of counting as idle.
            if w.review_quiet(state) {
                if let Some(snap) = &snap {
                    self.note_working_screen(key, &g, snap);
                }
            }
            if state == TaskState::Running {
                if let Some(snap) = &snap {
                    t.stale += self.check_stale(key, &g, snap).await?;
                }
            }
        } else if w.parked_since().is_some() {
            // Stopped on purpose: started again only when it is needed, and
            // never counted as a crash. Check the need here, as
            // `wake_parked` does, so a parked worker nobody needs
            // starts no job (and holds no worker slot) on every pass;
            // dropping a pending check that is no longer needed stays
            // in the pass.
            if state.is_finished() || !Self::wake_needed(&w, state) {
                self.drop_resume_check(project, task, &w).await?;
            } else {
                // A wake runs as a background job; the pass only
                // starts it. The job counts the wake when it
                // actually launches, drained into the next pass's
                // `Tick`.
                self.start_restart_job(key, RestartJobKind::Wake { opened: false })
                    .await;
            }
        } else if !w.is_released() && (active || (state == TaskState::InReview && w.round_open())) {
            // Ended earlier and not yet replaced (a crash between noticing
            // and relaunching). The session is already gone, so there is no
            // screen left to compare; the fast-exit check still applies.
            // `w.last_exit_screen` is this generation's own screen here,
            // not the previous generation's, so pass no previous screen.
            self.start_restart_job(
                key,
                RestartJobKind::Recover {
                    exit: ExitInfo {
                        code: g.exited.flatten(),
                        screen: None,
                        previous_screen: None,
                    },
                    generation: g.id.clone(),
                },
            )
            .await;
        } else if !w.is_released() && !state.is_finished() {
            self.park_ended(project, task, &g).await?;
        }
        Ok(())
    }

    async fn recover_worker(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
        exit: ExitInfo,
        t: &mut Tick,
    ) -> Result<()> {
        // In review with a round open, recovery must not fail the
        // task when a limit is reached: it stays in review, parked
        // with `stopped_mid`, and the coordinator is told once.
        // `Recover` (not `Wake`) is used for the restart itself:
        // the worker was lost, not parked on purpose, so it
        // resumes its conversation like any other recovery and
        // the unanswered message is handed over again.
        let review_round = self.state(project, task) == TaskState::InReview && w.round_open();
        // Its session may be live in another server: decide again
        // from the database, every recovery, instead of trusting a
        // set that a restart would forget. A second worker in the
        // same worktree would race it.
        if let Some(g) = w.current.as_ref() {
            if let Some(session) = &g.agent_session {
                if self
                    .manifests
                    .resolve(&g.harness)
                    .is_some_and(|m| quark_harness::opencode::is_opencode(m))
                {
                    let key = (project.clone(), task.clone(), g.id.clone());
                    let decision = self.live_decision(w, g, &key).await;
                    use quark_harness::opencode::Claimed;
                    match decision {
                        Claimed::Live => {
                            {
                                let mut watches = self.server_watches.lock().await;
                                if let Some(watch) = watches.get_mut(&key) {
                                    watch.unknown_since = None;
                                    watch.unknown_claim = None;
                                }
                            }
                            self.mark_live_held(w, session, &g.id);
                            if !w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                                self.unhealthy_locked(project, task, g, Self::LIVE_REASON)
                                    .await?;
                            }
                            return Ok(());
                        }
                        Claimed::Unknown => {
                            // A short bounded hold, looking whether
                            // the claim still moves. This worker's
                            // server is gone, so a moved claim (with
                            // the mark set, as `Unknown` implies) is
                            // another server: hold as proven Live,
                            // tell the coordinator once, look again.
                            // An unmoved claim is only "cannot tell":
                            // hold silently, then recover.
                            let (held, moved) = {
                                let now = Instant::now();
                                let mut watches = self.server_watches.lock().await;
                                let watch = watches.entry(key).or_default();
                                if watch.unknown_since.is_none() {
                                    watch.unknown_since = Some(now);
                                    watch.unknown_claim = None;
                                }
                                let current = match &w.assignment.host {
                                    Some(_) => watch.last_answer.and_then(|a| a.claim_ms),
                                    None => self.config.opencode_db.as_deref().and_then(|db| {
                                        quark_harness::opencode::session_claim_ms(db, session)
                                    }),
                                };
                                let moved = match (watch.unknown_claim, current) {
                                    (Some(prev), Some(cur)) => prev != cur,
                                    _ => false,
                                };
                                if watch.unknown_claim.is_none() {
                                    watch.unknown_claim = current;
                                }
                                if moved {
                                    // Proven: keep the hold open
                                    // until the mark clears.
                                    (true, true)
                                } else if w.assignment.host.is_some()
                                    && watch.host_decision_at.is_some_and(|at| {
                                        watch.unknown_since.is_some_and(|since| at <= since)
                                    })
                                {
                                    // No fresh decision since the
                                    // hold started: the answer in
                                    // hand is stale, keep holding
                                    // until one lands.
                                    (true, false)
                                } else {
                                    (
                                        watch.unknown_since.is_some_and(|since| {
                                            now.duration_since(since) < self.config.unknown_hold
                                        }),
                                        false,
                                    )
                                }
                            };
                            if held {
                                self.mark_live_held(w, session, &g.id);
                                if moved
                                    && !w.health().is_some_and(|u| u.reason == Self::LIVE_REASON)
                                {
                                    self.unhealthy_locked(project, task, g, Self::LIVE_REASON)
                                        .await?;
                                }
                                return Ok(());
                            }
                            // The hold ran out: the session may be
                            // settled again, with the exit as the
                            // claim deadline.
                            self.release_live_hold_and_queue(session, &g.id, g.exited_at);
                            tracing::warn!(%project, %task, %session, "cannot tell whether the OpenCode session is live elsewhere after the hold; recovering anyway");
                        }
                        Claimed::NotLive => {
                            let mut watches = self.server_watches.lock().await;
                            if let Some(watch) = watches.get_mut(&key) {
                                watch.unknown_since = None;
                                watch.unknown_claim = None;
                            }
                            drop(watches);
                            if w.health().is_some_and(|u| u.reason == Self::LIVE_REASON) {
                                self.healthy_locked(project, task, &g.id).await?;
                            }
                            self.release_live_hold_and_queue(session, &g.id, g.exited_at);
                        }
                    }
                }
            }
        }
        let how = match exit.code {
            Some(crate::hosts::NO_WORKTREE) if w.assignment.host.is_some() => {
                "could not start: its worktree was missing on the worker host".to_string()
            }
            Some(c) => format!("ended with exit code {c}"),
            None => "ended".to_string(),
        };
        // A missing worktree on a worker host is taken again before the
        // relaunch, so it gets its recoveries like any other end. Every
        // other non-zero end that never got going is stopped here instead:
        // relaunched, it lands on the same start-up problem. Failing the
        // task (rather than asking a decision) is what stops it, since a
        // decision raised first would be unanswerable once the task has
        // finished; the failure, with the last screen in it, is what a
        // person or the coordinator sees.
        if let Some(reason) = early_exit_reason(
            &how,
            exit.code,
            exit.code == Some(crate::hosts::NO_WORKTREE) && w.assignment.host.is_some(),
            w.current.as_ref().and_then(|g| g.started_at),
            SystemTime::now(),
            self.config.fast_exit_after,
            exit.screen.as_deref(),
            exit.previous_screen.as_deref(),
        ) {
            if review_round {
                return self.park_review_round_limit(project, task, w, reason).await;
            }
            tracing::warn!(%project, %task, %reason, "a worker kept exiting before it got going; failing the task instead of recovering it");
            self.fail_if_still_needed(
                project,
                task,
                Cause::Recover,
                w.current.as_ref().map(|g| g.id.as_str()),
                None,
                reason,
            )
            .await?;
            return Ok(());
        }
        let host_lost = w.assignment.host.is_some() && lost(w, exit.code);
        // Read again: recording this exit starts the count over after a long
        // run, and `w` is from before that.
        let host_losses = self.worker(project, task)?.host_losses;
        let spent = match host_lost {
            true => (host_losses >= self.config.max_host_losses).then(|| {
                format!(
                    "its worker host was lost {} times in a row while it worked; its work is in \
                     its last checkpoint, and relaunching the task carries on from there",
                    host_losses + 1
                )
            }),
            false => (w.recoveries >= self.config.max_recoveries).then(|| {
                format!(
                    "the worker's session {how} and was restarted {} times already",
                    w.recoveries
                )
            }),
        };
        if let Some(reason) = spent {
            if review_round {
                return self.park_review_round_limit(project, task, w, reason).await;
            }
            self.fail_if_still_needed(
                project,
                task,
                Cause::Recover,
                w.current.as_ref().map(|g| g.id.as_str()),
                None,
                reason,
            )
            .await?;
            return Ok(());
        }
        if let (true, Some(h), Some(hosts)) = (host_lost, &w.assignment.host, &self.hosts) {
            if !hosts.may_restart(h) {
                tracing::debug!(%project, %task, host = %h, "waiting for room on the worker host before starting its lost worker again");
                return Ok(());
            }
        }
        // A settle-cancel job still running for the previous
        // generation's session: defer before asking the host again
        // for its worktree or conversation.
        if let Some(session) = w.current.as_ref().and_then(|g| g.agent_session.clone()) {
            if self.resume_job_blocking(w.assignment.host.as_ref(), &session) {
                return Ok(());
            }
        }
        // First, so the conversation is looked for on a host that is there.
        // While a "cannot tell" is being asked again, the worktree is
        // already taken again; only the check itself repeats.
        let waiting = w.resume_pending().is_some();
        let mut on_host = waiting;
        if !waiting {
            on_host = self.retake_host_worktree(project, task, w).await?;
            self.bring_back_conversation(w).await;
        }
        let Some(decision) = self.resume_decision(project, task, w, false, None).await? else {
            return Ok(());
        };
        if waiting {
            on_host = self.retake_host_worktree(project, task, w).await?;
            self.bring_back_conversation(w).await;
        }
        let resume = decision.resume;
        let what = if resume {
            "the same conversation, resumed"
        } else {
            "a new session"
        };
        let mut note = format!(
            "Your previous session {how}. This is {what} in the same worktree, which \
             still has all of your work: check `git status` and the log, then carry on."
        );
        if on_host {
            note = format!(
                "Your previous session {how}. This is {what}. If your worker host restarted, \
                 your worktree was restored from Quark's last checkpoint of it, taken every few \
                 minutes, so the newest changes may be missing: run `git fetch`, compare with \
                 what you pushed, check `git status` and the log, then carry on."
            );
        }
        if decision.unknown {
            note = format!(
                "{note} Quark could not tell whether your previous conversation still exists, \
                 so this is a new session; your worktree still has all of your work."
            );
        }
        match self
            .launch(
                project,
                task,
                Cause::Recover,
                Some(&note),
                None,
                resume,
                SettleWait::Short,
                None,
            )
            .await
        {
            Ok(_) => {
                t.recovered += 1;
                t.recovered_tasks.push(task.clone());
                Ok(())
            }
            // The host is connected but its harness will not prepare: a
            // retry on the next tick would meet the same prepare, so the
            // task fails with the cause. A later relaunch, once the host
            // is healthy, starts it again; the worktree is kept.
            Err(e) => {
                if matches!(e, LaunchError::NotNeeded) {
                    // The task ended or went into review meanwhile:
                    // the report already counts, no worker is needed.
                    return Ok(());
                }
                if e.is_settle_pending() {
                    // The settle is still stopping: retry next pass,
                    // without counting a recovery or failing the task.
                    return Ok(());
                }
                let Some(reason) = e.prepare_failed().map(str::to_string) else {
                    return Err(e.into_core());
                };
                if review_round {
                    return self.park_review_round_limit(project, task, w, reason).await;
                }
                self.fail_if_still_needed(
                    project,
                    task,
                    Cause::Recover,
                    w.current.as_ref().map(|g| g.id.as_str()),
                    None,
                    reason,
                )
                .await?;
                Ok(())
            }
        }
    }

    /// A worker host can lose its clones with it (a crash, or a host
    /// replaced by its doctor): take the task's worktree again before a
    /// worker starts there, which restores the work from the task's last
    /// checkpoint when the clone is gone. Returns whether the worker is on
    /// a worker host.
    async fn retake_host_worktree(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
    ) -> Result<bool> {
        let Some(h) = &w.assignment.host else {
            return Ok(false);
        };
        let a = &w.assignment;
        self.host_ready(h).await?;
        self.worktrees
            .get(&WorktreeRequest {
                project: project.clone(),
                task: task.clone(),
                repo: a.repo.clone(),
                branch: a.branch.clone(),
                base: a.base.clone(),
                host: a.host.clone(),
            })
            .await?;
        Ok(true)
    }

    /// The worker of a task in review ended (its host crashed or restarted,
    /// or it exited by itself): park it, so it is woken (and its worktree
    /// taken again) when it is needed, rather than left ended with nothing
    /// to bring it back for the next message.
    async fn park_ended(&self, project: &ProjectId, task: &TaskId, g: &Generation) -> Result<()> {
        tracing::info!(%project, %task, generation = %g.id, "worker ended while it waited; parking it to be woken when it is needed");
        self.record(
            project,
            task,
            SupervisorEvent::Parked {
                generation: g.id.clone(),
                idle_secs: 0,
                stopped_mid: false,
                background_command: None,
            },
        )
        .await
    }

    /// A worker in review with a round open could not be started
    /// again (its restart limit was reached, or it kept exiting
    /// before it got going): tell the coordinator once, then park
    /// it with `stopped_mid`. The telling is a `supervisor`
    /// event the coordinator wakes on, recorded before the park,
    /// once per generation and kept across a restart; only then
    /// may it be parked. Never fails the task for this.
    async fn park_review_round_limit(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
        reason: String,
    ) -> Result<()> {
        let Some(g) = w.current.as_ref() else {
            return Ok(());
        };
        if w.round_limit_told.as_deref() != Some(g.id.as_str()) {
            tracing::warn!(%project, %task, generation = %g.id, "a worker in review could not be started again; telling the coordinator and parking it until its next message");
            self.record(
                project,
                task,
                SupervisorEvent::RoundLimitTold {
                    generation: g.id.clone(),
                    reason,
                },
            )
            .await?;
        }
        self.record(
            project,
            task,
            SupervisorEvent::Parked {
                generation: g.id.clone(),
                idle_secs: 0,
                stopped_mid: true,
                background_command: None,
            },
        )
        .await
    }

    /// Refresh the watch's activity when an in-review worker working on
    /// a steer changes its screen, so `quiet_workers` sees its last
    /// activity (the parking check does this too, when it runs).
    fn note_working_screen(&self, key: &Key, g: &Generation, snap: &Snapshot) {
        let screen = hash(&snap.bytes);
        let mut watches = self.watches.lock().unwrap();
        if let Some(watch) = watches.get_mut(key).filter(|x| x.generation == g.id) {
            if !watch.seen_screen {
                watch.screen = screen;
                watch.seen_screen = true;
                watch.active_at = Instant::now();
                return;
            }
            if watch.screen != screen {
                watch.screen = screen;
                watch.active_at = Instant::now();
                watch.screen_changed_at = Some(SystemTime::now());
                self.drop_no_sign_of_life(key);
            }
        }
    }

    /// Park the worker if it has waited in review or on a decision with
    /// nothing to do for [`Config::park_after`]: no screen change, no
    /// message from it, none waiting for it or unanswered, no prompt on its
    /// screen (answering one needs the screen), healthy, and able to
    /// resume its conversation (a worker that would wake
    /// without it is left running). It is stopped and its worktree kept;
    /// [`Supervisor::wake`] starts it again. The caller holds the task's
    /// lock. Returns 1 when it was parked.
    async fn check_park(
        &self,
        key: &Key,
        g: &Generation,
        w: &Worker,
        snap: &Snapshot,
        state: TaskState,
    ) -> Result<usize> {
        let Some(after) = self.config.park_after else {
            return Ok(0);
        };
        if !matches!(state, TaskState::InReview | TaskState::NeedsDecision) {
            return Ok(0);
        }
        let screen = hash(&snap.bytes);
        let idle = {
            let mut watches = self.watches.lock().unwrap();
            let Some(watch) = watches.get_mut(key).filter(|x| x.generation == g.id) else {
                return Ok(0);
            };
            if !watch.seen_screen {
                watch.screen = screen;
                watch.seen_screen = true;
                watch.active_at = Instant::now();
                return Ok(0);
            }
            if watch.screen != screen {
                watch.screen = screen;
                watch.active_at = Instant::now();
                watch.screen_changed_at = Some(SystemTime::now());
                self.drop_no_sign_of_life(key);
                return Ok(0);
            }
            if watch.prompt.is_some() {
                return Ok(0);
            }
            watch.active_at.elapsed()
        };
        let (project, task) = key;
        // Stopped in the middle of a new round: a `working` report
        // after a `done`, turn ended, task in review or on a decision.
        // Parking now would kill a background command still running
        // (OpenCode resumes from the screen, and the command would
        // never come back), and nobody would be told. Wait instead:
        // the fleet check nudges it once and then wakes the
        // coordinator, and only then may it be parked. Cheap checks
        // come first, and the wake gate before any host question, so
        // a worker host is asked only when parking is otherwise
        // decided; the question itself is time-bounded.
        // Every open round in review, not only a stopped-mid one:
        // a worker still in a turn whose last word is `working`,
        // or with a message it never reacted to, must not be
        // parked before the fleet check has nudged it and the
        // coordinator was woken, or it would be woken at once
        // again by `wake_needed` and parked again, for ever.
        let stopped_mid =
            w.stopped_mid() || w.stopped_read() || (state == TaskState::InReview && w.round_open());
        if stopped_mid {
            if idle < after
                || w.undelivered().next().is_some()
                || w.health().is_some()
                || self.has_open_permission(project, task)
                || prompt::detect(&ready::viewport(snap)).is_some()
            {
                return Ok(0);
            }
            if w.mid_round_woken.as_deref() != Some(g.id.as_str()) {
                return Ok(0);
            }
            // An unanswered message from a coordinator or a person
            // still keeps it from being parked, as for every worker;
            // only the fleet check's own nudge (which is what was
            // sent to get the wake) does not.
            if w.steers.iter().any(|s| {
                s.delivered_to.as_deref() == Some(g.id.as_str())
                    && s.answered_at.is_none()
                    && !s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
            }) {
                return Ok(0);
            }
            let bg =
                tokio::time::timeout(BACKGROUND_ASK_TIMEOUT, self.background_state(project, task))
                    .await
                    .unwrap_or(BackgroundState::Unknown);
            let may_park = match bg {
                BackgroundState::None => true,
                // Cannot tell (every agent but OpenCode, an older
                // relay, a host out of reach): the fleet check
                // nudged and woke at the usual times, but parking
                // waits until the background limit, so a command
                // that may be running gets its chance.
                BackgroundState::Unknown => idle >= self.config.background_limit,
                // A command is running: the coordinator was told at
                // the limit; park only after another `park_after`
                // of quiet past it, so it cannot run for ever.
                BackgroundState::Running => idle >= self.config.background_limit + after,
            };
            if !may_park || !self.resumable(w).await.unwrap_or(false) {
                return Ok(0);
            }
            return self.park_now(project, task, g, idle, true).await;
        }
        if idle < after
            || w.undelivered().next().is_some()
            || w.unanswered().is_some()
            || w.health().is_some()
            || self.has_open_permission(project, task)
            || prompt::detect(&ready::viewport(snap)).is_some()
            || !self.resumable(w).await.unwrap_or(false)
        {
            return Ok(0);
        }
        // Last, only when parking is otherwise decided: a command
        // still running must not be killed silently here either.
        // `Unknown` (every agent but OpenCode, an older relay) may
        // park as before, or a waiting worker of another agent
        // would never be parked. `Running` first wakes the
        // coordinator (the fleet check, from `background_waiting`),
        // and only then, past the background limit plus another
        // `park_after`, may it be parked.
        let bg = tokio::time::timeout(BACKGROUND_ASK_TIMEOUT, self.background_state(project, task))
            .await
            .unwrap_or(BackgroundState::Unknown);
        if matches!(bg, BackgroundState::Running)
            && (w.mid_round_woken.as_deref() != Some(g.id.as_str())
                || idle < self.config.background_limit + after)
        {
            return Ok(0);
        }
        self.park_now(project, task, g, idle, false).await
    }

    async fn park_now(
        &self,
        project: &ProjectId,
        task: &TaskId,
        g: &Generation,
        idle: Duration,
        stopped_mid: bool,
    ) -> Result<usize> {
        tracing::info!(%project, %task, generation = %g.id, idle_secs = idle.as_secs(), stopped_mid, "parking an idle worker");
        // Record the command whenever one is known, not only for
        // stopped_mid: a waiting worker parked with a command
        // still running is told it on waking.
        let background_command = self.background_job_text(project, task).await;
        self.record(
            project,
            task,
            SupervisorEvent::Parked {
                generation: g.id.clone(),
                idle_secs: idle.as_secs(),
                stopped_mid,
                background_command,
            },
        )
        .await?;
        self.stop(project, task, g).await?;
        Ok(1)
    }

    /// Start a parked worker again now, for a person who opened its
    /// terminal: told to wait for their message rather than to carry on.
    /// Returns whether it woke; a worker that is not parked, or whose task
    /// finished, is left as it is.
    pub async fn wake_now(
        &self,
        project: &ProjectId,
        task: &TaskId,
        start_id: Option<&str>,
    ) -> Result<bool> {
        let key = (project.clone(), task.clone());
        self.refresh().await?;
        let was_parked = self
            .worker(project, task)
            .is_ok_and(|w| w.parked_since().is_some());
        // A background wake may be on its way: wait for it, then go
        // on and wake inline. The job may have found nothing to do
        // (a `Wake { opened: false }` started by a pass), in which
        // case this opening is what makes it needed; under the
        // lock, `wake_parked` looks at `parked_since` again, so a
        // worker the job did wake is not started twice.
        if self
            .restart_jobs
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|entry| entry.running)
        {
            self.await_restart_job(&key).await;
        }
        self.clear_restart_job(&key);
        let _guard = self.lock(&key).await;
        self.refresh().await?;
        if self.wake_parked(project, task, true, start_id).await? {
            return Ok(true);
        }
        // The job that was waited on may have woken it.
        Ok(was_parked
            && self
                .worker(project, task)
                .is_ok_and(|w| w.parked_since().is_none()))
    }

    /// Start a parked worker again if it is needed: a message is waiting
    /// for it, or its task is running again (its decision was answered).
    /// The caller holds the task's lock; the wake itself runs as a
    /// background restart job, so a slow host holds up only this task.
    /// Returns whether a job was started (or one is already running).
    async fn wake(&self, project: &ProjectId, task: &TaskId) -> Result<bool> {
        let key = (project.clone(), task.clone());
        Ok(self
            .start_restart_job(&key, RestartJobKind::Wake { opened: false })
            .await
            || self
                .restart_jobs
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|entry| entry.running))
    }

    /// Whether a parked worker is needed now, without an opening:
    /// a message is waiting for it, a pending check was opened, or
    /// its task is running again. The pass checks this before
    /// starting a wake job, so a parked worker that nobody needs
    /// does not spawn a job on every pass.
    fn wake_needed(w: &Worker, state: TaskState) -> bool {
        w.undelivered().next().is_some()
            // A pending check a person opened keeps its worker
            // needed on ticks, with no message waiting and the
            // task in review.
            || w.resume_pending().is_some_and(|p| p.opened)
            // Parked wrongly with a round still open (parked with
            // `stopped_mid: false` before the round was seen): wake
            // it once. A `stopped_mid` park was decided after the
            // coordinator was told, so it still waits for a message.
            // In review only: a task waiting on a decision parks
            // and wakes by message, as before.
            || (state == TaskState::InReview
                && w.round_open()
                && !w.parked.as_ref().is_some_and(|p| p.stopped_mid))
            || matches!(
                state,
                TaskState::Running | TaskState::Blocked | TaskState::Paused
            )
    }

    /// [`Supervisor::wake`], or with `opened` whether needed or not. It
    /// continues its conversation when it can, else starts fresh in the
    /// same worktree with what it missed. A finished task's worker stays
    /// stopped.
    async fn wake_parked(
        &self,
        project: &ProjectId,
        task: &TaskId,
        opened: bool,
        start_id: Option<&str>,
    ) -> Result<bool> {
        let w = self.worker(project, task)?;
        // A deferred opening remembered its id on the pending check.
        let pending_start_id = w.resume_pending().and_then(|p| p.start_id.clone());
        let start_id = start_id.or(pending_start_id.as_deref());
        if w.parked_since().is_none() || w.is_released() {
            return Ok(false);
        }
        let state = self.state(project, task);
        let since = (state, self.log.head().await?);
        let previous = w.current.as_ref().map(|g| g.id.clone());
        let waiting = w.undelivered().next().is_some();
        let needed = opened || Self::wake_needed(&w, state);
        if state.is_finished() || !needed {
            // No longer needed (message withdrawn, task finished): drop
            // the pending check so the next one starts a fresh window.
            self.drop_resume_check(project, task, &w).await?;
            return Ok(false);
        }
        // Remember an opening in the pending check itself, so ticks
        // after a restart still carry it.
        if opened && w.resume_pending().is_some_and(|p| !p.opened) {
            let generation = w.current.as_ref().unwrap().id.clone();
            self.record(
                project,
                task,
                SupervisorEvent::ResumeCheck {
                    generation,
                    opened: true,
                    start_id: start_id.map(str::to_owned),
                },
            )
            .await?;
        }
        // A settle-cancel job still running for the parked
        // generation's session: defer before asking the host again
        // for its worktree or conversation.
        if let Some(session) = w.current.as_ref().and_then(|g| g.agent_session.clone()) {
            if self.resume_job_blocking(w.assignment.host.as_ref(), &session) {
                return Ok(false);
            }
        }
        // A host asleep is woken first, so its conversation can be found,
        // and the task's worktree taken again: a replaced host has lost it.
        // While a "cannot tell" is being asked again, the worktree is
        // already taken again; only the check itself repeats.
        let retrying = w.resume_pending().is_some();
        let mut on_host = retrying;
        if !retrying {
            on_host = self.retake_host_worktree(project, task, &w).await?;
            self.bring_back_conversation(&w).await;
        }
        let Some(decision) = self
            .resume_decision(project, task, &w, opened, start_id)
            .await?
        else {
            return Ok(false);
        };
        if retrying {
            on_host = self.retake_host_worktree(project, task, &w).await?;
            self.bring_back_conversation(&w).await;
        }
        let resume = decision.resume;
        let mut note = String::from("You were stopped while you waited, to free resources. ");
        if let Some(cmd) = w.parked.as_ref().and_then(|p| p.background_command.clone()) {
            note.push_str(&format!(
                "A background command was still running when you were stopped: {cmd}. \
                 It was stopped with you; run it again if you still need its result. "
            ));
        }
        if decision.unknown {
            note.push_str(
                "Quark could not tell whether your previous conversation still exists, so this is a new session. ",
            );
        }
        note.push_str(match (resume, on_host) {
            (true, _) => "This resumes your conversation in the same worktree. ",
            (false, false) => {
                "This is a new session in the same worktree, which still has all of your work: \
                 check `git status` and the log. "
            }
            (false, true) => {
                "This is a new session. If your worker host restarted, your worktree was \
                 restored from Quark's last checkpoint of it, taken every few minutes, so the \
                 newest changes may be missing: check `git status` and the log. "
            }
        });
        note.push_str(match (decision.opened, waiting) {
            (true, false) => {
                "A person opened your terminal: wait for their message and do nothing until it \
                 comes."
            }
            _ => "Read what follows and carry on.",
        });
        tracing::info!(%project, %task, resume, opened = decision.opened, "waking a parked worker");
        match self
            .launch(
                project,
                task,
                Cause::Wake,
                Some(&note),
                None,
                resume,
                // Even an opening defers: the opening is remembered
                // below and the next pass wakes the worker, so
                // opening a terminal never waits on a settle.
                SettleWait::Short,
                start_id,
            )
            .await
        {
            Ok(_) => {
                // The wake happened: forget an opening remembered
                // while it was deferred.
                self.drop_resume_check(project, task, &w).await?;
                Ok(true)
            }
            // As in recovery: a prepare that fails now will fail on the
            // next tick too, so fail the task with the cause instead of
            // leaving it parked to be retried. A later relaunch works
            // once the host is healthy.
            Err(e) => {
                if matches!(e, LaunchError::NotNeeded) {
                    // The task ended meanwhile: stay as it is.
                    return Ok(false);
                }
                if e.is_settle_pending() {
                    // The settle is still stopping: stay parked and
                    // try again on the next pass. A person opening
                    // the terminal is remembered in the event log,
                    // since the next pass wakes with `opened`
                    // false and would otherwise find nothing waiting
                    // and leave the worker parked.
                    if opened && !w.resume_pending().is_some_and(|pending| pending.opened) {
                        if let Some(generation) = w.current.as_ref().map(|g| g.id.clone()) {
                            self.record(
                                project,
                                task,
                                SupervisorEvent::ResumeCheck {
                                    generation,
                                    opened: true,
                                    start_id: start_id.map(str::to_owned),
                                },
                            )
                            .await?;
                        }
                    }
                    return Ok(false);
                }
                let Some(reason) = e.prepare_failed().map(str::to_string) else {
                    return Err(e.into_core());
                };
                self.fail_if_still_needed(
                    project,
                    task,
                    Cause::Wake,
                    previous.as_deref(),
                    Some(since),
                    reason,
                )
                .await?;
                Ok(false)
            }
        }
    }

    /// Put a stopped worker's conversation back on its worker host, if the
    /// host lost it. Without it the worker starts a new session.
    async fn bring_back_conversation(&self, w: &Worker) {
        let (Some(h), Some(worktree)) = (&w.assignment.host, &w.worktree) else {
            return;
        };
        let harness = w
            .current
            .as_ref()
            .map_or(&w.assignment.harness, |g| &g.harness);
        let (Some(m), Some(place)) = (
            self.manifests.resolve(harness),
            self.hosts.as_ref().and_then(|hs| hs.connected(h)),
        ) else {
            return;
        };
        if !m.launch.can_resume() {
            return;
        }
        match place
            .restore_conversation(m, &worktree.path, w.worktree_at)
            .await
        {
            Ok(true) => {
                tracing::info!(task = %w.task, host = %h, "put the worker's conversation back on its host")
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(task = %w.task, host = %h, error = %e, "could not put the worker's conversation back on its host")
            }
        }
    }

    /// Whether the worker's next generation can continue its conversation:
    /// its harness resumes, and has logged a conversation in the worktree
    /// since this task took it. A worker host is asked; one that is not
    /// connected is an error, to try again, rather than a worker started
    /// without a conversation it has. A harness that resumes by an id
    /// Quark chose (`launch.session_id`) instead needs the previous
    /// generation's id and proof that id still exists: `--session`
    /// creates a missing session, so resuming a gone one would silently
    /// start a new conversation under the old id. On a worker host the
    /// host's relay gives that proof from its own OpenCode database; an
    /// older relay is not proof, so the worker starts fresh at once.
    /// "Cannot tell" is kept apart: waking and recovery ask again over
    /// about a minute before starting fresh, and `check_park` only
    /// parks what this proves resumable.
    async fn resume_state(&self, w: &Worker) -> Result<ResumeState> {
        let Some(worktree) = &w.worktree else {
            return Ok(ResumeState::Fresh);
        };
        let harness = w
            .current
            .as_ref()
            .map_or(&w.assignment.harness, |g| &g.harness);
        let Some(m) = self.manifests.resolve(harness) else {
            return Ok(ResumeState::Fresh);
        };
        if !m.launch.can_resume() {
            return Ok(ResumeState::Fresh);
        }
        if m.launch.session_id.is_some() {
            let Some(id) = w
                .current
                .as_ref()
                .filter(|g| g.harness == *harness)
                .and_then(|g| g.agent_session.as_deref())
            else {
                return Ok(ResumeState::Fresh);
            };
            let Some(h) = &w.assignment.host else {
                return Ok(match self.conversations.as_ref() {
                    Some(c) => match c.session_state(m, id) {
                        quark_harness::opencode::SessionState::Present => ResumeState::Resume,
                        quark_harness::opencode::SessionState::Absent => ResumeState::Fresh,
                        quark_harness::opencode::SessionState::Unknown => ResumeState::Unknown,
                    },
                    None => ResumeState::Fresh,
                });
            };
            let place = || self.hosts.as_ref().and_then(|hs| hs.connected(h));
            let gone = || CoreError::Backend(format!("worker host {h} is not connected"));
            let there = place().ok_or_else(gone)?;
            return match there.opencode_session_exists(id).await {
                Ok(Some(quark_harness::opencode::SessionState::Present)) => Ok(ResumeState::Resume),
                Ok(Some(quark_harness::opencode::SessionState::Absent)) => Ok(ResumeState::Fresh),
                Ok(Some(quark_harness::opencode::SessionState::Unknown)) => {
                    Ok(ResumeState::Unknown)
                }
                // A relay too old to know the question: fresh at once.
                Ok(None) => Ok(ResumeState::Fresh),
                Err(_) if place().is_none() => Err(gone()),
                Err(e) => {
                    tracing::warn!(task = %w.task, host = %h, error = %e, "could not check the worker's OpenCode session on its host");
                    Ok(ResumeState::Unknown)
                }
            };
        }
        Ok(match &w.assignment.host {
            None => ResumeState::of(
                self.conversations
                    .as_ref()
                    .is_some_and(|c| c.exists(m, &worktree.path, &w.assignment.env, w.worktree_at)),
            ),
            Some(h) => {
                let place = || self.hosts.as_ref().and_then(|hs| hs.connected(h));
                let gone = || CoreError::Backend(format!("worker host {h} is not connected"));
                let there = place().ok_or_else(gone)?;
                match there
                    .has_conversation(m, &worktree.path, w.worktree_at)
                    .await
                {
                    Ok(found) => ResumeState::of(found),
                    Err(_) if place().is_none() => return Err(gone()),
                    Err(e) => {
                        tracing::warn!(task = %w.task, host = %h, error = %e, "could not look for the worker's conversation on its host");
                        ResumeState::Fresh
                    }
                }
            }
        })
    }

    /// [`Self::resume_state`] as a yes/no: only a proven resume parks.
    async fn resumable(&self, w: &Worker) -> Result<bool> {
        Ok(matches!(self.resume_state(w).await?, ResumeState::Resume))
    }

    /// Drop a pending check that is no longer needed, so the next
    /// check starts a fresh window instead of inheriting a stale one.
    async fn drop_resume_check(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
    ) -> Result<()> {
        if let Some(p) = w.resume_pending() {
            self.record(
                project,
                task,
                SupervisorEvent::ResumeCheckDropped {
                    generation: p.generation.clone(),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// The decision to launch with, or `None` to wait for a later tick:
    /// a "cannot tell" is recorded and asked again over
    /// [`Config::session_check_window`], on [`Config::session_check_interval`]
    /// spacing, before a new conversation is started for it. Absent and
    /// an old relay decide fresh at once; present decides resume at
    /// once. The wait is a recorded [`SupervisorEvent::ResumeCheck`], so
    /// a restart of quarkd in the middle keeps the same pending check
    /// and starts no second worker. A fresh start needs several asks
    /// spread over the window with no long break: if the last ask is
    /// longer ago than the window (quarkd was down, or the need went
    /// away and came back), the window starts again from this ask, so
    /// one old "cannot tell" never decides fresh at once.
    async fn resume_decision(
        &self,
        project: &ProjectId,
        task: &TaskId,
        w: &Worker,
        opened: bool,
        start_id: Option<&str>,
    ) -> Result<Option<ResumeDecision>> {
        let was_opened = w.resume_pending().is_some_and(|p| p.opened);
        let opened = opened || was_opened;
        let decide = |resume: bool, unknown: bool| ResumeDecision {
            resume,
            unknown,
            opened,
        };
        match self.resume_state(w).await? {
            ResumeState::Resume => Ok(Some(decide(true, false))),
            ResumeState::Fresh => Ok(Some(decide(false, false))),
            ResumeState::Unknown => {
                let Some(generation) = w.current.as_ref().map(|g| g.id.clone()) else {
                    return Ok(Some(decide(false, false)));
                };
                let now = SystemTime::now();
                let since = |t: SystemTime| now.duration_since(t).unwrap_or_default();
                match w.resume_pending() {
                    Some(p) if since(p.last_at) > self.config.session_check_window => {
                        // A long break: start the window again, fresh.
                        // The passed start id wins, else the pending
                        // check's survives, as in the last branch.
                        let start_id = start_id.map(str::to_owned).or_else(|| p.start_id.clone());
                        self.drop_resume_check(project, task, w).await?;
                        self.record(
                            project,
                            task,
                            SupervisorEvent::ResumeCheck {
                                generation,
                                opened,
                                start_id,
                            },
                        )
                        .await?;
                        Ok(None)
                    }
                    Some(p)
                        if p.checks >= MIN_SESSION_CHECKS
                            && since(p.first_at) >= self.config.session_check_window =>
                    {
                        if !p.noted {
                            self.record(
                                project,
                                task,
                                SupervisorEvent::ResumeUnknown { generation },
                            )
                            .await?;
                        }
                        Ok(Some(decide(false, true)))
                    }
                    Some(p) if since(p.last_at) < self.config.session_check_interval => Ok(None),
                    _ => {
                        // The first "cannot tell" records the
                        // opening's start id; later passes keep
                        // the pending check's.
                        let pending_start_id = w.resume_pending().and_then(|p| p.start_id.clone());
                        self.record(
                            project,
                            task,
                            SupervisorEvent::ResumeCheck {
                                generation,
                                opened,
                                start_id: start_id.map(str::to_owned).or(pending_start_id),
                            },
                        )
                        .await?;
                        Ok(None)
                    }
                }
            }
        }
    }

    /// Watch the worker's screen for a prompt waiting for a keypress. One
    /// that stays [`Config::prompt_after`] is recorded as the worker asking
    /// it (so it reaches the coordinator and the user like any question,
    /// and [`Supervisor::answer`] picks the choice on screen); one that goes
    /// away unanswered was answered in the terminal, and its question
    /// closes. The caller holds the task's lock. Returns how many questions
    /// were asked or closed.
    async fn check_prompt(&self, key: &Key, g: &Generation, snap: &Snapshot) -> Result<usize> {
        // The same menu seen by the hook (`form:<id>`) and by the screen
        // is asked once, as the form. A screen prompt is not asked
        // beside an open form for this generation.
        if self.open_form_key(&key.0, &key.1, &g.id).is_some() {
            return Ok(0);
        }
        let screen = ready::viewport(snap);
        let found = prompt::detect(&screen).map(|mut p| {
            // A one-time agreement is asked as itself, the line a person reads first.
            if let Some(c) = self
                .manifests
                .resolve(&g.harness)
                .and_then(|m| quark_harness::consents::showing(m, &screen))
            {
                p.context.push(quark_harness::consents::ask_line(c));
            }
            p
        });
        let now = Instant::now();
        let (ask, close) = {
            let mut watches = self.watches.lock().unwrap();
            let Some(w) = watches.get_mut(key).filter(|w| w.generation == g.id) else {
                return Ok(0);
            };
            match found {
                Some(p) => match w.prompt.as_mut().filter(|s| s.prompt.key == p.key) {
                    Some(s) => {
                        s.seen_at = now;
                        s.prompt = p;
                        let due = !s.asked
                            && now.saturating_duration_since(s.since) >= self.config.prompt_after;
                        if due {
                            s.asked = true;
                        }
                        (due.then(|| s.prompt.clone()), None)
                    }
                    None => {
                        // Another prompt replaced it: the earlier one was
                        // answered.
                        let close = w.prompt.take().filter(|s| s.asked).map(|s| s.prompt.key);
                        w.prompt = Some(PromptSeen {
                            prompt: p,
                            since: now,
                            seen_at: now,
                            asked: false,
                        });
                        (None, close)
                    }
                },
                None => match &w.prompt {
                    Some(s) if now.saturating_duration_since(s.seen_at) >= PROMPT_GONE => {
                        let s = w.prompt.take().expect("checked");
                        (None, s.asked.then_some(s.prompt.key))
                    }
                    _ => (None, None),
                },
            }
        };
        let (project, task) = key;
        let open = |k: &str| {
            self.ledger
                .states()
                .get(project, task)
                .is_some_and(|r| r.open_decisions.contains(k))
        };
        let mut n = 0;
        if let Some(k) = close.filter(|k| open(k)) {
            tracing::info!(%task, key = %k, "a prompt left the worker's screen; its question is closed");
            self.transition(project, task, TaskEvent::DecisionAnswered { key: k })
                .await?;
            n += 1;
        }
        if let Some(p) = ask.filter(|p| !open(&p.key)) {
            tracing::info!(%task, key = %p.key, "a prompt waits on the worker's screen; asking it");
            let envelope = WorkerIdentity::new(task.clone(), &g.id)
                .via_file()
                .envelope(
                    Transport::Screen,
                    WorkerMessage::Ask {
                        key: p.key.clone(),
                        question: p.question(),
                    },
                );
            use quark_core::worker::WorkerProtocol as _;
            self.recorder.receive(envelope).await?;
            n += 1;
        }
        Ok(n)
    }

    /// Whether a prompt is on the worker's screen, as of the last pass.
    /// Typed text would land in it, so steering waits.
    fn prompt_on_screen(&self, key: &Key, generation: &str) -> bool {
        self.watches
            .lock()
            .unwrap()
            .get(key)
            .is_some_and(|w| w.generation == generation && w.prompt.is_some())
    }

    /// Answer the prompt on the worker's screen asked under `key`: move its
    /// cursor to the choice `answer` names and press Enter.
    async fn answer_prompt(
        &self,
        project: &ProjectId,
        task: &TaskId,
        key: &str,
        answer: &str,
    ) -> Result<String> {
        // Forms are answered only through the harness API by id, never
        // by pressing keys into a menu.
        if prompt::is_form_key(key) {
            return Err(CoreError::Invalid(
                "this question is answered through the harness API, not on the screen".into(),
            ));
        }
        let lock_key = (project.clone(), task.clone());
        let _guard = self.lock(&lock_key).await;
        self.refresh().await?;
        let open = self
            .ledger
            .states()
            .get(project, task)
            .is_some_and(|r| r.open_decisions.contains(key));
        if !open {
            return Err(CoreError::NotFound(format!(
                "open decision {key} on {task}"
            )));
        }
        let g = self.live(project, task)?;
        let mut chosen: Option<(usize, String)> = None;
        let mut pressed = false;
        for _ in 0..PROMPT_KEYS {
            let snap = self.sessions.snapshot(&g.session).await?;
            let Some(p) = prompt::detect(&ready::viewport(&snap)).filter(|p| p.key == key) else {
                break;
            };
            let (target, _) = match &chosen {
                Some(c) => c.clone(),
                None => {
                    let i = p.choice(answer).map_err(CoreError::Invalid)?;
                    let c = (i, p.options[i].clone());
                    chosen = Some(c.clone());
                    c
                }
            };
            // A prompt answered by a key (`Press y to accept…`) takes it
            // alone; a menu, arrows until its cursor is there, then Enter.
            if let Some(k) = p.keys.get(target) {
                self.sessions.input(&g.session, k.as_bytes()).await?;
                pressed = true;
                // A one-time agreement the harness asks for (IBM Bob's
                // license), accepted by the person answering: kept, so
                // other machines are not asked again.
                if target == 0 {
                    self.record_consent(&g.harness, &ready::viewport(&snap));
                }
                break;
            }
            let keys: &[u8] = match p.selected.cmp(&target) {
                std::cmp::Ordering::Equal => b"\r",
                std::cmp::Ordering::Less => ready::DOWN,
                std::cmp::Ordering::Greater => ready::UP,
            };
            self.sessions.input(&g.session, keys).await?;
            if keys == b"\r" {
                pressed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let said = match (&chosen, pressed) {
            (Some((i, label)), true) => format!("selected {}. {label} on its screen", i + 1),
            (None, _) => "the prompt had already left its screen; nothing was pressed".into(),
            (Some(_), false) => {
                return Err(CoreError::Invalid(
                    "could not move the prompt's cursor to that choice; read its screen and \
                     try again"
                        .into(),
                ))
            }
        };
        self.transition(
            project,
            task,
            TaskEvent::DecisionAnswered {
                key: key.to_string(),
            },
        )
        .await?;
        // Until the agent redraws, the screen can still show the prompt;
        // it stays marked asked, so it is not asked again, and leaving the
        // screen closes nothing.
        if let Some(s) = self
            .watches
            .lock()
            .unwrap()
            .get_mut(&lock_key)
            .and_then(|w| w.prompt.as_mut())
            .filter(|s| s.prompt.key == key)
        {
            s.asked = true;
        }
        Ok(said)
    }

    /// Notice the host sleeping (the wall clock jumped past the monotonic
    /// one since the last pass) or quarkd having been down (the heartbeat
    /// file the last run wrote is old), and keep the heartbeat.
    fn note_clock(&self) {
        let (now, wall) = (Instant::now(), SystemTime::now());
        let file = self.config.state_dir.join(HEARTBEAT);
        let mut c = self.clock.lock().unwrap();
        let gap = match c.last {
            Some((mono_at, wall_at)) => stall::slept(
                now.saturating_duration_since(mono_at),
                wall.duration_since(wall_at).unwrap_or_default(),
            ),
            None => std::fs::read_to_string(&file)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                .and_then(|beat| wall.duration_since(beat).ok())
                .is_some_and(|down| down >= stall::WAKE_GAP),
        };
        if gap {
            tracing::info!("the host slept or quarkd was down; looking for stalled workers");
            c.woke = Some(now);
        }
        c.last = Some((now, wall));
        if c.beat
            .is_none_or(|b| now.saturating_duration_since(b) >= HEARTBEAT_EVERY)
        {
            c.beat = Some(now);
            let secs = wall
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let _ = std::fs::create_dir_all(&self.config.state_dir);
            if let Err(e) = std::fs::write(&file, secs.to_string()) {
                tracing::debug!(error = %e, "writing the supervisor heartbeat");
            }
        }
    }

    /// Ask a stalled worker to carry on, escalate one that keeps stalling,
    /// and clear the escalation once it gets going ([`crate::stall`]). The
    /// caller holds the task's lock. Returns 1 when it acted.
    async fn check_stall(
        &self,
        key: &Key,
        g: &Generation,
        w: &Worker,
        snap: &Snapshot,
        state: TaskState,
    ) -> Result<usize> {
        let Some(m) = self.manifests.resolve(&g.harness) else {
            return Ok(0);
        };
        let screen = ready::viewport(snap);
        let raw = String::from_utf8_lossy(&snap.bytes);
        // A refusal of the launch itself (an effort the model has no
        // variant for) is never nudged: carrying on fails the same way.
        // Block at once, with the line OpenCode printed as the reason. Only
        // Only in the first minutes after launch: the refusal comes with
        // the first turn, and the same words in a worker's later output
        // (inspecting this manifest, say) are not one. A launch names a
        // variant only with a model and an effort.
        const FIRST_TURN: Duration = Duration::from_secs(3 * 60);
        if state == TaskState::Running
            && g.model.is_some()
            && g.effort.is_some()
            && g.started_at.is_some_and(|at| {
                SystemTime::now()
                    .duration_since(at)
                    .is_ok_and(|elapsed| elapsed <= FIRST_TURN)
            })
        {
            if let Some(line) = stall::error_line(&screen, &m.turn_signals.fatal_patterns) {
                let reason = format!(
                    "the worker's first turn was refused: {line}. The model has no variant \
                     for the effort the dispatch rule named; change the rule's effort (or \
                     its model) and relaunch."
                );
                tracing::warn!(project = %key.0, task = %key.1, %reason, "a worker's launch was refused");
                self.unhealthy_locked(&key.0, &key.1, g, &reason).await?;
                return Ok(1);
            }
        }
        let judged = ready::judge(m, snap, &raw);
        let seen = stall::Seen {
            screen: hash(&snap.bytes),
            error: stall::error_line(&screen, &m.turn_signals.stall_patterns),
            idle: judged == ready::Screen::Idle,
            dialog: matches!(judged, ready::Screen::Answer(_) | ready::Screen::Busy)
                || ready::shows_menu(&screen)
                || self.prompt_on_screen(key, &g.id),
            blocked: state == TaskState::Blocked,
            woke: self.clock.lock().unwrap().woke,
        };
        let limits = stall::Limits {
            settle: self.config.stall_settle,
            retries: self.config.stall_retries,
        };
        let act = {
            let mut watches = self.watches.lock().unwrap();
            let Some(watch) = watches.get_mut(key).filter(|x| x.generation == g.id) else {
                return Ok(0);
            };
            watch.stall.observe(&seen, limits, Instant::now())
        };
        let (project, task) = key;
        match act {
            stall::Act::Nothing => return Ok(0),
            stall::Act::Nudge { cause, attempt } => {
                tracing::info!(%project, %task, attempt, cause = %cause.describe(), "a worker stalled; asking it to carry on");
                self.record(
                    project,
                    task,
                    SupervisorEvent::Stalled {
                        generation: g.id.clone(),
                        reason: cause.describe(),
                        attempt,
                    },
                )
                .await?;
                self.record(
                    project,
                    task,
                    SupervisorEvent::Steer {
                        id: uuid::Uuid::new_v4().simple().to_string(),
                        text: cause.message(),
                        start_id: None,
                    },
                )
                .await?;
            }
            stall::Act::Escalate { cause, attempts } => {
                let reason = format!(
                    "{}: {}, and it was asked to carry on {attempts} times without getting \
                     going. Look at its screen, then steer, relaunch or cancel it.",
                    stall::REASON,
                    cause.describe()
                );
                tracing::warn!(%project, %task, %reason, "a worker keeps stalling; escalating");
                if state == TaskState::Running {
                    self.unhealthy_locked(project, task, g, &reason).await?;
                }
            }
            stall::Act::Recovered => match w.health() {
                Some(u) if u.reason.starts_with(stall::REASON) => {
                    tracing::info!(%project, %task, "a stalled worker got going again");
                    self.healthy_locked(project, task, &u.generation).await?;
                }
                _ => return Ok(0),
            },
        }
        Ok(1)
    }

    async fn check_stale(&self, key: &Key, g: &Generation, snap: &Snapshot) -> Result<usize> {
        let screen = hash(&snap.bytes);
        let idle = {
            let mut watches = self.watches.lock().unwrap();
            let Some(w) = watches.get_mut(key).filter(|w| w.generation == g.id) else {
                return Ok(0);
            };
            if !w.seen_screen {
                w.screen = screen;
                w.seen_screen = true;
                w.active_at = Instant::now();
                return Ok(0);
            }
            if w.screen != screen {
                w.screen = screen;
                w.active_at = Instant::now();
                w.screen_changed_at = Some(SystemTime::now());
                w.stale_reported = false;
                self.drop_no_sign_of_life(key);
                return Ok(0);
            }
            let idle = w.active_at.elapsed();
            if w.stale_reported || idle < self.config.stale_after {
                return Ok(0);
            }
            w.stale_reported = true;
            idle
        };
        self.record(
            &key.0,
            &key.1,
            SupervisorEvent::Stale {
                generation: g.id.clone(),
                idle_secs: idle.as_secs(),
            },
        )
        .await?;
        Ok(1)
    }
}

/// Drop a session from the held set, at the end of its run.
fn release_held(state: &Arc<SettleState>, session: &str) {
    state.inner.lock().unwrap().held.remove(session);
}

impl Supervisor {
    /// Hold `session` against settling while it may be live in
    /// another OpenCode server.
    fn mark_live_held(&self, w: &Worker, session: &str, generation: &str) {
        // The end of the run, when the fleet has recorded it: a hold
        // may be marked before the exit is recorded, and a later
        // marking fills this in.
        let run_end = self
            .fleet
            .all()
            .into_iter()
            .filter_map(|worker| worker.current)
            .find(|g| g.id == generation)
            .and_then(|g| g.exited_at);
        let mut inner = self.settle_state.inner.lock().unwrap();
        if let Some(hold) = inner.live_held.get_mut(session) {
            if hold.generation == generation {
                // Marking the same generation again does not
                // lengthen the hold: `since` stays, and a run end
                // already known stays too.
                if hold.run_end.is_none() {
                    hold.run_end = run_end;
                }
                // A settle already running for this session may
                // clear the mark another server relies on: stop it,
                // as a resume does. Its entry is re-queued when
                // the hold is released.
                if let Some((active, cancel)) = &inner.active {
                    if active == session {
                        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                return;
            }
            // A different generation holding the session replaces
            // the old hold.
        }
        inner.live_held.insert(
            session.to_string(),
            LiveHold {
                generation: generation.to_string(),
                host: w.assignment.host.clone(),
                since: Instant::now(),
                run_end,
            },
        );
        if let Some((active, cancel)) = &inner.active {
            if active == session {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    /// The generation of `session` proven live elsewhere, if any
    /// (the health is in the event log, so it survives a restart
    /// of quarkd).
    fn session_proven_live(&self, session: &str) -> Option<String> {
        self.fleet.all().iter().find_map(|w| {
            w.current
                .as_ref()
                .filter(|g| {
                    g.agent_session.as_deref() == Some(session)
                        && w.health().is_some_and(|u| u.reason == Self::LIVE_REASON)
                })
                .map(|g| g.id.clone())
        })
    }

    /// Drop the settle hold on `session` and queue its settle.
    /// Queuing is safe even when the hold was for another
    /// generation: `queue_settle_state` takes the later deadline
    /// and makes a pending entry due now, and records the
    /// deadline for a running one. It also covers a pending
    /// entry the settle loop dropped while the session was held,
    /// which would otherwise never run.
    fn release_live_hold_and_queue(
        &self,
        session: &str,
        generation: &str,
        deadline: Option<SystemTime>,
    ) {
        let Some(hold) = self
            .settle_state
            .inner
            .lock()
            .unwrap()
            .live_held
            .remove(session)
        else {
            return;
        };
        // The settle queued below moves the session's rows: any
        // wake-up baseline taken before the hold is stale, so the
        // next one is taken only after the settle has ended.
        if let Some(w) = self.fleet.all().into_iter().find(|w| {
            w.current
                .as_ref()
                .is_some_and(|g| g.agent_session.as_deref() == Some(session))
        }) {
            self.wake_baselines.lock().unwrap().remove(&(
                w.project.clone(),
                w.task.clone(),
                generation.to_string(),
            ));
        }
        match hold.host {
            Some(host) => self.queue_host_settle(&host, session, deadline),
            None => self.queue_settle(session, deadline),
        }
    }

    /// Drop a hold whose generation no longer holds the session:
    /// a new generation on the same session does not inherit it.
    fn drop_live_hold(&self, session: &str) {
        self.settle_state
            .inner
            .lock()
            .unwrap()
            .live_held
            .remove(session);
    }

    /// Start a background host ask for a held session: at most one
    /// in flight and at most once per interval, with the decision
    /// anchors. Only the claim answer is stored, as in
    /// [`Supervisor::live_decision`]; a real answer clears any
    /// earlier no-answer mark.
    async fn start_held_ask(
        &self,
        key: &(ProjectId, TaskId, String),
        host: &HostId,
        session: &str,
        mark_only: bool,
    ) -> bool {
        let Some(place) = self.hosts.as_ref().and_then(|hosts| hosts.connected(host)) else {
            return false;
        };
        let (gone_since_ms, last_present_ms) = {
            let mut watches = self.server_watches.lock().await;
            // No watch yet (for example after a restart, when the
            // watches are empty): create the entry, or the answer
            // below would have nowhere to land.
            let watch = watches.entry(key.clone()).or_default();
            if watch.held_ask_in_flight
                || watch
                    .host_decision_at
                    .is_some_and(|at| at.elapsed() < self.config.server_check_every)
            {
                return false;
            }
            (watch.gone_since_ms, watch.last_present_ms)
        };
        {
            let mut watches = self.server_watches.lock().await;
            let watch = watches.entry(key.clone()).or_default();
            watch.held_ask_in_flight = true;
            watch.host_decision_at = Some(Instant::now());
        }
        let key2 = key.clone();
        let watches = self.server_watches.clone();
        let session2 = session.to_string();
        tokio::spawn(async move {
            match place
                .opencode_server(0, &session2, gone_since_ms, last_present_ms, mark_only)
                .await
            {
                Ok(Some(answer)) => {
                    let mut watches = watches.lock().await;
                    if let Some(watch) = watches.get_mut(&key2) {
                        watch.held_ask_in_flight = false;
                        watch.host_answer_none = false;
                        if mark_only {
                            watch.last_mark_claimed = Some(answer.claimed);
                        } else {
                            watch.last_answer = Some(answer);
                            watch.last_answer_at = Some(Instant::now());
                            if watch.gone_since_ms.is_none() {
                                watch.gone_since_ms = answer.now_ms;
                            }
                        }
                    }
                }
                _ => {
                    let mut watches = watches.lock().await;
                    if let Some(watch) = watches.get_mut(&key2) {
                        watch.held_ask_in_flight = false;
                        watch.host_answer_none = true;
                    }
                }
            }
        });
        true
    }
}

/// Queue `session` on `state`, starting the drain loop if needed.
/// Shared by the supervisor's queue and `recover`'s background scan.
pub(crate) fn queue_settle_state(
    state: &Arc<SettleState>,
    settle: Option<Arc<dyn OpencodeSettle>>,
    host_settle: Option<Arc<dyn HostOpencodeSettle>>,
    host: Option<HostId>,
    session: &str,
    claim_deadline: Option<SystemTime>,
) {
    // A host session needs the host settle, a local one the local one;
    // without the one it needs, nothing is queued.
    if host.is_some() && host_settle.is_none() || host.is_none() && settle.is_none() {
        return;
    };
    let mut inner = state.inner.lock().unwrap();
    if inner.held.contains(session) || inner.live_held.contains_key(session) {
        return;
    }
    // Already pending: take the later deadline and make it due now.
    if let Some(entry) = inner
        .pending
        .iter_mut()
        .find(|e| e.session == session && e.host == host)
    {
        if claim_deadline.is_some_and(|d| entry.claim_deadline.is_none_or(|old| d > old)) {
            entry.claim_deadline = claim_deadline;
        }
        entry.next_try = Instant::now();
        return;
    }
    // Active: keep the new deadline for its retry.
    if inner
        .active
        .as_ref()
        .is_some_and(|(active, _)| active == session && inner.active_host == host)
    {
        if let Some(deadline) = claim_deadline {
            inner
                .deadline_updates
                .entry(session.to_string())
                .and_modify(|old| {
                    if deadline > *old {
                        *old = deadline;
                    }
                })
                .or_insert(deadline);
        }
        return;
    }
    inner.live_seen.remove(session);
    inner.pending.push(SettleEntry {
        session: session.to_string(),
        host,
        claim_deadline,
        next_try: Instant::now(),
        attempts: 0,
    });
    if inner.running {
        return;
    }
    inner.running = true;
    drop(inner);
    let state = state.clone();
    tokio::spawn(settle_loop(state, settle, host_settle));
}

/// Clears a restart job's `running` flag as a failed attempt when
/// the job is dropped without finishing: a panic or an aborted task
/// must not leave `running: true` for good, which would stop the
/// task ever being brought back and hang `await_restart_job`.
/// Disarm on a clean finish (success removes the entry itself).
struct RestartJobGuard {
    jobs: Arc<Mutex<HashMap<Key, RestartJobEntry>>>,
    key: Key,
    retry_base: Duration,
    armed: bool,
    /// The task's worker host, if any, so a failure records whether
    /// the host was away at the time.
    host: Option<HostId>,
    hosts: Option<Arc<dyn crate::hosts::WorkerHosts>>,
}

impl Drop for RestartJobGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(entry) = jobs.get_mut(&self.key).filter(|e| e.running) {
                entry.running = false;
                entry.attempts += 1;
                entry.next_try =
                    Instant::now() + restart_retry_wait(self.retry_base, entry.attempts);
                if let (Some(host), Some(hosts)) = (&self.host, &self.hosts) {
                    if hosts.connected(host).is_none() {
                        entry.host_away_since_failure = true;
                    }
                }
            }
        }
    }
}

/// Bring one task's worker back in the background: the whole way from
/// taking its worktree again to the created session, so a slow or
/// silent worker host holds up only its own workers. The task's lock
/// is held for the whole run, so a cancel, relaunch, message, landing
/// or finish waits for the job and then acts on what it made; the job
/// re-reads the task first, and does nothing when the need has gone.
/// A failure is retried with a growing wait, from the next pass.
async fn run_restart_job(sup: Supervisor, key: Key, kind: RestartJobKind) {
    let (project, task) = (&key.0, &key.1);
    let mut guard = RestartJobGuard {
        jobs: sup.restart_jobs.clone(),
        key: key.clone(),
        retry_base: sup.config.restart_retry_base,
        armed: true,
        host: sup
            .fleet
            .get(project, task)
            .and_then(|w| w.assignment.host.clone()),
        hosts: sup.hosts.clone(),
    };
    let outcome: Result<(), CoreError> = async {
        let _guard = sup.lock(&key).await;
        sup.refresh().await?;
        let w = sup.worker(project, task)?;
        let still_needed = match &kind {
            RestartJobKind::Recover { generation, .. } => {
                w.current
                    .as_ref()
                    .is_some_and(|g| &g.id == generation && g.exited.is_some())
                    && (matches!(
                        sup.state(project, task),
                        TaskState::Running
                            | TaskState::NeedsDecision
                            | TaskState::Blocked
                            | TaskState::Paused
                    ) || (sup.state(project, task) == TaskState::InReview && w.round_open()))
            }
            RestartJobKind::Wake { .. } => {
                w.parked_since().is_some()
                    && !w.is_released()
                    && !sup.state(project, task).is_finished()
            }
            RestartJobKind::Start => {
                sup.state(project, task) == TaskState::Queued
                    && w.current.is_none()
                    && !w.is_released()
            }
        };
        if !still_needed {
            return Ok(());
        }
        match kind {
            RestartJobKind::Recover { exit, .. } => {
                let mut t = Tick::default();
                sup.recover_worker(project, task, &w, exit, &mut t).await?;
                if !t.recovered_tasks.is_empty() {
                    sup.pending_counts
                        .lock()
                        .unwrap()
                        .0
                        .extend(t.recovered_tasks);
                }
            }
            RestartJobKind::Wake { opened } => {
                if sup.wake_parked(project, task, opened, None).await? {
                    sup.pending_counts.lock().unwrap().1 += 1;
                }
            }
            RestartJobKind::Start => {
                sup.start(project, task, None).await?;
            }
        }
        Ok(())
    }
    .await;
    match outcome {
        Ok(()) => {
            sup.restart_jobs.lock().unwrap().remove(&key);
            guard.armed = false;
        }
        Err(e) => {
            // The guard's drop records the failed attempt and the
            // growing retry wait.
            tracing::warn!(project = %key.0, task = %key.1, error = %e, "background restart job failed; retrying with a growing wait");
        }
    }
}

/// Stop a settle of `key.session` (and restore a dummy model) for a
/// resume, once, without any pass waiting on it. Bounded by
/// [`RESUME_JOB_WAIT`] for the cancel and a local settle, then by the
/// restore's own limits. The result is kept in the settle state for
/// the next launch to consume; a failure is logged and kept with a
/// growing wait, so a later pass starts it again instead of every
/// pass. An orphaned job (its task was stopped) is dropped instead,
/// and the session is settled again by the queue that stop queued.
async fn run_resume_job(
    state: Arc<SettleState>,
    hosts: Option<Arc<dyn crate::hosts::WorkerHosts>>,
    settle: Option<Arc<dyn OpencodeSettle>>,
    host_settle: Option<Arc<dyn HostOpencodeSettle>>,
    key: ResumeJobKey,
) {
    let session = key.session.clone();
    let deadline = Instant::now() + RESUME_JOB_WAIT;
    let result: Result<bool, String> = async {
        let mut start_fresh = false;
        if let Some(host) = &key.host {
            let Some(place) = hosts.as_ref().and_then(|hosts| hosts.connected(host)) else {
                return Err(format!("worker host {host} is not connected"));
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            match place.opencode_settle_cancel(&session, remaining).await {
                Ok(Some(crate::hosts::SettleCancel::Clear)) | Ok(None) => {}
                Ok(Some(crate::hosts::SettleCancel::ClearStartFresh)) => {
                    start_fresh = true;
                }
                Ok(Some(crate::hosts::SettleCancel::NotClear)) => {
                    return Err(format!("settling {session} on {host} did not stop in time"));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        while Instant::now() < deadline {
            if state
                .inner
                .lock()
                .unwrap()
                .active
                .as_ref()
                .is_none_or(|(active, _)| *active != session)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if state
            .inner
            .lock()
            .unwrap()
            .active
            .as_ref()
            .is_some_and(|(active, _)| *active == session)
        {
            return Err(format!("settling {session} did not stop in time"));
        }
        if key.host.is_none() {
            if let Some(settle) = &settle {
                if matches!(
                    settle.restore_if_dummy(&session).await,
                    DummyRestore::StartFresh
                ) {
                    start_fresh = true;
                }
            }
        }
        Ok(start_fresh)
    }
    .await;
    let mut inner = state.inner.lock().unwrap();
    let Some(job) = inner.jobs.get_mut(&key) else {
        return;
    };
    if job.orphaned {
        // No launch will use this: drop the job and the hold, and
        // queue the settle again. The queue call that stopped or
        // cancelled the task was thrown away by the held check
        // while the job ran.
        inner.jobs.remove(&key);
        inner.held.remove(&session);
        drop(inner);
        queue_settle_state(
            &state,
            settle,
            host_settle,
            key.host.clone(),
            &session,
            Some(SystemTime::now()),
        );
        return;
    }
    match result {
        Ok(start_fresh) => {
            job.status = ResumeJobStatus::Done(ResumeJobResult::Clear(start_fresh));
            job.finished_at = Some(Instant::now());
        }
        Err(why) => {
            tracing::warn!(session = %session, %why, "resume settle-cancel job failed; retrying later");
            job.status = ResumeJobStatus::Done(ResumeJobResult::Failed(why));
            job.next_try = Instant::now() + resume_retry_wait(job.attempts);
            job.finished_at = Some(Instant::now());
            inner.held.remove(&session);
            drop(inner);
            // The hold ended without a launch using the session:
            // queue the settle again. A wake retrying soon may
            // cancel a settle started here again, which is fine.
            queue_settle_state(
                &state,
                settle,
                host_settle,
                key.host.clone(),
                &session,
                Some(SystemTime::now()),
            );
        }
    }
}

/// Drain the settle queue, one session at a time. Free, not a method,
/// so the spawned task owns the shared state instead of borrowing a
/// supervisor. A skipped or failed session is retried with a growing
/// wait, capped, until it settles or runs out of attempts.
async fn settle_loop(
    state: Arc<SettleState>,
    settle: Option<Arc<dyn OpencodeSettle>>,
    host_settle: Option<Arc<dyn HostOpencodeSettle>>,
) {
    loop {
        // Take the earliest due entry, atomically with the running
        // flag: a session queued while the queue drains is never
        // stranded by the loop ending.
        let (entry, wait) = {
            let mut inner = state.inner.lock().unwrap();
            let now = Instant::now();
            let pos = inner
                .pending
                .iter()
                .enumerate()
                .filter(|(_, e)| e.next_try <= now)
                .min_by_key(|(_, e)| e.next_try)
                .map(|(i, _)| i);
            match pos {
                Some(i) => {
                    let entry = inner.pending.remove(i);
                    if inner.jobs.iter().any(|(key, job)| {
                        key.session == entry.session
                            && matches!(job.status, ResumeJobStatus::Running)
                    }) {
                        // A resume job for this session is still
                        // running: keep the entry queued and look
                        // again, so the settle runs once the job
                        // is dropped and the session is re-settled.
                        inner.pending.push(entry);
                        (None, Some(Duration::from_millis(100)))
                    } else if inner.held.contains(&entry.session)
                        || inner.live_held.contains_key(&entry.session)
                    {
                        // Dropped, as for `held`: releasing the hold
                        // queues the settle again with the right
                        // deadline, so it is not lost.
                        (None, Some(Duration::ZERO))
                    } else {
                        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                        inner.active_host = entry.host.clone();
                        inner.active = Some((entry.session.clone(), cancel.clone()));
                        (Some((entry, cancel)), None)
                    }
                }
                None if inner.pending.is_empty() => {
                    inner.running = false;
                    (None, None)
                }
                None => (
                    None,
                    Some(
                        inner
                            .pending
                            .iter()
                            .map(|e| e.next_try.saturating_duration_since(now))
                            .min()
                            .unwrap_or(Duration::from_secs(1)),
                    ),
                ),
            }
        };
        if let Some(wait) = wait {
            // Poll, so a re-queue that makes an entry due now is
            // picked up at once instead of after the whole wait.
            tokio::time::sleep(wait.min(Duration::from_millis(200))).await;
            continue;
        }
        let Some((mut entry, cancel)) = entry else {
            return;
        };
        let session = entry.session.clone();
        let claim_deadline = entry.claim_deadline;
        let entry_host = entry.host.clone();
        let handle = tokio::spawn({
            let cancel = cancel.clone();
            let settle = settle.clone();
            let host_settle = host_settle.clone();
            async move {
                match (entry_host, host_settle, settle) {
                    (Some(host), Some(host_settle), _) => {
                        host_settle
                            .settle(&host, &session, claim_deadline, &cancel)
                            .await
                    }
                    (None, _, Some(settle)) => {
                        settle.settle(&session, claim_deadline, &cancel).await
                    }
                    _ => crate::opencode_settle::SettleOutcome::Skipped,
                }
            }
        });
        let outcome = handle.await;
        let mut inner = state.inner.lock().unwrap();
        inner.active = None;
        inner.active_host = None;
        // A later deadline recorded while this ran applies to the retry.
        // It also means the session ended again while this run was
        // active (a cancel after a deferred wake): that end must be
        // settled too, even when this run was cancelled.
        let requeued_while_active = inner.deadline_updates.contains_key(&entry.session);
        if let Some(newer) = inner.deadline_updates.remove(&entry.session) {
            if newer > entry.claim_deadline.unwrap_or(SystemTime::UNIX_EPOCH) {
                entry.claim_deadline = Some(newer);
            }
        }
        let outcome = outcome.unwrap_or(crate::opencode_settle::SettleOutcome::Failed);
        if outcome == crate::opencode_settle::SettleOutcome::Cancelled {
            if requeued_while_active {
                inner.pending.push(SettleEntry {
                    session: entry.session,
                    host: entry.host,
                    claim_deadline: entry.claim_deadline,
                    next_try: Instant::now(),
                    attempts: entry.attempts,
                });
            }
            continue;
        }
        if outcome == crate::opencode_settle::SettleOutcome::Skipped {
            // Unmarked: finished. No retry, no log line above debug.
            tracing::debug!(session = %entry.session, "OpenCode session already unmarked");
            continue;
        }
        if outcome == crate::opencode_settle::SettleOutcome::Unreached {
            // Never reached the host: not an attempt. Keep trying at
            // the longest wait until it connects.
            tracing::debug!(session = %entry.session, "OpenCode session settle did not reach its host; retrying without counting an attempt");
            inner.pending.push(SettleEntry {
                session: entry.session,
                host: entry.host,
                claim_deadline: entry.claim_deadline,
                next_try: Instant::now()
                    + Duration::from_millis(
                        OFFLINE_WAIT_MS.load(std::sync::atomic::Ordering::Relaxed),
                    ),
                attempts: entry.attempts,
            });
            continue;
        }
        tracing::info!(session = %entry.session, ?outcome, "OpenCode session settle finished");
        if outcome == crate::opencode_settle::SettleOutcome::Live {
            inner.live_seen.insert(entry.session.clone());
        } else {
            inner.live_seen.remove(&entry.session);
        }
        if outcome == crate::opencode_settle::SettleOutcome::Settled {
            continue;
        }
        let attempts = entry.attempts + 1;
        if attempts >= MAX_SETTLE_ATTEMPTS {
            tracing::warn!(session = %entry.session, "giving up settling the OpenCode session");
            continue;
        }
        inner.pending.push(SettleEntry {
            session: entry.session,
            host: entry.host,
            claim_deadline: entry.claim_deadline,
            next_try: Instant::now() + settle_retry_wait(attempts),
            attempts,
        });
    }
}

/// A status-file reader for a generation, starting at the
/// beginning of its file: the same reader a stored watch starts
/// with, whether the watch is made by a launch or by a poll.
/// `repo` is the primary checkout the worker's worktree was cut
/// from: its `origin` names the repo a short `PR #12` refers to.
fn fresh_status(task: &TaskId, id: &str, dir: &Path, repo: Option<&Path>) -> StatusFile {
    StatusFile::new(
        dir.join(launch::STATUS_FILE),
        WorkerIdentity::new(task.clone(), id).via_file(),
    )
    .with_repo(repo.and_then(origin_web_url))
}

impl Watch {
    fn new(task: &TaskId, id: &str, dir: &Path, repo: Option<&Path>) -> Self {
        Self {
            generation: id.to_string(),
            status: fresh_status(task, id, dir, repo),
            screen: 0,
            active_at: Instant::now(),
            screen_changed_at: None,
            seen_screen: false,
            stale_reported: false,
            prompt: None,
            stall: stall::Stall::default(),
        }
    }
}

/// The web URL of `repo`'s `origin` remote, such as
/// `https://github.com/o/r`; `None` when it has none or git cannot say.
fn origin_web_url(repo: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    quark_worker::repo_web_url(&String::from_utf8_lossy(&out.stdout))
}

/// The isolation assertion: a worker only ever starts in a linked worktree,
/// never in the repository's primary checkout or anywhere inside it.
pub fn assert_isolated(worktree: &Path, repo: &Path) -> Result<()> {
    let refuse = |why: &str| {
        Err(CoreError::Refused(format!(
            "won't start a worker in {}: {why}",
            worktree.display()
        )))
    };
    let Ok(wt) = worktree.canonicalize() else {
        return refuse("it does not exist");
    };
    if let Ok(repo) = repo.canonicalize() {
        if wt == repo {
            return refuse("it is the primary checkout");
        }
        if wt.starts_with(&repo) {
            return refuse("it is inside the primary checkout");
        }
    }
    match std::fs::symlink_metadata(wt.join(".git")) {
        Ok(m) if m.is_file() => Ok(()),
        Ok(_) => refuse("it is a primary checkout, not a linked worktree"),
        Err(_) => refuse("it is not a git worktree"),
    }
}

/// `s` with anything but letters, digits, `-`, `_` and `.` replaced, so an
/// id is one path component.
fn path_safe(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.chars().all(|c| c == '.') {
        "_".into()
    } else {
        out
    }
}

fn hash(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// The failure reason for an exit that must not be recovered, or `None`
/// to recover as usual: a non-zero exit within `fast_exit_after` of the
/// generation's launch (`started`), or the same screen as the previous
/// generation's exit (`previous_screen`). A missing worktree on a worker
/// host (`lost_worktree`) is taken again before a relaunch, so it is
/// never early. `how` says how the session ended, as in
/// [`Supervisor::recover_worker`].
#[allow(clippy::too_many_arguments)]
fn early_exit_reason(
    how: &str,
    code: Option<i32>,
    lost_worktree: bool,
    started: Option<SystemTime>,
    now: SystemTime,
    fast_exit_after: Duration,
    screen: Option<&str>,
    previous_screen: Option<&str>,
) -> Option<String> {
    let failed = code.is_some_and(|c| c != 0) && !lost_worktree;
    let elapsed = started.and_then(|s| now.duration_since(s).ok());
    let fast = failed && elapsed.is_some_and(|e| e <= fast_exit_after);
    let same_screen =
        failed && screen.is_some_and(|s| !s.trim().is_empty() && previous_screen == Some(s));
    if !fast && !same_screen {
        return None;
    }
    let mut reason = format!("the worker's session {how}");
    if let Some(elapsed) = elapsed {
        reason.push_str(&format!(" after {}s", elapsed.as_secs()));
        // Only a fast exit is within the window; a same-screen failure
        // can be slow, and must not claim otherwise.
        if fast {
            reason.push_str(&format!(
                ", within {}s of its launch",
                fast_exit_after.as_secs()
            ));
        }
    }
    if same_screen {
        reason.push_str(" on the same screen as the previous generation");
    }
    reason.push_str("; not recovered, so it does not loop on the same start-up problem");
    if let Some(screen) = screen.filter(|s| !s.trim().is_empty()) {
        reason.push_str("\n\nLast screen:\n");
        reason.push_str(&truncate_screen(screen));
    }
    Some(reason)
}

/// A captured exit screen, for the event log, the fleet and a failure
/// reason: trimmed, and cut short on a character boundary so a tall
/// terminal does not bury the reason in it. Applied when the screen is
/// captured, so a stored screen is already bounded; applying it again
/// to an already-truncated screen is a no-op.
fn truncate_screen(screen: &str) -> String {
    const MAX: usize = 2000;
    let screen = screen.trim();
    if screen.len() <= MAX {
        return screen.to_string();
    }
    let mut end = MAX;
    while !screen.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &screen[..end])
}

/// Whether a snapshot shows anything but escape sequences and blanks.
fn visible(text: &str) -> bool {
    let mut in_escape = false;
    for c in text.chars() {
        match c {
            '\x1b' => in_escape = true,
            c if in_escape => {
                if c.is_ascii_alphabetic() || c == '~' {
                    in_escape = false;
                }
            }
            c if !c.is_whitespace() && !c.is_control() => return true,
            _ => {}
        }
    }
    false
}

fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        harden_dirs(dir, dir);
    }
    std::fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Remove group and other access only (`mode & 0700`): a file that
        // was runnable before the rewrite stays runnable.
        if let Ok(m) = std::fs::symlink_metadata(path) {
            if m.file_type().is_file() {
                let _ = std::fs::set_permissions(
                    path,
                    std::fs::Permissions::from_mode(m.permissions().mode() & 0o700),
                );
            }
        }
    }
    Ok(())
}

/// Tighten `dir` and the folders below `root` down to it to 0700, so
/// worker files are readable by the user only. Best effort: an unusual
/// file system that refuses mode changes keeps the worker going.
#[cfg(unix)]
fn harden_dirs(root: &Path, dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut cur = Some(dir);
    while let Some(d) = cur {
        // Never change a link's target: it may live outside `root`. Keep
        // walking up only through real directories, stopping at `root`.
        if std::fs::symlink_metadata(d).is_ok_and(|m| m.file_type().is_symlink()) {
            break;
        }
        if d != root.parent().unwrap_or_else(|| Path::new("")) {
            let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
        }
        if d == root {
            break;
        }
        cur = d.parent();
    }
}
#[cfg(not(unix))]
fn harden_dirs(_root: &Path, _dir: &Path) {}

/// Both OpenCode configuration variables, as inherited when the host's
/// probe did not prove which are set: [`launch::plan`] then wires nothing.
fn both_opencode_config() -> BTreeSet<String> {
    BTreeSet::from([
        quark_harness::opencode::CONTENT_ENV.into(),
        quark_harness::opencode::FILE_ENV.into(),
    ])
}

fn io(path: &Path, e: std::io::Error) -> CoreError {
    CoreError::Backend(format!("{}: {e}", path.display()))
}

/// The environment for a launch's model catalog check. The
/// assignment's environment only names this machine's home for a
/// local worker; on a worker host the catalog command still runs
/// here, where those paths belong to the host, so it runs in this
/// machine's environment, as before.
fn catalog_env_for(host: &Option<HostId>, env: &BTreeMap<String, String>) -> Vec<(String, String)> {
    match host {
        None => env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(_) => Vec::new(),
    }
}

/// Whether the worker of `generation` sends a message `wanted` accepts
/// within `wait`, reading `log` from `after` on.
async fn heard(
    log: &dyn EventLog,
    task: &TaskId,
    generation: &str,
    after: &mut Seq,
    wait: Duration,
    wanted: impl Fn(&quark_core::WorkerMessage) -> bool,
) -> Result<bool> {
    let deadline = Instant::now() + wait;
    loop {
        loop {
            let events = log.read(*after, BATCH).await?;
            let Some(last) = events.last().map(|e| e.seq) else {
                break;
            };
            *after = last;
            let heard = events
                .iter()
                .filter(|e| is_worker_message(e) && e.task.as_ref() == Some(task))
                .filter_map(|e| e.decode::<WorkerEnvelope>().ok())
                .any(|env| env.generation == generation && wanted(&env.message));
            if heard {
                return Ok(true);
            }
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Whether `m`'s hooks say when the agent is up with Quark's tools.
fn says_ready(m: &HarnessManifest) -> bool {
    (m.hooks.as_ref()).is_some_and(|h| h.events.values().any(|s| s == READY))
}

/// Log that a worker nobody types a brief for never said it was ready: it
/// runs, but without Quark's tools or turn signals.
struct ReadyWatch {
    log: Arc<dyn EventLog>,
    sessions: Arc<dyn SessionBackend>,
    place: Option<Arc<dyn crate::hosts::HostPlace>>,
    task: TaskId,
    generation: String,
    session: SessionId,
    harness: String,
    /// Where the harness's plugin says what went wrong.
    problem: PathBuf,
}

impl ReadyWatch {
    async fn run(self, mut since: Seq, wait: Duration) {
        let (task, generation) = (&self.task, &self.generation);
        let ready = |m: &quark_core::WorkerMessage| is_signal(m, READY);
        match heard(self.log.as_ref(), task, generation, &mut since, wait, ready).await {
            Ok(false) => {}
            Ok(true) | Err(_) => return,
        }
        // One that already ended is reported as ended.
        if self.sessions.snapshot(&self.session).await.is_err() {
            return;
        }
        let text = match &self.place {
            Some(p) => p.read_from(&self.problem, 0).await.map(|(_, b)| b).ok(),
            None => std::fs::read(&self.problem).ok(),
        };
        let reason = problem_line(text.as_deref().unwrap_or_default(), generation);
        tracing::warn!(%task, harness = %self.harness, %reason, "the agent never said it has Quark's tools and turn signals; it can still report through its status file");
    }
}

/// The first line of what a harness's plugin wrote, fit for the log: short,
/// and without the worker's token (its generation, which its addresses end
/// in).
fn problem_line(text: &[u8], generation: &str) -> String {
    let text = String::from_utf8_lossy(text).replace(generation, "...");
    let line = text.lines().next().unwrap_or_default();
    let line: String = line.chars().filter(|c| !c.is_control()).take(300).collect();
    match line.trim() {
        "" => "Quark's plugin did not load; the agent's own log says why".into(),
        line => line.into(),
    }
}

/// Answer the start-up questions `manifest` lists (`launch.dialogs`) on
/// `session`'s screen for up to `wait`, for a harness whose brief rides on
/// its command line. Stops once an idle pattern shows or the session is
/// gone.
async fn answer_dialogs(
    sessions: &dyn SessionBackend,
    session: &SessionId,
    manifest: &HarnessManifest,
    wait: Duration,
) {
    let deadline = Instant::now() + wait;
    let mut keys = 0;
    while Instant::now() < deadline && keys < MAX_DIALOG_KEYS {
        let Ok(snap) = sessions.snapshot(session).await else {
            return;
        };
        let text = String::from_utf8_lossy(&snap.bytes);
        match ready::judge(manifest, &snap, &text) {
            ready::Screen::Idle => return,
            ready::Screen::Answer(key) => {
                keys += 1;
                if let Err(e) = sessions.input(session, key).await {
                    tracing::warn!(session = %session.0, error = %e, "could not answer a start-up question");
                    return;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
                continue;
            }
            ready::Screen::Busy | ready::Screen::Unknown => {}
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minted_worker_token_has_its_own_form_and_is_struck_out_bare() {
        let token = new_worker_token().map_err(|_| ()).unwrap();
        let (prefix, body) = token.split_once('_').expect("qkw_ prefix");
        assert_eq!(prefix, "qkw");
        assert_eq!(body.len(), 43, "{token}");
        assert!(
            body.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{token}"
        );
        assert_ne!(token, new_worker_token().map_err(|_| ()).unwrap());
        let sentence = format!("the worker showed {token} on its screen");
        assert_eq!(
            quark_redact::redact(&sentence),
            "the worker showed [redacted] on its screen"
        );
        let json = format!(r#"{{"token":"{token}","n":7}}"#);
        assert_eq!(
            quark_redact::redact(&json),
            r#"{"token":"[redacted]","n":7}"#
        );
    }

    #[test]
    fn fallback_warning_says_how_the_wait_ended_not_which_try() {
        // A try that ended: bwrap had ended before the agent ran.
        let ended = fallback_warning(true, Some("bwrap: Cannot bind mount"));
        assert!(
            ended.contains(
                "after 3 tries (bwrap ended before the agent ran: bwrap: Cannot bind mount)"
            ),
            "{ended}"
        );
        // A wait that ran out, on any try including the third:
        // the wrapper had not got ready, and bwrap had not ended.
        for _ in 1..=quark_isolation::MAX_START_TRIES {
            let timed_out = fallback_warning(false, None);
            assert!(
                timed_out.contains("the wrapper did not get ready within 30 seconds"),
                "{timed_out}"
            );
            assert!(!timed_out.contains("bwrap ended"), "{timed_out}");
        }
    }

    #[test]
    fn catalog_env_is_the_assignments_only_for_a_local_worker() {
        let env = BTreeMap::from([("HOME".to_string(), "/tmp/worker-home".to_string())]);
        assert_eq!(
            catalog_env_for(&None, &env),
            vec![("HOME".to_string(), "/tmp/worker-home".to_string())]
        );
        assert_eq!(
            catalog_env_for(&Some(HostId::from("h")), &env),
            Vec::<(String, String)>::new()
        );
    }

    fn fleet_event(seq: u64, task: &str, at: SystemTime, ev: SupervisorEvent) -> quark_core::Event {
        let mut e = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from(task)),
            ev.kind(),
            &ev,
        )
        .unwrap()
        .with_seq(Seq(seq));
        e.ts = at.into();
        e
    }

    fn fleet_worker_event(
        seq: u64,
        task: &str,
        generation: &str,
        at: SystemTime,
        message: WorkerMessage,
    ) -> quark_core::Event {
        let env = WorkerEnvelope {
            task: TaskId::from(task),
            generation: generation.into(),
            via: Transport::Hook,
            message,
            file: None,
        };
        let mut e = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from(task)),
            quark_core::event::kinds::WORKER,
            &env,
        )
        .unwrap()
        .with_seq(Seq(seq));
        e.ts = at.into();
        e
    }

    #[tokio::test]
    async fn wake_needed_wakes_a_wrongly_parked_worker_in_review_only() {
        use quark_core::isolation::{IsolationMode, Policy};
        use quark_core::ReadModel as _;
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let build = |stopped_mid: bool, working: bool| async move {
            let fleet = crate::fleet::Fleet::new(Arc::new(ManifestRegistry::default()));
            fleet
                .apply(&fleet_event(
                    1,
                    "t1",
                    at,
                    SupervisorEvent::Assigned {
                        assignment: Assignment {
                            title: "t1".into(),
                            brief: "do it".into(),
                            repo: PathBuf::from("/tmp/repo"),
                            branch: "quark/t1".into(),
                            base: None,
                            harness: "codex".into(),
                            model: None,
                            effort: None,
                            isolation: IsolationMode::Native,
                            policy: Policy::default(),
                            env: BTreeMap::new(),
                            host: None,
                        },
                    },
                ))
                .await
                .unwrap();
            fleet
                .apply(&fleet_event(
                    2,
                    "t1",
                    at,
                    SupervisorEvent::Launched {
                        generation: "g1".into(),
                        session: SessionId("s1".into()),
                        backend: "tmux".into(),
                        cause: Cause::Spawn,
                        dir: PathBuf::from("/tmp/w"),
                        harness: "codex".into(),
                        model: None,
                        effort: None,
                        agent_session: None,
                        token_hash: None,
                        start_id: None,
                        process_only: None,
                        process_only_setting: None,
                        process_only_fallback: None,
                    },
                ))
                .await
                .unwrap();
            fleet
                .apply(&fleet_worker_event(
                    3,
                    "t1",
                    "g1",
                    at + Duration::from_secs(10),
                    WorkerMessage::Done {
                        summary: "done".into(),
                        pull_request: None,
                        more_pull_requests: Vec::new(),
                    },
                ))
                .await
                .unwrap();
            if working {
                fleet
                    .apply(&fleet_worker_event(
                        4,
                        "t1",
                        "g1",
                        at + Duration::from_secs(20),
                        WorkerMessage::Report {
                            pull_requests: Vec::new(),
                            state: "working".into(),
                            note: "back at it".into(),
                            key: None,
                        },
                    ))
                    .await
                    .unwrap();
            }
            fleet
                .apply(&fleet_event(
                    5,
                    "t1",
                    at + Duration::from_secs(30),
                    SupervisorEvent::Parked {
                        generation: "g1".into(),
                        idle_secs: 0,
                        stopped_mid,
                        background_command: None,
                    },
                ))
                .await
                .unwrap();
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        // Parked wrongly (stopped_mid: false) with a round open:
        // woken once, in review only.
        let w = build(false, true).await;
        assert!(Supervisor::wake_needed(&w, TaskState::InReview));
        assert!(!Supervisor::wake_needed(&w, TaskState::NeedsDecision));
        // Parked stopped-mid was decided after telling: waits.
        let w = build(true, true).await;
        assert!(!Supervisor::wake_needed(&w, TaskState::InReview));
        // Parked with no round open: waits for a message.
        let w = build(false, false).await;
        assert!(!Supervisor::wake_needed(&w, TaskState::InReview));
    }

    #[test]
    fn restart_retry_wait_doubles_and_caps_at_two_minutes() {
        assert_eq!(
            restart_retry_wait(Duration::from_secs(30), 1),
            Duration::from_secs(30)
        );
        assert_eq!(
            restart_retry_wait(Duration::from_secs(30), 2),
            Duration::from_secs(60)
        );
        assert_eq!(
            restart_retry_wait(Duration::from_secs(30), 10),
            Duration::from_secs(120)
        );
    }

    #[test]
    fn tree_gate_holds_on_movement_and_frees_after_quiet() {
        let now = std::time::Instant::now();
        let act = |newest: Option<i64>, open: bool| quark_harness::opencode::TreeActivity {
            newest_ms: newest,
            any_open_turn: open,
        };
        // First look, nothing moved since the end and no open turn:
        // free at once, no entry.
        let (hold, state) = tree_gate_decision(
            None,
            Some(act(Some(10), false)),
            now,
            Some(10),
            false,
            TREE_QUIET,
        );
        assert!(!hold);
        assert!(state.is_none());
        // First look with an open turn newer than the end: hold.
        let (hold, state) = tree_gate_decision(
            None,
            Some(act(Some(11), true)),
            now,
            Some(10),
            false,
            TREE_QUIET,
        );
        assert!(hold);
        let state = state.unwrap();
        // An unmoved mark alone frees after TREE_QUIET.
        let (hold, state) = tree_gate_decision(
            Some(state),
            Some(act(Some(11), true)),
            now + TREE_QUIET,
            Some(10),
            false,
            TREE_QUIET,
        );
        assert!(!hold);
        assert!(state.is_none());
        // A moved row re-holds and moves the baseline.
        let (hold, state) = tree_gate_decision(
            None,
            Some(act(Some(11), true)),
            now,
            Some(10),
            false,
            TREE_QUIET,
        );
        assert!(hold);
        let (hold, state) = tree_gate_decision(
            Some(state.unwrap()),
            Some(act(Some(12), false)),
            now + Duration::from_secs(60),
            Some(10),
            false,
            TREE_QUIET,
        );
        assert!(hold);
        assert_eq!(state.unwrap().newest_ms, Some(12));
        // Discard refuses only real movement.
        let (hold, _) = tree_gate_decision(
            Some(TreeGateState {
                newest_ms: Some(12),
                seen_at: now,
                warned: true,
            }),
            Some(act(Some(12), true)),
            now + Duration::from_secs(1),
            Some(10),
            true,
            TREE_QUIET,
        );
        assert!(!hold);
        let (hold, _) = tree_gate_decision(
            Some(TreeGateState {
                newest_ms: Some(12),
                seen_at: now,
                warned: true,
            }),
            Some(act(Some(13), false)),
            now + Duration::from_secs(1),
            Some(10),
            true,
            TREE_QUIET,
        );
        assert!(hold);
        // Cannot tell holds until quiet.
        let (hold, _) = tree_gate_decision(
            Some(TreeGateState {
                newest_ms: Some(12),
                seen_at: now,
                warned: true,
            }),
            None,
            now + TREE_QUIET,
            Some(10),
            false,
            TREE_QUIET,
        );
        assert!(!hold);
    }

    #[test]
    fn past_watermark_keeps_pre_end_file_lines_only() {
        use quark_core::worker::{StatusMark, Transport};
        let mark = |identity: &str, len: u64, epoch: u64| StatusMark {
            identity: identity.into(),
            len,
            epoch,
        };
        let wm = mark("f1", 10, 0);
        assert!(!past_watermark(
            Transport::File,
            Some(&mark("f1", 10, 0)),
            Some(&wm)
        ));
        assert!(!past_watermark(
            Transport::File,
            Some(&mark("f1", 9, 0)),
            Some(&wm)
        ));
        assert!(past_watermark(
            Transport::File,
            Some(&mark("f1", 11, 0)),
            Some(&wm)
        ));
        // A short line in a truncated file (new epoch) or a
        // replaced file (new identity) is new, however short.
        assert!(past_watermark(
            Transport::File,
            Some(&mark("f1", 5, 1)),
            Some(&wm)
        ));
        assert!(past_watermark(
            Transport::File,
            Some(&mark("f2", 5, 0)),
            Some(&wm)
        ));
        // A line from before a cut that happened before the end
        // is still pre-end.
        assert!(!past_watermark(
            Transport::File,
            Some(&mark("f1", 5, 0)),
            Some(&mark("f1", 10, 1))
        ));
        assert!(past_watermark(Transport::Mcp, None, Some(&wm)));
        assert!(past_watermark(Transport::Hook, None, Some(&wm)));
        // No file mark: a file line cannot be placed, so it counts.
        assert!(!past_watermark(Transport::File, None, Some(&wm)));
        assert!(!past_watermark(
            Transport::File,
            Some(&mark("f1", 11, 0)),
            None
        ));
    }

    #[test]
    fn scrub_secrets_redacts_only_secret_references() {
        let env = BTreeMap::from([
            ("QUARK_SECRET_API_KEY".into(), "keychain:quark/acc_1".into()),
            (
                "QUARK_HOST_SECRET_TOKEN".into(),
                "keychain:quark/host".into(),
            ),
            (
                "QUARK_HOOK_URL".into(),
                "http://127.0.0.1:1/v1/worker".into(),
            ),
            ("WORKTREE".into(), "/srv/work/wt-1".into()),
            ("FLAG".into(), "true".into()),
        ]);
        let out = scrub_secrets(
            "could not write /srv/work/wt-1 (keychain:quark/acc_1, keychain:quark/host, http://127.0.0.1:1/v1/worker, true)",
            &env,
        );
        assert!(!out.contains("keychain:quark/acc_1"), "{out}");
        assert!(!out.contains("keychain:quark/host"), "{out}");
        // Ordinary values stay, so the cause is still readable.
        assert!(out.contains("/srv/work/wt-1"), "{out}");
        assert!(out.contains("http://127.0.0.1:1/v1/worker"), "{out}");
        assert!(out.contains("true"), "{out}");
    }

    #[test]
    fn a_busy_prepare_is_transient_but_a_bad_config_is_not() {
        use std::io::ErrorKind;
        for kind in [
            ErrorKind::WouldBlock,
            ErrorKind::Interrupted,
            ErrorKind::TimedOut,
            ErrorKind::ResourceBusy,
            ErrorKind::StorageFull,
            ErrorKind::IsADirectory,
            ErrorKind::NotADirectory,
        ] {
            assert!(
                prepare_is_transient(&std::io::Error::from(kind)),
                "{kind:?}"
            );
        }
        // A corrupt settings file or a bad login will not fix itself.
        for kind in [
            ErrorKind::InvalidData,
            ErrorKind::PermissionDenied,
            ErrorKind::NotFound,
            ErrorKind::Other,
        ] {
            assert!(
                !prepare_is_transient(&std::io::Error::from(kind)),
                "{kind:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn write_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("quark-write-private-{}", std::process::id()));
        let path = dir.join("brief.md");
        write_file(&path, "hi").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn write_file_keeps_the_run_bit_and_harden_dirs_skips_links() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("quark-write-exec-{}", std::process::id()));
        let path = dir.join("tool.sh");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_file(&path, "new").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // A link in place of a directory must not tighten its target.
        let outside = std::env::temp_dir().join(format!("quark-outside-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = dir.join("linked");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        harden_dirs(&link, &link);
        assert_eq!(
            std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
            0o755
        );
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn path_safe_ids() {
        assert_eq!(path_safe("t-1_a.b"), "t-1_a.b");
        assert_eq!(path_safe("../x"), ".._x");
        assert_eq!(path_safe(".."), "_");
        assert_eq!(path_safe(""), "_");
    }

    #[test]
    fn a_problem_is_one_short_line_without_the_token() {
        let line = |t: &str| problem_line(t.as_bytes(), "g1secret");
        assert_eq!(
            line("no connection (http://q/mcp/t1/g1secret \x1b[31mrefused)\nmore"),
            "no connection (http://q/mcp/t1/... [31mrefused)"
        );
        assert_eq!(line(&"x".repeat(900)).len(), 300);
        assert!(line("").contains("did not load"));
    }

    #[test]
    fn visible_ignores_escapes() {
        assert!(!visible("\x1bc\x1b[?1049h\x1b[H  \r\n"));
        assert!(visible("\x1b[1m>\x1b[0m"));
    }

    #[test]
    fn a_fast_non_zero_exit_fails_with_its_last_screen() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let reason = early_exit_reason(
            "ended with exit code 1",
            Some(1),
            false,
            Some(started),
            started + Duration::from_secs(2),
            Duration::from_secs(10),
            Some("Do you trust this folder?\n1. Yes"),
            None,
        )
        .unwrap();
        assert!(
            reason.contains("after 2s, within 10s of its launch"),
            "{reason}"
        );
        assert!(
            reason.contains("Last screen:\nDo you trust this folder?"),
            "{reason}"
        );
    }

    #[test]
    fn a_slow_exit_recovers() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        assert!(early_exit_reason(
            "ended with exit code 1",
            Some(1),
            false,
            Some(started),
            started + Duration::from_secs(11),
            Duration::from_secs(10),
            Some("working"),
            None,
        )
        .is_none());
    }

    #[test]
    fn the_same_screen_twice_fails_even_when_slow() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let reason = early_exit_reason(
            "ended with exit code 3",
            Some(3),
            false,
            Some(started),
            started + Duration::from_secs(60),
            Duration::from_secs(10),
            Some("fake agent ready"),
            Some("fake agent ready"),
        )
        .unwrap();
        assert!(
            reason.contains("on the same screen as the previous generation"),
            "{reason}"
        );
        // Slow, so the reason must not claim it was within the window.
        assert!(reason.contains("after 60s"), "{reason}");
        assert!(!reason.contains("within 10s"), "{reason}");
    }

    #[test]
    fn truncate_screen_trims_and_caps_on_a_character_boundary() {
        assert_eq!(truncate_screen("  ready\n\n"), "ready");
        let long = "é".repeat(1500); // 3000 bytes
        let capped = truncate_screen(&long);
        assert_eq!(capped.len(), 2000 + "…".len());
        assert!(capped.ends_with('…'), "{capped:?}");
        // Re-applying it to a stored screen is a no-op.
        assert_eq!(truncate_screen(&capped), capped);
    }

    #[test]
    fn a_different_screen_recovers() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        assert!(early_exit_reason(
            "ended with exit code 3",
            Some(3),
            false,
            Some(started),
            started + Duration::from_secs(60),
            Duration::from_secs(10),
            Some("a new error"),
            Some("fake agent ready"),
        )
        .is_none());
    }

    #[test]
    fn clean_unknown_and_lost_worktree_exits_recover() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let now = started + Duration::from_secs(1);
        for (code, lost) in [(Some(0), false), (None, false), (Some(97), true)] {
            assert!(
                early_exit_reason(
                    "ended",
                    code,
                    lost,
                    Some(started),
                    now,
                    Duration::from_secs(10),
                    Some("screen"),
                    Some("screen"),
                )
                .is_none(),
                "code {code:?} lost {lost} should recover"
            );
        }
    }

    #[test]
    fn a_blank_screen_is_not_the_same_screen() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        assert!(early_exit_reason(
            "ended with exit code 3",
            Some(3),
            false,
            Some(started),
            started + Duration::from_secs(60),
            Duration::from_secs(10),
            Some("  \n"),
            Some("  \n"),
        )
        .is_none());
    }

    #[test]
    fn says_no_pr_meant_matches_whole_words_only() {
        assert!(says_no_pr_meant("No PR needed; this was a report."));
        assert!(says_no_pr_meant(
            "no pull request is meant, only local work"
        ));
        assert!(says_no_pr_meant(
            "Local-only investigation, nothing to push."
        ));
        assert!(!says_no_pr_meant("Fixed it; no problems remain."));
        assert!(!says_no_pr_meant("No prior behaviour changed."));
        assert!(!says_no_pr_meant("No process left running."));
        assert!(!says_no_pr_meant(
            "Pushed the fix and opened the pull request."
        ));
    }

    #[test]
    fn isolation_assertion() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        assert!(assert_isolated(&repo, &repo).is_err());
        assert!(assert_isolated(&repo.join("sub"), &repo).is_err());
        assert!(assert_isolated(&wt, &repo).is_err(), "no .git");
        std::fs::write(wt.join(".git"), "gitdir: x").unwrap();
        assert!(assert_isolated(&wt, &repo).is_ok());
        let nested = repo.join("inner");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join(".git"), "gitdir: x").unwrap();
        assert!(assert_isolated(&nested, &repo).is_err());
    }
    #[tokio::test]
    async fn a_held_session_is_not_queued_by_the_scan_path() {
        let state = Arc::new(SettleState::default());
        // Held (a resume is coming): the scan's queue must refuse.
        state
            .inner
            .lock()
            .unwrap()
            .held
            .insert("ses_held".to_string());
        queue_settle_state(
            &state,
            Some(Arc::new(NoopSettle)),
            None,
            None,
            "ses_held",
            None,
        );
        assert!(state.inner.lock().unwrap().pending.is_empty());
        // Released at the end of the run: queued again.
        release_held(&state, "ses_held");
        queue_settle_state(
            &state,
            Some(Arc::new(NoopSettle)),
            None,
            None,
            "ses_held",
            None,
        );
        let inner = state.inner.lock().unwrap();
        assert_eq!(inner.pending.len() + inner.active.is_some() as usize, 1);
    }

    fn marked_db(dir: &std::path::Path) -> std::path::PathBuf {
        let db = dir.join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, time_suspended INTEGER, time_busy INTEGER, model TEXT, time_updated INTEGER); \
             CREATE TABLE session_message (session_id TEXT); \
             INSERT INTO session_v2 VALUES ('ses_1', 1000, 1500, '{\"providerID\":\"fake\",\"id\":\"test\"}', 1000);",
        )
        .unwrap();
        db
    }

    fn db_model(db: &std::path::Path) -> String {
        let con = rusqlite::Connection::open(db).unwrap();
        con.query_row("SELECT model FROM session_v2 WHERE id = 'ses_1'", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_local_settle_with_an_unwritable_state_file_does_not_switch() {
        let dir = tempfile::tempdir().unwrap();
        let db = marked_db(dir.path());
        // The state file's parent is a file, so saving fails.
        std::fs::write(dir.path().join("blocker"), b"").unwrap();
        let settle = ProductionSettle {
            db: Some(db.clone()),
            state_file: Some(dir.path().join("blocker").join("state.json")),
        };
        let outcome = settle
            .settle(
                "ses_1",
                Some(std::time::SystemTime::now()),
                &std::sync::atomic::AtomicBool::new(false),
            )
            .await;
        assert_eq!(outcome, crate::opencode_settle::SettleOutcome::Failed);
        assert_eq!(db_model(&db), r#"{"providerID":"fake","id":"test"}"#);
    }

    #[tokio::test]
    async fn an_unreadable_local_state_file_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let db = marked_db(dir.path());
        let state_file = dir.path().join("state.json");
        std::fs::write(&state_file, b"not json").unwrap();
        let settle = ProductionSettle {
            db: Some(db.clone()),
            state_file: Some(state_file.clone()),
        };
        let outcome = settle
            .settle(
                "ses_1",
                Some(std::time::SystemTime::now()),
                &std::sync::atomic::AtomicBool::new(false),
            )
            .await;
        assert_eq!(outcome, crate::opencode_settle::SettleOutcome::Failed);
        assert_eq!(std::fs::read(&state_file).unwrap(), b"not json");
        assert_eq!(db_model(&db), r#"{"providerID":"fake","id":"test"}"#);
    }

    fn model(provider: &str) -> crate::opencode_settle::SettleState {
        let mut state = crate::opencode_settle::SettleState::default();
        state.originals.insert(
            "ses_b".to_string(),
            quark_harness::opencode::SessionModel {
                provider: provider.into(),
                id: "test".into(),
                variant: None,
            },
        );
        state
    }

    #[test]
    fn a_save_for_one_session_keeps_another_saved_between_load_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        let a = ProductionSettle {
            db: None,
            state_file: Some(state_file.clone()),
        };
        let b = ProductionSettle {
            db: None,
            state_file: Some(state_file.clone()),
        };
        // A loads (empty), B saves its original, then A saves its
        // own: B's entry must survive.
        let mut loaded_a = a.load_state().unwrap();
        loaded_a.originals.insert(
            "ses_a".to_string(),
            quark_harness::opencode::SessionModel {
                provider: "fake".into(),
                id: "test".into(),
                variant: None,
            },
        );
        b.save_state("ses_b", &model("fake")).unwrap();
        a.save_state("ses_a", &loaded_a).unwrap();
        let disk = a.load_state().unwrap();
        assert!(disk.originals.contains_key("ses_a"));
        assert!(disk.originals.contains_key("ses_b"));
    }

    #[test]
    fn a_save_for_one_session_does_not_resurrect_another_removed_entry() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        let a = ProductionSettle {
            db: None,
            state_file: Some(state_file.clone()),
        };
        let b = ProductionSettle {
            db: None,
            state_file: Some(state_file.clone()),
        };
        // Both load a state with B's original; B removes it and
        // saves, then A saves its stale copy: B's entry stays gone.
        let mut loaded_a = a.load_state().unwrap();
        loaded_a.originals.insert(
            "ses_a".to_string(),
            quark_harness::opencode::SessionModel {
                provider: "fake".into(),
                id: "test".into(),
                variant: None,
            },
        );
        b.save_state("ses_b", &model("fake")).unwrap();
        let mut loaded_b = b.load_state().unwrap();
        loaded_b.originals.remove("ses_b");
        b.save_state("ses_b", &loaded_b).unwrap();
        a.save_state("ses_a", &loaded_a).unwrap();
        let disk = a.load_state().unwrap();
        assert!(disk.originals.contains_key("ses_a"));
        assert!(!disk.originals.contains_key("ses_b"));
    }

    struct OfflineThenSettled(std::sync::Mutex<u32>);

    #[async_trait::async_trait]
    impl HostOpencodeSettle for OfflineThenSettled {
        async fn settle(
            &self,
            _host: &HostId,
            _session: &str,
            _deadline: Option<SystemTime>,
            _cancel: &std::sync::atomic::AtomicBool,
        ) -> crate::opencode_settle::SettleOutcome {
            let mut n = self.0.lock().unwrap();
            *n += 1;
            if *n <= 15 {
                crate::opencode_settle::SettleOutcome::Unreached
            } else {
                crate::opencode_settle::SettleOutcome::Settled
            }
        }
    }

    #[tokio::test]
    async fn an_unreached_host_settle_is_retried_past_the_attempt_limit() {
        // 15 misses, more than MAX_SETTLE_ATTEMPTS, then a hit: an
        // attempt that never reached the host must not count.
        OFFLINE_WAIT_MS.store(10, std::sync::atomic::Ordering::Relaxed);
        let state = Arc::new(SettleState::default());
        let settle = Arc::new(OfflineThenSettled(std::sync::Mutex::new(0)));
        queue_settle_state(
            &state,
            None,
            Some(settle.clone() as Arc<dyn HostOpencodeSettle>),
            Some(HostId::from("m1")),
            "ses_offline",
            None,
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if *settle.0.lock().unwrap() >= 16 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*settle.0.lock().unwrap(), 16);
        OFFLINE_WAIT_MS.store(15 * 60 * 1000, std::sync::atomic::Ordering::Relaxed);
    }

    struct NoopSettle;

    #[async_trait::async_trait]
    impl OpencodeSettle for NoopSettle {
        async fn settle(
            &self,
            _session: &str,
            _deadline: Option<SystemTime>,
            _cancel: &std::sync::atomic::AtomicBool,
        ) -> crate::opencode_settle::SettleOutcome {
            // Block so the entry stays visible to the test.
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            crate::opencode_settle::SettleOutcome::Settled
        }
    }
}
