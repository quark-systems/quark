//! First-run setup: what this machine needs before Quark can run a Project,
//! and the fixes Quark can make for it.
//!
//! [`check`] looks at the tools quarkd runs (git, tmux 3.2+, gh signed in, SSH
//! to GitHub working, a coordinator harness signed in, Beads and Dolt) and the optional ones
//! (treehouse, only when `QUARK_WORKTREE_POOL` asks for it), plus the home itself (writable,
//! format, free disk). `quarkd doctor` prints it; `GET /v1/setup` serves it
//! to the app's setup screen.
//!
//! A check that fails may carry a [`Fix`]. A fix with `runnable` is one
//! quarkd can do itself without admin rights or a prompt: a Homebrew or npm
//! install, the pinned treehouse download, or GitHub's published SSH host
//! keys added to ~/.ssh/known_hosts. Only `POST /v1/setup/<id>`
//! (the person pressing the button) runs it; nothing installs silently.
//! Sign-ins are interactive, so their fix is the command to run in a
//! terminal.

use std::path::{Path, PathBuf};
use std::time::Duration;

use quark_gh::Gh;
use quark_harness::HostEnv;
use quark_systems::{AgentRole, AuthState};
use serde::Serialize;
use utoipa::ToSchema;

use crate::harness::HarnessRegistry;

/// The oldest tmux quarkd works with (control mode features).
pub const TMUX_MIN: (u32, u32) = (3, 2);
/// The oldest treehouse the worktree pool works with.
pub const TREEHOUSE_MIN: (u32, u32, u32) = (3, 1, 2);
/// Below this much free disk in the home, setup warns.
pub const LOW_DISK_BYTES: u64 = 5 * 1024 * 1024 * 1024;
/// How long one probe (`tmux -V`, `gh auth status`) may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a fix may take.
const FIX_TIMEOUT: Duration = Duration::from_secs(600);
/// `ssh -T git@github.com`, without a prompt: GitHub answers a working key
/// with a greeting, and ssh says which part is missing otherwise.
const GITHUB_SSH_PROBE: &[&str] = &[
    "-T",
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=5",
    "git@github.com",
];
/// What the `github_ssh` fix does, shown on its button.
const GITHUB_HOST_KEYS_FIX: &str =
    "add GitHub's published SSH host keys (gh api meta, over HTTPS) to ~/.ssh/known_hosts";
/// The pinned treehouse installer, the same one self-hosting runs.
const TREEHOUSE_SH: &str = include_str!("../../../selfhost/treehouse.sh");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// Present and working.
    Ok,
    /// Works, but something is worth a look (old, low, unknown).
    Warn,
    /// Not there or not working.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Fix {
    /// The button's words, e.g. "Install with Homebrew".
    pub label: String,
    /// What it runs, shown so the person knows; for a sign-in, the command
    /// to run in a terminal.
    pub command: String,
    /// quarkd can run it itself (`POST /v1/setup/<id>`).
    pub runnable: bool,
    /// Optional URL to open (e.g. the platform's GitHub connect page in hosted mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Options that adapt setup checks for hosted workspaces (Q8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckOptions {
    /// True in hosted workspace mode (skips SSH-to-GitHub, treats free disk as
    /// unknown because gVisor reports bogus disk sizes, hides Homebrew fixes,
    /// and points failed GitHub auth at `github_connect_url`).
    pub hosted: bool,
    /// Platform URL to connect GitHub when hosted.
    pub github_connect_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Check {
    /// Stable id, also the fix's path: `tmux`, `gh_auth`, `coordinator`, ...
    pub id: String,
    pub title: String,
    pub status: CheckStatus,
    /// Quark cannot run a Project until a required check is ok or warn.
    pub required: bool,
    /// What was found, e.g. `tmux 3.4 at /opt/homebrew/bin/tmux`.
    pub detail: String,
    /// What it is for, one line.
    pub why: String,
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SetupReport {
    /// Every required check is ok or warn.
    pub ready: bool,
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FixOutcome {
    pub id: String,
    pub ok: bool,
    /// The fix's output, stdout then stderr, trimmed to the last 8 KB.
    pub output: String,
    /// The checks again, after the fix.
    pub report: SetupReport,
}

impl SetupReport {
    fn new(checks: Vec<Check>) -> Self {
        let ready = checks
            .iter()
            .all(|c| !c.required || c.status != CheckStatus::Missing);
        Self { ready, checks }
    }

    pub fn get(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.id == id)
    }
}

/// Every check, for the home at `home` (local/desktop defaults).
pub async fn check(home: &Path, harnesses: &HarnessRegistry) -> SetupReport {
    check_with(home, harnesses, &CheckOptions::default()).await
}

/// Every check, for the home at `home`, adapted according to `opts`.
pub async fn check_with(
    home: &Path,
    harnesses: &HarnessRegistry,
    opts: &CheckOptions,
) -> SetupReport {
    let env = harnesses.env();
    let brew = if opts.hosted { None } else { env.which("brew") };
    let npm = env.which("npm");
    // The native worktree pool is the default; treehouse is checked only when
    // QUARK_WORKTREE_POOL asks for it (the fallback pool or the shadow).
    let treehouse_needed = crate::native_worktrees::Mode::parse(
        env.var(crate::native_worktrees::ENV),
        env.var(crate::native_worktrees::LEGACY_SHADOW_ENV),
    ) != crate::native_worktrees::Mode::Native;
    let treehouse_probe = async {
        if treehouse_needed {
            version_of(env, "treehouse", &["--version"]).await
        } else {
            None
        }
    };
    let (git, git_lfs, tmux, gh, treehouse, bd, dolt) = tokio::join!(
        version_of(env, "git", &["--version"]),
        version_of(env, "git-lfs", &["version"]),
        version_of(env, "tmux", &["-V"]),
        version_of(env, "gh", &["--version"]),
        treehouse_probe,
        version_of(env, "bd", &["--version"]),
        version_of(env, "dolt", &["version"]),
    );
    // Hosted workspaces have no SSH egress and rewrite GitHub URLs to HTTPS.
    let github_ssh = if opts.hosted {
        None
    } else {
        match env.which("ssh") {
            Some(ssh) => Some(run(&ssh, GITHUB_SSH_PROBE).await),
            None => None,
        }
    };
    let gh_auth = match &gh {
        Some((path, _)) => Some(gh_auth_probe(&Gh::new(path.to_string_lossy())).await),
        None => None,
    };
    let (gh_auth, keyring_unusable) =
        gh_auth.map_or((None, false), |(probe, unusable)| (Some(probe), unusable));
    let infos = harnesses.list(true).await;

    let brew_fix = |formula: &str| {
        if opts.hosted {
            None
        } else {
            Some(Fix {
                label: "Install with Homebrew".into(),
                command: format!("brew install {formula}"),
                runnable: brew.is_some(),
                url: None,
            })
        }
    };
    let mut checks = Vec::new();

    let mut git_check = tool(
        "git",
        "git",
        true,
        "Repos, worktrees, branches and merges.",
        git.as_ref(),
        None,
        brew_fix("git"),
    );
    // Quark is checked against git 2.34 or later; older versions are not
    // checked. The trial merges behind conflict lists and landed work use
    // a throwaway-index fallback there, so an old git warns rather than
    // blocks, and anything it cannot answer counts as unlanded.
    if let Some((_, version)) = &git {
        if git_is_old(version) {
            git_check.status = CheckStatus::Warn;
            git_check
                .detail
                .push_str("; older than git 2.34, the version Quark is checked against");
        }
    }
    checks.push(git_check);
    checks.push(tool(
        "git-lfs",
        "Git LFS",
        false,
        "Keeps images, binaries and large files in each project's library, every version.",
        git_lfs.as_ref(),
        Some("Without it the library keeps those files in git as they are."),
        brew_fix("git-lfs"),
    ));
    if !opts.hosted {
        let vscodium = detect_vscodium(env).await;
        checks.push(tool(
            "vscodium",
            "VSCodium",
            false,
            "Open project folders directly in VSCodium from Quark.",
            vscodium.as_ref(),
            Some("Without it Open in VSCodium is unavailable."),
            Some(Fix {
                label: "Install with Homebrew".into(),
                command: "brew install --cask vscodium".into(),
                runnable: brew.is_some(),
                url: None,
            }),
        ));
    }
    let tmux_old = tmux
        .as_ref()
        .and_then(|(_, v)| parse_version(v))
        .is_some_and(|(a, b, _)| (a, b) < TMUX_MIN);
    let mut tmux_check = tool(
        "tmux",
        "tmux 3.2 or later",
        true,
        "Coordinator terminals run on a private tmux server.",
        tmux.as_ref(),
        None,
        brew_fix("tmux"),
    );
    if tmux_old {
        tmux_check.status = CheckStatus::Missing;
        tmux_check.detail = format!("{}; 3.2 or later is needed", tmux_check.detail);
        tmux_check.fix = if opts.hosted {
            None
        } else {
            Some(Fix {
                label: "Upgrade with Homebrew".into(),
                command: "brew upgrade tmux".into(),
                runnable: brew.is_some(),
                url: None,
            })
        };
    }
    checks.push(tmux_check);
    checks.push(tool(
        "gh",
        "GitHub CLI",
        true,
        "Cloning, the PR center and merges.",
        gh.as_ref(),
        None,
        brew_fix("gh"),
    ));
    checks.push(if crate::credentials::org_github_unlinked() {
        org_github_check(opts.github_connect_url.as_deref())
    } else {
        gh_auth_check(
            gh_auth.as_ref(),
            opts.github_connect_url.as_deref(),
            keyring_unusable,
        )
    });
    if !opts.hosted {
        checks.push(github_ssh_check(github_ssh.as_ref(), gh.is_some()));
    }
    checks.push(coordinator_check(&infos, npm.is_some()));
    if treehouse_needed {
        let tree_old = treehouse
            .as_ref()
            .and_then(|(_, v)| parse_version(v))
            .is_some_and(|v| v < TREEHOUSE_MIN || v.0 != TREEHOUSE_MIN.0);
        let treehouse_fix = Fix {
            label: "Install treehouse 3.1.2".into(),
            command:
                "the pinned treehouse 3.1.2 release, into ~/.local/bin (selfhost/treehouse.sh)"
                    .into(),
            runnable: true,
            url: None,
        };
        let mut tree_check = tool(
            "treehouse",
            "treehouse 3.1.2 or a later 3.x",
            true,
            "The worktree pool workers run in (QUARK_WORKTREE_POOL asks for treehouse).",
            treehouse.as_ref(),
            None,
            Some(treehouse_fix.clone()),
        );
        if tree_old {
            tree_check.status = CheckStatus::Missing;
            tree_check.detail = format!("{}; 3.1.2 or a later 3.x is needed", tree_check.detail);
            tree_check.fix = Some(treehouse_fix);
        }
        checks.push(tree_check);
    }
    checks.push(tool(
        "bd",
        "Beads (bd)",
        true,
        "Issues, decisions and memory live in each project's Beads database.",
        bd.as_ref(),
        None,
        Some(Fix {
            label: "How to install".into(),
            command: "see https://beads.gascity.com".into(),
            runnable: false,
            url: None,
        }),
    ));
    checks.push(tool(
        "dolt",
        "Dolt",
        true,
        "The database server Beads runs on.",
        dolt.as_ref(),
        None,
        brew_fix("dolt"),
    ));
    checks.extend(home_checks(home, opts.hosted));
    SetupReport::new(checks)
}

/// The host Quark's PR center and clones talk to.
const GITHUB_HOST: &str = "github.com";

/// One account `gh auth status --json hosts` lists.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
struct GhAccount {
    #[serde(default)]
    host: String,
    #[serde(default)]
    login: String,
    #[serde(default)]
    active: bool,
    /// `success`, `error` or `timeout`.
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct GhStatus {
    #[serde(default)]
    hosts: std::collections::BTreeMap<String, Vec<GhAccount>>,
}

/// What `gh` says about signing in to github.com.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GhAuth {
    /// Every account gh knows, on every host (`--json hosts`).
    Accounts(Vec<GhAccount>),
    /// An older gh: `gh auth status --hostname github.com`.
    Plain(Ran),
    /// It did not answer, so nothing is known about signing in.
    NoAnswer(String),
    /// It works, but the login may be in a system keyring that can't be
    /// read now: why, and what to do.
    LockedOut(String),
}

/// When GitHub could not be asked, in plain words. All of these mean
/// "couldn't check GitHub just now", never "not signed in": a rate limit
/// (primary or secondary), a server error, no network, or a request that
/// timed out. Only a 401 or no account at all is really signed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unavailable {
    RateLimited,
    ServerError,
    NoNetwork,
    Timeout,
    Refused,
}

impl Unavailable {
    fn reason(self) -> &'static str {
        match self {
            Unavailable::RateLimited => "GitHub is rate limiting requests right now",
            Unavailable::ServerError => "GitHub had a server error",
            Unavailable::NoNetwork => "there is no network connection",
            Unavailable::Timeout => "GitHub timed out",
            Unavailable::Refused => "GitHub refused the request",
        }
    }
}

/// Why `gh` could not answer, from what it printed. A 403 or 429 counts as
/// a rate limit only with GitHub's rate-limit words (a plain 403 is just
/// refused), and the words `gh auth status` adds about the token cannot be
/// trusted alone: a rate limit also prints "The token ... is invalid".
fn classify_unavailable(text: &str) -> Option<Unavailable> {
    let t = text.to_ascii_lowercase();
    let has_status = |code: &str| {
        t.contains(&format!("http {code}"))
            || t.contains(&format!("status {code}"))
            || t.contains(&format!(": {code} "))
            || t.contains(&format!(": {code}"))
            || t.contains(&format!("({code})"))
    };
    let rate_words = t.contains("rate limit")
        || t.contains("too many requests")
        || t.contains("secondary rate limit");
    if rate_words || has_status("429") {
        return Some(Unavailable::RateLimited);
    }
    if has_status("403") {
        return Some(Unavailable::Refused);
    }
    if (500..=599).any(|c| has_status(&c.to_string()))
        || t.contains("bad gateway")
        || t.contains("service unavailable")
        || t.contains("server error")
        || t.contains("internal server error")
    {
        return Some(Unavailable::ServerError);
    }
    if t.contains("could not resolve")
        || t.contains("no such host")
        || t.contains("network is unreachable")
        || t.contains("connection refused")
        || t.contains("connection reset")
        || t.contains("could not connect")
        || t.contains("network error")
        || t.contains("dns")
    {
        return Some(Unavailable::NoNetwork);
    }
    if t.contains("timed out") || t.contains("timeout") {
        return Some(Unavailable::Timeout);
    }
    None
}

/// Really signed out: a 401, or gh saying there is no account / no login.
/// Anything else that fails to answer is `Unavailable`, not this.
fn is_signed_out_text(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("401")
        || t.contains("not logged in")
        || t.contains("failed to log in")
        || t.contains("no accounts")
        || t.contains("no active account")
        || t.contains("authentication failed")
        // Plain `gh auth status` on a revoked/expired token: "The token in
        // GH_TOKEN is invalid." (Transient causes are classified first.)
        || (t.contains("token") && t.contains("invalid"))
}

/// When the last probe confirmed signing in, so a warning can say the last
/// good answer was recent instead of leaving the sign-in in doubt.
static LAST_GOOD_GH_AUTH: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

fn remember_good_gh_auth() {
    if let Ok(mut slot) = LAST_GOOD_GH_AUTH.lock() {
        *slot = Some(std::time::Instant::now());
    }
}

/// `; last good check was 2 min ago` when a good answer is recent, else "".
fn last_good_note() -> String {
    let Ok(slot) = LAST_GOOD_GH_AUTH.lock() else {
        return String::new();
    };
    let Some(at) = *slot else {
        return String::new();
    };
    let secs = at.elapsed().as_secs();
    if secs >= 30 * 60 {
        return String::new();
    }
    if secs < 60 {
        format!("; last good check was {secs} s ago")
    } else {
        format!("; last good check was {} min ago", secs / 60)
    }
}

/// Asks gh about each account. Plain `gh auth status` exits 1 when any
/// account on any host has a problem (a GitHub Enterprise host that is down,
/// a second, expired account), which said "not signed in" while the account
/// gh uses for github.com worked. `--json` always exits 0 and reports each
/// account. github.com is asked on its own so a host that hangs until the
/// probe times out cannot hide it; the full listing only names other
/// accounts.
/// What `gh` says about signing in, and whether a sign-in command shown
/// to a person must avoid the system keyring (locked, missing or failing
/// on Linux, so plain `gh auth login` would wait on a prompt).
async fn gh_auth_probe(gh: &Gh) -> (GhAuth, bool) {
    // Someone may have unlocked the keyring just now.
    gh.look_again().await;
    let found = gh_auth_answer(gh).await;
    // A rate limit, server error or lost connection is not signed out.
    let unsure = |text: &str| classify_unavailable(text).is_some();
    let signed_out = match &found {
        GhAuth::Accounts(a) => !a.iter().any(|a| {
            a.host == GITHUB_HOST
                && a.active
                && (a.state == "success"
                    || a.error.as_deref().is_some_and(unsure)
                    || a.state == "timeout")
        }),
        GhAuth::Plain(r) => !r.ok && !unsure(&r.output),
        _ => false,
    };
    if matches!(&found, GhAuth::Plain(r) if r.ok)
        || matches!(&found, GhAuth::Accounts(a) if a.iter().any(|a| a.host == GITHUB_HOST && a.active && a.state == "success"))
    {
        remember_good_gh_auth();
    }
    let unusable = gh.keyring_unusable().await;
    match gh.locked_out().await {
        Some(help) if signed_out => (GhAuth::LockedOut(help), unusable),
        _ => (found, unusable),
    }
}

async fn gh_auth_answer(gh: &Gh) -> GhAuth {
    let (github, all) = tokio::join!(
        run_gh(
            gh,
            &[
                "auth",
                "status",
                "--hostname",
                GITHUB_HOST,
                "--json",
                "hosts"
            ]
        ),
        run_gh(gh, &["auth", "status", "--json", "hosts"]),
    );
    let github = match github {
        Ok(r) => r,
        Err(e) => return GhAuth::NoAnswer(e),
    };
    let Some(mut accounts) = parse_gh_status(&github.output) else {
        return match run_gh(gh, &["auth", "status", "--hostname", GITHUB_HOST]).await {
            Ok(r) => GhAuth::Plain(r),
            Err(e) => GhAuth::NoAnswer(e),
        };
    };
    accounts.extend(
        all.ok()
            .and_then(|r| parse_gh_status(&r.output))
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a.host != GITHUB_HOST),
    );
    GhAuth::Accounts(accounts)
}

/// Runs gh as a probe: what it printed, or why it did not answer.
async fn run_gh(gh: &Gh, args: &[&str]) -> Result<Ran, String> {
    // Setup is what a person opens: it goes first, not behind a hold.
    let a = gh
        .run_now(args, PROBE_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Ran {
        ok: a.ok,
        output: format!("{}{}", String::from_utf8_lossy(&a.stdout), a.stderr),
    })
}

/// Every account from `gh auth status --json hosts`, or `None` when the
/// output is not that JSON (a gh without `--json`).
fn parse_gh_status(out: &str) -> Option<Vec<GhAccount>> {
    let json = &out[out.find('{')?..];
    let mut stream = serde_json::Deserializer::from_str(json).into_iter::<GhStatus>();
    let status = stream.next()?.ok()?;
    Some(
        status
            .hosts
            .into_iter()
            .flat_map(|(host, accounts)| {
                accounts.into_iter().map(move |mut a| {
                    if a.host.is_empty() {
                        a.host = host.clone();
                    }
                    a
                })
            })
            .collect(),
    )
}

/// On a Cluster whose org has no GitHub linked: the core reaches GitHub
/// only with the org's installation token, so no one signs in here; an
/// admin links the org's GitHub once, in Quark Cloud's console.
fn org_github_check(connect_url: Option<&str>) -> Check {
    Check {
        id: "gh_auth".into(),
        title: "Signed in to GitHub".into(),
        status: CheckStatus::Missing,
        required: true,
        detail: "your org hasn't linked GitHub yet: an admin links it once in Quark Cloud's \
                 console, and every Cluster in the org gets the org's repositories"
            .into(),
        why: "Quark reads and merges pull requests with your org's GitHub App.".into(),
        fix: connect_url.map(|url| Fix {
            label: "Open Quark Cloud settings".into(),
            command: String::new(),
            runnable: false,
            url: Some(url.to_string()),
        }),
    }
}

/// Plain words for why the file-based sign-in is the one shown: the
/// system keyring can't be read here, and plain `gh auth login` would
/// wait on a keyring prompt nobody can answer.
const KEYRING_SIGN_IN_NOTE: &str =
    "the system keyring can't be read here, so this form keeps the sign-in in a file only you can read, not in the keyring";

/// How to sign in when not signed in: the deployment's connect page when
/// it named one, else a terminal command — the file-based form when the
/// keyring can't be read, plain `gh auth login` when it can.
fn sign_in_fix(connect_url: Option<&str>, keyring_unusable: bool) -> Fix {
    if let Some(url) = connect_url {
        return Fix {
            label: "Connect GitHub".into(),
            command: String::new(),
            runnable: false,
            url: Some(url.to_string()),
        };
    }
    if keyring_unusable {
        return Fix {
            label: "Sign in without the keyring".into(),
            command: quark_gh::SIGN_IN.into(),
            runnable: false,
            url: None,
        };
    }
    Fix {
        label: "Sign in".into(),
        command: "gh auth login".into(),
        runnable: false,
        url: None,
    }
}

fn gh_auth_check(
    probe: Option<&GhAuth>,
    connect_url: Option<&str>,
    keyring_unusable: bool,
) -> Check {
    let check = |status, detail: String, fix| Check {
        id: "gh_auth".into(),
        title: "Signed in to GitHub".into(),
        status,
        required: true,
        detail,
        why: "Quark reads and merges pull requests as you.".into(),
        fix,
    };
    let login = || Some(sign_in_fix(connect_url, keyring_unusable));
    // Say what the file-based form does, in the check's detail, when that
    // is the command shown.
    let note = |detail: String| -> String {
        if keyring_unusable && connect_url.is_none() {
            format!("{detail} ({KEYRING_SIGN_IN_NOTE})")
        } else {
            detail
        }
    };
    let accounts = match probe {
        None => {
            return check(
                CheckStatus::Missing,
                "needs the GitHub CLI first".into(),
                None,
            )
        }
        Some(GhAuth::NoAnswer(why)) => {
            let reason = classify_unavailable(why)
                .map(|u| u.reason().to_string())
                .unwrap_or_else(|| why.clone());
            return check(
                CheckStatus::Warn,
                format!(
                    "couldn't check GitHub just now: {reason}{}",
                    last_good_note()
                ),
                None,
            );
        }
        Some(GhAuth::LockedOut(why)) => {
            let fix = connect_url.map_or_else(
                || {
                    Some(Fix {
                        label: "Sign in without the keyring".into(),
                        command: quark_gh::SIGN_IN.into(),
                        runnable: false,
                        url: None,
                    })
                },
                |_| login(),
            );
            // The command is the fix, shown beside it.
            let command = format!(": {}", quark_gh::SIGN_IN);
            let why = why.strip_suffix(&command).unwrap_or(why);
            return check(CheckStatus::Missing, why.into(), fix);
        }
        Some(GhAuth::Plain(r)) if r.ok => {
            let detail =
                first_line_with(&r.output, "Logged in").unwrap_or_else(|| "signed in".into());
            return check(CheckStatus::Ok, detail, None);
        }
        Some(GhAuth::Plain(r)) if classify_unavailable(&r.output).is_some() => {
            // The rate-limit words win over "the token is invalid": gh
            // prints both for a limit, and the sign-in is fine.
            let reason = classify_unavailable(&r.output).unwrap().reason();
            return check(
                CheckStatus::Warn,
                format!(
                    "couldn't check GitHub just now: {reason}{}",
                    last_good_note()
                ),
                None,
            );
        }
        Some(GhAuth::Plain(r)) if !is_signed_out_text(&r.output) => {
            // A failure that is neither a classified outage nor a 401 is
            // still not proof of sign-out: warn, do not offer Sign in.
            return check(
                CheckStatus::Warn,
                format!(
                    "couldn't check GitHub just now: {}{}",
                    r.output
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty() && !l.starts_with(GITHUB_HOST))
                        .unwrap_or("gh did not answer"),
                    last_good_note()
                ),
                None,
            );
        }
        Some(GhAuth::Plain(r)) => {
            let why = r
                .output
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with(GITHUB_HOST))
                .map(|l| {
                    l.trim_start_matches(|c: char| !c.is_alphanumeric())
                        .to_string()
                });
            let detail = why.map_or("not signed in".into(), |w| format!("not signed in: {w}"));
            return check(CheckStatus::Missing, note(detail), login());
        }
        Some(GhAuth::Accounts(a)) => a,
    };
    // Each account on its own: only github.com's active account (the one gh
    // uses) decides the check; a broken account elsewhere is only named.
    let works = |a: &GhAccount| a.state == "success";
    let why = |a: &GhAccount| {
        let e = a.error.as_deref().map(str::trim).filter(|e| !e.is_empty());
        e.map_or_else(|| a.state.clone(), str::to_string)
    };
    let github: Vec<&GhAccount> = accounts.iter().filter(|a| a.host == GITHUB_HOST).collect();
    let broken: Vec<String> = accounts
        .iter()
        .filter(|a| !works(a) && !(a.host == GITHUB_HOST && a.active))
        .map(|a| format!("{} on {} ({})", a.login, a.host, a.state))
        .collect();
    let also = if broken.is_empty() {
        String::new()
    } else {
        format!("; not working, not used: {}", broken.join(", "))
    };
    match github.iter().find(|a| a.active) {
        Some(a) if works(a) => check(
            CheckStatus::Ok,
            format!("{GITHUB_HOST} as {}{also}", a.login),
            None,
        ),
        Some(a) if a.state == "timeout" || classify_unavailable(&why(a)).is_some() => {
            // Not signed in: GitHub could not be asked. A 401 falls
            // through to the Missing arm below.
            let reason = if a.state == "timeout" {
                Unavailable::Timeout.reason().to_string()
            } else {
                classify_unavailable(&why(a)).unwrap().reason().to_string()
            };
            check(
                CheckStatus::Warn,
                format!(
                    "couldn't check GitHub just now: {reason}{}",
                    last_good_note()
                ),
                None,
            )
        }
        Some(a) => {
            let detail = format!(
                "{GITHUB_HOST} account {} does not work: {}",
                a.login,
                why(a)
            );
            match github.iter().find(|o| !o.active && works(o)) {
                Some(o) => check(
                    CheckStatus::Missing,
                    format!("{detail}; {} works", o.login),
                    Some(Fix {
                        label: "Switch account".into(),
                        command: format!(
                            "gh auth switch --hostname {GITHUB_HOST} --user {}",
                            o.login
                        ),
                        runnable: false,
                        url: None,
                    }),
                ),
                None => check(CheckStatus::Missing, note(detail), login()),
            }
        }
        None => check(
            CheckStatus::Missing,
            note(format!("not signed in to {GITHUB_HOST}{also}")),
            login(),
        ),
    }
}

/// Cloning a GitHub repo: Quark clones over SSH (`git@github.com:…`), and
/// quarkd has no terminal for ssh to ask whether to trust github.com, so a
/// Mac that never connected to it before fails with "Host key verification
/// failed". `probe` is [`GITHUB_SSH_PROBE`]'s result.
fn github_ssh_check(probe: Option<&Ran>, gh: bool) -> Check {
    let check = |status, detail: String, fix| Check {
        id: "github_ssh".into(),
        title: "SSH to GitHub".into(),
        status,
        required: true,
        detail,
        why: "Quark clones GitHub repos over SSH (git@github.com).".into(),
        fix,
    };
    let Some(r) = probe else {
        return check(CheckStatus::Missing, "ssh not found".into(), None);
    };
    if r.output.contains("successfully authenticated") {
        let who = first_line_with(&r.output, "Hi ")
            .and_then(|l| {
                l.split('!')
                    .next()
                    .map(|h| h.trim_start_matches("Hi ").to_string())
            })
            .unwrap_or_default();
        let detail = if who.is_empty() {
            "works".into()
        } else {
            format!("works as {who}")
        };
        return check(CheckStatus::Ok, detail, None);
    }
    if r.output.contains("Host key verification failed") {
        return check(
            CheckStatus::Missing,
            "github.com is not in known_hosts yet".into(),
            Some(Fix {
                label: "Trust GitHub's host keys".into(),
                command: GITHUB_HOST_KEYS_FIX.into(),
                runnable: gh,
                url: None,
            }),
        );
    }
    if r.output.contains("Permission denied") {
        return check(
            CheckStatus::Missing,
            "GitHub does not know this machine's SSH key".into(),
            Some(Fix {
                label: "Add an SSH key".into(),
                command: "gh auth login (choose SSH, and let it upload a key), or gh ssh-key add ~/.ssh/id_ed25519.pub".into(),
                runnable: false,
                url: None,
            }),
        );
    }
    let why = r.output.lines().map(str::trim).find(|l| !l.is_empty());
    check(
        CheckStatus::Warn,
        why.map_or("could not reach github.com over SSH".into(), |l| {
            format!("could not check: {l}")
        }),
        None,
    )
}

/// GitHub's SSH host keys from `gh api meta` as known_hosts lines, added to
/// `known_hosts` unless already there. Returns what was added.
fn add_github_host_keys(known_hosts: &Path, meta_keys: &str) -> std::io::Result<Vec<String>> {
    let have = std::fs::read_to_string(known_hosts).unwrap_or_default();
    let added: Vec<String> = meta_keys
        .lines()
        .map(str::trim)
        .filter(|k| k.starts_with("ssh-") || k.starts_with("ecdsa-"))
        .map(|k| format!("github.com {k}"))
        .filter(|line| !have.lines().any(|h| h.trim() == line))
        .collect();
    if added.is_empty() {
        return Ok(added);
    }
    if let Some(dir) = known_hosts.parent() {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    let mut text = have;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for line in &added {
        text.push_str(line);
        text.push('\n');
    }
    std::fs::write(known_hosts, text)?;
    Ok(added)
}

/// The checks on the home itself: writable, its format, free disk.
fn home_checks(home: &Path, hosted: bool) -> Vec<Check> {
    let mut out = Vec::new();
    let probe = home.join(format!(".setup-probe-{}", std::process::id()));
    let writable = std::fs::create_dir_all(home)
        .and_then(|_| std::fs::write(&probe, b""))
        .and_then(|_| std::fs::remove_file(&probe));
    let format = crate::home_format::read(home);
    let (status, detail) = match (&writable, &format) {
        (Err(e), _) => (CheckStatus::Missing, format!("cannot write: {e}")),
        (Ok(()), Err(e)) => (CheckStatus::Missing, format!("{e:#}")),
        (Ok(()), Ok(Some(f))) if f.format > crate::home_format::CURRENT => (
            CheckStatus::Missing,
            format!(
                "format {} is newer than this quarkd knows ({})",
                f.format,
                crate::home_format::CURRENT
            ),
        ),
        (Ok(()), Ok(Some(f))) => (
            CheckStatus::Ok,
            format!("{} (format {})", home.display(), f.format),
        ),
        (Ok(()), Ok(None)) => (
            CheckStatus::Ok,
            format!("{} (set up on first start)", home.display()),
        ),
    };
    out.push(Check {
        id: "home".into(),
        title: "Quark home".into(),
        status,
        required: true,
        detail,
        why: "Where Quark keeps projects, their working copies and its databases.".into(),
        fix: None,
    });
    // In hosted gVisor workspaces `df` reports a synthetic multi-exabyte size,
    // so treat free disk as unknown rather than showing a misleading number.
    if !hosted {
        if let Some(free) = free_bytes(home) {
            out.push(Check {
                id: "disk".into(),
                title: "Free disk".into(),
                status: if free < LOW_DISK_BYTES {
                    CheckStatus::Warn
                } else {
                    CheckStatus::Ok
                },
                required: false,
                detail: format!("{:.1} GB free", free as f64 / 1e9),
                why: "Worktrees and agent logs need room; below 5 GB new workers may not start."
                    .into(),
                fix: None,
            });
        }
    }
    out
}

/// At least one harness that can coordinate is installed and signed in.
fn coordinator_check(infos: &[quark_systems::HarnessInfo], npm: bool) -> Check {
    let coordinators: Vec<_> = infos
        .iter()
        .filter(|h| h.roles.contains(&AgentRole::Coordinator))
        .collect();
    let installed: Vec<_> = coordinators
        .iter()
        .filter(|h| h.install.installed)
        .collect();
    let signed_in = installed
        .iter()
        .find(|h| h.auth.state == AuthState::Configured);
    let unknown = installed
        .iter()
        .find(|h| h.auth.state == AuthState::Unknown);
    let why = "The coordinator runs each project's conversation and starts workers.".to_string();
    let base = |status, detail: String, fix| Check {
        id: "coordinator".into(),
        title: "Coordinator harness, signed in".into(),
        status,
        required: true,
        detail,
        why: why.clone(),
        fix,
    };
    if let Some(h) = signed_in {
        return base(
            CheckStatus::Ok,
            format!("{} {}", h.name, h.install.version.as_deref().unwrap_or(""))
                .trim()
                .into(),
            None,
        );
    }
    if let Some(h) = unknown {
        return base(
            CheckStatus::Warn,
            format!(
                "{} is installed; Quark can't tell whether it is signed in",
                h.name
            ),
            None,
        );
    }
    if let Some(h) = installed.first() {
        let cmd = match h.id.as_str() {
            "claude-code" => "claude, then /login",
            "codex" => "codex login",
            "pi" | "pi-signed" => "pi, then /login",
            _ => "the agent's own login",
        };
        return base(
            CheckStatus::Missing,
            format!(
                "{} is installed but not signed in ({})",
                h.name, h.auth.detail
            ),
            Some(Fix {
                label: "Sign in".into(),
                command: cmd.into(),
                runnable: false,
                url: None,
            }),
        );
    }
    let hint = coordinators
        .iter()
        .find(|h| h.id == "claude-code")
        .map(|h| h.install.install_hint.clone())
        .unwrap_or_else(|| "npm install -g @anthropic-ai/claude-code".into());
    base(
        CheckStatus::Missing,
        "no coordinator harness installed (Claude Code, Codex or Pi)".into(),
        Some(Fix {
            label: "Install Claude Code".into(),
            runnable: npm && hint.starts_with("npm install -g "),
            command: hint,
            url: None,
        }),
    )
}

/// A git version line older than 2.34, the version Quark is checked
/// against. Unparseable lines are not old: the probe itself succeeded.
fn git_is_old(version: &str) -> bool {
    parse_version(version).is_some_and(|v| v < (2, 34, 0))
}

/// A tool check from its probe: `found` is the binary and its version line.
fn tool(
    id: &str,
    title: &str,
    required: bool,
    why: &str,
    found: Option<&(PathBuf, String)>,
    missing_note: Option<&str>,
    fix: Option<Fix>,
) -> Check {
    match found {
        Some((path, version)) => Check {
            id: id.into(),
            title: title.into(),
            status: CheckStatus::Ok,
            required,
            detail: format!("{} at {}", version, path.display()),
            why: why.into(),
            fix: None,
        },
        None => Check {
            id: id.into(),
            title: title.into(),
            status: CheckStatus::Missing,
            required,
            detail: match missing_note {
                Some(n) => format!("not installed; {n}"),
                None => "not installed".into(),
            },
            why: why.into(),
            fix,
        },
    }
}

/// Detects VSCodium via `codium` on PATH or macOS `.app` bundles.
async fn detect_vscodium(env: &HostEnv) -> Option<(PathBuf, String)> {
    if let Some(found) = version_of(env, "codium", &["--version"]).await {
        return Some(found);
    }
    if cfg!(target_os = "macos") {
        let system_app = PathBuf::from("/Applications/VSCodium.app");
        if system_app.is_dir() {
            return Some((system_app, "VSCodium.app".into()));
        }
        if let Some(user_app) = env.home_join("Applications/VSCodium.app") {
            if user_app.is_dir() {
                return Some((user_app, "VSCodium.app".into()));
            }
        }
    }
    None
}

/// The binary `name` on PATH; for `gh`, the one behind Quark's own wrapper.
fn which(env: &HostEnv, name: &str) -> Option<PathBuf> {
    match name {
        "gh" => quark_gh::find(env.path.as_deref()),
        _ => env.which(name),
    }
}

/// The binary `name` on PATH and the first line of its version output.
async fn version_of(env: &HostEnv, name: &str, args: &[&str]) -> Option<(PathBuf, String)> {
    let path = which(env, name)?;
    let output = match name {
        // An old config is migrated by whatever runs first, which reads
        // the keyring.
        "gh" => run_gh(&Gh::new(path.to_string_lossy()), args)
            .await
            .map_or_else(|e| e, |r| r.output),
        _ => run(&path, args).await.output,
    };
    let line = output
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("version unknown")
        .to_string();
    Some((path, line))
}

/// The first `x.y` or `x.y.z` in `s` (`tmux 3.3a` → 3.3.0).
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // A version starts after a non-alphanumeric, or after a `v` that does (`v3.1.5`).
        let starts = i == 0
            || !bytes[i - 1].is_ascii_alphanumeric()
            || (bytes[i - 1] == b'v' && (i == 1 || !bytes[i - 2].is_ascii_alphanumeric()));
        if bytes[i].is_ascii_digit() && starts {
            let rest = &s[i..];
            let end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            let nums: Vec<u32> = rest[..end]
                .split('.')
                .take(3)
                .map_while(|p| p.parse().ok())
                .collect();
            if nums.len() >= 2 {
                return Some((nums[0], nums[1], nums.get(2).copied().unwrap_or(0)));
            }
        }
        i += 1;
    }
    None
}

fn first_line_with(text: &str, needle: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| l.contains(needle))
        .map(|l| {
            l.trim_start_matches(|c: char| !c.is_alphanumeric())
                .to_string()
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Ran {
    ok: bool,
    output: String,
}

async fn run(bin: &Path, args: &[&str]) -> Ran {
    run_with(tokio::process::Command::new(bin).args(args), PROBE_TIMEOUT).await
}

async fn run_with(cmd: &mut tokio::process::Command, timeout: Duration) -> Ran {
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            Ran {
                ok: out.status.success(),
                output: text,
            }
        }
        Ok(Err(e)) => Ran {
            ok: false,
            output: e.to_string(),
        },
        Err(_) => Ran {
            ok: false,
            output: format!("timed out after {}s", timeout.as_secs()),
        },
    }
}

/// Run check `id`'s fix, if quarkd can run it, and check again.
pub async fn fix(home: &Path, harnesses: &HarnessRegistry, id: &str) -> Result<FixOutcome, String> {
    fix_with(home, harnesses, id, &CheckOptions::default()).await
}

/// Run check `id`'s fix with `opts`, if quarkd can run it, and check again.
pub async fn fix_with(
    home: &Path,
    harnesses: &HarnessRegistry,
    id: &str,
    opts: &CheckOptions,
) -> Result<FixOutcome, String> {
    let before = check_with(home, harnesses, opts).await;
    let Some(c) = before.get(id) else {
        return Err(format!("no setup check {id:?}"));
    };
    let Some(f) = c.fix.as_ref().filter(|f| f.runnable) else {
        return Err(format!("{} has no fix Quark can run", c.title));
    };
    let env = harnesses.env();
    let ran = if id == "github_ssh" {
        let Some(gh) = which(env, "gh") else {
            return Err("gh is not on PATH".into());
        };
        let Some(known_hosts) = env.home_join(".ssh/known_hosts") else {
            return Err("no home directory".into());
        };
        let gh = Gh::new(gh.to_string_lossy());
        let meta = run_gh(&gh, &["api", "meta", "--jq", ".ssh_keys[]"])
            .await
            .unwrap_or_else(|e| Ran {
                ok: false,
                output: e,
            });
        if !meta.ok {
            meta
        } else {
            match add_github_host_keys(&known_hosts, &meta.output) {
                Ok(added) if added.is_empty() => Ran {
                    ok: true,
                    output: format!("{} already has GitHub's host keys", known_hosts.display()),
                },
                Ok(added) => Ran {
                    ok: true,
                    output: format!("added to {}:\n{}", known_hosts.display(), added.join("\n")),
                },
                Err(e) => Ran {
                    ok: false,
                    output: format!("could not write {}: {e}", known_hosts.display()),
                },
            }
        }
    } else if id == "treehouse" {
        let mut cmd = tokio::process::Command::new("bash");
        cmd.args(["-c", TREEHOUSE_SH, "treehouse.sh"]);
        run_with(&mut cmd, FIX_TIMEOUT).await
    } else {
        let mut words = f.command.split_whitespace();
        let program = words.next().unwrap_or_default();
        // Only the installers the checks above offer.
        if !matches!(program, "brew" | "npm") {
            return Err(format!("{} has no fix Quark can run", c.title));
        }
        let Some(bin) = env.which(program) else {
            return Err(format!("{program} is not on PATH"));
        };
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(words).env("HOMEBREW_NO_AUTO_UPDATE", "1");
        run_with(&mut cmd, FIX_TIMEOUT).await
    };
    let report = check_with(home, harnesses, opts).await;
    let tail = ran.output.len().saturating_sub(8 * 1024);
    let tail = (tail..ran.output.len())
        .find(|i| ran.output.is_char_boundary(*i))
        .unwrap_or(ran.output.len());
    Ok(FixOutcome {
        id: id.into(),
        ok: ran.ok,
        output: ran.output[tail..].trim().to_string(),
        report,
    })
}

/// Free bytes on the file system holding `path` (or its nearest existing
/// parent).
fn free_bytes(path: &Path) -> Option<u64> {
    let mut p = path;
    while !p.exists() {
        p = p.parent()?;
    }
    let out = std::process::Command::new("df")
        .arg("-Pk")
        .arg(p)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

/// Available bytes from `df -Pk` output (the fourth field of the second line).
fn parse_df(text: &str) -> Option<u64> {
    let kb: u64 = text
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    Some(kb * 1024)
}

/// The report as text, for `quarkd doctor`.
pub fn render(report: &SetupReport) -> String {
    let mut s = String::new();
    for c in &report.checks {
        let mark = match c.status {
            CheckStatus::Ok => "ok  ",
            CheckStatus::Warn => "warn",
            CheckStatus::Missing if c.required => "FAIL",
            CheckStatus::Missing => "--  ",
        };
        s.push_str(&format!("{mark}  {:<32} {}\n", c.title, c.detail));
        if c.status != CheckStatus::Ok {
            if let Some(f) = &c.fix {
                s.push_str(&format!("      {:<32} {}\n", "", f.command));
            }
        }
    }
    s.push_str(if report.ready {
        "\nReady: Quark can run a project.\n"
    } else {
        "\nNot ready: fix the FAIL lines above (or open Quark's setup screen).\n"
    });
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ran(output: &str) -> Ran {
        Ran {
            ok: false,
            output: output.into(),
        }
    }

    fn acct(host: &str, login: &str, active: bool, state: &str) -> GhAccount {
        GhAccount {
            host: host.into(),
            login: login.into(),
            active,
            state: state.into(),
            error: (state != "success").then(|| format!("{state} on {host}")),
        }
    }

    #[test]
    fn gh_auth_parses_json_status() {
        let out = r#"{"hosts":{"github.ibm.com":[{"state":"timeout","error":"timed out","active":true,"host":"github.ibm.com","login":"matt"}],"github.com":[{"state":"success","active":true,"host":"github.com","login":"matt"}]}}"#;
        let a = parse_gh_status(out).unwrap();
        assert_eq!(a.len(), 2);
        assert!(a
            .iter()
            .any(|a| a.host == "github.ibm.com" && a.state == "timeout"));
        assert!(parse_gh_status("unknown flag: --json").is_none());
    }

    #[test]
    fn gh_auth_judges_github_com_active_account_only() {
        // Another host timing out does not fail the check.
        let c = gh_auth_check(
            Some(&GhAuth::Accounts(vec![
                acct("github.ibm.com", "matt", true, "timeout"),
                acct("github.com", "matt", true, "success"),
            ])),
            None,
            false,
        );
        assert_eq!(c.status, CheckStatus::Ok);
        assert!(c.detail.starts_with("github.com as matt"), "{}", c.detail);
        assert!(
            c.detail.contains("matt on github.ibm.com (timeout)"),
            "{}",
            c.detail
        );

        // Nor does a second, broken github.com account that is not active.
        let c = gh_auth_check(
            Some(&GhAuth::Accounts(vec![
                acct("github.com", "work", false, "error"),
                acct("github.com", "matt", true, "success"),
            ])),
            None,
            false,
        );
        assert_eq!(c.status, CheckStatus::Ok);

        // A broken active account with a working one points at gh auth switch.
        let c = gh_auth_check(
            Some(&GhAuth::Accounts(vec![
                acct("github.com", "work", true, "error"),
                acct("github.com", "matt", false, "success"),
            ])),
            None,
            false,
        );
        assert_eq!(c.status, CheckStatus::Missing);
        assert_eq!(
            c.fix.unwrap().command,
            "gh auth switch --hostname github.com --user matt"
        );

        // Only another host: not signed in to github.com.
        let c = gh_auth_check(
            Some(&GhAuth::Accounts(vec![acct(
                "github.ibm.com",
                "matt",
                true,
                "success",
            )])),
            None,
            false,
        );
        assert_eq!(c.status, CheckStatus::Missing);
        assert_eq!(c.fix.unwrap().command, "gh auth login");

        // No connect page and a working keyring: plain sign-in.
        let c = gh_auth_check(Some(&GhAuth::Accounts(vec![])), None, false);
        assert_eq!(c.fix.as_ref().unwrap().command, "gh auth login");
        assert!(!c.detail.contains("only you can read"));

        // No connect page and a keyring that can't be read: the file-based
        // form, which never waits on a keyring prompt.
        let c = gh_auth_check(Some(&GhAuth::Accounts(vec![])), None, true);
        let fix = c.fix.as_ref().unwrap();
        assert_eq!(fix.command, quark_gh::SIGN_IN);
        assert_eq!(fix.label, "Sign in without the keyring");
        assert!(
            c.detail.contains("a file only you can read"),
            "{}",
            c.detail
        );

        // A named connect page wins over the keyring form.
        let c = gh_auth_check(
            Some(&GhAuth::Accounts(vec![])),
            Some("https://example.test/connect"),
            true,
        );
        assert_eq!(
            c.fix.as_ref().unwrap().url.as_deref(),
            Some("https://example.test/connect")
        );

        // Hosted mode points failed GitHub auth at the platform connect URL.
        let hosted = gh_auth_check(
            Some(&GhAuth::Accounts(vec![])),
            Some("/settings/github"),
            false,
        );
        assert_eq!(hosted.status, CheckStatus::Missing);
        let fix = hosted.fix.unwrap();
        assert_eq!(fix.label, "Connect GitHub");
        assert_eq!(fix.url.as_deref(), Some("/settings/github"));
        assert!(!fix.runnable);
    }

    /// Not knowing is never "not signed in".
    #[test]
    fn gh_auth_that_could_not_be_checked_says_so() {
        let slow = GhAuth::Accounts(vec![acct("github.com", "matt", true, "timeout")]);
        let stuck = GhAuth::NoAnswer("gh gave no answer in 10 s".into());
        for probe in [slow, stuck] {
            let c = gh_auth_check(Some(&probe), None, false);
            assert_eq!(c.status, CheckStatus::Warn);
            assert!(c.detail.starts_with("couldn't check"), "{}", c.detail);
            assert!(!c.detail.contains("signed in"), "{}", c.detail);
            assert!(c.fix.is_none());
        }
        let help = format!("sign in without it: {}", quark_gh::SIGN_IN);
        let locked = GhAuth::LockedOut(help);
        let c = gh_auth_check(Some(&locked), None, true);
        assert_eq!(c.detail, "sign in without it");
        assert_eq!(c.fix.unwrap().command, quark_gh::SIGN_IN);
        let hosted = gh_auth_check(Some(&locked), Some("/settings/github"), true);
        assert_eq!(hosted.fix.unwrap().label, "Connect GitHub");
    }

    fn acct_err(host: &str, login: &str, active: bool, error: &str) -> GhAccount {
        GhAccount {
            host: host.into(),
            login: login.into(),
            active,
            state: "error".into(),
            error: Some(error.into()),
        }
    }

    #[test]
    fn gh_auth_classifies_unavailable_not_signed_out() {
        assert_eq!(
            classify_unavailable("HTTP 403: API rate limit exceeded for user ID 123"),
            Some(Unavailable::RateLimited)
        );
        assert_eq!(
            classify_unavailable(
                "You have triggered an abuse detection mechanism. secondary rate limit"
            ),
            Some(Unavailable::RateLimited)
        );
        assert_eq!(
            classify_unavailable("HTTP 429"),
            Some(Unavailable::RateLimited)
        );
        assert_eq!(
            classify_unavailable("HTTP 503: Service Unavailable"),
            Some(Unavailable::ServerError)
        );
        assert_eq!(
            classify_unavailable("could not resolve host: api.github.com"),
            Some(Unavailable::NoNetwork)
        );
        assert_eq!(classify_unavailable("HTTP 401: Bad credentials"), None);
        assert!(is_signed_out_text("HTTP 401: Bad credentials"));
        assert!(is_signed_out_text(
            "Failed to log in to github.com\n  The token in GH_TOKEN is invalid."
        ));
        assert!(!is_signed_out_text("HTTP 403: API rate limit exceeded"));
    }

    #[test]
    fn gh_auth_rate_limit_is_a_warning_not_sign_in() {
        for error in [
            "HTTP 403: API rate limit exceeded for user ID 123",
            "secondary rate limit exceeded",
            "HTTP 503: Service Unavailable",
            "could not resolve host: api.github.com",
        ] {
            let c = gh_auth_check(
                Some(&GhAuth::Accounts(vec![acct_err(
                    "github.com",
                    "matt",
                    true,
                    error,
                )])),
                None,
                false,
            );
            assert_eq!(c.status, CheckStatus::Warn, "{error}");
            assert!(
                c.detail.starts_with("couldn't check GitHub just now: "),
                "{}",
                c.detail
            );
            assert!(c.fix.is_none(), "{error}");
        }
        // The plain fallback prints the same rate limit with a misleading
        // token line: the rate limit wins.
        let c = gh_auth_check(
            Some(&GhAuth::Plain(ran(
                "github.com\n  X The token in keyring is invalid.\n  HTTP 403: API rate limit exceeded for user ID 123",
            ))),
            None,
            false,
        );
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(c.detail.contains("rate limiting"), "{}", c.detail);
        assert!(c.fix.is_none());
        // A 401 is really signed out.
        let c = gh_auth_check(
            Some(&GhAuth::Accounts(vec![acct_err(
                "github.com",
                "matt",
                true,
                "HTTP 401: Bad credentials",
            )])),
            None,
            false,
        );
        assert_eq!(c.status, CheckStatus::Missing);
        assert_eq!(c.fix.unwrap().command, "gh auth login");
        let c = gh_auth_check(
            Some(&GhAuth::Plain(ran(
                "github.com\n  X You are not logged in to GitHub",
            ))),
            None,
            false,
        );
        assert_eq!(c.status, CheckStatus::Missing);
    }

    #[test]
    fn gh_auth_falls_back_to_exit_code() {
        let ok = Ran {
            ok: true,
            output: "github.com\n  ✓ Logged in to github.com as matt (keyring)\n".into(),
        };
        let c = gh_auth_check(Some(&GhAuth::Plain(ok)), None, false);
        let org = org_github_check(Some("http://cloud/console/settings"));
        assert_eq!(org.status, CheckStatus::Missing);
        assert!(org.detail.contains("hasn't linked GitHub"));
        assert_eq!(
            org.fix.and_then(|f| f.url).as_deref(),
            Some("http://cloud/console/settings")
        );
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(c.detail, "Logged in to github.com as matt (keyring)");
        let c = gh_auth_check(None, None, false);
        assert_eq!(c.status, CheckStatus::Missing);
    }

    #[tokio::test]
    async fn hosted_setup_skips_ssh_disk_and_brew_fixes() {
        let dir = tempfile::tempdir().unwrap();
        let harnesses = HarnessRegistry::new(crate::harness::builtin(), HostEnv::default());
        let report = check_with(
            dir.path(),
            &harnesses,
            &CheckOptions {
                hosted: true,
                github_connect_url: Some("/settings/github".into()),
            },
        )
        .await;
        assert!(report.get("github_ssh").is_none());
        assert!(report.get("disk").is_none());
        assert!(report.get("vscodium").is_none());
        assert!(report
            .checks
            .iter()
            .filter_map(|c| c.fix.as_ref())
            .all(|f| !f.command.contains("brew ")));

        let local = check_with(dir.path(), &harnesses, &CheckOptions::default()).await;
        let codium = local
            .get("vscodium")
            .expect("local setup lists optional vscodium");
        assert!(!codium.required);
        if codium.status == CheckStatus::Missing {
            assert_eq!(
                codium.fix.as_ref().map(|f| f.command.as_str()),
                Some("brew install --cask vscodium")
            );
        }
    }

    #[test]
    fn github_ssh_reads_what_ssh_said() {
        let ok = github_ssh_check(
            Some(&ran("Hi octo! You've successfully authenticated, but GitHub does not provide shell access.")),
            true,
        );
        assert_eq!(
            (ok.status, ok.detail.as_str()),
            (CheckStatus::Ok, "works as octo")
        );
        assert!(ok.fix.is_none());

        let hk = github_ssh_check(Some(&ran("Host key verification failed.\r\n")), true);
        assert_eq!(hk.status, CheckStatus::Missing);
        assert!(hk.required);
        assert!(hk.fix.as_ref().unwrap().runnable);
        // Without gh there is nothing to fetch the keys with.
        let hk = github_ssh_check(Some(&ran("Host key verification failed.")), false);
        assert!(!hk.fix.unwrap().runnable);

        let key = github_ssh_check(
            Some(&ran("git@github.com: Permission denied (publickey).")),
            true,
        );
        assert_eq!(key.status, CheckStatus::Missing);
        assert!(!key.fix.unwrap().runnable);

        let net = github_ssh_check(
            Some(&ran(
                "ssh: connect to host github.com port 22: Operation timed out",
            )),
            true,
        );
        assert_eq!(net.status, CheckStatus::Warn);
        assert!(net.detail.contains("Operation timed out"));

        assert_eq!(github_ssh_check(None, true).status, CheckStatus::Missing);
    }

    #[test]
    fn github_host_keys_are_added_once() {
        let dir = tempfile::tempdir().unwrap();
        let kh = dir.path().join(".ssh/known_hosts");
        let meta = "ssh-ed25519 AAAAed\necdsa-sha2-nistp256 AAAAec\nnot a key\n";
        let added = add_github_host_keys(&kh, meta).unwrap();
        assert_eq!(
            added,
            [
                "github.com ssh-ed25519 AAAAed",
                "github.com ecdsa-sha2-nistp256 AAAAec"
            ]
        );
        assert!(
            add_github_host_keys(&kh, meta).unwrap().is_empty(),
            "already there"
        );
        // Existing entries stay, and a missing newline is added before ours.
        std::fs::write(&kh, "example.com ssh-ed25519 AAAAx").unwrap();
        add_github_host_keys(&kh, meta).unwrap();
        let text = std::fs::read_to_string(&kh).unwrap();
        assert!(text.starts_with("example.com ssh-ed25519 AAAAx\ngithub.com ssh-ed25519 AAAAed\n"));
    }

    #[test]
    fn versions_parse_from_tool_output() {
        assert_eq!(parse_version("tmux 3.4"), Some((3, 4, 0)));
        assert_eq!(parse_version("tmux 3.3a"), Some((3, 3, 0)));
        assert_eq!(parse_version("tmux next-3.6"), Some((3, 6, 0)));
        assert_eq!(parse_version("treehouse version 3.1.2"), Some((3, 1, 2)));
        assert_eq!(parse_version("v3.1.5"), Some((3, 1, 5)));
        assert_eq!(parse_version("treehouse v3.1.5"), Some((3, 1, 5)));
        assert_eq!(parse_version("dev3.1"), None);
        assert_eq!(
            parse_version("git version 2.50.1 (Apple Git-155)"),
            Some((2, 50, 1))
        );
        assert!(git_is_old("git version 2.33.9"));
        assert!(!git_is_old("git version 2.34.1"));
        assert!(!git_is_old("git version 2.50.1 (Apple Git-155)"));
        assert!(!git_is_old("version unknown"));
        assert_eq!(parse_version("v1x 2"), None);
    }

    #[test]
    fn df_output_parses() {
        let out = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                   /dev/disk3s5 971350180 500000000 400000000 56% /System/Volumes/Data\n";
        assert_eq!(parse_df(out), Some(400_000_000 * 1024));
        assert_eq!(parse_df("header only"), None);
    }

    #[test]
    fn ready_ignores_optional_checks() {
        let c = |id: &str, required, status| Check {
            id: id.into(),
            title: id.into(),
            status,
            required,
            detail: String::new(),
            why: String::new(),
            fix: None,
        };
        let r = SetupReport::new(vec![
            c("git", true, CheckStatus::Ok),
            c("coordinator", true, CheckStatus::Warn),
            c("bd", false, CheckStatus::Missing),
        ]);
        assert!(r.ready);
        let r = SetupReport::new(vec![c("tmux", true, CheckStatus::Missing)]);
        assert!(!r.ready);
    }

    #[tokio::test]
    async fn a_bare_path_reports_what_is_missing() {
        let home = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let env = HostEnv {
            path: Some(empty.path().as_os_str().to_owned()),
            home: Some(home.path().to_path_buf()),
            ..HostEnv::default()
        };
        let reg = HarnessRegistry::new(crate::harness::builtin(), env);
        let r = check(home.path(), &reg).await;
        assert!(!r.ready);
        for id in [
            "git",
            "tmux",
            "gh",
            "gh_auth",
            "github_ssh",
            "coordinator",
            "bd",
            "dolt",
        ] {
            assert_eq!(r.get(id).unwrap().status, CheckStatus::Missing, "{id}");
        }
        assert!(r.get("bd").unwrap().required && r.get("dolt").unwrap().required);
        // treehouse is not checked unless the treehouse pool is asked for.
        assert!(r.get("treehouse").is_none());
        let mut env = reg.env().clone();
        env.vars
            .insert(crate::native_worktrees::ENV.into(), "treehouse".into());
        let tree_reg = HarnessRegistry::new(crate::harness::builtin(), env);
        let tree = check(home.path(), &tree_reg).await;
        let t = tree.get("treehouse").unwrap();
        assert!(t.required && t.status == CheckStatus::Missing);
        assert!(t.fix.as_ref().unwrap().runnable);
        assert_eq!(r.get("home").unwrap().status, CheckStatus::Ok);
        let tmux = r.get("tmux").unwrap().fix.clone().unwrap();
        assert_eq!(tmux.command, "brew install tmux");
        assert!(!tmux.runnable, "no brew on this PATH");
        assert!(render(&r).contains("Not ready"));
        // A fix Quark can't run is refused.
        assert!(fix(home.path(), &reg, "gh_auth").await.is_err());
        assert!(fix(home.path(), &reg, "nope").await.is_err());
    }
}
