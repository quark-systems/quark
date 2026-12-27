//! Clearing a suspended OpenCode session, through OpenCode's own API.
//!
//! Shared by the supervisor on quarkd's machine and by the relay on a
//! worker host: the host's own OpenCode database is settled in the same
//! way, from the relay's one-shot `opencode-settle` command.
//!
//! A worker stopped or killed mid-turn leaves its session marked
//! `time_suspended` in OpenCode's database (the mark is set while a session
//! runs, and only a run that ends clears it). The next `opencode serve
//! --service` Quark did not start then resumes every marked session, not
//! just workers'. Quark therefore never starts `--service` against the
//! shared database, and settles its own sessions itself: on a private
//! bare server (which resumes nothing by itself), it switches the named
//! session to a settle-only dummy provider, starts it with one synthetic
//! message and interrupts it, then switches the model back, which clears
//! the mark. No request reaches a real provider and no tool from the old
//! turn runs.
//!
//! Only the session id Quark recorded is ever named. Other sessions in
//! the database — the person's own, or one live in another server — are
//! not touched.

use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

/// How long to wait for the synthetic run to start and for the interrupt
/// to finish it.
const WAIT: Duration = Duration::from_secs(20);

/// The configuration for the private server: only the settle-only
/// dummy provider, which points at a closed local port. Every settle
/// run switches to it, whatever the session's own provider is, so no
/// provider from the person's or a project folder's configuration is
/// ever reached. No plugins and no MCP servers either: the settle run
/// needs neither, and a plugin or server from the person's
/// configuration must not act in it.
pub fn settle_config() -> String {
    json!({"providers": {
        DUMMY_PROVIDER: {"name": "Quark settle", "package": "@ai-sdk/openai-compatible",
            "settings": {"baseURL": "http://127.0.0.1:1/v1", "apiKey": "quark-settle"},
            "models": {"dummy": {"name": "dummy", "limit": {"context": 1000, "output": 100}}}}
    }, "plugin": [], "mcp": {"servers": {}}})
    .to_string()
}

/// The settle-only dummy provider, switched to and back from.
pub const DUMMY_PROVIDER: &str = "quark-settle";
pub const DUMMY_MODEL: &str = "dummy";

/// The boot time in `sysctl -n kern.boottime` output
/// (`{ sec = 1700000000, usec = 0 }`), in epoch milliseconds.
pub fn parse_boottime(text: &str) -> Option<i64> {
    let sec = text.split('=').nth(1)?.split(',').next()?.trim();
    sec.parse::<i64>().ok().map(|s| s * 1000)
}

/// Where `opencode` is: first on `PATH`, then the per-user install
/// locations a login shell may not put on `PATH` (the installer's
/// `~/.opencode/bin`, and `~/.local/bin`). The relay's environment
/// comes from its carrier, which is not a login shell, so `PATH`
/// alone is not enough on a worker host. `home` is `HOME`, or the
/// process's own when `None` is not wanted: callers pass the home
/// they settle from, so tests stay in a temporary one.
pub fn find_opencode(home: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    if let Some(found) = which("opencode") {
        return Some(found);
    }
    let owned_home;
    let home = match home {
        Some(h) => h,
        None => {
            owned_home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
            &owned_home
        }
    };
    for rel in [".opencode/bin/opencode", ".local/bin/opencode"] {
        let candidate = home.join(rel);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn which(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

/// Save `state`'s entries for `session` only into the state file
/// at `path`, merging into whatever is on disk: read the file
/// again, change those entries and write it, all under one short
/// lock not held across an await. A settle of one session and a
/// restore of another can therefore run together without either
/// save deleting the other's entries. A missing file is an empty
/// state; an unreadable or unparseable file is an error, so a
/// save never writes over remembered originals it could not read.
pub fn persist_session_state(
    path: &std::path::Path,
    session: &str,
    state: &SettleState,
) -> Result<(), String> {
    #[cfg(unix)]
    let _lock = {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let lock_path = path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(&lock_path)
            .map_err(|e| e.to_string())?;
        // SAFETY: a plain flock on an fd this File owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        file
    };
    let mut disk: SettleState = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("reading the settle state {}: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SettleState::default(),
        Err(e) => return Err(format!("reading the settle state {}: {e}", path.display())),
    };
    match state.claims.get(session) {
        Some(claim) => {
            disk.claims.insert(session.to_string(), *claim);
        }
        None => {
            disk.claims.remove(session);
        }
    }
    match state.originals.get(session) {
        Some(model) => {
            disk.originals.insert(session.to_string(), model.clone());
        }
        None => {
            disk.originals.remove(session);
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&disk).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Whether the parent has changed since it was recorded before the
/// fork: if it has, the parent died between fork and `pre_exec`.
/// Comparing with 1 would be wrong where Quark or the relay itself
/// runs as process 1 of a container.
fn parent_changed(recorded: i32, current: i32) -> bool {
    recorded != current
}

/// Die with the parent: if this process is killed (SIGKILL, so no
/// `kill_on_drop` runs), the kernel ends the child too, so a private
/// `opencode serve` is never left running. `recorded` is the
/// parent's pid taken before the fork; if the child already has a
/// different parent, the parent died in between and the child ends
/// itself at once.
///
/// `PR_SET_PDEATHSIG` fires when the *thread* that set it ends, not
/// the process, so the children are only ever spawned from threads
/// that outlive the settle: tokio worker threads and the runtime's
/// main thread, which live until the process ends. A child spawned
/// from a short-lived thread would be killed when that thread
/// ended, even though the settle was still running.
#[cfg(target_os = "linux")]
fn die_with_parent(recorded: i32) -> impl FnMut() -> std::io::Result<()> + Send + Sync {
    move || {
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if parent_changed(recorded, libc::getppid()) {
                libc::raise(libc::SIGTERM);
            }
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
fn die_with_parent(_recorded: i32) -> impl FnMut() -> std::io::Result<()> + Send + Sync {
    || Ok(())
}

/// This machine's last boot, in epoch milliseconds.
#[cfg(target_os = "linux")]
pub fn boot_ms() -> Option<i64> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse::<i64>().ok().map(|s| s * 1000);
        }
    }
    None
}

#[cfg(target_os = "macos")]
pub fn boot_ms() -> Option<i64> {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "kern.boottime"])
        .output()
        .ok()?;
    parse_boottime(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn boot_ms() -> Option<i64> {
    None
}

/// What Quark's own settle attempts remember, by session: a settle
/// run claims the session itself, so a later retry must accept the
/// claim it made rather than refusing it as another server's, and a
/// switch back that did not complete must restore the remembered
/// original rather than whatever the session currently shows (the
/// dummy model). The supervisor keeps one in process; the relay, which
/// settles one session per process, loads and saves it as JSON beside
/// its own state so a retry there remembers the same way.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SettleState {
    #[serde(default)]
    pub claims: std::collections::HashMap<String, i64>,
    #[serde(default)]
    pub originals: std::collections::HashMap<String, quark_harness::opencode::SessionModel>,
}

static STATE: std::sync::OnceLock<std::sync::Mutex<SettleState>> = std::sync::OnceLock::new();

fn state() -> &'static std::sync::Mutex<SettleState> {
    STATE.get_or_init(Default::default)
}

/// Whether the last claim is safe to settle: this settle's own
/// earlier claim, or one inside Quark's own run that has ended
/// (`claim_deadline`), or before boot. A later claim was made by
/// another server. With no recorded end, only a pre-boot or own
/// claim is safe: the safe side.
pub fn claim_accepted(
    claim_ms: Option<i64>,
    claim_deadline: Option<SystemTime>,
    boot: Option<i64>,
    own_claim: Option<i64>,
) -> bool {
    let Some(claim) = claim_ms else {
        return false;
    };
    if own_claim == Some(claim) {
        return true;
    }
    if let Some(boot) = boot {
        if claim < boot {
            return true;
        }
    }
    match claim_deadline {
        Some(deadline) => {
            let deadline_ms = deadline
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(i64::MAX);
            claim <= deadline_ms
        }
        None => false,
    }
}

/// What a settle attempt ended in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SettleOutcome {
    /// The mark was set, and is clear afterwards.
    Settled,
    /// Not settled, and no harm done: the session is unmarked, so
    /// there is nothing to do. Not retried.
    Skipped,
    /// Skipped because the session may be live in another server or
    /// another server claimed it. Retried, in case it has ended.
    Live,
    /// The mark was set but the settle did not clear it.
    Failed,
    /// The settle never reached the host (it was not connected).
    /// Not an attempt: the caller retries without counting it.
    Unreached,
    /// Cancelled for a resume: the run was interrupted, the model
    /// switched back and the server ended. Not retried.
    Cancelled,
}

/// The server password from a `serve` process's first lines.
pub fn server_password(line: &str) -> Option<String> {
    line.split("server password ")
        .nth(1)?
        .split_whitespace()
        .next()
        .map(str::to_string)
}

/// The calls the settle makes, one named session at a time. Kept behind a
/// trait so tests drive it without an OpenCode server.
#[async_trait::async_trait]
pub trait SettleApi: Send + Sync {
    /// Background jobs of `session`, as their ids.
    async fn jobs(&self, session: &str) -> Result<Vec<String>, String>;
    /// Cancel job `id`, quietly: no cancellation notice is queued.
    async fn cancel_job(&self, id: &str) -> Result<(), String>;
    /// Start the session with a synthetic message (it claims the session
    /// and runs until interrupted).
    async fn synthetic(&self, session: &str) -> Result<(), String>;
    /// Whether `session` is running in this server.
    async fn running(&self, session: &str) -> Result<bool, String>;
    /// Interrupt the session's running execution.
    async fn interrupt(&self, session: &str) -> Result<(), String>;
    /// Switch the session's model, for the settle run only.
    async fn switch_model(
        &self,
        session: &str,
        model: &quark_harness::opencode::SessionModel,
    ) -> Result<(), String>;
}

/// Settle `session`: cancel its background jobs quietly, start it with a
/// synthetic message, and interrupt it as soon as it runs. Returns
/// whether the run started and was interrupted. A session that never
/// starts (already clean, or the server cannot claim it) is left alone.
pub async fn settle_with(api: &dyn SettleApi, session: &str) -> bool {
    settle_with_wait(api, session, WAIT).await
}

pub async fn settle_with_cancel(
    api: &dyn SettleApi,
    session: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> bool {
    settle_with_cancel_wait(api, session, WAIT, cancel).await
}

pub async fn settle_with_wait(api: &dyn SettleApi, session: &str, wait: Duration) -> bool {
    settle_with_cancel_wait(
        api,
        session,
        wait,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .await
}

pub async fn settle_with_cancel_wait(
    api: &dyn SettleApi,
    session: &str,
    wait: Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> bool {
    if let Ok(jobs) = api.jobs(session).await {
        for job in jobs {
            if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                return false;
            }
            // A job that cannot be cancelled is not a reason to leave the
            // session marked; the interrupt below still settles it.
            let _ = api.cancel_job(&job).await;
        }
    }
    if api.synthetic(session).await.is_err() {
        return false;
    }
    // A run that fails at once (dead provider) can end before a poll
    // sees it; the caller judges by the mark afterwards, so only
    // wait briefly for the run to appear before giving up.
    let deadline = tokio::time::Instant::now() + wait.min(Duration::from_secs(2));
    while tokio::time::Instant::now() < deadline {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        match api.running(session).await {
            Ok(true) => {
                if api.interrupt(session).await.is_err() {
                    return false;
                }
                let end = tokio::time::Instant::now() + wait;
                while tokio::time::Instant::now() < end {
                    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                        return false;
                    }
                    match api.running(session).await {
                        Ok(false) => return true,
                        Err(_) => return false,
                        Ok(true) => tokio::time::sleep(Duration::from_millis(200)).await,
                    }
                }
                return false;
            }
            Ok(false) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(_) => return false,
        }
    }
    false
}

/// Whether the session's rows changed during a one-second watch: a
/// session live in another server writes as it works. A stopped one
/// does not change. Relies on `time_updated`/`time_busy`/message count
/// moving while a turn runs; a live session between turns can look
/// stopped, so callers re-check right before starting.
pub async fn session_is_live(db: &std::path::Path, session: &str) -> bool {
    let Some(first) = quark_harness::opencode::session_activity(db, session) else {
        return false;
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    quark_harness::opencode::session_activity(db, session).is_some_and(|second| second != first)
}

/// A free local port for the private server.
fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .ok()?
        .local_addr()
        .ok()
        .map(|a| a.port())
}

/// What a remembered original model (from a switch back that did
/// not complete) means for the session's current model.
enum RememberedAction {
    /// Still on the dummy model: only switch the remembered model
    /// back, on a fresh server.
    RestoreOnly,
    /// On another model: the session was resumed, so drop the
    /// remembered one and settle normally.
    DropAndContinue,
    /// Current model unreadable: keep the remembered one and retry.
    Retry,
}

fn remembered_action(current: Option<&quark_harness::opencode::SessionModel>) -> RememberedAction {
    match current {
        Some(model) if model.provider == DUMMY_PROVIDER => RememberedAction::RestoreOnly,
        Some(_) => RememberedAction::DropAndContinue,
        None => RememberedAction::Retry,
    }
}

/// Switch `session` back to `original` on a fresh private bare
/// server, and verify the database shows the original afterwards.
/// A fresh server resumes nothing, so the switch is safe however
/// the previous server's run ended. Public so a cancel on a worker
/// host can restore a remembered original before a resume starts.
pub async fn restore_original(
    db: &std::path::Path,
    session: &str,
    original: &quark_harness::opencode::SessionModel,
) -> bool {
    let Some(mut fresh) = start_private_server(session).await else {
        return false;
    };
    let switched = fresh.switch_model(session, original).await.is_ok();
    fresh.kill().await;
    switched && quark_harness::opencode::session_model(db, session).as_ref() == Some(original)
}

/// Settle one OpenCode session on a private bare server, decided by
/// its suspended mark in the database at `db`. Never starts
/// `--service`, and never names any session but `session`. The whole
/// settle is bounded, and the server is killed on every exit path.
/// `cancel` asks the settle to stop cleanly: the run is interrupted,
/// the model switched back and the server ended, before returning
/// [`SettleOutcome::Cancelled`].
pub async fn settle(
    db: &std::path::Path,
    session: &str,
    claim_deadline: Option<SystemTime>,
    cancel: &std::sync::atomic::AtomicBool,
) -> SettleOutcome {
    let mut remembered = state().lock().unwrap().clone();
    let mut persist = |s: &SettleState| -> Result<(), String> {
        *state().lock().unwrap() = s.clone();
        Ok(())
    };
    let outcome = settle_with_state(
        db,
        session,
        claim_deadline,
        cancel,
        &mut remembered,
        &mut persist,
    )
    .await;
    *state().lock().unwrap() = remembered;
    outcome
}

/// [`settle`] over an explicit [`SettleState`], for a caller that
/// persists it between attempts (the relay on a worker host).
pub async fn settle_with_state(
    db: &std::path::Path,
    session: &str,
    claim_deadline: Option<SystemTime>,
    cancel: &std::sync::atomic::AtomicBool,
    state: &mut SettleState,
    persist: &mut (dyn FnMut(&SettleState) -> Result<(), String> + Send),
) -> SettleOutcome {
    // A previous attempt switched the model to the dummy provider
    // but did not switch it back. Its mark may already be clear, so
    // the mark check below must not run first: the session would be
    // skipped and left on the dummy model for good.
    let remembered = state.originals.get(session).cloned();
    if let Some(original) = remembered {
        let current = quark_harness::opencode::session_model(db, session);
        match remembered_action(current.as_ref()) {
            RememberedAction::RestoreOnly => {
                if restore_original(db, session, &original).await {
                    state.originals.remove(session);
                    return SettleOutcome::Settled;
                }
                // Still on the dummy model and the switch back
                // failed again: keep the remembered original and
                // retry, rather than reading the dummy model back.
                return SettleOutcome::Failed;
            }
            RememberedAction::DropAndContinue => {
                // Resumed on its own model: the remembered one is
                // stale, and an old model must never be put back.
                state.originals.remove(session);
            }
            RememberedAction::Retry => {
                // The current model cannot be read: keep the
                // remembered original and retry rather than guess.
                return SettleOutcome::Failed;
            }
        }
    }
    let mark = quark_harness::opencode::suspended_mark(db, session);
    if mark == quark_harness::opencode::SuspendedMark::Unmarked {
        return SettleOutcome::Skipped;
    }
    if mark == quark_harness::opencode::SuspendedMark::Unknown {
        tracing::warn!(session, "not settling: cannot read the suspended mark");
        return SettleOutcome::Failed;
    }
    // Who made the last claim? A claim after Quark's own run ended
    // (or after boot, when no end was recorded) was made by another
    // server, so settling would start a second run beside it. A
    // claim this settle itself made earlier is accepted.
    let claim_before = quark_harness::opencode::session_claim_ms(db, session);
    let own = state.claims.get(session).copied();
    if !claim_accepted(claim_before, claim_deadline, boot_ms(), own) {
        tracing::info!(
            session,
            "not settling: the last claim was made after Quark's run ended"
        );
        return SettleOutcome::Live;
    }
    if session_is_live(db, session).await {
        tracing::info!(
            session,
            "not settling yet: the session is live in another server"
        );
        return SettleOutcome::Live;
    }
    // The original model, whole (variant included): the settle run
    // switches away from it and back, and a model that cannot be read
    // is not switched at all.
    let current_model = quark_harness::opencode::session_model(db, session);
    let remembered = state.originals.get(session).cloned();
    let Some(original) = remembered.clone().or_else(|| current_model.clone()) else {
        tracing::warn!(session, "not settling: cannot read the session's model");
        return SettleOutcome::Failed;
    };
    // Already on the dummy model: a previous attempt left it there,
    // and the remembered original is the only safe one to restore.
    // With nothing remembered the dummy model itself must never be
    // taken as the original: restoring it would leave the session
    // on the dummy model for good.
    let already_dummy = current_model
        .as_ref()
        .is_some_and(|m| m.provider == DUMMY_PROVIDER);
    if already_dummy && remembered.is_none() {
        tracing::warn!(
            session,
            "not settling: session is on the settle dummy model with no remembered original; refusing to switch"
        );
        return SettleOutcome::Failed;
    }
    // Make the original durable BEFORE switching: if this process is
    // killed (a lost link, a timeout) after the switch, the next
    // attempt must still know what to switch back to. If it cannot
    // be saved, do not switch at all.
    if !already_dummy {
        state
            .originals
            .insert(session.to_string(), original.clone());
        if let Err(e) = persist(state) {
            state.originals.remove(session);
            tracing::warn!(session, error = %e, "not settling: cannot save the session's original model before switching");
            return SettleOutcome::Failed;
        }
    }
    let Some(mut api) = start_private_server(session).await else {
        return SettleOutcome::Failed;
    };
    let dummy = quark_harness::opencode::SessionModel {
        provider: DUMMY_PROVIDER.into(),
        id: DUMMY_MODEL.into(),
        variant: None,
    };
    if !already_dummy && api.switch_model(session, &dummy).await.is_err() {
        api.kill().await;
        return SettleOutcome::Failed;
    }
    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
        let _ = api.interrupt(session).await;
    } else {
        let _ = tokio::time::timeout(
            Duration::from_secs(90),
            settle_with_cancel(&api.api, session, cancel),
        )
        .await;
    }
    // Always interrupt, end this server, and switch back on a fresh
    // bare one. The run may not have started yet when the settle was
    // cancelled, so confirming "not running" here proves nothing: on
    // this server it could start after the switch back and call the
    // original provider. A fresh server resumes nothing, so the
    // switch back there is safe however the run ended.
    let _ = api.interrupt(session).await;
    api.kill().await;
    let restored = restore_original(db, session, &original).await;
    if !restored {
        // Keep the original for a retry: the session may still be on
        // the dummy model, and reading it back as "original" would
        // restore nothing. It was saved before the switch; save
        // again in case a fresh server start overwrote the state.
        state.originals.insert(session.to_string(), original);
        let _ = persist(state);
        return SettleOutcome::Failed;
    }
    state.originals.remove(session);
    // Persist the removal; if it fails the next attempt restores
    // the same original again, which is safe.
    let _ = persist(state);
    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
        return SettleOutcome::Cancelled;
    }
    // Settled only when the mark is clear afterwards, whether or not
    // a poll caught the run.
    let outcome = if quark_harness::opencode::suspended_mark(db, session)
        == quark_harness::opencode::SuspendedMark::Unmarked
    {
        state.claims.remove(session);
        SettleOutcome::Settled
    } else {
        // Remember the claim this attempt made, so a retry accepts it.
        if let Some(claim) = quark_harness::opencode::session_claim_ms(db, session) {
            if Some(claim) != claim_before {
                state.claims.insert(session.to_string(), claim);
            }
        }
        SettleOutcome::Failed
    };
    let _ = persist(state);
    outcome
}

/// Start a private bare `opencode serve` (never `--service`) with
/// only the dummy provider configured, and wait for its password.
async fn start_private_server(session: &str) -> Option<PrivateServer> {
    let port = free_port()?;
    let Some(binary) = find_opencode(None) else {
        tracing::warn!(session, "not settling: opencode not found on PATH or in $HOME/.opencode/bin or $HOME/.local/bin");
        return None;
    };
    let port = port.to_string();
    let settle_config = settle_config();
    let mut child = {
        let args = ["serve", "--port", port.as_str(), "--hostname", "127.0.0.1"];
        let mut cmd = tokio::process::Command::new(&binary);
        cmd.args(args);
        cmd.env("OPENCODE_CONFIG_CONTENT", &settle_config);
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::null());
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(die_with_parent(std::process::id() as i32));
        }
        cmd.spawn()
    }
    .map_err(|e| tracing::warn!(session, error = %e, "not settling: cannot start a private OpenCode server"))
    .ok()?;
    let mut stdout = child.stdout.take()?;
    let password = tokio::time::timeout(Duration::from_secs(15), async {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut lines = BufReader::new(&mut stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(pw) = server_password(&line) {
                return Some(pw);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()?;
    Some(PrivateServer {
        child,
        api: CliApi {
            base: format!("http://127.0.0.1:{port}"),
            password,
            binary: binary.clone(),
        },
    })
}

struct PrivateServer {
    child: tokio::process::Child,
    api: CliApi,
}

impl std::ops::Deref for PrivateServer {
    type Target = CliApi;
    fn deref(&self) -> &CliApi {
        &self.api
    }
}

impl PrivateServer {
    async fn kill(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

/// [`SettleApi`] over the `opencode api` CLI, against one private server.
struct CliApi {
    base: String,
    password: String,
    binary: std::path::PathBuf,
}

impl CliApi {
    async fn call(
        &self,
        operation: &str,
        params: &[(&str, &str)],
        data: Option<Value>,
    ) -> Result<String, String> {
        let mut cmd = tokio::process::Command::new(&self.binary);
        cmd.args(["api", "--server", &self.base, operation])
            .env("OPENCODE_PASSWORD", &self.password)
            .kill_on_drop(true);
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(die_with_parent(std::process::id() as i32));
        }
        for (k, v) in params {
            cmd.args(["--param", &format!("{k}={v}")]);
        }
        if let Some(data) = data {
            cmd.args(["--data", &data.to_string()]);
        }
        let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
            .await
            .map_err(|_| "opencode api timed out".to_string())?
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[async_trait::async_trait]
impl SettleApi for CliApi {
    async fn jobs(&self, session: &str) -> Result<Vec<String>, String> {
        let raw = self
            .call("experimental.job.list", &[("sessionID", session)], None)
            .await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let mut ids = Vec::new();
        if let Some(data) = value.get("data").and_then(Value::as_array) {
            for job in data {
                if let Some(id) = job.get("id").and_then(Value::as_str) {
                    ids.push(id.to_string());
                }
            }
        }
        Ok(ids)
    }

    async fn cancel_job(&self, id: &str) -> Result<(), String> {
        self.call(
            "experimental.job.cancel",
            &[("id", id), ("quiet", "true")],
            None,
        )
        .await
        .map(|_| ())
    }

    async fn synthetic(&self, session: &str) -> Result<(), String> {
        self.call(
            "session.synthetic",
            &[("sessionID", session)],
            Some(json!({
                "id": format!("msg_quark_settle_{}", uuid::Uuid::new_v4()),
                "text": "Quark is settling this session so it is not resumed by mistake.",
                "description": "Quark settling",
                "delivery": "steer",
                "resume": true,
            })),
        )
        .await
        .map(|_| ())
    }

    async fn running(&self, session: &str) -> Result<bool, String> {
        let raw = self.call("session.active", &[], None).await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        Ok(value
            .get("data")
            .and_then(Value::as_object)
            .is_some_and(|data| data.contains_key(session)))
    }

    async fn interrupt(&self, session: &str) -> Result<(), String> {
        self.call("session.interrupt", &[("sessionID", session)], None)
            .await
            .map(|_| ())
    }

    async fn switch_model(
        &self,
        session: &str,
        model: &quark_harness::opencode::SessionModel,
    ) -> Result<(), String> {
        let mut wire = json!({"providerID": model.provider, "id": model.id});
        if let Some(variant) = &model.variant {
            wire["variant"] = json!(variant);
        }
        self.call(
            "session.switchModel",
            &[("sessionID", session)],
            Some(json!({"model": wire})),
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake {
        calls: Mutex<Vec<String>>,
        running_after: u32,
        polls: Mutex<u32>,
        fail_synthetic: bool,
    }

    #[async_trait::async_trait]
    impl SettleApi for Fake {
        async fn jobs(&self, session: &str) -> Result<Vec<String>, String> {
            self.calls.lock().unwrap().push(format!("jobs:{session}"));
            Ok(vec!["job_1".into(), "job_2".into()])
        }
        async fn cancel_job(&self, id: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("cancel:{id}:quiet"));
            Ok(())
        }
        async fn synthetic(&self, session: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("synthetic:{session}"));
            if self.fail_synthetic {
                Err("no such session".into())
            } else {
                Ok(())
            }
        }
        async fn running(&self, session: &str) -> Result<bool, String> {
            let mut polls = self.polls.lock().unwrap();
            *polls += 1;
            // Running on the second poll, done on the second poll after
            // the interrupt (tracked by call count).
            let interrupted = self
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == &format!("interrupt:{session}"));
            if interrupted {
                Ok(*polls % 2 == 0)
            } else {
                Ok(*polls > self.running_after)
            }
        }
        async fn interrupt(&self, session: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("interrupt:{session}"));
            Ok(())
        }
        async fn switch_model(
            &self,
            session: &str,
            model: &quark_harness::opencode::SessionModel,
        ) -> Result<(), String> {
            let label = match &model.variant {
                Some(variant) => format!("{}/{}#{variant}", model.provider, model.id),
                None => format!("{}/{}", model.provider, model.id),
            };
            self.calls
                .lock()
                .unwrap()
                .push(format!("switch:{session}:{label}"));
            Ok(())
        }
    }

    #[tokio::test]
    async fn settles_one_session_cancel_jobs_quietly_then_interrupts() {
        let api = Fake {
            calls: Mutex::new(vec![]),
            running_after: 1,
            polls: Mutex::new(0),
            fail_synthetic: false,
        };
        assert!(settle_with(&api, "ses_1").await);
        let calls = api.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                "jobs:ses_1",
                "cancel:job_1:quiet",
                "cancel:job_2:quiet",
                "synthetic:ses_1",
                "interrupt:ses_1",
            ]
        );
    }

    #[tokio::test]
    async fn a_session_that_never_runs_is_not_interrupted() {
        let api = Fake {
            calls: Mutex::new(vec![]),
            running_after: u32::MAX,
            polls: Mutex::new(0),
            fail_synthetic: false,
        };
        assert!(!settle_with_wait(&api, "ses_1", Duration::from_millis(300)).await);
        let calls = api.calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|c| !c.starts_with("interrupt:")),
            "{calls:?}"
        );
        // Jobs were still cancelled quietly first.
        assert_eq!(
            &calls[..3],
            ["jobs:ses_1", "cancel:job_1:quiet", "cancel:job_2:quiet"]
        );
    }

    #[tokio::test]
    async fn a_failed_synthetic_means_no_interrupt() {
        let api = Fake {
            calls: Mutex::new(vec![]),
            running_after: 0,
            polls: Mutex::new(0),
            fail_synthetic: true,
        };
        assert!(!settle_with_wait(&api, "ses_1", Duration::from_millis(300)).await);
        assert!(api
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|c| !c.starts_with("interrupt:")));
    }

    #[test]
    fn persist_session_state_merges_only_its_session_and_errors_on_broken_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut a = SettleState::default();
        a.originals.insert(
            "ses_a".into(),
            quark_harness::opencode::SessionModel {
                provider: "fake".into(),
                id: "test".into(),
                variant: None,
            },
        );
        persist_session_state(&path, "ses_a", &a).unwrap();
        let mut b = SettleState::default();
        b.originals.insert(
            "ses_b".into(),
            quark_harness::opencode::SessionModel {
                provider: "fake".into(),
                id: "test".into(),
                variant: None,
            },
        );
        persist_session_state(&path, "ses_b", &b).unwrap();
        let disk: SettleState = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(disk.originals.contains_key("ses_a"));
        assert!(disk.originals.contains_key("ses_b"));
        // A broken file is an error, not an empty state to write over.
        std::fs::write(&path, b"not json").unwrap();
        assert!(persist_session_state(&path, "ses_a", &a).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"not json");
    }

    #[test]
    fn a_parent_whose_pid_is_one_is_not_taken_for_a_dead_parent() {
        // Quark or the relay may itself be process 1: still alive.
        assert!(!parent_changed(1, 1));
        // A different parent means the recorded one died.
        assert!(parent_changed(1, 2));
        assert!(parent_changed(42, 1));
    }

    #[test]
    fn boottime_parses_the_sysctl_output() {
        assert_eq!(
            parse_boottime("{ sec = 1700000000, usec = 0 }"),
            Some(1_700_000_000_000)
        );
        assert_eq!(parse_boottime("garbage"), None);
        assert_eq!(parse_boottime(""), None);
    }

    #[test]
    fn a_claim_after_quarks_run_ended_is_another_servers() {
        let boot = Some(1_000);
        let ended = SystemTime::UNIX_EPOCH + Duration::from_millis(2_000);
        // Claimed inside Quark's run: safe.
        assert!(claim_accepted(Some(1_500), Some(ended), boot, None));
        // Claimed after Quark's run ended: another server.
        assert!(!claim_accepted(Some(2_500), Some(ended), boot, None));
        // Before boot: Quark's run died with the machine.
        assert!(claim_accepted(Some(500), None, boot, None));
        // After boot with no recorded end: the safe side is no.
        assert!(!claim_accepted(Some(1_500), None, boot, None));
        assert!(!claim_accepted(None, Some(ended), boot, None));
        // A claim this settle made itself is accepted on a retry,
        // even though it is later than the deadline.
        assert!(claim_accepted(Some(2_500), Some(ended), boot, Some(2_500)));
        assert!(!claim_accepted(Some(2_500), Some(ended), boot, Some(1_500)));
    }

    #[test]
    fn a_remembered_original_on_the_dummy_model_is_restored_only() {
        let dummy = quark_harness::opencode::SessionModel {
            provider: DUMMY_PROVIDER.into(),
            id: DUMMY_MODEL.into(),
            variant: None,
        };
        assert!(matches!(
            remembered_action(Some(&dummy)),
            RememberedAction::RestoreOnly
        ));
    }

    #[test]
    fn a_remembered_original_on_another_model_is_dropped() {
        // Resumed on its own model: an old remembered model must
        // never be put back later.
        let resumed = quark_harness::opencode::SessionModel {
            provider: "fake".into(),
            id: "test".into(),
            variant: None,
        };
        assert!(matches!(
            remembered_action(Some(&resumed)),
            RememberedAction::DropAndContinue
        ));
        // Unreadable: keep the remembered one and retry.
        assert!(matches!(remembered_action(None), RememberedAction::Retry));
    }

    #[test]
    fn password_is_read_from_the_listening_line() {
        assert_eq!(
            server_password("server password abc-123_X"),
            Some("abc-123_X".to_string())
        );
        assert_eq!(
            server_password("server listening on http://127.0.0.1:1"),
            None
        );
    }
}
