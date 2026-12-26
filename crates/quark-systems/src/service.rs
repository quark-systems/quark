//! Daemon health and the error body every endpoint returns.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Version of the `/v1` API contract. Clients compare it with the one they were built
/// against: the desktop app, QuarkBar and a daemon updated on its own (in WSL on Windows)
/// can differ in release version and still work while this matches. Bump it on a change a
/// client built for the old contract can't handle.
pub const API_CONTRACT: u32 = 1;

/// The oldest `/v1` contract this daemon still serves. A client built for contract `c`
/// works with a daemon when `API_CONTRACT_MIN <= c <= API_CONTRACT`. After a breaking
/// change bumps [`API_CONTRACT`], keep serving the old shape for one minor release, so an
/// app or QuarkBar that hasn't restarted since an update keeps working, then raise this.
pub const API_CONTRACT_MIN: u32 = 1;

/// Optional capabilities this daemon has, which clients check before showing what needs
/// them, instead of reading a release version. Add a name when a client must tell a
/// daemon with a feature from one without it; never remove one while it's served.
pub const FEATURES: &[&str] = &["compat", "idempotency_key", "update"];

/// Which optional features and UI surfaces are enabled on this daemon.
///
/// Desktop installs default to everything on (except OS-gated features like the
/// macOS Keychain). Hosted deployments turn off local-only surfaces via
/// `QUARKD_HOSTED_LISTEN` or individual `QUARKD_DISABLE_*` environment
/// variables, and the web app reads these flags to hide unavailable controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Capabilities {
    /// Whether this daemon stores API keys, tokens and Projects' secrets;
    /// `secrets` says where. Named for the first store, the macOS Keychain.
    #[serde(default = "default_true")]
    pub keychain: bool,
    /// Whether the loopback HTML artifact preview sandbox is running.
    #[serde(default = "default_true")]
    pub sandbox: bool,
    /// Whether the self-updater UI and endpoints are active.
    #[serde(default = "default_true")]
    pub updates: bool,
    /// Whether the remote Worker Hosts surface is enabled.
    #[serde(default = "default_true")]
    pub hosts: bool,
    /// Whether importing projects from another local tool is enabled.
    #[serde(default = "default_true")]
    pub import: bool,
    /// Optional URL template for "Open in VS Code / VSCodium", with `{path}`
    /// replaced by the URL-encoded project folder path.
    /// Example (hosted): `/code/?folder={path}`; (desktop): `vscodium://file/{path}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_url_template: Option<String>,
    /// Whether `/v1/shells` (the terminal drawer) is served. A Quark
    /// Cluster core leaves shells off its public API.
    #[serde(default = "default_true")]
    pub shells: bool,
    /// Whether Project folders are on the same machine as this daemon's
    /// loopback clients, so a desktop app there may open them in local
    /// apps (Finder, VSCodium) and offer local folder pickers. False on a
    /// hosted workspace and on a Quark Cluster core.
    #[serde(default = "default_true")]
    pub local_paths: bool,
    /// Where API keys and tokens are kept: the macOS Keychain, this Linux
    /// machine, a managed secret store (a Quark Cluster's Secrets Manager),
    /// or nowhere.
    #[serde(default)]
    pub secrets: SecretsKind,
    /// Why nothing is kept, when `secrets` is `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_off: Option<SecretsOff>,
    /// Whether devices that reach this daemon over a network sign in with a
    /// code (`/v1/paired-devices`).
    #[serde(default)]
    pub pairing: bool,
}

/// A device signed in to this daemon with a code (`/v1/paired-devices`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub paired_at: String,
    /// When it last called, to about a minute.
    pub last_seen_at: String,
    /// Whether it is the one asking.
    #[serde(default)]
    pub current: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Phone,
    Tablet,
    Desktop,
    Cli,
    Browser,
}

/// A code one more device can sign in with, once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeviceCode {
    /// Eight letters, as people read them: `BCDF-GHJK`.
    pub code: String,
    pub expires_at: String,
    /// Where the device reaches this daemon, when this daemon knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// What the Quark app opens to sign in, with the address and the code.
    /// Present with `address`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// `link` as a QR code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr: Option<QrCode>,
}

/// A QR code to draw: an SVG path of its dark squares, on a `size` by `size`
/// grid with no quiet zone around it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct QrCode {
    pub size: u32,
    pub path: String,
}

/// A device signing in with a code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PairDevice {
    /// The code, however it was typed.
    pub code: String,
    /// What the person calls the device, up to 80 characters.
    pub name: String,
    pub kind: DeviceKind,
}

/// A device's new sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeviceSignIn {
    pub device: PairedDevice,
    /// Sent as `Authorization: Bearer` from now on, and never shown again.
    /// Absent for a browser, which gets it as a cookie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Where a daemon keeps API keys and tokens ([`Capabilities::secrets`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecretsKind {
    #[default]
    Keychain,
    /// On this Linux machine: the system keyring when it is unlocked, else
    /// a sealed file in the Quark home.
    Local,
    Managed,
    None,
}

/// Why a daemon keeps no secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecretsOff {
    /// `--disable-keychain` (`QUARKD_DISABLE_KEYCHAIN`).
    Disabled,
    /// The hosted listener checks no caller, so anyone who reaches it could
    /// set secrets.
    HostedUnchecked,
    /// A hosted quarkd on macOS uses the Keychain only when told to.
    HostedMacos,
    /// Quark has no secret store on this system.
    Unsupported,
}

impl std::fmt::Display for SecretsOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Disabled => {
                "this Quark is set not to store secrets (--disable-keychain or \
                 QUARKD_DISABLE_KEYCHAIN)"
            }
            Self::HostedUnchecked => {
                "this Quark stores no secrets because its hosted listener checks no caller; start \
                 quarkd without --hosted-allow-anyone-unsafe, so that each device signs in with a \
                 code"
            }
            Self::HostedMacos => {
                "a hosted Quark on macOS stores no secrets unless quarkd starts with \
                 --disable-keychain=false, which uses the login Keychain"
            }
            Self::Unsupported => "Quark can't store secrets on this system",
        })
    }
}

/// Which store has a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecretPlace {
    /// The macOS login Keychain.
    Keychain,
    /// The Linux system keyring (the freedesktop Secret Service).
    Keyring,
    /// The sealed file in the Quark home.
    File,
    /// A Quark Cluster's secret store.
    Managed,
}

/// The system keyring as Quark finds it, never asking for it to be unlocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyringState {
    Unlocked,
    Locked,
    /// No session bus, no keyring service on it, or no default keyring.
    Absent,
    /// It is there but doesn't answer as it should.
    Failing,
}

/// Where a daemon keeps secrets now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SecretStorage {
    /// Where a value saved now goes; none when storage is off.
    pub place: Option<SecretPlace>,
    /// Why storage is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<SecretsOff>,
    /// On Linux, the system keyring's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring: Option<KeyringState>,
    /// On Linux, the sealed file's path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// How many secrets of this Quark are in the system keyring.
    #[serde(default)]
    pub in_keyring: usize,
    /// How many replaced or removed values may still be in the system
    /// keyring, because it couldn't be reached. Quark deletes them once it can.
    #[serde(default)]
    pub old_copies: usize,
    /// Why some saved secrets can't be read now, and what to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            keychain: true,
            sandbox: true,
            updates: true,
            hosts: true,
            import: true,
            editor_url_template: None,
            shells: true,
            local_paths: true,
            secrets: SecretsKind::Keychain,
            secrets_off: None,
            pairing: false,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Health {
    pub status: String,
    /// The release version (Cargo's), what compatibility checks compare.
    pub version: String,
    /// What this build is, for people: `version` for a release, `0.5.0+51.gdefcd16d17d2` for a build 51 commits
    /// after it (`.dirty` when built with uncommitted changes). Missing on daemons before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// Abbreviated commit the build was made from, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The `/v1` contract version, [`API_CONTRACT`].
    pub api_version: u32,
    /// The oldest contract still served, [`API_CONTRACT_MIN`].
    #[serde(default = "contract_min_default")]
    pub api_min: u32,
    /// Optional capabilities, [`FEATURES`].
    #[serde(default)]
    pub features: Vec<String>,
    /// Name of the engine adapter in use.
    pub engine: String,
    /// Highest event `seq` in the store; 0 when empty.
    pub last_seq: i64,
    /// Persisted identifier for this Quark home / workspace instance.
    /// Clients reset their state and event cursor if this changes (e.g. after
    /// switching workspaces behind a shared hosted origin).
    #[serde(default)]
    pub instance_id: String,
    /// True when the daemon is serving in hosted mode.
    #[serde(default)]
    pub hosted: bool,
    /// Feature toggles reported to the UI.
    #[serde(default)]
    pub capabilities: Capabilities,
}

/// Loopback workspace activity report for idle-suspend probes (Q7).
///
/// NOTE (platform contract): Served on the loopback listener only at
/// `GET /v1/internal/activity` with `version: 1` and RFC 3339 UTC timestamps.
/// Any HTTP error or missing field means "do not suspend". Path and field
/// names may be adjusted once Quark8s platform probe P3 is finalized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceActivity {
    /// Contract version of this probe response.
    pub version: u32,
    /// True when a coordinator or worker is actively mid-turn, or a project
    /// setup/provisioning, verification, or PR merge is running. An idle worker
    /// sitting at its prompt does NOT count as busy.
    pub busy: bool,
    /// True when at least one decision is open waiting on a person. Allows sleep.
    pub waiting: bool,
    /// Latest RFC 3339 UTC timestamp of a user message, terminal input, or
    /// agent turn. Does not advance for background quota/PR polling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
    /// Earliest RFC 3339 UTC timestamp an enabled timed rule is next due.
    /// `None` when no timed rules are enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due: Option<String>,
    /// People's requests that change something and are not answered yet. The
    /// platform pauses the sandbox for a snapshot only once there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_writes: Option<usize>,
}

/// Daemons from before `api_min` served only contract 1.
fn contract_min_default() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErrorDetail {
    /// Stable machine-readable code, e.g. `not_found`.
    pub code: String,
    pub message: String,
}
