use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use quark_systems::Capabilities;

use crate::engine::{EngineAdapter, StubEngine};

/// Default localhost port for the daemon API.
pub const DEFAULT_PORT: u16 = 7380;

/// Default platform GitHub connect URL in hosted mode.
/// NOTE (platform contract): Guessed path; override with `QUARKD_GITHUB_CONNECT_URL`
/// once the workspace gateway's GitHub connection route is finalized.
pub const DEFAULT_HOSTED_GITHUB_CONNECT_URL: &str = "/settings/github";

/// Default web editor URL template in hosted mode (VSCodium / code-server /
/// openvscode-server behind the workspace gateway).
/// NOTE (platform contract): Guessed path; override with `QUARKD_EDITOR_URL`
/// (or set to empty string to hide "Open in VS Code").
pub const DEFAULT_HOSTED_EDITOR_URL: &str = "/code/?folder={path}";

/// Default desktop editor URL template (opens the project workspace in VSCodium).
/// Override with `QUARKD_EDITOR_URL` (e.g. `vscode://file/{path}`).
pub const DEFAULT_DESKTOP_EDITOR_URL: &str = "vscodium://file/{path}";

#[derive(Debug, Clone)]
pub struct Config {
    /// Quark home, `~/.quark` by default.
    pub home: PathBuf,
    pub listen: SocketAddr,
    pub refresh_interval: Duration,
    /// How often open pull requests are read from their forge.
    pub pr_refresh_interval: Duration,
    /// tmux binary for terminal sessions; `tmux` from `PATH` when unset.
    pub tmux: Option<PathBuf>,
    /// How often each account's quota is read.
    pub quota_refresh_interval: Duration,
    /// User-level memory directory; `<home>/memory` when unset.
    pub user_memory: Option<PathBuf>,
    /// Extra allowed `Origin` values on the loopback listener (e.g. for `verify-quark`).
    pub allow_origins: Vec<String>,
    /// Optional non-loopback listener serving the web app and browser `/v1` API
    /// (without `/v1/worker/*`, `/v1/coordinator/*`, or loopback-only internal probes).
    pub hosted_listen: Option<SocketAddr>,
    /// Directory containing the built web app (`app/dist`), served on `hosted_listen`.
    pub web_dir: Option<PathBuf>,
    /// Run in hosted workspace mode (auto-enabled when `hosted_listen` is set).
    pub hosted: bool,
    /// Individual feature overrides (`Some(true)` disables, `Some(false)` forces on,
    /// `None` follows the default for hosted vs desktop mode).
    pub disable_keychain: Option<bool>,
    pub disable_sandbox: Option<bool>,
    pub disable_updates: Option<bool>,
    pub disable_hosts: Option<bool>,
    pub disable_import: Option<bool>,
    /// URL to link failed GitHub auth checks to in hosted mode.
    pub github_connect_url: Option<String>,
    /// URL template for "Open in VS Code / VSCodium" (`{path}` placeholder).
    /// Empty string disables the button.
    pub editor_url_template: Option<String>,
    /// Run as a data-plane core: a public, token-checked API beside the
    /// loopback one, secrets in Secrets Manager (`docs/engine/remote-core.md`).
    pub remote: Option<crate::remote_core::RemoteConfig>,
}

impl Config {
    pub fn db_path(&self) -> PathBuf {
        self.home.join("quark.db")
    }

    /// The native engine's event log, separate from the projection store.
    pub fn events_path(&self) -> PathBuf {
        self.home.join(quark_eventlog::FILE_NAME)
    }

    /// Runtime files such as workspace tmux sockets, `~/.quark/run`.
    pub fn run_dir(&self) -> PathBuf {
        self.home.join("run")
    }

    /// Whether hosted mode is active (explicitly requested or via `--hosted-listen`).
    pub fn is_hosted(&self) -> bool {
        self.hosted || self.hosted_listen.is_some()
    }

    /// Effective feature capabilities advertised on `/v1/health` and enforced by `quarkd`.
    pub fn capabilities(&self) -> Capabilities {
        let hosted = self.is_hosted();
        // Cores use Secrets Manager. Otherwise, the Keychain is only
        // available by default for local macOS installs.
        let keychain_disabled = self
            .disable_keychain
            .unwrap_or(self.remote.is_none() && (hosted || !cfg!(target_os = "macos")));
        let sandbox_disabled = self.disable_sandbox.unwrap_or(hosted);
        let updates_disabled = self.disable_updates.unwrap_or(hosted);
        let hosts_disabled = self.disable_hosts.unwrap_or(hosted);
        let import_disabled = self.disable_import.unwrap_or(hosted);
        let editor_url_template = match self.editor_url_template.as_deref() {
            Some("") => None,
            Some(custom) => Some(custom.to_string()),
            None => Some(if hosted {
                DEFAULT_HOSTED_EDITOR_URL.to_string()
            } else {
                DEFAULT_DESKTOP_EDITOR_URL.to_string()
            }),
        };
        Capabilities {
            keychain: !keychain_disabled,
            sandbox: !sandbox_disabled,
            updates: !updates_disabled,
            hosts: !hosts_disabled,
            import: !import_disabled,
            editor_url_template,
        }
    }

    /// Platform GitHub connect URL when hosted.
    pub fn github_connect_url(&self) -> Option<String> {
        if let Some(u) = self.github_connect_url.as_deref() {
            let trimmed = u.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        self.is_hosted()
            .then(|| DEFAULT_HOSTED_GITHUB_CONNECT_URL.to_string())
    }
}

/// Loads or creates the persisted instance identifier for `home` (`<home>/instance_id`).
///
/// Persisting this ID in the Quark home means restarting or cold-booting the same
/// workspace keeps the same `instance_id` (no unnecessary client reloads), while
/// switching to a different workspace behind a shared hosted origin produces a
/// different ID so open browser tabs reset their state and event cursor.
pub fn load_or_create_instance_id(home: &Path) -> std::io::Result<String> {
    let path = home.join("instance_id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let id = existing.trim();
        if !id.is_empty() {
            return Ok(id.to_string());
        }
    }
    std::fs::create_dir_all(home)?;
    let id = uuid::Uuid::new_v4().to_string();
    let tmp = home.join(format!(".instance_id.tmp.{}", std::process::id()));
    std::fs::write(&tmp, format!("{id}\n"))?;
    std::fs::rename(&tmp, &path)?;
    Ok(id)
}

/// `$QUARK_HOME`, else `$HOME/.quark`.
pub fn default_home() -> PathBuf {
    if let Some(h) = std::env::var_os("QUARK_HOME") {
        return PathBuf::from(h);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".quark")
}

/// Engine adapters the daemon can be started with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum EngineKind {
    /// In-memory adapter with no engine behind it.
    Stub,
    /// quarkd's own engine: the native supervisor over the event log
    /// ([`crate::engine::native`]).
    Native,
}

/// The engine for `kind`. The native engine needs the running supervisor,
/// so `serve` builds it.
pub fn build_engine(kind: EngineKind) -> anyhow::Result<Arc<dyn EngineAdapter>> {
    match kind {
        EngineKind::Stub => Ok(Arc::new(StubEngine::new())),
        EngineKind::Native => anyhow::bail!("the native engine is built by serve"),
    }
}
