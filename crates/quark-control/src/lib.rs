//! The multi-tenant control plane (`docs/engine/remote-control-plane.md`).
//!
//! It signs people in, keeps orgs, members and roles, keeps the registry of
//! data planes, and issues the short-lived tokens that let a person reach
//! one data plane (`docs/engine/remote-auth.md`). It holds no code,
//! transcripts, task state or tenant secrets: each data-plane core keeps
//! those (CRED-1).

pub mod agent_sidecar;
pub mod api;
pub mod chatgpt;
pub mod cloud_accounts;
pub mod clusters;
pub mod db;
pub mod deletions;
pub mod github;
pub mod idp;
pub mod instance;
pub mod kiro_sso;
pub mod pages;
pub mod push;
pub mod releases;
pub mod runtime_map;
pub mod secret;
pub mod secrets;
pub mod sign_in;
pub mod telemetry;
pub mod trackers;
pub mod updates;
pub mod web;

use std::sync::Arc;
use std::time::Duration;

use quark_auth::Issuer;

pub use api::router;

/// Refresh tokens last this long unused, and rotate on every use.
pub const REFRESH_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
/// How long a spent refresh token may be tried again while its replacement is
/// unused. Long enough for a phone that lost the answer and was put away.
pub const REFRESH_RETRY: Duration = Duration::from_secs(24 * 3600);
/// Session and user tokens.
pub const ACCESS_TTL: Duration = Duration::from_secs(15 * 60);
/// From the redirect to the provider to its callback.
pub const LOGIN_STATE_TTL: Duration = Duration::from_secs(10 * 60);
/// From the callback to the app trading its code.
pub const LOGIN_CODE_TTL: Duration = Duration::from_secs(2 * 60);
/// From a device asking to sign in to a person approving it.
pub const DEVICE_CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// How often a device polls, in seconds.
pub const DEVICE_POLL_INTERVAL: u64 = 5;
pub const INVITATION_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

/// Everything a request handler needs.
pub struct App {
    pub db: db::Db,
    /// Signs session and user tokens; `iss` is the control plane's public
    /// URL, such as `https://quark.example.com`.
    pub issuer: Issuer,
    pub idp: Arc<dyn idp::IdentityProvider>,
    /// The Quark GitHub App, whose installation tokens cores clone and
    /// push with.
    pub github: Arc<dyn github::GitHubApp>,
    /// The Quark Cluster that makes Clusters for Quark Cloud (workspace-gateway's
    /// cluster API); none: Clusters are deployed by hand and register with a code.
    pub clusters: Option<Arc<dyn clusters::Clusters>>,
    /// Checks the Jira sites orgs point their trackers at.
    pub sites: Arc<dyn trackers::Sites>,
    /// OpenAI's device sign-in, for Codex with a person's ChatGPT plan.
    pub openai: Arc<dyn chatgpt::OpenAiAuth>,
    /// AWS's device sign-in, for Kiro with a person's Builder ID.
    pub kiro: Arc<dyn kiro_sso::KiroAuth>,
    /// Who may sign in: anyone, or the allowlist ([`sign_in`]).
    pub sign_in: sign_in::Policy,
    /// Sends notifications to people's iPhones and iPads.
    pub push: Arc<dyn push::Push>,
}

impl App {
    /// The public URL, without a trailing slash.
    pub fn url(&self) -> &str {
        self.issuer.iss().trim_end_matches('/')
    }

    /// What a data-plane core signs its own tokens as.
    pub fn core_issuer(data_plane: &str) -> String {
        format!("quark-core:{data_plane}")
    }
}

/// Whether a control plane URL is on this machine: `localhost`, a name under
/// `.localhost` (RFC 6761 keeps those on loopback, such as `quark.localhost`)
/// or a loopback address. Only such a URL may be plain http or use the dev
/// identity.
pub fn on_this_machine(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn on_this_machine_is_loopback_only() {
        let yes = [
            "http://localhost:8091",
            "http://quark.localhost:8091",
            "http://127.0.0.1",
            "http://[::1]:1",
        ];
        let no = [
            "https://quark.example.com",
            "http://localhost.example.com",
            "http://10.0.0.1",
        ];
        for u in yes {
            assert!(super::on_this_machine(&url::Url::parse(u).unwrap()), "{u}");
        }
        for u in no {
            assert!(!super::on_this_machine(&url::Url::parse(u).unwrap()), "{u}");
        }
    }
}
