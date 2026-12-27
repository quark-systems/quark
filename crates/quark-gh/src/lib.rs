//! The one way Quark runs the GitHub CLI.
//!
//! `gh` keeps its login in the system keyring when it can. On Linux, reading
//! it from a locked keyring asks the keyring to unlock, and on a machine
//! nobody sits at that prompt is never answered: every `gh` command hangs.
//! So before `gh` runs, Quark looks whether the keyring can be read without
//! a prompt ([`keyring::Keyring::check_gh`], which never asks to unlock):
//!
//! - it can: `gh` runs as it would for the person;
//! - it can't (locked, not running, not answering): `gh` runs without a
//!   session bus ([`NO_BUS`]) and uses the login in its own config file or
//!   in `GH_TOKEN`. When it has neither, the error says where the login may
//!   be and how to sign in without the keyring.
//!
//! [`Gh`] is that for quarkd's own calls, each with a time limit. [`shim`]
//! is the same for everyone else who runs `gh` under quarkd: workers,
//! coordinators, and git through its credential helper. Other systems than
//! Linux have no such keyring; there `gh` runs as it is.

pub mod keyring;
pub mod shim;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use keyring::{Keyring, Trouble};

const BUS: &str = "DBUS_SESSION_BUS_ADDRESS";
/// An address no D-Bus client can connect to. Unsetting [`BUS`] is not
/// enough: `gh` then finds the bus in `/run/user/<uid>`.
const NO_BUS: &str = "disabled:";
/// How to sign `gh` in on a machine whose keyring nobody unlocks: the token
/// goes to `gh`'s own config file, readable by its user only.
pub const SIGN_IN: &str = "DBUS_SESSION_BUS_ADDRESS=disabled: gh auth login --insecure-storage";
/// How long a keyring that can't be used is taken to stay so. One that can
/// be used is looked at again before every call (a few milliseconds): it may
/// lock at any time, and a `gh` that meets that hangs.
const RECHECK: Duration = Duration::from_secs(30);
/// Longest a killed `gh` is waited for.
const REAP: Duration = Duration::from_secs(5);
/// `ETXTBSY` on Linux and macOS.
const TEXT_FILE_BUSY: i32 = 26;

/// The keyring as `gh` would meet it, and what was found last.
#[derive(Debug, Clone, Default)]
struct Gate {
    keyring: Keyring,
    last: Arc<Mutex<Option<(Instant, Trouble)>>>,
}

impl Gate {
    fn shared() -> &'static Gate {
        static SHARED: OnceLock<Gate> = OnceLock::new();
        SHARED.get_or_init(Gate::default)
    }

    /// Why `gh` must stay off the keyring now; `None` when it can use it.
    /// Calls at the same time wait for one look.
    async fn trouble(&self) -> Option<Trouble> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let mut last = self.last.lock().await;
        if let Some((at, t)) = &*last {
            if at.elapsed() < RECHECK {
                return Some(t.clone());
            }
        }
        let now = self.keyring.check_gh().await.err();
        *last = now.clone().map(|t| (Instant::now(), t));
        now
    }
}

/// What a `gh` command answered.
#[derive(Debug, Clone, Default)]
pub struct Answer {
    /// It exited with 0.
    pub ok: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
    /// The output was longer than asked for and is cut there.
    pub cut: bool,
    status: String,
    /// What to do about a login `gh` could not get at, when it failed.
    pub help: Option<String>,
    /// GitHub answered with a rate limit (its words, not a guess from
    /// free text): the sign-in is fine, and `help` is never set.
    pub rate_limited: bool,
}

impl Answer {
    /// Why the command failed, in words.
    pub fn error(&self) -> String {
        if let Some(help) = &self.help {
            return help.clone();
        }
        match self.stderr.trim() {
            "" => self.status.clone(),
            e => e.to_string(),
        }
    }
}

/// Why `gh` gave no answer at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// There is no `gh` on `PATH`.
    Missing,
    Failed(String),
    /// It was still running at its time limit, and is stopped.
    TimedOut {
        limit: Duration,
        /// What is wrong with the keyring, when that may be why.
        keyring: Option<Trouble>,
    },
    /// GitHub is limiting this allowance, so the call is not made at
    /// all: the message says until when. Background calls get this at
    /// once instead of sleeping through a hold.
    Limiting(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "gh is not installed or not on PATH"),
            Self::Failed(e) => write!(f, "{e}"),
            Self::TimedOut { limit, keyring } => {
                write!(f, "gh gave no answer in {} s", limit.as_secs_f32())?;
                match keyring {
                    Some(t) => write!(
                        f,
                        "; it may have waited for the system keyring to be unlocked ({t})"
                    ),
                    None => Ok(()),
                }
            }
            Self::Limiting(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

/// Which GitHub allowance a call uses. `gh api` is REST (`core`);
/// `gh pr` and `gh repo` read through GraphQL (`graphql`); the two
/// limits are kept apart, since a GraphQL success says nothing about
/// the REST limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Resource {
    Core,
    Graphql,
    Other,
}

fn resource_for(args: &[&str]) -> Resource {
    match args.first() {
        Some(&"api") => Resource::Core,
        Some(&"pr") | Some(&"repo") => Resource::Graphql,
        _ => Resource::Other,
    }
}

/// One resource's hold: until when, how many limits in a row, and
/// whether the deadline was learned from GitHub's reset header (a
/// guess never shortens a learned wait).
#[derive(Debug, Default, Clone)]
struct Hold {
    until: Option<Instant>,
    fails: u32,
    learned: bool,
}

/// When GitHub is limiting this account, background calls in quarkd
/// fail at once on the shared hold for their resource instead of
/// running `gh` again and deepening the limit. A successful call
/// clears only its own resource's hold; a limited one sets it from
/// GitHub's own wait (Retry-After / reset time) when it gives one,
/// else a growing wait.
#[derive(Debug, Default)]
struct Throttle {
    holds: std::collections::HashMap<Resource, Hold>,
}

fn throttle() -> &'static std::sync::Mutex<Throttle> {
    static SHARED: OnceLock<std::sync::Mutex<Throttle>> = OnceLock::new();
    SHARED.get_or_init(|| std::sync::Mutex::new(Throttle::default()))
}

/// Whether any resource is on hold, and until when (the latest).
pub fn limiting_until() -> Option<Instant> {
    throttle()
        .lock()
        .unwrap()
        .holds
        .values()
        .filter_map(|h| h.until)
        .filter(|u| *u > Instant::now())
        .max()
}

/// Plain words for a hold on `resource`, for a person waiting on a click.
fn hold_message(resource: Resource) -> Option<String> {
    let until = throttle()
        .lock()
        .unwrap()
        .holds
        .get(&resource)
        .and_then(|h| h.until)
        .filter(|u| *u > Instant::now())?;
    let secs = until.saturating_duration_since(Instant::now()).as_secs();
    Some(format!(
        "GitHub is limiting requests until about {} min from now: try again shortly",
        secs.div_ceil(60)
    ))
}

/// Clear every hold. Tests only: the hold is global, so tests that
/// set one must not leak it into another. It cannot be `cfg(test)`:
/// `quarkd`'s tests use it too.
#[doc(hidden)]
pub fn reset_holds_for_tests() {
    throttle().lock().unwrap().holds.clear();
}

/// The words GitHub uses when it is limiting requests.
fn rate_limit_words(text: &str) -> bool {
    let e = text.to_ascii_lowercase();
    e.contains("rate limit")
        || e.contains("abuse detection")
        || e.contains("http 429")
        || e.contains("too many requests")
}

/// The `error` fields of `gh auth status --json hosts`, and only those:
/// the JSON is structured, unlike the free text of a pull request body.
fn auth_status_errors(stdout: &[u8]) -> Vec<String> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    v.get("hosts")
        .and_then(serde_json::Value::as_object)
        .map(|hosts| {
            hosts
                .values()
                .flat_map(|accounts| accounts.as_array().cloned().unwrap_or_default())
                .filter_map(|a| {
                    a.get("error")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `gh` answered with GitHub limiting requests. A call that
/// succeeded is never a rate limit, whatever its output says (a pull
/// request or comment may quote "API rate limit exceeded" itself). A
/// failed call is judged on gh's stderr only; `gh auth status --json`
/// is the one exception, judged on each account's `error` field, since
/// it exits 0 even when an account's error is a rate limit.
fn is_rate_limited(args: &[&str], a: &Answer) -> bool {
    if args.first() == Some(&"auth") && args.get(1) == Some(&"status") && args.contains(&"--json") {
        return rate_limit_words(&a.stderr)
            || auth_status_errors(&a.stdout)
                .iter()
                .any(|e| rate_limit_words(e));
    }
    !a.ok && rate_limit_words(&a.stderr)
}

/// The text a rate-limit wait is read from: the auth JSON's error field
/// when that is what reported it, else gh's stderr.
fn rate_limit_text(args: &[&str], a: &Answer) -> String {
    if args.first() == Some(&"auth") && args.get(1) == Some(&"status") && args.contains(&"--json") {
        if let Some(e) = auth_status_errors(&a.stdout)
            .into_iter()
            .find(|e| rate_limit_words(e))
        {
            return e;
        }
    }
    a.stderr.clone()
}

/// Longest a wait read from GitHub may be: a nonsense or far-future
/// value must not stop quarkd's GitHub work for days.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(60 * 60);

/// How long to wait after a rate limit, from GitHub's words when it gives
/// one (`Retry-After: 60`, `X-RateLimit-Reset: <epoch>`, "try again in
/// 60 seconds"), capped at [`MAX_RATE_LIMIT_WAIT`]; a past or missing
/// reset, and no wait named, use the growing wait (30 s, 60 s, 120 s,
/// capped at 5 min).
fn rate_limit_wait(text: &str, fails: u32) -> Duration {
    let growing = || Duration::from_secs((30u64 << fails.min(4)).min(300));
    let e = text.to_ascii_lowercase();
    let after_num = |key: &str| -> Option<u64> {
        let i = e.find(key)? + key.len();
        e[i..]
            .trim_start_matches([':', ' ', '"'])
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()
    };
    if let Some(secs) = after_num("retry-after") {
        return Duration::from_secs(secs.clamp(1, MAX_RATE_LIMIT_WAIT.as_secs()));
    }
    if let Some(epoch) = after_num("x-ratelimit-reset") {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if epoch > now {
            return Duration::from_secs((epoch - now).min(MAX_RATE_LIMIT_WAIT.as_secs()));
        }
        // Past: the reset already passed, so fall through to growing.
    }
    if let Some(rest) = e.split("try again in ").nth(1) {
        if let Ok(secs) = rest
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u64>()
        {
            return Duration::from_secs(secs.clamp(1, MAX_RATE_LIMIT_WAIT.as_secs()));
        }
    }
    growing()
}

/// Record a call's answer in the shared hold for its resource. Only a
/// call that actually talked to the API clears a hold, and only its
/// own resource's: `gh pr view` (GraphQL) succeeding says nothing
/// about the REST limit, and `gh auth status --json` never clears
/// anything. A guessed wait never shortens an existing (learned or
/// guessed) deadline.
fn record_throttle(args: &[&str], a: &Answer) {
    let mut t = throttle().lock().unwrap();
    let resource = resource_for(args);
    if is_rate_limited(args, a) {
        let hold = t.holds.entry(resource).or_default();
        let wait = rate_limit_wait(&rate_limit_text(args, a), hold.fails);
        hold.fails += 1;
        let candidate = Instant::now() + wait;
        if hold.until.is_none_or(|u| candidate > u) {
            hold.until = Some(candidate);
            // A guess is not a learned reset: the next window must
            // look the reset up again.
            hold.learned = false;
        }
    } else if a.ok && resource != Resource::Other {
        if let Some(hold) = t.holds.get_mut(&resource) {
            if hold.until.is_some() || hold.fails > 0 {
                *hold = Hold::default();
            }
        }
    }
}

/// The resource and wait until GitHub's reset, from `gh api -i`
/// response headers, when a limit is exhausted
/// (`X-RateLimit-Remaining: 0`). Capped at one hour; `None` when no
/// usable reset is shown. The header names the resource, so a REST
/// hold is never cleared or set by a GraphQL answer.
fn parse_reset_header(stdout: &[u8]) -> Option<(Resource, Duration)> {
    let mut reset: Option<u64> = None;
    let mut remaining: Option<u64> = None;
    let mut resource = Resource::Core;
    for line in String::from_utf8_lossy(stdout).lines() {
        if line.is_empty() {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "x-ratelimit-reset" => reset = v.trim().parse().ok(),
            "x-ratelimit-remaining" => remaining = v.trim().parse().ok(),
            "x-ratelimit-resource" => {
                resource = match v.trim().to_ascii_lowercase().as_str() {
                    "graphql" => Resource::Graphql,
                    _ => Resource::Core,
                };
            }
            _ => {}
        }
    }
    if remaining != Some(0) {
        return None;
    }
    let reset = reset?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    (reset > now).then(|| (resource, Duration::from_secs((reset - now).min(3600))))
}

/// The GitHub CLI, run by quarkd.
#[derive(Debug, Clone)]
pub struct Gh {
    bin: String,
    gate: Gate,
    env: BTreeMap<String, String>,
}

impl Default for Gh {
    fn default() -> Self {
        Self::new("gh")
    }
}

impl Gh {
    /// `gh` from `PATH`, or the program at a path.
    pub fn new(bin: impl Into<String>) -> Self {
        Self {
            bin: bin.into(),
            gate: Gate::shared().clone(),
            env: BTreeMap::new(),
        }
    }

    /// With the keyring on the bus at `address`, for `gh` too (tests).
    pub fn on_bus(mut self, address: &str, timeout: Duration) -> Self {
        self.gate = Gate {
            keyring: Keyring::at(address).with_timeout(timeout),
            last: Arc::default(),
        };
        self.env(BUS, address)
    }

    /// With a variable set for `gh`.
    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Look at the keyring again before the next call, whatever was found
    /// last: a person just changed something and asks whether it helped.
    pub async fn look_again(&self) {
        *self.gate.last.lock().await = None;
    }

    /// Run `gh` with `args` for at most `limit`, as a background call:
    /// while GitHub is limiting this call's allowance it answers at
    /// once with [`Error::Limiting`] instead of running `gh` at all.
    pub async fn run(&self, args: &[&str], limit: Duration) -> Result<Answer, Error> {
        self.run_with(args, None, usize::MAX, limit).await
    }

    /// As [`Gh::run`], but for what a person asked for by a click: it
    /// goes first, even during a rate-limit hold. Its answer still
    /// records one when GitHub is limiting.
    pub async fn run_now(&self, args: &[&str], limit: Duration) -> Result<Answer, Error> {
        self.run_with_priority(args, None, usize::MAX, limit, true)
            .await
    }

    /// As [`Gh::run_with`], but going first during a rate-limit hold:
    /// what a person is waiting on.
    pub async fn run_now_with(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        max: usize,
        limit: Duration,
    ) -> Result<Answer, Error> {
        self.run_with_priority(args, input, max, limit, true).await
    }

    /// As [`Gh::run`], with `input` on its stdin, and at most `max` bytes of
    /// its stdout.
    pub async fn run_with(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        max: usize,
        limit: Duration,
    ) -> Result<Answer, Error> {
        self.run_with_priority(args, input, max, limit, false).await
    }

    async fn run_with_priority(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        max: usize,
        limit: Duration,
        priority: bool,
    ) -> Result<Answer, Error> {
        if !priority {
            // A background call during a hold answers at once instead
            // of sleeping through it, so state already read stays
            // fresh and the next refresh tries again.
            if let Some(message) = hold_message(resource_for(args)) {
                return Err(Error::Limiting(message));
            }
        }
        let answer = self.run_once(args, input, max, limit).await?;
        self.record_answer(args, answer).await
    }

    /// One `gh` run: no hold check, no recording. The reset-time
    /// probe uses this so it never fails on a hold or recurses.
    async fn run_once(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        max: usize,
        limit: Duration,
    ) -> Result<Answer, Error> {
        let trouble = self.gate.trouble().await;
        let mut cmd = Command::new(self.program()?);
        cmd.args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1")
            .envs(&self.env)
            .stdin(match input {
                Some(_) => Stdio::piped(),
                None => Stdio::null(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if trouble.is_some() {
            cmd.env(BUS, NO_BUS);
        }
        let mut running = Running::start(&mut cmd).await?;
        let mut answer = match tokio::time::timeout(limit, running.answer(input, max)).await {
            Ok(a) => {
                let a = a.map_err(|e| Error::Failed(e.to_string()))?;
                if a.cut {
                    running.stop().await;
                }
                a
            }
            Err(_) => {
                running.stop().await;
                // It was let at the keyring: did that lock meanwhile?
                let keyring = match trouble {
                    Some(_) => None,
                    None => self.gate.trouble().await,
                };
                return Err(Error::TimedOut { limit, keyring });
            }
        };
        // `gh auth` says itself what it could not do; other calls get
        // sign-in help when they answer as someone without a login.
        // A rate limit is never a sign-in problem.
        answer.rate_limited = is_rate_limited(args, &answer);
        let lacks_login = match args.first() {
            Some(&"auth") => wants_sign_in(&answer),
            _ => wants_sign_in(&answer) || refused(&answer),
        };
        if !answer.ok && !answer.rate_limited && lacks_login {
            answer.help = trouble.and_then(|t| self.help(&t));
        }
        Ok(answer)
    }

    /// Record an answer in the shared hold, learning the real reset
    /// time from response headers when GitHub is limiting.
    async fn record_answer(&self, args: &[&str], answer: Answer) -> Result<Answer, Error> {
        if is_rate_limited(args, &answer) {
            let resource = resource_for(args);
            // Only a first refusal asks the headers; a learned hold is
            // never re-probed or shortened by later refusals.
            let learned = throttle()
                .lock()
                .unwrap()
                .holds
                .get(&resource)
                .is_some_and(|h| h.learned && h.until.is_some_and(|u| u > Instant::now()));
            record_throttle(args, &answer);
            if !learned {
                // `gh`'s error text holds no reset time; one `gh api -i`
                // request does. Never `gh api rate_limit`: it claimed
                // thousands left minutes before the hourly limit hit.
                if let Ok(probe) = self
                    .run_once(
                        &["api", "-i", "user"],
                        None,
                        64 * 1024,
                        Duration::from_secs(15),
                    )
                    .await
                {
                    if let Some((res, reset)) = parse_reset_header(&probe.stdout) {
                        let until = Instant::now() + reset;
                        let mut t = throttle().lock().unwrap();
                        let hold = t.holds.entry(res).or_default();
                        if hold.until.is_none_or(|u| until > u) {
                            hold.until = Some(until);
                            hold.learned = true;
                        }
                    }
                }
            }
        } else {
            record_throttle(args, &answer);
        }
        Ok(answer)
    }

    /// Whether `gh` must stay off the system keyring now: Linux, and the
    /// keyring can't be read without a prompt (locked, missing or failing).
    /// A sign-in shown to a person then must not be plain `gh auth login`,
    /// which would wait on that prompt; use [`SIGN_IN`] instead.
    pub async fn keyring_unusable(&self) -> bool {
        self.gate.trouble().await.is_some()
    }

    /// What to say when `gh` is kept off the keyring now and its login may
    /// be in there; `None` when it isn't, or the keyring can be read.
    pub async fn locked_out(&self) -> Option<String> {
        self.gate.trouble().await.and_then(|t| self.help(&t))
    }

    fn program(&self) -> Result<PathBuf, Error> {
        if self.bin.contains('/') {
            return Ok(self.bin.clone().into());
        }
        find(std::env::var_os("PATH").as_deref()).ok_or(Error::Missing)
    }

    fn var(&self, name: &str) -> Option<String> {
        let own = self.env.get(name).cloned();
        own.or_else(|| std::env::var(name).ok())
            .filter(|v| !v.trim().is_empty())
    }

    fn help(&self, t: &Trouble) -> Option<String> {
        if self.var("GH_TOKEN").is_some() || self.var("GITHUB_TOKEN").is_some() {
            return None;
        }
        let maybe = match (self.logins(), t) {
            (Logins::NotInFile, _) => true,
            (Logins::InFile, _) => false,
            // No trace of a login. A keyring that isn't there has none.
            (Logins::None, Trouble::Absent(_)) => false,
            (Logins::None, _) => true,
        };
        let first = match t {
            Trouble::Locked => "Unlock the keyring",
            Trouble::Absent(_) => "Start the keyring",
            Trouble::Failing(_) => "Check the keyring",
        };
        maybe.then(|| {
            format!(
                "gh has no sign-in Quark can use: it may be in the system keyring, but {t}, and \
                 Quark never waits for someone to answer a keyring prompt. {first} on this \
                 machine, or sign in without it: {SIGN_IN}"
            )
        })
    }

    /// Where `gh`'s config file says its logins are. The tokens themselves
    /// are never kept.
    fn logins(&self) -> Logins {
        let Some(text) = self
            .config_dir()
            .and_then(|d| std::fs::read_to_string(d.join("hosts.yml")).ok())
        else {
            return Logins::None;
        };
        logins_from_yaml(&text)
    }

    fn config_dir(&self) -> Option<PathBuf> {
        let dir = |name| self.var(name).map(PathBuf::from);
        dir("GH_CONFIG_DIR")
            .or_else(|| dir("XDG_CONFIG_HOME").map(|d| d.join("gh")))
            .or_else(|| dir("HOME").map(|d| d.join(".config/gh")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Logins {
    None,
    /// The token for github.com is in the file, or, when `gh` doesn't know
    /// that host, those of every host it does know.
    InFile,
    NotInFile,
}

/// Where `hosts.yml` says the logins are, read as a generic YAML value so an
/// odd or unknown key never fails the whole file or panics.
///
/// gh's shapes (checked against cli/cli's `internal/config`): the host
/// itself carries `oauth_token` (the active copy `activateUser` mirrors in),
/// and `users:` carries one entry per account, each with its own
/// `oauth_token` or a `refreshable_oauth_token` record. `TokenForUser`
/// resolves a user from their keyring slot, then their refreshable record,
/// then their per-user `oauth_token`, and `ActiveToken` first tries the
/// host-level token, then the user named by the host's `user:` field. So a
/// host counts as in the file when the host, or that active user, has a
/// non-empty `oauth_token` or a `refreshable_oauth_token` with a non-empty
/// `access_token` or `refresh_token`; a token belonging only to another
/// user does not count for the active one. An older layout has only the
/// host-level `oauth_token` and no `users:`. Reading is generous beyond
/// those shapes: any other non-empty key whose name contains `token`
/// (except expiry-only keys) also counts, so a future gh shape does not
/// get blamed on the keyring.
fn logins_from_yaml(text: &str) -> Logins {
    let Ok(serde_yaml_ng::Value::Mapping(hosts)) =
        serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text)
    else {
        return Logins::None;
    };
    if hosts.is_empty() {
        return Logins::None;
    }
    let in_file = |v: &serde_yaml_ng::Value| host_in_file(v);
    match hosts.get(serde_yaml_ng::Value::String("github.com".into())) {
        Some(host) => {
            if in_file(host) {
                Logins::InFile
            } else {
                Logins::NotInFile
            }
        }
        None => {
            if hosts.values().all(in_file) {
                Logins::InFile
            } else {
                Logins::NotInFile
            }
        }
    }
}

/// Whether one host entry (or one entry under `users:`) holds a usable
/// token in the file itself.
fn host_in_file(v: &serde_yaml_ng::Value) -> bool {
    if non_empty_str(v.get("oauth_token")) || unknown_token_key(v) {
        return true;
    }
    // The active user, and only that user.
    let Some(user) = v.get("user").and_then(serde_yaml_ng::Value::as_str) else {
        return false;
    };
    if user.trim().is_empty() {
        return false;
    }
    let Some(users) = v.get("users") else {
        return false;
    };
    match users.get(serde_yaml_ng::Value::String(user.to_string())) {
        Some(entry) => host_in_file(entry),
        None => false,
    }
}

fn non_empty_str(v: Option<&serde_yaml_ng::Value>) -> bool {
    v.and_then(serde_yaml_ng::Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// A token in the file under a name Quark does not know yet, so a future
/// gh shape still counts as in the file instead of blaming the keyring:
/// any key, at any depth except under `users:` (the active user is
/// checked separately, so another user's token never counts for them),
/// whose name contains `token` and that holds a non-empty string, or a
/// mapping holding such a key. Keys that only describe a token's expiry
/// (`..._expires_at`, `..._expires_in`) never count on their own.
fn unknown_token_key(v: &serde_yaml_ng::Value) -> bool {
    let Some(map) = v.as_mapping() else {
        return false;
    };
    map.iter().any(|(k, child)| {
        let Some(key) = k.as_str() else {
            return false;
        };
        let lower = key.to_ascii_lowercase();
        if lower == "users" {
            return false;
        }
        if lower.contains("token")
            && !lower.ends_with("_expires_at")
            && !lower.ends_with("_expires_in")
        {
            return non_empty_str(Some(child)) || unknown_token_key(child);
        }
        child.as_mapping().is_some() && unknown_token_key(child)
    })
}

/// Whether GitHub answered as it does to someone without a login, for whom
/// a private repository is "not found": that must not pass for there being
/// nothing. Any other refusal (a 422) says something about the request.
fn refused(a: &Answer) -> bool {
    let e = a.stderr.to_lowercase();
    ["http 401", "http 403", "http 404", "could not resolve to a"]
        .iter()
        .any(|s| e.contains(s))
}

/// Whether `gh` failed for want of a login.
fn wants_sign_in(a: &Answer) -> bool {
    let e = a.stderr.to_lowercase();
    e.contains("gh auth login") || e.contains("oauth token") || e.contains("not logged in")
}

/// A `gh` that is running, with whatever it started. Dropped, it is killed.
struct Running {
    child: Child,
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
}

impl Running {
    async fn start(cmd: &mut Command) -> Result<Self, Error> {
        // A group of its own, so stopping it stops what it started too.
        #[cfg(unix)]
        cmd.process_group(0);
        let mut tries = 0u64;
        let child = loop {
            match cmd.spawn() {
                // A program written just now (as tests do) can be busy while
                // another thread's freshly forked child holds it open.
                Err(e) if e.raw_os_error() == Some(TEXT_FILE_BUSY) && tries < 20 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(10 * tries)).await;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Error::Missing),
                Err(e) => return Err(Error::Failed(e.to_string())),
                Ok(c) => break c,
            }
        };
        Ok(Self {
            #[cfg(unix)]
            group: child
                .id()
                .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
            child,
        })
    }

    async fn answer(&mut self, input: Option<&[u8]>, max: usize) -> std::io::Result<Answer> {
        let stdin = self.child.stdin.take();
        let mut stdout = self.child.stdout.take().expect("piped");
        let mut stderr = self.child.stderr.take().expect("piped");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let read_out = async {
            // On the heap, so it isn't part of every future that awaits this.
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = stdout.read(&mut buf).await?;
                if n == 0 || out.len() > max {
                    return Ok::<_, std::io::Error>(());
                }
                out.extend_from_slice(&buf[..n]);
            }
        };
        let write_in = async {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                // gh that exits before reading it all says why on stderr.
                let _ = stdin.write_all(input).await;
            }
        };
        let (r1, r2, ()) = tokio::join!(read_out, stderr.read_to_end(&mut err), write_in);
        r1?;
        r2?;
        if out.len() > max {
            out.truncate(max);
            return Ok(Answer {
                ok: true,
                stdout: out,
                cut: true,
                ..Answer::default()
            });
        }
        let status = self.child.wait().await?;
        #[cfg(unix)]
        {
            self.group = None;
        }
        Ok(Answer {
            ok: status.success(),
            stdout: out,
            stderr: String::from_utf8_lossy(&err).into_owned(),
            status: status.to_string(),
            ..Answer::default()
        })
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }

    /// Kill it and wait until it is gone, so no process is left behind.
    async fn stop(&mut self) {
        self.kill();
        let _ = self.child.start_kill();
        if tokio::time::timeout(REAP, self.child.wait()).await.is_err() {
            tracing::warn!("a gh that ran out of time is killed but not gone yet");
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The first `gh` on `path` that isn't Quark's own wrapper ([`shim`]).
pub fn find(path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .map(|dir| dir.join("gh"))
        .find(|p| is_executable(p) && !shim::is_shim(p))
}

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hold is global: tests that touch it run one at a time.
    static THROTTLE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn answer(ok: bool, stderr: &str) -> Answer {
        Answer {
            ok,
            stderr: stderr.into(),
            ..Default::default()
        }
    }

    #[test]
    fn logins_from_yaml_shapes() {
        // Older layout: host-level token only.
        assert_eq!(
            logins_from_yaml(
                "github.com:\n    oauth_token: made-up\n    git_protocol: https\n    user: octo\n"
            ),
            Logins::InFile
        );
        // Secure storage: users entry with no token (keyring only).
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        octo:\n"),
            Logins::NotInFile
        );
        // Per-user oauth_token for the active user.
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        octo:\n            oauth_token: made-up\n"),
            Logins::InFile
        );
        // Refreshable only, as gh 2.108 writes it.
        let refreshable = "github.com:\n    users:\n        someone:\n            refreshable_oauth_token:\n                access_token: made-up\n                refresh_token: made-up\n                expires_in: 28800\n                expires_at: 2026-12-27T01:33:21Z\n                refresh_token_expires_in: 15897600\n                refresh_token_expires_at: 2027-06-26T17:33:21Z\n    git_protocol: https\n    user: someone\n";
        assert_eq!(logins_from_yaml(refreshable), Logins::InFile);
        // Refresh token alone still counts as in the file.
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        octo:\n            refreshable_oauth_token:\n                refresh_token: made-up\n"),
            Logins::InFile
        );
        // Only another user has a token: not the active one's.
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        other:\n            oauth_token: made-up\n        octo:\n"),
            Logins::NotInFile
        );
        // Host-level refreshable record.
        assert_eq!(
            logins_from_yaml("github.com:\n    refreshable_oauth_token:\n        access_token: made-up\n    user: octo\n"),
            Logins::InFile
        );
        // Empty tokens do not count.
        assert_eq!(
            logins_from_yaml("github.com:\n    oauth_token: ''\n    user: octo\n    users:\n        octo:\n            refreshable_oauth_token:\n                access_token: ''\n"),
            Logins::NotInFile
        );
        // Unknown token-like keys and odd values do not panic or hide a real token.
        assert_eq!(
            logins_from_yaml("github.com:\n    some_new_token_key: made-up\n    oauth_token: 42\n    user: octo\n    users:\n        octo:\n            oauth_token: made-up\n"),
            Logins::InFile
        );
        // A future gh shape: an unknown token key on the host, or only
        // under the active user, counts as in the file.
        assert_eq!(
            logins_from_yaml("github.com:\n    future_token: made-up\n    user: octo\n"),
            Logins::InFile
        );
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        octo:\n            some_new_token: made-up\n"),
            Logins::InFile
        );
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        octo:\n            credential:\n                api_token: made-up\n"),
            Logins::InFile
        );
        // Expiry-only keys do not count, and neither does an unknown
        // token key belonging only to another user.
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        octo:\n            refresh_token_expires_at: 2099-01-01T00:00:00Z\n            token_expires_in: 28800\n"),
            Logins::NotInFile
        );
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        other:\n            future_token: made-up\n        octo:\n"),
            Logins::NotInFile
        );
        // A user entry with no token key at all is still keyring-only.
        assert_eq!(
            logins_from_yaml("github.com:\n    user: octo\n    users:\n        octo:\n            git_protocol: https\n"),
            Logins::NotInFile
        );
        assert_eq!(
            logins_from_yaml("github.com:\n    oauth_token: 42\n"),
            Logins::NotInFile
        );
        // No github.com: every host must be in the file.
        assert_eq!(
            logins_from_yaml("ghe.example:\n    oauth_token: made-up\n"),
            Logins::InFile
        );
        assert_eq!(
            logins_from_yaml("ghe.example:\n    user: octo\n"),
            Logins::NotInFile
        );
        // Unreadable / odd files: no panic, no login.
        for bad in ["", "not: [valid", "- just\n- a\n- list"] {
            assert_eq!(logins_from_yaml(bad), Logins::None, "{bad:?}");
        }
        // A host present but with no usable token shape.
        for odd in ["github.com: hello\n", "github.com:\n    users: []\n"] {
            assert_eq!(logins_from_yaml(odd), Logins::NotInFile, "{odd:?}");
        }
    }

    #[test]
    fn reset_header_gives_the_real_wait() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let headers = |reset: u64, remaining: u64| {
            format!(
                "HTTP/2 403\r\nX-RateLimit-Limit: 5000\r\nX-RateLimit-Remaining: {remaining}\r\nX-RateLimit-Resource: core\r\nX-RateLimit-Reset: {reset}\r\n\r\n{{}}"
            )
        };
        assert_eq!(
            parse_reset_header(headers(now + 687, 0).as_bytes()),
            Some((Resource::Core, Duration::from_secs(687)))
        );
        assert_eq!(
            parse_reset_header(headers(now + 7200, 0).as_bytes()),
            Some((Resource::Core, Duration::from_secs(3600)))
        );
        assert_eq!(parse_reset_header(headers(now + 60, 4991).as_bytes()), None);
        assert_eq!(parse_reset_header(headers(now - 60, 0).as_bytes()), None);
        assert_eq!(parse_reset_header(b"HTTP/2 200\r\n\r\n{}"), None);
        let graphql = format!(
            "HTTP/2 403\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Resource: graphql\r\nX-RateLimit-Reset: {}\r\n\r\n{{}}",
            now + 120
        );
        assert_eq!(
            parse_reset_header(graphql.as_bytes()),
            Some((Resource::Graphql, Duration::from_secs(120)))
        );
    }

    #[test]
    fn auth_status_never_clears_the_hold() {
        let _guard = THROTTLE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        record_throttle(
            &["api", "repos/o/r"],
            &answer(false, "HTTP 429: rate limit"),
        );
        assert!(throttle()
            .lock()
            .unwrap()
            .holds
            .get(&Resource::Core)
            .is_some_and(|h| h.until.is_some()));
        // A JSON auth probe exiting 0 with a clean-looking answer must
        // not erase the hold; only a real API call clears it.
        record_throttle(
            &["auth", "status", "--json", "hosts"],
            &answer(true, r#"{"hosts":{"github.com":[{"state":"success"}]}}"#),
        );
        assert!(throttle()
            .lock()
            .unwrap()
            .holds
            .get(&Resource::Core)
            .is_some_and(|h| h.until.is_some()));
        record_throttle(&["api", "repos/o/r"], &answer(true, ""));
        assert!(throttle()
            .lock()
            .unwrap()
            .holds
            .get(&Resource::Core)
            .is_none_or(|h| h.until.is_none()));
    }

    #[test]
    fn a_guess_never_shortens_a_learned_hold_and_graphql_clears_only_graphql() {
        let _guard = THROTTLE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        // A learned 40 minute hold on core.
        {
            let mut t = throttle().lock().unwrap();
            t.holds.insert(
                Resource::Core,
                Hold {
                    until: Some(Instant::now() + Duration::from_secs(2400)),
                    fails: 1,
                    learned: true,
                },
            );
        }
        // A refused click's guess (30 s) must not shorten it.
        record_throttle(
            &["api", "repos/o/r"],
            &answer(false, "HTTP 429: rate limit"),
        );
        let core = throttle().lock().unwrap().holds[&Resource::Core].clone();
        assert!(core.learned);
        assert!(core.until.unwrap() > Instant::now() + Duration::from_secs(2300));
        // A GraphQL success clears only GraphQL, not core.
        record_throttle(
            &["pr", "view", "https://github.com/o/r/pull/1"],
            &answer(true, ""),
        );
        assert!(throttle()
            .lock()
            .unwrap()
            .holds
            .get(&Resource::Core)
            .is_some_and(|h| h.until.is_some()));
        // A REST success clears core.
        record_throttle(&["api", "repos/o/r"], &answer(true, ""));
        assert!(throttle()
            .lock()
            .unwrap()
            .holds
            .get(&Resource::Core)
            .is_none_or(|h| h.until.is_none()));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_rate_limit_is_never_reported_as_a_sign_in_problem() {
        let _guard = THROTTLE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("gh");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n\
             api) echo 'gh: HTTP 403: API rate limit exceeded for user ID 1' >&2; exit 1;;\n\
             *) echo 'You are not logged in to GitHub, run gh auth login' >&2; exit 1;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        // No usable keyring (the bus address is disabled) and no token
        // in the environment: the old code blamed the keyring here.
        let gh = Gh::new(script.display().to_string())
            .on_bus("disabled:", Duration::from_millis(200))
            .env("GH_TOKEN", "")
            .env("GITHUB_TOKEN", "");
        let a = gh
            .run(&["api", "repos/o/r"], Duration::from_secs(10))
            .await
            .unwrap();
        assert!(!a.ok);
        assert!(a.rate_limited);
        assert!(a.help.is_none());
        assert!(a.error().contains("rate limit"), "{}", a.error());
        assert!(!a.error().contains("keyring"), "{}", a.error());
        let a = gh
            .run(&["auth", "token"], Duration::from_secs(10))
            .await
            .unwrap();
        assert!(!a.ok);
        assert!(!a.rate_limited);
        // Sign-in help when the keyring is the issue, else gh's own
        // words (help is suppressed when a token is in the
        // environment, as in CI).
        assert!(
            a.help.is_some() || a.error().contains("not logged in"),
            "{}",
            a.error()
        );
        assert!(wants_sign_in(&answer(
            false,
            "You are not logged in to GitHub, run gh auth login"
        )));
        assert!(!wants_sign_in(&answer(
            false,
            "gh: HTTP 403: API rate limit exceeded for user ID 1"
        )));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_click_goes_first_during_a_hold() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = THROTTLE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        throttle().lock().unwrap().holds.clear();
        // A 40 minute GraphQL hold.
        throttle().lock().unwrap().holds.insert(
            Resource::Graphql,
            Hold {
                until: Some(Instant::now() + Duration::from_secs(2400)),
                fails: 1,
                learned: true,
            },
        );
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("gh");
        std::fs::write(&script, "#!/bin/sh\necho '{\"ok\":true}'\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = Gh::new(script.display().to_string());
        let started = Instant::now();
        let a = gh
            .run_now(
                &["pr", "view", "https://github.com/o/r/pull/1"],
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        assert!(a.ok);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "goes first, not behind the hold"
        );
        // A REST call has no hold of its own and also answers at once.
        let started = Instant::now();
        let a = gh
            .run(&["api", "repos/o/r"], Duration::from_secs(10))
            .await
            .unwrap();
        assert!(a.ok);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_guess_on_an_expired_learned_hold_looks_up_the_reset_again() {
        let _guard = THROTTLE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        throttle().lock().unwrap().holds.insert(
            Resource::Core,
            Hold {
                until: Some(Instant::now() - Duration::from_secs(60)),
                fails: 3,
                learned: true,
            },
        );
        record_throttle(
            &["api", "repos/o/r"],
            &answer(false, "HTTP 429: rate limit"),
        );
        let hold = throttle().lock().unwrap().holds[&Resource::Core].clone();
        assert!(!hold.learned, "the next refusal probes the headers again");
        assert!(hold.until.unwrap() > Instant::now());
    }

    #[test]
    fn rate_limit_wait_uses_githubs_own_wait() {
        assert_eq!(
            rate_limit_wait("gh: HTTP 429: Too Many Requests\nRetry-After: 90", 0),
            Duration::from_secs(90)
        );
        assert_eq!(
            rate_limit_wait(
                "API rate limit exceeded for user ID 1; try again in 42 seconds",
                0
            ),
            Duration::from_secs(42)
        );
        // No wait named: growing, capped.
        assert_eq!(
            rate_limit_wait("HTTP 403: API rate limit exceeded", 0),
            Duration::from_secs(30)
        );
        assert_eq!(
            rate_limit_wait("HTTP 403: API rate limit exceeded", 2),
            Duration::from_secs(120)
        );
        assert_eq!(
            rate_limit_wait("HTTP 403: API rate limit exceeded", 9),
            Duration::from_secs(300)
        );
        // Huge and past waits never stop work for days.
        assert_eq!(
            rate_limit_wait("HTTP 429\nRetry-After: 99999999", 0),
            Duration::from_secs(3600)
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(
            rate_limit_wait(&format!("X-RateLimit-Reset: {}", now + 7200), 0),
            Duration::from_secs(3600)
        );
        assert_eq!(
            rate_limit_wait(&format!("X-RateLimit-Reset: {}", now.saturating_sub(60)), 1),
            Duration::from_secs(60)
        );
        assert!(is_rate_limited(
            &["api", "repos/o/r"],
            &answer(false, "HTTP 403: API rate limit exceeded for user ID 1")
        ));
        assert!(is_rate_limited(
            &["api", "repos/o/r"],
            &answer(false, "You have triggered an abuse detection mechanism")
        ));
        assert!(!is_rate_limited(
            &["api", "repos/o/r"],
            &answer(false, "HTTP 401: Bad credentials")
        ));
        // A successful call is never a rate limit, whatever its text
        // says: pull request bodies quote these words themselves.
        assert!(!is_rate_limited(
            &["pr", "view", "https://github.com/o/r/pull/1"],
            &answer(true, "API rate limit exceeded\nRetry-After: 99999999")
        ));
        // Auth status JSON: only an account's error field counts.
        let json = Answer {
            ok: true,
            stdout: br#"{"hosts":{"github.com":[{"state":"error","error":"HTTP 403: API rate limit exceeded for user ID 1","active":true,"host":"github.com","login":"matt"}]}}"#.to_vec(),
            ..Default::default()
        };
        assert!(is_rate_limited(
            &[
                "auth",
                "status",
                "--hostname",
                "github.com",
                "--json",
                "hosts"
            ],
            &json
        ));
        let clean = Answer {
            ok: true,
            stdout: br#"{"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"matt"}]}}"#.to_vec(),
            ..Default::default()
        };
        assert!(!is_rate_limited(
            &["auth", "status", "--json", "hosts"],
            &clean
        ));
    }
}
