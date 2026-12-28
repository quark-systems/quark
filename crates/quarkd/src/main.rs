use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use quarkd::config::{self, Config, EngineKind};

#[derive(Parser)]
#[command(name = "quarkd", version = quark_build::VERSION, about = "Quark local control plane daemon")]
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand, Debug)]
enum StateCopyCommand {
    /// Write the next part to stdout, after a line saying which it is. Exits
    /// with 3 when nothing changed, and with 4 when this home is older than
    /// the copy.
    Pack {
        /// The copy's last part, `<generation>.<part>`; none without a copy.
        #[arg(long)]
        had: Option<quarkd::state_copy::At>,
        /// Start a new generation.
        #[arg(long)]
        fresh: bool,
        /// Also from a home that is older than the copy, which was given up.
        #[arg(long, requires = "fresh")]
        even_behind: bool,
        /// Write nothing: only exit with 4 or 3.
        #[arg(long, requires = "had")]
        check: bool,
    },
    /// Make the home directory what the parts on stdin say. Nothing in it
    /// may be running.
    Restore {
        /// The last part on stdin.
        #[arg(long)]
        to: quarkd::state_copy::At,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon (the default).
    Serve(Box<ServeArgs>),
    /// Print the OpenAPI document for the /v1 API.
    Openapi,
    /// Print the telemetry events recorded most recently, sent or not:
    /// exactly what left this machine (docs/configuration/telemetry.md).
    Telemetry {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        /// How many events, newest last.
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Print as JSON lines.
        #[arg(long)]
        json: bool,
    },
    /// Copy the home's databases to <home>/backups/pre-<label> (the updater
    /// does this before an update migrates them). Keeps the newest two.
    Backup {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        /// Name for the backup, such as the version about to be installed.
        #[arg(long, default_value = env!("CARGO_PKG_VERSION"))]
        label: String,
    },
    /// Copy what changed in the home directory, or put a copy back
    /// (docs/engine/remote-core.md "Durability"). A Quark Cluster's
    /// workspace-pairing runs it.
    #[command(hide = true)]
    StateCopy {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        #[command(subcommand)]
        what: StateCopyCommand,
    },
    /// Install the update or rollback `/v1/update` prepared in
    /// `<home>/updates/intent.json` (run as quark-updater, a copy of quarkd).
    #[command(hide = true)]
    UpdateInstall {
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Print what this build is compatible with: its API contract and the
    /// home and database formats it writes. The release workflow puts it in
    /// the update feed.
    Compat {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Read a harness's quota (Claude Code, Codex, IBM Bob, Kiro CLI, Grok,
    /// Kimi Code, Cursor, Antigravity, Muse, Gemini CLI or GitHub Copilot)
    /// the way dispatch and Accounts do, or anchor Bob's estimate with the
    /// "Monthly Usage" figure its /status shows.
    Quota {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        #[command(subcommand)]
        provider: QuotaCommand,
    },
    /// Report what went wrong lately: logged warnings and errors, failed
    /// engine reads, supervisor and dispatch trouble, quiet workers. Reads
    /// the home directly, so it works with the daemon down.
    Diagnose {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        /// Hours back to look.
        #[arg(long, default_value_t = 24)]
        hours: u32,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show which idle worktree slots the hourly sweep removes, under
    /// `<home>/worktrees` and the old `~/.treehouse` pools, and which it
    /// keeps and why. Changes nothing unless `--apply`. Slots that are
    /// leased or in use are never candidates and are not listed.
    Worktrees {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        /// Remove them now instead of only reporting.
        #[arg(long)]
        apply: bool,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check that this machine has what Quark needs (git, tmux, gh signed
    /// in, a coordinator agent, treehouse, ...). Exits 1 when a required
    /// check fails. The app's setup screen shows the same checks.
    Doctor {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// File what `diagnose` finds as beads: a new finding becomes a bug, one
    /// seen again gets a comment, one that came back after closing is
    /// reopened.
    Triage {
        /// Quark home directory [default: $QUARK_HOME or ~/.quark]
        #[arg(long)]
        home: Option<PathBuf>,
        /// Hours back to look.
        #[arg(long, default_value_t = 24)]
        hours: u32,
        /// The Beads database to file into (a `.beads` directory).
        #[arg(long, env = "BEADS_DIR", required_unless_present = "project")]
        beads_dir: Option<PathBuf>,
        /// File into this Project's Beads database instead.
        #[arg(long, conflicts_with = "beads_dir")]
        project: Option<String>,
        /// Least severe finding to file.
        #[arg(long, value_enum, default_value_t = quarkd::diagnose::Severity::Warn)]
        min: quarkd::diagnose::Severity,
        /// Print what would be filed without filing it.
        #[arg(long)]
        dry_run: bool,
        /// `bd dolt pull` first and `bd dolt push` after, for a database
        /// shared between Macs.
        #[arg(long)]
        sync: bool,
        /// bd binary.
        #[arg(long, env = "QUARKD_BD", default_value = "bd")]
        bd: PathBuf,
    },
    /// The connections this computer's Quark clients share (the desktop
    /// app, QuarkBar and this CLI): list them, sign in to Quark Cloud from a
    /// machine with no browser, and check that one answers.
    Connections {
        #[command(subcommand)]
        action: quarkd::connections_cli::Action,
    },
    /// Let one more device sign in to this Quark: prints a code, good once
    /// for ten minutes, and a QR code for the phone app. Run it on the
    /// machine quarkd runs on.
    Pair {
        /// The daemon's address.
        #[arg(long, env = "QUARKD_LISTEN",
              default_value_t = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config::DEFAULT_PORT))]
        daemon: SocketAddr,
        /// Print the code as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The devices signed in to this Quark: list them, or end one's sign-in.
    Devices {
        #[command(subcommand)]
        action: Option<quarkd::pairing_cli::Action>,
        /// The daemon's address.
        #[arg(long, env = "QUARKD_LISTEN", global = true,
              default_value_t = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config::DEFAULT_PORT))]
        daemon: SocketAddr,
    },
    /// Bring projects over from another tool, through the running daemon.
    Import {
        #[command(subcommand)]
        source: ImportCommand,
    },
    /// Write a Project as a bundle another Quark can import, through the
    /// running daemon: its settings, Project repo (instructions, dispatch
    /// rules, memory, library), Beads issues and memories, decisions and
    /// memory proposals under review. No sign-in or key is ever in it.
    Export {
        /// The Project's id.
        project: String,
        /// Where to write the bundle [default: <project>.quark.tar.gz]
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Print what the bundle would hold; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Split the Project as the plan in this folder says: one
        /// `teams/<team>/` directory per new Project, with `project.yaml`,
        /// `issues.jsonl`, `memories.jsonl`, `artifacts.txt`,
        /// `instructions.md` and `first-sprint.md`.
        #[arg(long, value_name = "PLAN_DIR")]
        split: Option<PathBuf>,
        /// With --split: one more Project, of this name, takes everything
        /// no team takes (the program office), memories several teams
        /// share included.
        #[arg(long, requires = "split")]
        rest: Option<String>,
        /// With --split: print the split the plan makes, as JSON for
        /// `POST /v1/projects/{id}/export`; reach no daemon.
        #[arg(long, requires = "split")]
        print_spec: bool,
        /// The daemon's address.
        #[arg(long, env = "QUARKD_LISTEN",
              default_value_t = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config::DEFAULT_PORT))]
        daemon: SocketAddr,
    },
    /// Run the PTY supervisor the native engine's workers live in (what
    /// `quark-ptyd` runs). quarkd starts it itself; it outlives quarkd.
    #[command(hide = true)]
    Ptyd {
        #[arg(long)]
        socket: PathBuf,
    },
}

#[derive(Subcommand)]
enum QuotaCommand {
    /// Claude Code's session and weekly windows.
    Claude {
        /// Print the reading as JSON (schema 5).
        #[arg(long)]
        json: bool,
        /// Another login's config directory (its CLAUDE_CONFIG_DIR).
        #[arg(long, value_name = "DIR")]
        config_dir: Option<PathBuf>,
        /// Wait for a macOS Keychain prompt instead of giving up on it.
        #[arg(long)]
        allow_keychain_prompt: bool,
    },
    /// Codex's session and weekly windows.
    Codex {
        /// Print the reading as JSON (schema 5).
        #[arg(long)]
        json: bool,
        /// Another login's config directory (its CODEX_HOME).
        #[arg(long, value_name = "DIR")]
        config_dir: Option<PathBuf>,
    },
    /// IBM Bob's monthly Bobcoins.
    Bob {
        /// Print the reading as JSON (schema 5).
        #[arg(long)]
        json: bool,
        /// Record this many used coins, from Bob's /status, as the anchor.
        #[arg(long, value_name = "COINS")]
        anchor: Option<f64>,
        /// With --anchor: the "Monthly Budget" /status shows.
        #[arg(long, requires = "anchor")]
        budget: Option<f64>,
    },
    /// Kiro CLI's plan credits.
    Kiro {
        /// Print the reading as JSON (schema 5).
        #[arg(long)]
        json: bool,
    },
    /// Grok's shared and per-product credits.
    Grok(ReadArgs),
    /// Kimi Code's session, weekly and monthly windows.
    Kimi(ReadArgs),
    /// Cursor's billing-cycle usage and Grok Bot allowance.
    Cursor(ReadArgs),
    /// Antigravity's Gemini and Claude/GPT windows (`agy /quota`).
    Agy(ReadArgs),
    /// Muse's session and weekly subscription windows.
    Muse(ReadArgs),
    /// Gemini CLI's daily per-model quota.
    Gemini(ReadArgs),
    /// GitHub Copilot's monthly allowances.
    Copilot(ReadArgs),
    /// OpenRouter's key cap or credit balance.
    Openrouter(ReadArgs),
    /// DeepSeek's balance.
    Deepseek(ReadArgs),
    /// Z.ai's (or Zhipu's) coding plan windows.
    Zai(ReadArgs),
    /// MiniMax's coding plan per model, or its balance.
    Minimax(ReadArgs),
    /// OpenCode Go's rolling, weekly and monthly windows.
    OpencodeGo(ReadArgs),
    /// Command Code's included credits and balance.
    Commandcode(ReadArgs),
    /// Xiaomi MiMo's sign-in.
    Mimo(ReadArgs),
    /// Alibaba Coding Plan's weekly and per-model usage (`bl`).
    Alibaba(ReadArgs),
    /// Every provider Pi is signed in to.
    Pi(ReadArgs),
    /// Every provider OpenCode is signed in to.
    Opencode(ReadArgs),
}

/// How to read one provider's quota.
#[derive(clap::Args)]
struct ReadArgs {
    /// Print the reading as JSON (schema 5).
    #[arg(long)]
    json: bool,
    /// Another login's config directory, where the provider has one.
    #[arg(long, value_name = "DIR")]
    config_dir: Option<PathBuf>,
    /// Wait for a macOS Keychain prompt instead of giving up on it.
    #[arg(long)]
    allow_keychain_prompt: bool,
}

#[derive(Subcommand)]
enum ImportCommand {
    /// A firstmate home: a Project per firstmate project, with its dispatch
    /// rules, backlog, holds, quota settings and memory. The home is only
    /// read. Importing again finishes what an earlier import left pending.
    Firstmate {
        /// The firstmate home (FM_HOME, usually the firstmate clone).
        path: PathBuf,
        /// Only this firstmate project; repeat for more [default: all]
        #[arg(long = "project", value_name = "NAME")]
        projects: Vec<String>,
        /// Route backlog items whose id starts with PREFIX to PROJECT when
        /// nothing in them says; repeat for more.
        #[arg(long = "route", value_name = "PREFIX=PROJECT", value_parser = parse_route)]
        routes: Vec<(String, String)>,
        /// Also import the Done entries of data/done-archive.md.
        #[arg(long)]
        include_archive: bool,
        /// Show what would be imported; change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Seconds to wait for each new Project to be set up [default: 120]
        #[arg(long)]
        wait_secs: Option<u64>,
        /// The daemon's address.
        #[arg(long, env = "QUARKD_LISTEN",
              default_value_t = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config::DEFAULT_PORT))]
        daemon: SocketAddr,
        /// Print the daemon's report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// A Project bundle, as `quarkd export` writes it: each Project in it
    /// with its Project repo, issues, memories, decisions and memory
    /// proposals. A one-Project bundle keeps its id. Importing again
    /// finishes what an earlier import left pending.
    Project {
        /// The bundle (`.quark.tar.gz`).
        bundle: PathBuf,
        /// Check the bundle and show what would be imported; change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Seconds to wait for each new Project to be set up [default: 120]
        #[arg(long)]
        wait_secs: Option<u64>,
        /// The daemon's address.
        #[arg(long, env = "QUARKD_LISTEN",
              default_value_t = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config::DEFAULT_PORT))]
        daemon: SocketAddr,
        /// Print the daemon's report as JSON.
        #[arg(long)]
        json: bool,
    },
}

fn parse_route(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((prefix, project)) if !prefix.is_empty() && !project.is_empty() => {
            Ok((prefix.to_string(), project.to_string()))
        }
        _ => Err("expected PREFIX=PROJECT".into()),
    }
}

#[derive(clap::Args)]
struct ServeArgs {
    /// Quark home directory [default: $QUARK_HOME or ~/.quark]
    #[arg(long)]
    home: Option<PathBuf>,
    /// Loopback address to listen on.
    #[arg(long, env = "QUARKD_LISTEN",
          default_value_t = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config::DEFAULT_PORT))]
    listen: SocketAddr,
    /// Engine to run: quarkd's own (native), or an in-memory stub for tests.
    #[arg(long, value_enum, default_value_t = EngineKind::Native)]
    engine: EngineKind,
    /// Seconds between projection refreshes.
    #[arg(long, default_value_t = 5)]
    refresh_secs: u64,
    /// Seconds between reads of open pull requests from their forge.
    #[arg(long, default_value_t = 30)]
    pr_refresh_secs: u64,
    /// tmux binary for terminal sessions [default: tmux on PATH]
    #[arg(long, env = "QUARKD_TMUX")]
    tmux: Option<PathBuf>,
    /// Seconds between reads of each account's quota.
    #[arg(long, default_value_t = 300)]
    quota_refresh_secs: u64,
    /// User-level memory directory, shared by every Project [default: <home>/memory]
    #[arg(long, env = "QUARK_USER_MEMORY")]
    user_memory: Option<PathBuf>,
    /// Extra allowed `Origin` headers on the loopback listener (comma-separated or repeated).
    #[arg(
        long = "allow-origin",
        env = "QUARKD_ALLOW_ORIGINS",
        value_delimiter = ','
    )]
    allow_origins: Vec<String>,
    /// Optional non-loopback address to serve the web app and browser `/v1` API
    /// (without `/v1/worker/*`, `/v1/coordinator/*`, or internal probes).
    #[arg(long, env = "QUARKD_HOSTED_LISTEN")]
    hosted_listen: Option<SocketAddr>,
    /// Directory containing the built web app (`app/dist`), served by `--hosted-listen`.
    #[arg(long, env = "QUARKD_WEB_DIR")]
    web_dir: Option<PathBuf>,
    /// Run in hosted workspace mode (auto-enabled when `--hosted-listen` is set).
    #[arg(long, env = "QUARKD_HOSTED", default_value_t = false)]
    hosted: bool,
    /// The gateway in front of `--hosted-listen` checks every caller, and
    /// nothing else can reach the listener (docs/engine/hosted-listener.md).
    #[arg(long, env = "QUARKD_HOSTED_TRUST_GATEWAY", default_value_t = false)]
    hosted_trust_gateway: bool,
    /// Where other devices reach `--hosted-listen`, such as
    /// `https://quark.example.com`: what `quarkd pair` tells a new device.
    /// Default: this machine's Tailscale name, when it has one.
    #[arg(long, env = "QUARKD_HOSTED_ADDRESS")]
    hosted_address: Option<String>,
    /// UNSAFE: check nobody on `--hosted-listen`, warning at every start.
    /// Anyone who can reach it can use the web app and the browser `/v1` API,
    /// terminals included. Without it each device signs in with a code
    /// (`quarkd pair`), unless `--hosted-oidc-issuer` or
    /// `--hosted-trust-gateway` says who checks (docs/engine/hosted-listener.md).
    #[arg(
        long,
        env = "QUARKD_HOSTED_ALLOW_ANYONE_UNSAFE",
        default_value_t = false
    )]
    hosted_allow_anyone_unsafe: bool,
    /// Apple's push key (.p8 file), for notifications this quarkd sends to
    /// iPhones and iPads connected to it (docs/engine/push.md).
    #[arg(long, env = "QUARKD_APNS_KEY_FILE")]
    apns_key_file: Option<PathBuf>,
    /// The push key's id, as Apple lists it.
    #[arg(long, env = "QUARKD_APNS_KEY_ID")]
    apns_key_id: Option<String>,
    /// The Apple developer team the push key is of.
    #[arg(long, env = "QUARKD_APNS_TEAM")]
    apns_team: Option<String>,
    /// The app's bundle id, for a build of your own.
    #[arg(long, env = "QUARKD_APNS_APP", default_value = "systems.quark.ios")]
    apns_app: String,
    /// OIDC issuer whose ID tokens the hosted listener requires.
    #[arg(long, env = "QUARKD_HOSTED_OIDC_ISSUER")]
    hosted_oidc_issuer: Option<String>,
    /// Accepted ID token audiences (the sign-in proxy's client id).
    #[arg(long, env = "QUARKD_HOSTED_OIDC_AUDIENCE", value_delimiter = ',')]
    hosted_oidc_audience: Vec<String>,
    /// Header carrying the ID token [default: authorization, as `Bearer <token>`].
    #[arg(long, env = "QUARKD_HOSTED_OIDC_HEADER")]
    hosted_oidc_header: Option<String>,
    /// Only these people (ID token `email`) may use the hosted listener.
    #[arg(long, env = "QUARKD_HOSTED_OIDC_EMAIL", value_delimiter = ',')]
    hosted_oidc_email: Vec<String>,
    /// A gateway's public key for identity notes, `<kid>:<base64url x>`
    /// (repeatable, for rotation). With `--hosted-gateway-identity-file`,
    /// turns the note check on; `--hosted-trust-gateway` may be set too
    /// and then still means "check the note".
    #[arg(long, env = "QUARKD_HOSTED_GATEWAY_KEY", value_delimiter = ',')]
    hosted_gateway_key: Vec<String>,
    /// File the gateway pushes this workspace's name into; read on each
    /// request. Required with `--hosted-gateway-key`.
    #[arg(long, env = "QUARKD_HOSTED_GATEWAY_IDENTITY_FILE")]
    hosted_gateway_identity_file: Option<PathBuf>,
    /// Keep no secrets: account keys, tokens, Projects' secrets. By default
    /// they are kept on Linux (the system keyring or a sealed file) and on
    /// macOS (the Keychain) unless hosted, but never while the hosted
    /// listener checks no caller (docs/engine/credentials.md).
    #[arg(long, env = "QUARKD_DISABLE_KEYCHAIN")]
    disable_keychain: Option<bool>,
    /// Disable the loopback HTML artifact preview sandbox (default: true when hosted).
    #[arg(long, env = "QUARKD_DISABLE_SANDBOX")]
    disable_sandbox: Option<bool>,
    /// Disable the self-updater UI (default: true when hosted).
    #[arg(long, env = "QUARKD_DISABLE_UPDATES")]
    disable_updates: Option<bool>,
    /// Disable the remote Worker Hosts UI (default: true when hosted).
    #[arg(long, env = "QUARKD_DISABLE_HOSTS")]
    disable_hosts: Option<bool>,
    /// Disable the local Import Projects UI (default: true when hosted).
    #[arg(long, env = "QUARKD_DISABLE_IMPORT")]
    disable_import: Option<bool>,
    /// Platform URL to link failed GitHub auth checks to in hosted mode.
    /// Unset or empty: Setup shows the terminal sign-in instead.
    #[arg(long, env = "QUARKD_GITHUB_CONNECT_URL")]
    github_connect_url: Option<String>,
    /// URL template for "Open in VS Code / VSCodium" (`{path}` placeholder; empty disables).
    #[arg(long, env = "QUARKD_EDITOR_URL")]
    editor_url: Option<String>,
    /// `local` (the default: loopback only, no tokens) or `core`: also serve
    /// a public API that takes tokens from the control plane, and keep
    /// secrets in Secrets Manager (docs/engine/remote-core.md).
    #[arg(long, env = "QUARKD_ROLE", value_enum, default_value_t = Role::Local)]
    role: Role,
    /// Core: where the load balancer reaches the public API.
    #[arg(long, env = "QUARKD_PUBLIC_LISTEN", default_value = "0.0.0.0:8443")]
    public_listen: SocketAddr,
    /// Core: this data plane's id (`dp_…`).
    #[arg(long, env = "QUARKD_DATA_PLANE")]
    data_plane: Option<String>,
    /// Core: the control plane's https URL (plain http only on this
    /// machine); also the issuer of people's tokens.
    #[arg(long, env = "QUARKD_CONTROL_PLANE")]
    control_plane: Option<String>,
    /// Core: where to reach the control plane when not at its public URL,
    /// such as its Kubernetes service.
    #[arg(long, env = "QUARKD_CONTROL_PLANE_INTERNAL")]
    control_plane_internal: Option<String>,
    /// Core: the URL clients reach this core at.
    #[arg(long, env = "QUARKD_ADDRESS")]
    address: Option<String>,
    /// Core: the AWS region of its secrets (Secrets Manager only).
    #[arg(long, env = "AWS_REGION")]
    region: Option<String>,
    /// Core: keep secrets sealed in a file on the home, with the key in
    /// this file, instead of in Secrets Manager.
    #[arg(long, env = "QUARKD_SECRETS_KEY_FILE")]
    secrets_key_file: Option<std::path::PathBuf>,
    /// Core: the registration code in a file, read on first start when the
    /// secret store has none.
    #[arg(long, env = "QUARKD_REGISTRATION_CODE_FILE")]
    registration_code_file: Option<std::path::PathBuf>,
    /// Core: the KMS key new secrets are encrypted with.
    #[arg(long, env = "QUARKD_KMS_KEY")]
    kms_key: Option<String>,
    /// Core: where cloud nodes' relays dial in (docs/engine/remote-nodes.md).
    #[arg(long, env = "QUARKD_NODE_LISTEN", default_value = "0.0.0.0:8444")]
    node_listen: SocketAddr,
    /// Core: the `host:port` nodes are told to dial.
    #[arg(
        long,
        env = "QUARKD_NODE_ADDRESS",
        default_value = "core.quark.internal:8444"
    )]
    node_address: String,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Role {
    Local,
    Core,
}

impl ServeArgs {
    fn remote(&self) -> anyhow::Result<Option<quarkd::remote_core::RemoteConfig>> {
        if self.role == Role::Local {
            return Ok(None);
        }
        let need = |v: &Option<String>, flag: &str| {
            v.clone()
                .ok_or_else(|| anyhow::anyhow!("--role core needs {flag}"))
        };
        Ok(Some(quarkd::remote_core::RemoteConfig {
            public_listen: self.public_listen,
            data_plane: need(&self.data_plane, "--data-plane")?,
            control_plane: need(&self.control_plane, "--control-plane")?,
            control_plane_internal: self.control_plane_internal.clone(),
            address: need(&self.address, "--address")?,
            region: match &self.secrets_key_file {
                Some(_) => self.region.clone().unwrap_or_default(),
                None => need(&self.region, "--region")?,
            },
            secrets_key_file: self.secrets_key_file.clone(),
            registration_code_file: self.registration_code_file.clone(),
            kms_key: self.kms_key.clone(),
            node_listen: self.node_listen,
            node_address: self.node_address.clone(),
        }))
    }
}

fn main() -> anyhow::Result<()> {
    // Quark's `gh` and `git` wrappers run this for every `gh` and `git`
    // of a worker.
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new(quark_gh::shim::COMMAND)) {
        let code = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(quark_gh::shim::run(args.collect()));
        std::process::exit(code);
    }
    if first.as_deref() == Some(std::ffi::OsStr::new(quark_gh::shim::GIT_COMMAND)) {
        let Some(dir) = args.next() else {
            std::process::exit(2);
        };
        std::process::exit(quark_gh::shim::git_run(
            std::path::Path::new(&dir),
            args.collect(),
        ));
    }
    // Before any thread starts (setting the environment is only sound then):
    // the Node version managers' bin directories, so harness CLIs installed
    // under a Node version other than nvm's default are found by detection
    // and by every worker quarkd launches.
    let widened = widen_path();
    leave_root_dir();
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Serve(Box::new(cli.serve)));
    let guarded = match &command {
        Command::Serve(args) => guard_gh(&args.home.clone().unwrap_or_else(config::default_home)),
        _ => Ok(()),
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(command, widened, guarded))
}

/// Makes `gh` Quark's wrapper for everything quarkd starts, so none of it
/// waits on a keyring prompt ([`quark_gh::shim`]). Linux only: elsewhere
/// `gh` has no such prompt.
fn guard_gh(home: &std::path::Path) -> std::io::Result<()> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let dir = std::path::absolute(home)?.join("shims");
    quark_gh::shim::install(&dir, &std::env::current_exe()?)?;
    // Only the `PATH` and shell variables: git's helpers are read where git
    // runs, by the `git` script, so a helper read here does not override a
    // repository's own helpers.
    for (k, v) in quark_gh::shim::base_env(&dir) {
        std::env::set_var(k, v);
    }
    Ok(())
}

/// launchd (and an app bundle) start quarkd in `/`, and every program it
/// runs without its own directory inherits that. A harness CLI that indexes
/// its working directory then walks the whole disk, and macOS asks for
/// Desktop, Documents, Downloads and other volumes in the name of QuarkBar.
/// Move to an empty directory instead; any other directory is kept, so
/// relative paths given on the command line still resolve.
fn leave_root_dir() {
    match std::env::current_dir() {
        Ok(d) if d != std::path::Path::new("/") => {}
        _ => {
            let _ = std::env::set_current_dir(quark_core::probe_dir());
        }
    }
}

/// Appends [`quark_harness::tool_dirs`] missing from `PATH`; returns them.
fn widen_path() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let nvm_dir = std::env::var_os("NVM_DIR").map(PathBuf::from);
    let extra = quark_harness::tool_dirs(&home, nvm_dir.as_deref());
    let path = std::env::var_os("PATH");
    let Some(wide) = quark_harness::widen_path(path.as_deref(), &extra) else {
        return Vec::new();
    };
    let had: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    std::env::set_var("PATH", wide);
    extra.into_iter().filter(|d| !had.contains(d)).collect()
}

async fn run(
    command: Command,
    widened: Vec<PathBuf>,
    guarded: std::io::Result<()>,
) -> anyhow::Result<()> {
    // The daemon also logs to <home>/logs, so a daemon the app launched
    // (whose stderr goes nowhere) still leaves a log to diagnose from.
    let log_dir = match &command {
        Command::Serve(args) => Some(
            args.home
                .clone()
                .unwrap_or_else(config::default_home)
                .join("logs"),
        ),
        _ => None,
    };
    let _log_guard = init_tracing(log_dir.as_deref());
    if let Command::Serve(_) = &command {
        // The PTY supervisor raises its own when quarkd starts it.
        let (before, after) = quark_sessions::limits::raise_open_file_limit();
        if before != after {
            tracing::info!(?before, ?after, "raised the open-file limit");
        }
    }
    if !widened.is_empty() && log_dir.is_some() {
        let dirs: Vec<String> = widened.iter().map(|d| d.display().to_string()).collect();
        tracing::info!(dirs = %dirs.join(":"), "added tool directories to PATH");
    }
    if let Err(e) = guarded {
        tracing::warn!(error = %e, "could not install the gh wrapper: a worker's gh may wait on a locked system keyring");
    }

    match command {
        Command::Ptyd { socket } => {
            quark_sessions::pty::run_daemon(&socket).await?;
            Ok(())
        }
        Command::Quota { home, provider } => {
            let home = home.unwrap_or_else(config::default_home);
            quota(&home, provider).await
        }
        Command::Diagnose { home, hours, json } => {
            let home = home.unwrap_or_else(config::default_home);
            let now = time::OffsetDateTime::now_utc();
            let report =
                quarkd::diagnose::diagnose(&home, now - time::Duration::hours(hours.into()), now)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", quarkd::diagnose::render(&report));
            }
            Ok(())
        }
        Command::Doctor { home, json } => {
            let home = home.unwrap_or_else(config::default_home);
            let harnesses = quarkd::harness::HarnessRegistry::load(&home.join("harnesses"));
            let report = quarkd::setup::check(&home, &harnesses).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", quarkd::setup::render(&report));
            }
            if !report.ready {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Triage {
            home,
            hours,
            beads_dir,
            project,
            min,
            dry_run,
            sync,
            bd,
        } => {
            let home = home.unwrap_or_else(config::default_home);
            let beads_dir = match (beads_dir, project) {
                (_, Some(p)) => quarkd::triage::project_beads_dir(&home, &p),
                (Some(d), None) => d,
                (None, None) => anyhow::bail!("give --beads-dir or --project"),
            };
            let now = time::OffsetDateTime::now_utc();
            let report =
                quarkd::diagnose::diagnose(&home, now - time::Duration::hours(hours.into()), now)?;
            let bd = quarkd::triage::Bd { bin: bd, beads_dir };
            quarkd::triage::triage(&report, &bd, min, dry_run, sync)?;
            Ok(())
        }
        Command::Import { source } => import(source).await,
        Command::Export {
            project,
            out,
            dry_run,
            split,
            rest,
            print_spec,
            daemon,
        } => {
            let spec = match &split {
                Some(dir) => {
                    let (spec, notes) = quarkd::split_plan::read(dir, rest.as_deref())?;
                    for name in &notes.lenient {
                        eprintln!("{name}: project.yaml is not valid YAML; read it line by line");
                    }
                    if !notes.shared_memories.is_empty() {
                        eprintln!(
                            "{} memories more than one team lists go to {}",
                            notes.shared_memories.len(),
                            rest.as_deref()
                                .unwrap_or("no team: they stay in this Project")
                        );
                    }
                    if !notes.shared_artifacts.is_empty() {
                        eprintln!(
                            "{} library files more than one team lists go to {}",
                            notes.shared_artifacts.len(),
                            rest.as_deref()
                                .unwrap_or("no team: they stay in this Project")
                        );
                    }
                    if print_spec {
                        println!("{}", serde_json::to_string_pretty(&spec)?);
                        return Ok(());
                    }
                    Some(spec)
                }
                None => None,
            };
            export(&project, out, dry_run, spec, daemon).await
        }
        Command::Connections { action } => quarkd::connections_cli::run(action).await,
        Command::Pair { daemon, json } => quarkd::pairing_cli::pair(daemon, json).await,
        Command::Devices { action, daemon } => quarkd::pairing_cli::run(action, daemon).await,
        Command::Telemetry { home, limit, json } => {
            let home = home.unwrap_or_else(config::default_home);
            let events = quark_telemetry::read_recent(&home, limit);
            if events.is_empty() {
                println!("No telemetry recorded in {}.", home.display());
            }
            for e in events {
                if json {
                    println!("{}", serde_json::to_string(&e)?);
                } else {
                    let sent = if e.sent { "sent" } else { "not sent" };
                    println!("{} {} ({sent})", e.at, e.event);
                    println!("  {}", serde_json::to_string(&e.properties)?);
                }
            }
            Ok(())
        }
        Command::Openapi => {
            print!("{}", quarkd::api::ApiDoc::json());
            Ok(())
        }
        Command::Backup { home, label } => {
            let home = home.unwrap_or_else(config::default_home);
            println!("{}", quarkd::backup::snapshot(&home, &label)?.display());
            Ok(())
        }
        Command::StateCopy { home, what } => {
            use quarkd::state_copy::{restore, Next, Packed, StateCopy};
            let home = home.unwrap_or_else(config::default_home);
            let root = PathBuf::from(std::env::var_os("HOME").context("$HOME is not set")?);
            match what {
                StateCopyCommand::Pack {
                    had,
                    fresh,
                    even_behind,
                    check,
                } => {
                    let copy = StateCopy::new(root, home);
                    let next = match (fresh, even_behind) {
                        (false, _) => Next::Changes,
                        (true, false) => Next::Whole,
                        (true, true) => Next::WholeEvenBehind,
                    };
                    let packed = match had {
                        Some(had) if check && copy.behind(had) => Packed::Behind,
                        _ if check => Packed::Nothing,
                        _ => copy.pack(had, next, std::io::stdout().lock())?,
                    };
                    match packed {
                        Packed::Part(_) => Ok(()),
                        Packed::Nothing => std::process::exit(3),
                        Packed::Behind => std::process::exit(4),
                    }
                }
                StateCopyCommand::Restore { to } => {
                    restore(&root, &home, std::io::stdin().lock(), to)
                }
            }
        }
        Command::UpdateInstall { home } => {
            let home = home.unwrap_or_else(config::default_home);
            let host = quarkd::update_install::Mac;
            let done =
                quarkd::update_install::run(&home, &host, quarkd::update_install::HEALTH_GATE)?;
            println!("{:?}: Quark {}", done.phase, done.installed());
            Ok(())
        }
        Command::Worktrees { home, apply, json } => {
            let home = home.unwrap_or_else(config::default_home);
            let pool = quarkd::native_worktrees::native_pool(&home);
            let out = tokio::task::spawn_blocking(move || pool.sweep_blocking(!apply)).await??;
            if json {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                print!("{}", quarkd::native_worktrees::render_sweep(&out, apply));
            }
            Ok(())
        }
        Command::Compat { json } => {
            let compat = quarkd::compat::Compat::current();
            if json {
                println!("{}", serde_json::to_string_pretty(&compat)?);
            } else {
                print!("{compat}");
            }
            Ok(())
        }
        Command::Serve(args) => {
            let args = *args;
            let remote = args.remote()?;
            let hosted_auth = quarkd::hosted_auth::HostedAuth::from_args(
                args.hosted_trust_gateway,
                args.hosted_oidc_issuer.clone(),
                args.hosted_oidc_audience.clone(),
                args.hosted_oidc_header.clone(),
                args.hosted_oidc_email.clone(),
                args.hosted_gateway_key.clone(),
                args.hosted_gateway_identity_file.clone(),
            )?
            .or_open(args.hosted_allow_anyone_unsafe);
            let config = Config {
                home: args.home.unwrap_or_else(config::default_home),
                listen: args.listen,
                refresh_interval: Duration::from_secs(args.refresh_secs.max(1)),
                pr_refresh_interval: Duration::from_secs(args.pr_refresh_secs.max(5)),
                tmux: args.tmux,
                quota_refresh_interval: Duration::from_secs(args.quota_refresh_secs.max(30)),
                user_memory: args.user_memory,
                allow_origins: args.allow_origins,
                hosted_listen: args.hosted_listen,
                web_dir: args.web_dir,
                hosted: args.hosted,
                hosted_auth,
                push_key: quarkd::own_push::PushKey {
                    file: args.apns_key_file,
                    id: args.apns_key_id,
                    team: args.apns_team,
                    app: args.apns_app,
                },
                hosted_address: args.hosted_address,
                disable_keychain: args.disable_keychain,
                disable_sandbox: args.disable_sandbox,
                disable_updates: args.disable_updates,
                disable_hosts: args.disable_hosts,
                disable_import: args.disable_import,
                github_connect_url: args.github_connect_url,
                editor_url_template: args.editor_url,
                remote,
            };
            quarkd::serve(config, args.engine).await
        }
    }
}

/// Logs to stdout, and with `log_dir` also as JSON lines to a file there
/// that rolls daily, keeping a week. The returned guard flushes the file on
/// drop. Every line is redacted first ([`quark_redact`]).
fn init_tracing(
    log_dir: Option<&std::path::Path>,
) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::Layer;

    quark_redact::remember_env();
    quark_redact::install_panic_hook();
    let filter = || {
        tracing_subscriber::EnvFilter::try_from_env("QUARKD_LOG").unwrap_or_else(|_| {
            // quark_verify: the merge guard's and the guarded merge's own
            // warnings, which name the read or write that failed.
            "quarkd=info,quark_supervisor=info,quark_worker=info,quark_verify=info,\
             tower_http=info"
                .into()
        })
    };
    let stdout = tracing_subscriber::fmt::layer()
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .with_writer(quark_redact::Redacted(std::io::stdout))
        .with_filter(filter());
    let file = log_dir.and_then(|dir| {
        let appender = tracing_appender::rolling::Builder::new()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("quarkd")
            .filename_suffix("jsonl")
            .max_log_files(7)
            .build(dir)
            .map_err(|e| eprintln!("quarkd: not logging to {}: {e}", dir.display()))
            .ok()?;
        Some(tracing_appender::non_blocking(appender))
    });
    let (file_layer, guard) = match file {
        Some((writer, guard)) => (
            Some(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_writer(quark_redact::Redacted(writer))
                    .with_filter(filter()),
            ),
            Some(guard),
        ),
        None => (None, None),
    };
    tracing_subscriber::registry()
        .with(stdout)
        .with(file_layer)
        .init();
    guard
}

async fn quota(home: &std::path::Path, provider: QuotaCommand) -> anyhow::Result<()> {
    use quark_dispatch::local::keyed::Api;
    use quark_dispatch::local::{
        agy, bob, copilot, cursor, gemini, grok, kimi, kiro, muse, windows, AlibabaUsage,
        ClaudeUsage, CodexUsage, Harness, KeyedUsage, LocalReading, LoginsUsage,
    };
    let user_home = std::env::var_os("HOME").map(PathBuf::from);
    let print = |v: serde_json::Value, json: bool| {
        if json {
            println!("{v}");
            return;
        }
        // A Pi or OpenCode reading holds a provider per login.
        for p in v["providers"].as_array().into_iter().flatten() {
            let line = windows::status_line(&serde_json::json!({ "providers": [p] }));
            match p["label"].as_str() {
                Some(label) => println!("{label}: {line}"),
                None => println!("{line}"),
            }
        }
    };
    match provider {
        QuotaCommand::Claude {
            json,
            config_dir,
            allow_keychain_prompt,
        } => {
            let v = ClaudeUsage::from_env()
                .read_account(config_dir.as_deref(), allow_keychain_prompt)
                .await
                .unwrap_or_default();
            print(v, json);
        }
        QuotaCommand::Codex { json, config_dir } => {
            let v = CodexUsage::from_env()
                .read_account(config_dir.as_deref(), false)
                .await
                .unwrap_or_default();
            print(v, json);
        }
        QuotaCommand::Bob {
            json,
            anchor,
            budget,
        } => {
            let reader = quarkd::native_dispatch::bob_usage(home, user_home.as_deref());
            if let Some(used) = anchor {
                let line = reader
                    .record_anchor(used, budget, "manual", time::OffsetDateTime::now_utc())
                    .map_err(anyhow::Error::msg)?;
                println!("{line}");
                return Ok(());
            }
            let v = reader.read().await;
            if json {
                println!("{v}");
            } else {
                println!("{}", bob::status_line(&v));
            }
        }
        QuotaCommand::Kiro { json } => {
            let v = quarkd::native_dispatch::kiro_usage(home).read().await;
            if json {
                println!("{v}");
            } else {
                println!("{}", kiro::status_line(&v));
            }
        }
        other => {
            let (reader, args): (Box<dyn LocalReading>, ReadArgs) = match other {
                QuotaCommand::Grok(a) => (Box::new(grok::GrokUsage::from_env()), a),
                QuotaCommand::Kimi(a) => (Box::new(kimi::KimiUsage::from_env()), a),
                QuotaCommand::Cursor(a) => (Box::new(cursor::CursorUsage::from_env()), a),
                QuotaCommand::Agy(a) => (Box::new(agy::AgyUsage::default()), a),
                QuotaCommand::Muse(a) => (Box::new(muse::MuseUsage::from_env()), a),
                QuotaCommand::Gemini(a) => (Box::new(gemini::GeminiUsage::from_env()), a),
                QuotaCommand::Copilot(a) => (Box::new(copilot::CopilotUsage::from_env()), a),
                QuotaCommand::Openrouter(a) => (Box::new(KeyedUsage::from_env(Api::OpenRouter)), a),
                QuotaCommand::Deepseek(a) => (Box::new(KeyedUsage::from_env(Api::DeepSeek)), a),
                QuotaCommand::Zai(a) => (Box::new(KeyedUsage::from_env(Api::Zai)), a),
                QuotaCommand::Minimax(a) => (Box::new(KeyedUsage::from_env(Api::MiniMax)), a),
                QuotaCommand::OpencodeGo(a) => (Box::new(KeyedUsage::from_env(Api::OpenCodeGo)), a),
                QuotaCommand::Commandcode(a) => {
                    (Box::new(KeyedUsage::from_env(Api::CommandCode)), a)
                }
                QuotaCommand::Mimo(a) => (Box::new(KeyedUsage::from_env(Api::Mimo)), a),
                QuotaCommand::Alibaba(a) => (Box::new(AlibabaUsage::default()), a),
                QuotaCommand::Pi(a) => (Box::new(LoginsUsage::from_env(Harness::Pi)), a),
                QuotaCommand::Opencode(a) => {
                    (Box::new(LoginsUsage::from_env(Harness::OpenCode)), a)
                }
                _ => unreachable!("handled above"),
            };
            let name = reader.provider().to_string();
            let v = reader
                .read_account(args.config_dir.as_deref(), args.allow_keychain_prompt)
                .await
                .ok_or_else(|| anyhow::anyhow!("{name} reads only its default login"))?;
            print(v, args.json);
        }
    }
    Ok(())
}

async fn export(
    project: &str,
    out: Option<PathBuf>,
    dry_run: bool,
    split: Option<quark_systems::SplitSpec>,
    daemon: SocketAddr,
) -> anyhow::Result<()> {
    use quark_systems::BundleManifest;
    if project.is_empty()
        || !project
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        anyhow::bail!("{project:?} is not a Project id");
    }
    let path = format!(
        "/v1/projects/{project}/export{}",
        if dry_run { "?dry_run=true" } else { "" }
    );
    let (method, sent) = match &split {
        Some(spec) => ("POST", serde_json::to_vec(spec)?),
        None => ("GET", Vec::new()),
    };
    let (status, body) = request(daemon, method, &path, &sent)
        .await
        .map_err(|e| anyhow::anyhow!("reaching quarkd at {daemon}: {e}; is it running?"))?;
    if !(200..300).contains(&status) {
        let message = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        anyhow::bail!("{message}");
    }
    if dry_run {
        let manifest: BundleManifest = serde_json::from_slice(&body)?;
        for t in &manifest.targets {
            let c = &t.counts;
            println!(
                "{}: {} issues ({} open), {} memories, {} decisions ({} open), \
                 {} memory proposals, {} artifacts, {} LFS objects",
                t.name,
                c.issues,
                c.open_issues,
                c.memories,
                c.decisions,
                c.open_decisions,
                c.memory_proposals,
                c.artifacts,
                c.lfs_objects
            );
        }
        return Ok(());
    }
    let out = out.unwrap_or_else(|| PathBuf::from(format!("{project}.quark.tar.gz")));
    std::fs::write(&out, &body)?;
    println!("Wrote {} ({} bytes)", out.display(), body.len());
    Ok(())
}

async fn import(source: ImportCommand) -> anyhow::Result<()> {
    use quark_systems::{FirstmateImportReport, ImportFirstmate, ImportOutcome};
    let (path, projects, routes, include_archive, dry_run, wait_secs, daemon, json) = match source {
        ImportCommand::Firstmate {
            path,
            projects,
            routes,
            include_archive,
            dry_run,
            wait_secs,
            daemon,
            json,
        } => (
            path,
            projects,
            routes,
            include_archive,
            dry_run,
            wait_secs,
            daemon,
            json,
        ),
        ImportCommand::Project {
            bundle,
            dry_run,
            wait_secs,
            daemon,
            json,
        } => return import_project(&bundle, dry_run, wait_secs, daemon, json).await,
    };
    let input = ImportFirstmate {
        home: std::path::absolute(&path)?.to_string_lossy().into_owned(),
        dry_run,
        projects,
        include_archive,
        routes: routes.into_iter().collect(),
        wait_secs,
    };
    let (status, body) = post(
        daemon,
        "/v1/imports/firstmate",
        &serde_json::to_vec(&input)?,
    )
    .await
    .map_err(|e| anyhow::anyhow!("reaching quarkd at {daemon}: {e}; is it running?"))?;
    if !(200..300).contains(&status) {
        let message = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        anyhow::bail!("{message}");
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body));
        return Ok(());
    }
    let report: FirstmateImportReport = serde_json::from_slice(&body)?;
    let outcome = |o: ImportOutcome| match o {
        ImportOutcome::Imported if report.dry_run => "would import",
        ImportOutcome::Imported => "imported",
        ImportOutcome::Present => "already there",
        ImportOutcome::Pending => "pending",
        ImportOutcome::NotImported => "not imported",
    };
    for p in &report.projects {
        println!(
            "{} ({}, {}): {} issues, {} decisions{}",
            p.name,
            p.project,
            outcome(p.outcome),
            p.tasks.imported,
            p.holds.imported,
            p.detail
                .as_deref()
                .map(|d| format!(": {d}"))
                .unwrap_or_default()
        );
    }
    println!();
    for i in report.inventory.iter().filter(|i| i.count > 0) {
        println!(
            "{:<13} {} ({}): {}",
            outcome(i.outcome),
            i.source,
            i.count,
            i.detail
        );
    }
    if !report.unrouted.is_empty() {
        println!("\nNot routed to a project (use --route PREFIX=PROJECT):");
        for u in &report.unrouted {
            println!("  {u}");
        }
    }
    if !report.notes.is_empty() {
        println!();
        for n in &report.notes {
            println!("note: {n}");
        }
    }
    if report.dry_run {
        println!("\nDry run: nothing was written.");
    } else if report
        .projects
        .iter()
        .any(|p| p.outcome == ImportOutcome::Pending)
    {
        println!("\nSome Projects are still being set up; run the import again to finish them.");
    }
    Ok(())
}

async fn import_project(
    bundle: &std::path::Path,
    dry_run: bool,
    wait_secs: Option<u64>,
    daemon: SocketAddr,
    json: bool,
) -> anyhow::Result<()> {
    use quark_systems::{ImportOutcome, ProjectImportReport};
    let bytes =
        std::fs::read(bundle).map_err(|e| anyhow::anyhow!("reading {}: {e}", bundle.display()))?;
    let mut path = format!("/v1/imports/project?dry_run={dry_run}");
    if let Some(w) = wait_secs {
        path.push_str(&format!("&wait_secs={w}"));
    }
    let (status, body) = post(daemon, &path, &bytes)
        .await
        .map_err(|e| anyhow::anyhow!("reaching quarkd at {daemon}: {e}; is it running?"))?;
    // An import that failed after its answer began says so in a 200.
    let refused = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string));
    if refused.is_some() || !(200..300).contains(&status) {
        let message = refused.unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        anyhow::bail!("{message}");
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body).trim_start());
        return Ok(());
    }
    let report: ProjectImportReport = serde_json::from_slice(&body)?;
    let outcome = |o: ImportOutcome| match o {
        ImportOutcome::Imported if report.dry_run => "would import",
        ImportOutcome::Imported => "imported",
        ImportOutcome::Present => "already there",
        ImportOutcome::Pending => "pending",
        ImportOutcome::NotImported => "not imported",
    };
    for t in &report.targets {
        println!(
            "{} ({}, {}, {}): {} issues, {} memories, {} decisions, {} memory proposals{}",
            t.name,
            t.project_id,
            t.project,
            outcome(t.outcome),
            t.issues.imported,
            t.memories.imported,
            t.decisions.imported,
            t.memory_proposals.imported,
            t.detail
                .as_deref()
                .map(|d| format!(": {d}"))
                .unwrap_or_default()
        );
    }
    if report.dry_run {
        println!("\nDry run: nothing was written.");
    } else if report
        .targets
        .iter()
        .any(|t| t.outcome == ImportOutcome::Pending)
    {
        println!("\nSome Projects are still being set up; run the import again to finish them.");
    }
    Ok(())
}

/// One JSON POST to the daemon over loopback HTTP/1.1. Returns the status
/// and body.
async fn post(addr: SocketAddr, path: &str, body: &[u8]) -> std::io::Result<(u16, Vec<u8>)> {
    request(addr, "POST", path, body).await
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &[u8],
) -> std::io::Result<(u16, Vec<u8>)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not an HTTP response");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(bad)?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(bad)?;
    let mut rest = raw[split + 4..].to_vec();
    if head.lines().any(|l| {
        l.to_ascii_lowercase()
            .starts_with("transfer-encoding: chunked")
    }) {
        rest = dechunk(&rest).ok_or_else(bad)?;
    }
    Ok((status, rest))
}

fn dechunk(mut raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = raw.windows(2).position(|w| w == b"\r\n")?;
        let size = std::str::from_utf8(&raw[..line]).ok()?;
        let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        raw = &raw[line + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(raw.get(..size)?);
        raw = raw.get(size + 2..)?;
    }
}
