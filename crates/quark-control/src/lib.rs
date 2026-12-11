//! The multi-tenant control plane (`docs/engine/remote-control-plane.md`).
//!
//! It signs people in, keeps orgs, members and roles, keeps the registry of
//! data planes, and issues the short-lived tokens that let a person reach
//! one data plane (`docs/engine/remote-auth.md`). It holds no code,
//! transcripts, task state or tenant secrets: each data-plane core keeps
//! those (CRED-1).

pub mod api;
pub mod db;
pub mod github;
pub mod idp;
pub mod secret;

use std::sync::Arc;
use std::time::Duration;

use quark_auth::Issuer;

pub use api::router;

/// Refresh tokens last this long unused, and rotate on every use.
pub const REFRESH_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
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
