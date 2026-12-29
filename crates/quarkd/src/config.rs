use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use quark_systems::{Capabilities, SecretsKind, SecretsOff};

use crate::engine::{EngineAdapter, StubEngine};

/// Default localhost port for the daemon API.
pub const DEFAULT_PORT: u16 = 7380;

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
    /// How the hosted listener checks its callers.
    pub hosted_auth: crate::hosted_auth::HostedAuth,
    /// Apple's push key, for notifications this quarkd sends itself.
    pub push_key: crate::own_push::PushKey,
    /// `--hosted-address`: where other devices reach `hosted_listen`, told to
    /// one being paired. Unset means this machine's Tailscale name.
    pub hosted_address: Option<String>,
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

    /// Whether a call without a person on this Quark is the
    /// declared person. True when no gate verifies a person, so
    /// the caller is this Quark's one person: a plain desktop
    /// Quark (no hosted listener, no remote — its `hosted_auth`
    /// is the `Paired` default and never consulted), `Paired`
    /// and `Open`. False when a gate really verifies a person
    /// (Quark Cloud's core, hosted OIDC, or a signed gateway
    /// note), and for `TrustGateway`, whose gateway checks
    /// people there but Quark does not learn who: a call without
    /// a person is unknown, never the declared person.
    pub fn local_calls_are_declared(&self) -> bool {
        if self.remote.is_some() {
            return false;
        }
        match self.hosted_auth {
            crate::hosted_auth::HostedAuth::Paired => true,
            crate::hosted_auth::HostedAuth::Open => true,
            crate::hosted_auth::HostedAuth::TrustGateway => false,
            crate::hosted_auth::HostedAuth::Gateway(_) => false,
            crate::hosted_auth::HostedAuth::Oidc(_) => false,
        }
    }

    /// Where this daemon keeps secrets, or why it keeps none. `os` is
    /// `std::env::consts::OS`.
    ///
    /// A core keeps them in its managed store. Elsewhere `disable_keychain`
    /// decides when it is set. By default secrets are kept on macOS (the
    /// Keychain) and Linux (the system keyring or a sealed file), except:
    ///
    /// - A hosted listener that checks no caller: whoever reaches it could
    ///   set a Project's secrets.
    /// - A hosted quarkd on macOS: the Keychain can ask on the Mac's screen,
    ///   where nobody may be looking, so it takes an explicit choice.
    fn secrets(&self, os: &str) -> Result<SecretsKind, SecretsOff> {
        let kind = match os {
            _ if self.remote.is_some() => Ok(SecretsKind::Managed),
            "macos" => Ok(SecretsKind::Keychain),
            "linux" => Ok(SecretsKind::Local),
            _ => Err(SecretsOff::Unsupported),
        };
        match self.disable_keychain {
            Some(true) => return Err(SecretsOff::Disabled),
            Some(false) => return kind,
            None if self.remote.is_some() => return kind,
            None => {}
        }
        let unchecked = self.hosted_listen.is_some()
            && self.hosted_auth == crate::hosted_auth::HostedAuth::Open;
        match kind {
            Ok(_) if unchecked => Err(SecretsOff::HostedUnchecked),
            Ok(SecretsKind::Keychain) if self.is_hosted() => Err(SecretsOff::HostedMacos),
            kind => kind,
        }
    }

    /// Effective feature capabilities advertised on `/v1/health` and enforced by `quarkd`.
    pub fn capabilities(&self) -> Capabilities {
        self.capabilities_on(std::env::consts::OS)
    }

    fn capabilities_on(&self, os: &str) -> Capabilities {
        let hosted = self.is_hosted();
        let core = self.remote.is_some();
        let secrets = self.secrets(os);
        let sandbox_disabled = self.disable_sandbox.unwrap_or(hosted);
        // A core's app and QuarkBar update from the Mac they run on, and a
        // core has no local tool to import from.
        let updates_disabled = self.disable_updates.unwrap_or(hosted || core);
        let hosts_disabled = self.disable_hosts.unwrap_or(hosted);
        let import_disabled = self.disable_import.unwrap_or(hosted || core);
        let editor_url_template = match self.editor_url_template.as_deref() {
            Some("") => None,
            Some(custom) => Some(custom.to_string()),
            // A core's folders are on the coordinator host: no editor
            // link unless the deployment names one.
            None if core => None,
            None => Some(if hosted {
                DEFAULT_HOSTED_EDITOR_URL.to_string()
            } else {
                DEFAULT_DESKTOP_EDITOR_URL.to_string()
            }),
        };
        Capabilities {
            keychain: secrets.is_ok(),
            sandbox: !sandbox_disabled,
            updates: !updates_disabled,
            hosts: !hosts_disabled,
            import: !import_disabled,
            editor_url_template,
            // `api::core_router` leaves /v1/shells off a core; a hosted
            // core (in an actor) keeps them, admin-only.
            shells: !core || hosted,
            local_paths: !hosted && !core,
            secrets: secrets.unwrap_or(SecretsKind::None),
            secrets_off: secrets.err(),
            // A core's callers are checked by Quark Cloud's tokens.
            pairing: !core
                && self.hosted_listen.is_some()
                && self.hosted_auth == crate::hosted_auth::HostedAuth::Paired,
        }
    }

    /// Where failed GitHub auth points: the URL a deployment names with
    /// `QUARKD_GITHUB_CONNECT_URL`, or, on a Quark Cloud Cluster's core,
    /// Quark Cloud's console settings, where an admin links the org's GitHub
    /// (its agents use that, not a person's own sign-in). An empty value
    /// means no page, as does naming none: Setup then shows the terminal
    /// sign-in instead of linking to a page that may not exist.
    pub fn github_connect_url(&self) -> Option<String> {
        if let Some(u) = self.github_connect_url.as_deref() {
            let trimmed = u.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        self.remote
            .as_ref()
            .map(|r| format!("{}/console/settings", r.control_plane.trim_end_matches('/')))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            home: PathBuf::from("/tmp/quark-test"),
            listen: SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT)),
            refresh_interval: Duration::from_secs(1),
            pr_refresh_interval: Duration::from_secs(1),
            tmux: None,
            quota_refresh_interval: Duration::from_secs(1),
            user_memory: None,
            allow_origins: Vec::new(),
            hosted_listen: None,
            web_dir: None,
            hosted: false,
            hosted_auth: Default::default(),
            push_key: Default::default(),
            hosted_address: None,
            disable_keychain: None,
            disable_sandbox: None,
            disable_updates: None,
            disable_hosts: None,
            disable_import: None,
            github_connect_url: None,
            editor_url_template: None,
            remote: None,
        }
    }

    fn remote() -> crate::remote_core::RemoteConfig {
        crate::remote_core::RemoteConfig {
            public_listen: SocketAddr::from(([0, 0, 0, 0], 8443)),
            data_plane: "dp".into(),
            control_plane: "https://cloud.example".into(),
            control_plane_internal: None,
            address: "https://cluster.example".into(),
            region: "us-west-2".into(),
            secrets_key_file: None,
            registration_code_file: None,
            kms_key: None,
            node_listen: SocketAddr::from(([0, 0, 0, 0], 47312)),
            node_address: "cluster.example:47312".into(),
        }
    }

    #[test]
    fn a_local_daemon_serves_shells_and_local_paths() {
        let c = config().capabilities();
        assert!(c.shells);
        assert!(c.local_paths);
        assert!(c.updates);
        assert!(c.import);
        assert_eq!(
            c.editor_url_template.as_deref(),
            Some(DEFAULT_DESKTOP_EDITOR_URL)
        );
    }

    #[test]
    fn a_core_advertises_its_own_capabilities() {
        let c = Config {
            remote: Some(remote()),
            ..config()
        }
        .capabilities();
        assert!(!c.shells, "core_router has no /v1/shells");
        assert!(!c.local_paths, "folders are on the coordinator host");
        assert!(!c.updates);
        assert!(!c.import);
        assert!(c.hosts);
        assert!(c.keychain);
        assert_eq!(c.secrets, SecretsKind::Managed);
        assert_eq!(c.editor_url_template, None);
    }

    #[test]
    fn a_hosted_core_keeps_shells_and_platform_secrets() {
        let c = Config {
            hosted: true,
            remote: Some(remote()),
            ..config()
        }
        .capabilities();
        assert!(c.shells);
        assert!(!c.local_paths);
        assert!(!c.updates);
        assert_eq!(c.secrets, SecretsKind::Managed);
    }

    #[test]
    fn a_hosted_workspace_has_shells_but_no_local_paths() {
        let c = Config {
            hosted: true,
            ..config()
        }
        .capabilities();
        assert!(c.shells);
        assert!(!c.local_paths);
        assert_eq!(
            c.editor_url_template.as_deref(),
            Some(DEFAULT_HOSTED_EDITOR_URL)
        );
    }

    #[test]
    fn local_calls_are_declared_only_when_no_gate_verifies_a_person() {
        use crate::hosted_auth::{HostedAuth, OidcConfig};
        let oidc = OidcConfig {
            issuer: "https://id.example".into(),
            audience: vec!["aud".into()],
            header: "authorization".into(),
            emails: Vec::new(),
        };
        assert!(config().local_calls_are_declared());
        assert!(!Config {
            remote: Some(remote()),
            ..config()
        }
        .local_calls_are_declared());
        assert!(!Config {
            hosted_auth: HostedAuth::Oidc(oidc),
            ..config()
        }
        .local_calls_are_declared());
        assert!(!Config {
            hosted_auth: HostedAuth::Gateway(crate::hosted_auth::GatewayConfig {
                jwks: quark_auth::Jwks::of(&[]),
                identity_file: std::path::PathBuf::from("/tmp/identity"),
            }),
            ..config()
        }
        .local_calls_are_declared());
        for auth in [HostedAuth::Paired, HostedAuth::Open] {
            assert!(Config {
                hosted: true,
                hosted_auth: auth,
                ..config()
            }
            .local_calls_are_declared());
        }
        assert!(!Config {
            hosted: true,
            hosted_auth: HostedAuth::TrustGateway,
            ..config()
        }
        .local_calls_are_declared());
    }

    fn agent_host(dir: &std::path::Path) -> crate::harness::HostEnv {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let (bin, home) = (dir.join("agent-bin"), dir.join("agent-home"));
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho '2.1.200 (Claude Code)'\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/.credentials.json"), "{}").unwrap();
        crate::harness::HostEnv {
            path: Some(bin.into_os_string()),
            home: Some(home),
            vars: Default::default(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_project_from_each_gate_gets_the_expected_starter() {
        use crate::hosted_auth::{HostedAuth, OidcConfig};
        use std::sync::Arc;
        use tower::ServiceExt as _;
        let oidc = OidcConfig {
            issuer: "https://id.example".into(),
            audience: vec!["aud".into()],
            header: "authorization".into(),
            emails: Vec::new(),
        };
        let cases: Vec<(&str, HostedAuth, &str)> = vec![
            ("desktop", HostedAuth::default(), "declared"),
            ("paired", HostedAuth::Paired, "declared"),
            ("open", HostedAuth::Open, "declared"),
            ("trust-gateway", HostedAuth::TrustGateway, "unknown"),
            ("oidc", HostedAuth::Oidc(oidc), "unknown"),
        ];
        for (name, auth, want) in cases {
            let home = tempfile::tempdir().unwrap();
            let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
            let config = Config {
                home: home.path().to_path_buf(),
                hosted: true,
                hosted_auth: auth,
                ..config()
            };
            crate::record_local_calls_are_declared(&store, "inst_1", &config);
            let harnesses = Arc::new(crate::harness::HarnessRegistry::new(
                crate::harness::builtin(),
                agent_host(home.path()),
            ));
            let state = crate::api::AppState {
                store: store.clone(),
                engine: Arc::new(crate::engine::StubEngine::new()),
                harnesses: harnesses.clone(),
                accounts: Arc::new(crate::accounts::Accounts::new(
                    store.clone(),
                    harnesses,
                    Arc::new(crate::accounts::StubQuota::new()),
                    &["CLAUDE_CONFIG_DIR"],
                )),
                sessions: crate::sessions::Sessions::disabled("unused"),
                layout: crate::provision::Layout::new(home.path().join("quark-home")),
                chat: Arc::new(crate::chat::RecordingInput::new()),
                forge: Arc::new(crate::forge::StubForge::new()),
                events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
                triggers: None,
                compaction: Default::default(),
                beads: Default::default(),
                coordinator: None,
                side_chats: None,
                pushes: false,
            };
            let ws = home.path().join("ws");
            std::fs::create_dir_all(&ws).unwrap();
            // The OIDC gate itself would refuse a tokenless call, so
            // this exercises the local listener (no token, no
            // person) — the answer must be unknown, not declared.
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/projects")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({"name": name, "workspace_path": ws}).to_string(),
                ))
                .unwrap();
            let res = crate::api::router(state).oneshot(req).await.unwrap();
            assert_eq!(res.status(), 201, "{name}");
            let body: serde_json::Value = serde_json::from_slice(
                &axum::body::to_bytes(res.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(
                body["accountable"]["source"],
                if want == "declared" {
                    "declared"
                } else {
                    "not_known"
                },
                "gate {name}: {body}"
            );
            assert_eq!(
                body["started_by"]["kind"],
                if want == "declared" {
                    "person"
                } else {
                    "unknown"
                },
                "gate {name}: {body}"
            );
        }
    }

    #[test]
    fn where_secrets_are_kept_per_system_and_mode() {
        use crate::hosted_auth::HostedAuth;
        let local = config();
        let hosted = Config {
            hosted: true,
            hosted_listen: Some(SocketAddr::from(([0, 0, 0, 0], 8080))),
            hosted_auth: HostedAuth::TrustGateway,
            ..config()
        };
        let unchecked = Config {
            hosted_auth: HostedAuth::Open,
            ..hosted.clone()
        };
        let core = Config {
            remote: Some(remote()),
            ..config()
        };
        let set = |c: &Config, disable: bool| Config {
            disable_keychain: Some(disable),
            ..c.clone()
        };
        let kept = Ok::<_, SecretsOff>;
        for (c, os, want) in [
            (&local, "linux", kept(SecretsKind::Local)),
            (&hosted, "linux", kept(SecretsKind::Local)),
            (&unchecked, "linux", Err(SecretsOff::HostedUnchecked)),
            (&local, "macos", kept(SecretsKind::Keychain)),
            (&hosted, "macos", Err(SecretsOff::HostedMacos)),
            (&local, "windows", Err(SecretsOff::Unsupported)),
            (&core, "linux", kept(SecretsKind::Managed)),
            (&core, "macos", kept(SecretsKind::Managed)),
            // The setting wins either way.
            (&set(&local, true), "linux", Err(SecretsOff::Disabled)),
            (&set(&hosted, true), "linux", Err(SecretsOff::Disabled)),
            (&set(&local, true), "macos", Err(SecretsOff::Disabled)),
            (&set(&core, true), "linux", Err(SecretsOff::Disabled)),
            (&set(&unchecked, false), "linux", kept(SecretsKind::Local)),
            (&set(&hosted, false), "macos", kept(SecretsKind::Keychain)),
            (&set(&local, false), "windows", Err(SecretsOff::Unsupported)),
        ] {
            assert_eq!(c.secrets(os), want, "{os} {c:?}");
            let caps = c.capabilities_on(os);
            assert_eq!(caps.keychain, want.is_ok());
            assert_eq!(caps.secrets, want.unwrap_or(SecretsKind::None));
            assert_eq!(caps.secrets_off, want.err());
        }
    }

    #[test]
    fn a_clusters_core_sends_github_sign_in_to_quark_clouds_console() {
        let core = Config {
            hosted: true,
            remote: Some(remote()),
            ..config()
        };
        assert_eq!(
            core.github_connect_url().as_deref(),
            Some("https://cloud.example/console/settings")
        );
        // A hosted deployment that names no connect page has none: Setup
        // shows the terminal sign-in instead of guessing a page.
        let hosted = Config {
            hosted: true,
            ..config()
        };
        assert_eq!(hosted.github_connect_url(), None);
        assert_eq!(config().github_connect_url(), None);
        // A named page is used as given; an empty value keeps meaning none.
        let named = Config {
            hosted: true,
            github_connect_url: Some("https://example.test/connect".into()),
            ..config()
        };
        assert_eq!(
            named.github_connect_url().as_deref(),
            Some("https://example.test/connect")
        );
        let empty = Config {
            hosted: true,
            github_connect_url: Some("  ".into()),
            ..config()
        };
        assert_eq!(empty.github_connect_url(), None);
    }
}
