//! The harness registry: one [`Harness`] per agent CLI the daemon can run.
//!
//! A harness covers detection, models and effort, credential health per
//! account, launch, turn signals, the session-log transcript and the
//! interrupt and exit keys (ADR-9). Each built-in harness is a
//! `quark-harness` TOML manifest describing firstmate's verified adapter, so
//! a launch delegates to the engine's own spawn; `<home>/harnesses/*.toml`
//! adds or replaces manifests without a release, and a harness that needs
//! custom logic implements the trait directly and registers next to them.

mod builtin;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_systems::{
    AgentConfig, AgentConfigValidation, AgentRole, ConfigIssue, Effort, HarnessAuth, HarnessInfo,
    HarnessInstall, HarnessModelList, HarnessModels, HarnessSupervision, ModelSelection,
};

pub use builtin::{all as builtin, from_manifests, ManifestHarness};
pub use quark_harness::HostEnv;

/// How long a detection result is reused before `GET /v1/harnesses` probes
/// the executables again.
pub const DETECT_TTL: Duration = Duration::from_secs(30);

/// Longest model id accepted in an agent config.
const MAX_MODEL_LEN: usize = 128;

/// Longest account pool name.
const MAX_POOL_LEN: usize = 64;

/// Pool names are lowercase letters, digits and dashes, not starting with a
/// dash, so they are safe in YAML, URLs and engine arguments alike.
pub fn pool_name_ok(pool: &str) -> bool {
    !pool.is_empty()
        && pool.len() <= MAX_POOL_LEN
        && !pool.starts_with('-')
        && pool
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// An account a harness runs under: its own config directory, or the
/// harness's default location when `config_dir` is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub config_dir: Option<PathBuf>,
}

/// Where busy and turn-end state come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalSource {
    /// The harness's own lifecycle hooks.
    Hooks,
    /// An engine-owned extension or plugin loaded into the harness.
    Extension,
    /// The harness's durable session or event log.
    SessionLog,
    /// The terminal screen. Lower confidence.
    Screen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signals {
    pub busy: SignalSource,
    pub turn_end: SignalSource,
    /// Human-readable summary for the API.
    pub summary: String,
}

impl Signals {
    pub fn confidence(&self) -> quark_systems::SupervisionConfidence {
        if self.busy == SignalSource::Screen || self.turn_end == SignalSource::Screen {
            quark_systems::SupervisionConfidence::Low
        } else {
            quark_systems::SupervisionConfidence::High
        }
    }
}

/// Interrupt and exit sequences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keys {
    /// Keys, in tmux `send-keys` notation, that cancel the current turn
    /// without exiting.
    pub interrupt: Vec<String>,
    /// Slash command typed and submitted to exit.
    pub exit_command: String,
}

/// Session-log formats the transcript tap can parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptFormat {
    ClaudeJsonl,
    CodexRollout,
    PiSession,
    OpencodeDb,
}

/// Where a harness writes its session log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSource {
    pub format: TranscriptFormat,
    /// Root directory holding the session logs for the account.
    pub root: PathBuf,
}

/// What the engine needs to start an agent: the engine's own adapter name,
/// the validated model and effort, and environment for the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// The engine adapter name, e.g. firstmate's `claude`. Internal only.
    pub engine_harness: String,
    pub model: Option<String>,
    /// Absent when unset or when the harness has no control for it.
    pub effort: Option<Effort>,
    pub env: Vec<(String, String)>,
    pub worktree: PathBuf,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LaunchError {
    #[error("invalid agent config: {0}")]
    Invalid(String),
    #[error("{0} supports only its default account")]
    SingleAccount(String),
}

/// One agent CLI.
#[async_trait]
pub trait Harness: Send + Sync {
    /// Stable id used in agent configs and dispatch rules.
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    /// The name the engine reports for this harness, e.g. firstmate's
    /// `claude` for `claude-code`.
    fn engine_name(&self) -> &str {
        self.id()
    }
    fn roles(&self) -> &[AgentRole];

    /// Installed executable and version.
    async fn detect(&self, env: &HostEnv) -> Detection;
    fn install_hint(&self) -> &str;

    fn models(&self) -> HarnessModels;

    /// The models a picker can offer: the harness's catalog (which may run
    /// a command), read as each of `accounts` (a label and the environment
    /// that signs in as it; none reads it once as this computer's login),
    /// then the ones its manifest names.
    async fn model_list(&self, accounts: &[ModelAccount]) -> HarnessModelList {
        let _ = accounts;
        HarnessModelList {
            harness: self.id().to_string(),
            selection: self.models().selection,
            models: Vec::new(),
            error: None,
        }
    }
    /// Accepted effort levels; empty when there is no effort control.
    fn efforts(&self) -> &[Effort];

    /// Errors and warnings for `config`, which names this harness.
    fn validate(&self, config: &AgentConfig) -> (Vec<ConfigIssue>, Vec<ConfigIssue>) {
        default_validate(self, config)
    }

    /// Credential health for `account`.
    fn auth_status(&self, env: &HostEnv, account: &Account) -> HarnessAuth;

    /// The environment variable that points the harness at an account's
    /// config directory, when it supports more than one account.
    fn account_env(&self) -> Option<&str>;

    /// The variable that signs the harness in with an API key, when its
    /// extra accounts are keys kept in the Keychain rather than
    /// directories.
    fn key_env(&self) -> Option<&str> {
        None
    }

    /// The harness's other sign-in variables, which a key launch clears so
    /// that a stale value inherited from the daemon or the PTY supervisor
    /// cannot override or conflict with the key (Bob refuses to start when
    /// `BOBSHELL_API_KEY` and `BOB_API_KEY` differ).
    fn other_key_envs(&self) -> Vec<&str> {
        Vec::new()
    }

    /// One-time agreements the harness asks for on a new machine.
    fn consents(&self) -> &[quark_core::harness::Consent] {
        &[]
    }

    /// The variable a key account's team is passed in, for a launch flag.
    fn team_env(&self) -> Option<&str> {
        None
    }

    /// The variable that signs the harness in on a worker host from the
    /// token kept for an account, when it takes one.
    fn host_token_env(&self) -> Option<&str> {
        None
    }

    /// The command that makes a host token.
    fn host_token_command(&self) -> Option<&str> {
        None
    }

    /// Whether the harness takes accounts beyond its default.
    fn multi_account(&self) -> bool {
        self.account_env().is_some() || self.key_env().is_some()
    }

    /// The default account's config directory: the account variable when it
    /// is set in the daemon's environment, else the harness's usual place.
    fn default_config_dir(&self, _env: &HostEnv) -> Option<PathBuf> {
        None
    }

    /// The quota provider (`claude`, `codex`, ...) that reads one account's
    /// quota with its config directory, when Quark has a reader for it.
    fn quota_provider(&self) -> Option<&str> {
        None
    }

    fn launch(
        &self,
        config: &AgentConfig,
        account: &Account,
        worktree: &Path,
    ) -> Result<LaunchPlan, LaunchError>;

    fn signals(&self) -> Signals;
    /// The session log the transcript tap reads, when the format is known.
    fn transcript(&self, env: &HostEnv, account: &Account) -> Option<TranscriptSource>;
    fn keys(&self) -> Keys;
}

/// Result of [`Harness::detect`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detection {
    pub path: Option<PathBuf>,
    pub version: Option<String>,
}

fn issue(field: &str, code: &str, message: impl Into<String>) -> ConfigIssue {
    ConfigIssue {
        field: field.into(),
        code: code.into(),
        message: message.into(),
    }
}

/// Model ids are passed to the harness as a single argument, so they must
/// not be empty, start with `-` or carry whitespace or shell metacharacters.
fn model_id_ok(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_MODEL_LEN
        && !model.starts_with('-')
        && model.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@' | '[' | ']')
        })
}

fn default_validate<H: Harness + ?Sized>(
    h: &H,
    config: &AgentConfig,
) -> (Vec<ConfigIssue>, Vec<ConfigIssue>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let models = h.models();
    if let Some(model) = config.model.as_deref() {
        if models.selection == ModelSelection::Automatic {
            warnings.push(issue(
                "model",
                "model_ignored",
                format!(
                    "{} picks its model automatically; `{model}` is ignored",
                    h.name()
                ),
            ));
        } else if !model_id_ok(model) {
            errors.push(issue(
                "model",
                "invalid_model",
                format!("`{model}` is not a valid model id"),
            ));
        } else if models.selection == ModelSelection::ProviderQualified
            && !model
                .split_once('/')
                .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty())
        {
            errors.push(issue(
                "model",
                "model_needs_provider",
                format!("{} needs a `provider/model` id, got `{model}`", h.name()),
            ));
        }
    }
    if let Some(pool) = config.pool.as_deref() {
        if !pool_name_ok(pool) {
            errors.push(issue(
                "pool",
                "invalid_pool",
                format!("pool `{pool}` must be lowercase letters, digits and dashes"),
            ));
        } else if !h.multi_account() {
            errors.push(issue(
                "pool",
                "pool_unsupported",
                format!("{} supports only its default account", h.name()),
            ));
        }
    }
    if let Some(raw) = config.effort.as_deref() {
        let accepted = h.efforts();
        let Some(effort) = Effort::parse(raw) else {
            let all: Vec<_> = Effort::ALL.iter().map(|e| e.as_str()).collect();
            errors.push(issue(
                "effort",
                "invalid_effort",
                format!("effort `{raw}` must be one of {}", all.join(", ")),
            ));
            return (errors, warnings);
        };
        if accepted.is_empty() {
            warnings.push(issue(
                "effort",
                "effort_ignored",
                format!(
                    "{} has no effort control; `{}` is ignored",
                    h.name(),
                    effort.as_str()
                ),
            ));
        } else if !accepted.contains(&effort) {
            let list: Vec<_> = accepted.iter().map(|e| e.as_str()).collect();
            errors.push(issue(
                "effort",
                "unsupported_effort",
                format!(
                    "{} accepts effort {}; `{}` is not one of them",
                    h.name(),
                    list.join(", "),
                    effort.as_str()
                ),
            ));
        }
    }
    (errors, warnings)
}

/// Every harness the daemon knows, in display order.
pub struct HarnessRegistry {
    harnesses: Vec<Arc<dyn Harness>>,
    env: HostEnv,
    cache: Mutex<Option<(Instant, Vec<HarnessInfo>)>>,
    model_lists: Mutex<std::collections::HashMap<String, (Instant, HarnessModelList)>>,
}

/// How long a harness's model list is reused before its catalog command
/// runs again.
/// An account a model catalog is read as: its label and the environment
/// (secrets resolved) that signs in as it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelAccount {
    pub label: String,
    pub env: Vec<(String, String)>,
}

pub const MODEL_LIST_TTL: Duration = Duration::from_secs(600);

impl HarnessRegistry {
    /// The built-in harnesses against this process's environment.
    pub fn builtin() -> Self {
        Self::new(builtin(), HostEnv::current())
    }

    /// The built-in harnesses overlaid with the manifests in `dir` (see
    /// `quark_harness::load_dir`), against this process's environment.
    /// Manifests that fail to load are logged and skipped.
    pub fn load(dir: &Path) -> Self {
        let (reg, errors) = quark_harness::ManifestRegistry::load(dir);
        for e in errors {
            tracing::warn!(path = %e.path.display(), error = %e.error, "skipping harness manifest");
        }
        Self::new(from_manifests(&reg), HostEnv::current())
    }

    pub fn new(harnesses: Vec<Arc<dyn Harness>>, env: HostEnv) -> Self {
        Self {
            harnesses,
            env,
            cache: Mutex::new(None),
            model_lists: Mutex::new(Default::default()),
        }
    }

    /// The models harness `id` offers, reused for [`MODEL_LIST_TTL`]
    /// unless `refresh`; `None` for an unknown harness. A catalog that
    /// could not be read is not kept, so the next ask tries again.
    /// `id`'s model list read as `accounts`, cached for [`MODEL_LIST_TTL`]
    /// per harness and set of accounts. A list with an error is not kept.
    pub async fn model_list(
        &self,
        id: &str,
        refresh: bool,
        accounts: &[ModelAccount],
    ) -> Option<HarnessModelList> {
        let h = self.get(id)?;
        let key = std::iter::once(id)
            .chain(accounts.iter().map(|a| a.label.as_str()))
            .collect::<Vec<_>>()
            .join("\u{0}");
        if !refresh {
            let lists = self.model_lists.lock().unwrap();
            if let Some((at, list)) = lists.get(&key) {
                if at.elapsed() < MODEL_LIST_TTL {
                    return Some(list.clone());
                }
            }
        }
        let list = h.model_list(accounts).await;
        if list.error.is_none() {
            self.model_lists
                .lock()
                .unwrap()
                .insert(key, (Instant::now(), list.clone()));
        }
        Some(list)
    }

    /// Harness `id`'s consent `consent` with its text, as the installed
    /// harness ships it, given or not as `given` says. `None` when either
    /// is unknown.
    pub async fn consent(
        &self,
        id: &str,
        consent: &str,
        given: Option<&quark_harness::consents::Given>,
    ) -> Option<quark_systems::HarnessConsentText> {
        let h = self.get(id)?;
        let c = h.consents().iter().find(|c| c.id == consent)?;
        let text = match h.detect(&self.env).await.path {
            Some(bin) => quark_harness::consents::text(c, &bin),
            None => None,
        };
        Some(quark_systems::HarnessConsentText {
            consent: quark_systems::HarnessConsent {
                id: c.id.clone(),
                title: c.title.clone(),
                given: given.is_some(),
                given_at: given.map(|g| g.at.clone()),
                has_text: c.text_near_bin.is_some(),
            },
            text,
        })
    }

    pub fn get(&self, id: &str) -> Option<&Arc<dyn Harness>> {
        self.harnesses.iter().find(|h| h.id() == id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> + '_ {
        self.harnesses.iter().map(|h| h.id())
    }

    /// Every harness, in display order.
    pub fn all(&self) -> &[Arc<dyn Harness>] {
        &self.harnesses
    }

    /// The host environment checks run against.
    pub fn env(&self) -> &HostEnv {
        &self.env
    }

    /// The harness a task reports, by its id or the engine's adapter name
    /// (firstmate reports `claude` for Claude Code).
    pub fn resolve(&self, reported: &str) -> Option<&Arc<dyn Harness>> {
        self.get(reported)
            .or_else(|| self.harnesses.iter().find(|h| h.engine_name() == reported))
    }

    /// Checks `config` for `role`. Unknown harnesses, unsupported roles,
    /// malformed models and unsupported efforts are errors; settings the
    /// harness would ignore are warnings.
    pub fn validate(&self, config: &AgentConfig, role: AgentRole) -> AgentConfigValidation {
        let Some(h) = self.get(&config.harness) else {
            let known: Vec<_> = self.ids().collect();
            return AgentConfigValidation {
                valid: false,
                errors: vec![issue(
                    "harness",
                    "unknown_harness",
                    format!(
                        "unknown harness `{}`; known: {}",
                        config.harness,
                        known.join(", ")
                    ),
                )],
                warnings: Vec::new(),
            };
        };
        let (mut errors, warnings) = h.validate(config);
        if !h.roles().contains(&role) {
            let role = match role {
                AgentRole::Coordinator => "coordinator",
                AgentRole::Worker => "worker",
            };
            errors.insert(
                0,
                issue(
                    "role",
                    "unsupported_role",
                    format!("{} cannot run as a {role}", h.name()),
                ),
            );
        }
        AgentConfigValidation {
            valid: errors.is_empty(),
            errors,
            warnings,
        }
    }

    /// Detection, models, efforts and default-account health for every
    /// harness. Probes run concurrently and are cached for [`DETECT_TTL`].
    pub async fn list(&self, refresh: bool) -> Vec<HarnessInfo> {
        if !refresh {
            if let Some((at, infos)) = self.cache.lock().unwrap().as_ref() {
                if at.elapsed() < DETECT_TTL {
                    return infos.clone();
                }
            }
        }
        let detections =
            futures_util::future::join_all(self.harnesses.iter().map(|h| h.detect(&self.env)))
                .await;
        let account = Account::default();
        let infos: Vec<HarnessInfo> = self
            .harnesses
            .iter()
            .zip(detections)
            .map(|(h, d)| {
                let signals = h.signals();
                HarnessInfo {
                    id: h.id().into(),
                    name: h.name().into(),
                    roles: h.roles().to_vec(),
                    install: HarnessInstall {
                        installed: d.path.is_some(),
                        version: d.version,
                        path: d.path.map(|p| p.display().to_string()),
                        install_hint: h.install_hint().into(),
                    },
                    models: h.models(),
                    efforts: h.efforts().to_vec(),
                    auth: h.auth_status(&self.env, &account),
                    supervision: HarnessSupervision {
                        confidence: signals.confidence(),
                        source: signals.summary,
                    },
                    transcript: crate::transcripts::Reader::for_harness(h.id()).is_some(),
                    account_env: h.account_env().map(Into::into),
                    key_env: h.key_env().map(Into::into),
                    host_token_env: h.host_token_env().map(Into::into),
                    host_token_command: h.host_token_command().map(Into::into),
                    consents: h
                        .consents()
                        .iter()
                        .map(|c| quark_systems::HarnessConsent {
                            id: c.id.clone(),
                            title: c.title.clone(),
                            given: false,
                            given_at: None,
                            has_text: c.text_near_bin.is_some(),
                        })
                        .collect(),
                }
            })
            .collect();
        *self.cache.lock().unwrap() = Some((Instant::now(), infos.clone()));
        infos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ids() {
        for ok in ["claude-sonnet-5", "openai/gpt-5.6", "sonnet[1m]", "x@y:1"] {
            assert!(model_id_ok(ok), "{ok}");
        }
        for bad in ["", "-rf", "a b", "a;b", "$(x)", &"m".repeat(200)] {
            assert!(!model_id_ok(bad), "{bad}");
        }
    }
}
