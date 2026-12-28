//! Accounts and pools per harness, with per-account quota (ADR-11).
//!
//! An account is a harness config directory (`CLAUDE_CONFIG_DIR`,
//! `CODEX_HOME` and equivalents). Every installed harness has a default
//! one, its usual login; harnesses with an account variable take more,
//! added through the API, and any account can be grouped into named pools. A dispatch profile (an [`AgentConfig`]) naming a pool
//! runs under one of the pool's accounts: the same one for the life of a
//! task (sticky), and the least busy one when a task or coordinator starts
//! (balanced).
//!
//! The daemon applies a choice where it starts an agent itself, a Project's
//! coordinator or a relaunched task, by setting the harness's account
//! variable on the engine call. Workers the coordinator starts inherit its
//! account through the engine.
//!
//! A harness whose logins cannot be moved to another directory but that
//! signs in with an API key (IBM Bob) takes key accounts instead: the key
//! is kept in the Keychain ([`crate::secrets`]) and reaches only the
//! worker's launch, as a reference the supervisor resolves.
//!
//! Quota comes from quarkd's own readers ([`quark_dispatch::local`]: Claude
//! Code, Codex, IBM Bob, Kiro CLI), one read per account with its config
//! directory (the daemon's own login for the default account), and changes
//! stream as `account.quota_changed`. Claude Code on macOS keeps each
//! login in its own Keychain item; should one want a prompt, background
//! reads give up on it and the account offers a grant
//! ([`Accounts::grant_keychain`]), a read that waits for the person.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use quark_dispatch::local::LocalReading;
use quark_systems::{
    Account, AccountAvailability, AccountChange, AccountChanged, AccountOwner, AccountQuota,
    AccountSource, AgentConfig, AuthState, CreateAccount, EventType, ProviderQuota, QuotaState,
    QuotaWindow, SecretPlace, UpdateAccount,
};
use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::credentials::{self, Credentials};
use crate::harness::{self, pool_name_ok, Harness, HarnessRegistry};
use crate::now_rfc3339;
use crate::secrets::SecretStore;
use crate::store::{
    default_account_id, AccountRow, AccountState, Store, StoreError, KEYCHAIN_PREFIX, TOKEN_ACCOUNT,
};

/// Longest account label.
const MAX_LABEL_CHARS: usize = 100;

/// Longest a single quota read may run.
const QUOTA_TIMEOUT: Duration = Duration::from_secs(60);

/// Longest quota failure detail kept, in characters.
const QUOTA_DETAIL_CHARS: usize = 300;

/// Longest API key accepted.
const MAX_KEY_CHARS: usize = 1024;

/// The Keychain service an account's API key is kept under.
pub fn key_service(account_id: &str) -> String {
    format!("quark/accounts/{account_id}")
}

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("{0}")]
    Invalid(String),
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Store(StoreError),
}

impl From<StoreError> for AccountError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound => AccountError::NotFound,
            StoreError::Conflict(m) => AccountError::Conflict(m),
            StoreError::Invalid(m) => AccountError::Invalid(m),
            e => AccountError::Store(e),
        }
    }
}

pub type Result<T> = std::result::Result<T, AccountError>;

/// What runs under a leased account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// A task's worker, by API task id.
    Task(String),
    /// A Project's coordinator, by Project id.
    Coordinator(String),
}

/// The account chosen for an agent start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub account_id: String,
    /// The harness's account variable and the account's directory; empty for
    /// the default account, which is the daemon's own environment.
    pub env: Vec<(String, String)>,
}

/// Reads one account's quota.
#[async_trait]
pub trait QuotaReader: Send + Sync {
    /// The provider's schema-5 report for the account whose config
    /// directory is `config_dir` (the daemon's own login for the `default`
    /// account, whose variable is left as it is, since setting it changes
    /// which Keychain item Claude Code uses).
    async fn read(
        &self,
        provider: &str,
        env_var: &str,
        config_dir: &Path,
        default: bool,
    ) -> std::result::Result<String, String>;

    /// [`Self::read`], waiting on a macOS Keychain prompt for the login's
    /// item instead of giving up on it. Once allowed ("Always Allow"),
    /// later reads of that item need no prompt.
    async fn grant(
        &self,
        provider: &str,
        env_var: &str,
        config_dir: &Path,
        default: bool,
    ) -> std::result::Result<String, String> {
        self.read(provider, env_var, config_dir, default).await
    }

    /// The report for an account that signs in with `key`.
    async fn read_key(&self, provider: &str, _key: &str) -> std::result::Result<String, String> {
        Err(format!("no per-key quota reading for {provider}"))
    }
}

/// quarkd's own quota readers, one per provider.
#[derive(Clone, Default)]
pub struct LocalReaders {
    pub readers: Vec<Arc<dyn LocalReading>>,
}

impl std::fmt::Debug for LocalReaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let readers: Vec<&str> = self.readers.iter().map(|r| r.provider()).collect();
        f.debug_struct("LocalReaders")
            .field("readers", &readers)
            .finish()
    }
}

impl LocalReaders {
    fn reader(&self, provider: &str) -> std::result::Result<&Arc<dyn LocalReading>, String> {
        self.readers
            .iter()
            .find(|r| r.provider() == provider)
            .ok_or_else(|| format!("Quark has no quota reader for {provider}"))
    }

    async fn run(
        &self,
        provider: &str,
        config_dir: &Path,
        default: bool,
        grant: bool,
    ) -> std::result::Result<String, String> {
        let r = self.reader(provider)?;
        let dir = (!default && !config_dir.as_os_str().is_empty()).then_some(config_dir);
        let read = tokio::time::timeout(QUOTA_TIMEOUT, r.read_account(dir, grant))
            .await
            .map_err(|_| {
                format!(
                    "the {provider} quota read timed out after {}s",
                    QUOTA_TIMEOUT.as_secs()
                )
            })?;
        read.map(|v| v.to_string())
            .ok_or_else(|| format!("{provider} has no quota reading for added accounts"))
    }
}

#[async_trait]
impl QuotaReader for LocalReaders {
    async fn read(
        &self,
        provider: &str,
        _env_var: &str,
        config_dir: &Path,
        default: bool,
    ) -> std::result::Result<String, String> {
        self.run(provider, config_dir, default, false).await
    }

    async fn grant(
        &self,
        provider: &str,
        _env_var: &str,
        config_dir: &Path,
        default: bool,
    ) -> std::result::Result<String, String> {
        self.run(provider, config_dir, default, true).await
    }

    async fn read_key(&self, provider: &str, key: &str) -> std::result::Result<String, String> {
        match self.reader(provider)?.read_with_key(key).await {
            Some(v) => Ok(v.to_string()),
            None => Err(format!("no per-key quota reading for {provider}")),
        }
    }
}

/// A quota reader for tests: canned output per config directory, and a log
/// of every read.
#[derive(Debug, Default)]
pub struct StubQuota {
    readings:
        std::sync::Mutex<std::collections::HashMap<PathBuf, std::result::Result<String, String>>>,
    calls: std::sync::Mutex<Vec<(String, String, PathBuf, bool)>>,
}

impl StubQuota {
    pub fn new() -> Self {
        Self::default()
    }

    /// What a read of `config_dir` returns: a schema-5 report, or a failure.
    pub fn set(&self, config_dir: impl Into<PathBuf>, out: std::result::Result<String, String>) {
        self.readings.lock().unwrap().insert(config_dir.into(), out);
    }

    /// Reads so far, as `(provider, variable, config_dir, default)`.
    pub fn calls(&self) -> Vec<(String, String, PathBuf, bool)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl QuotaReader for StubQuota {
    async fn read(
        &self,
        provider: &str,
        env_var: &str,
        config_dir: &Path,
        default: bool,
    ) -> std::result::Result<String, String> {
        self.calls.lock().unwrap().push((
            provider.into(),
            env_var.into(),
            config_dir.to_path_buf(),
            default,
        ));
        self.readings
            .lock()
            .unwrap()
            .get(config_dir)
            .cloned()
            .unwrap_or_else(|| Err("no reading".into()))
    }

    /// Set with `config_dir` `key:<key>`.
    async fn read_key(&self, provider: &str, key: &str) -> std::result::Result<String, String> {
        let dir = PathBuf::from(format!("key:{key}"));
        self.read(provider, "", &dir, false).await
    }
}

/// How far quota reads of one account have got: `next` numbers the
/// next read to start, `stored` the newest read stored so far.
#[derive(Default)]
struct QuotaOrder {
    next: u64,
    stored: u64,
}

/// Accounts, pools, leases and quota.
pub struct Accounts {
    store: Arc<Store>,
    harnesses: Arc<HarnessRegistry>,
    quota: Arc<dyn QuotaReader>,
    /// Where key accounts' keys are kept.
    secrets: Arc<dyn SecretStore>,
    /// Accounts' host tokens.
    credentials: Arc<Credentials>,
    /// Account variables the engine carries onto a launch.
    forwarded: &'static [&'static str],
    /// Serializes choices so two starts never pick the same idle account
    /// from stale counts.
    lease_lock: tokio::sync::Mutex<()>,
    /// Per-account ordering of quota reads, taken only to store a
    /// reading: each read is numbered when it starts, and a read whose
    /// number is older than the last one stored is dropped, so a slow
    /// background refresh cannot overwrite a newer reading.
    quota_order: tokio::sync::Mutex<std::collections::HashMap<String, QuotaOrder>>,
    /// A data plane's core: no one logs in here, so harnesses' own logins
    /// are not accounts (only a kept key makes one).
    on_core: bool,
    /// quarkd's home, where placeholder logins are written
    /// ([`crate::person_agents`]); `$QUARK_HOME` or `~/.quark` when unset.
    home: Option<PathBuf>,
}

impl Accounts {
    pub fn new(
        store: Arc<Store>,
        harnesses: Arc<HarnessRegistry>,
        quota: Arc<dyn QuotaReader>,
        forwarded: &'static [&'static str],
    ) -> Self {
        let secrets: Arc<dyn SecretStore> = Arc::new(crate::secrets::default_store());
        Self {
            credentials: Arc::new(Credentials::new(store.clone(), secrets.clone())),
            store,
            harnesses,
            quota,
            secrets,
            forwarded,
            lease_lock: tokio::sync::Mutex::new(()),
            quota_order: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            on_core: false,
            home: None,
        }
    }

    /// quarkd's home directory.
    pub fn with_home(mut self, home: &Path) -> Self {
        self.home = Some(home.to_path_buf());
        self
    }

    /// quarkd's home directory.
    pub fn home(&self) -> PathBuf {
        self.home
            .clone()
            .unwrap_or_else(crate::config::default_home)
    }

    /// Keep key accounts' keys in `secrets` instead of the Keychain.
    /// As a data plane's core: list no harness's own login as an account.
    pub fn on_core(mut self) -> Self {
        self.on_core = true;
        self
    }

    /// Whether this is a data plane's core.
    pub fn is_core(&self) -> bool {
        self.on_core
    }

    /// The token or key account `a` keeps here, to hand to its owner's
    /// account on Quark Cloud ([`crate::person_agents::move_kept`]). `None`
    /// for an account that keeps none.
    pub async fn kept_secret(&self, a: &Account) -> Result<Option<String>> {
        let service = if a.token {
            credentials::service(credentials::ACCOUNT, &a.id, credentials::HOST_TOKEN)
        } else if a.api_key && !a.default {
            key_service(&a.id)
        } else {
            return Ok(None);
        };
        self.secrets
            .get(&service)
            .await
            .map(Some)
            .map_err(|e| AccountError::Invalid(format!("could not read the kept sign-in: {e}")))
    }

    /// Makes token or key account `a` its owner's account sign-in in place
    /// ([`crate::person_agents::move_kept`]): what it keeps becomes
    /// `placeholder`, and it takes `label`. Its pools and running work stay.
    pub async fn keep_with_account(
        &self,
        a: &Account,
        placeholder: &str,
        label: &str,
    ) -> Result<Account> {
        let kept = if a.token {
            self.credentials
                .set(
                    credentials::ACCOUNT,
                    &a.id,
                    credentials::HOST_TOKEN,
                    placeholder,
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        } else {
            self.secrets.set(&key_service(&a.id), placeholder).await
        };
        kept.map_err(|e| {
            AccountError::Invalid(format!("could not replace the kept sign-in: {e}"))
        })?;
        self.update(
            &a.id,
            UpdateAccount {
                label: Some(label.into()),
                pools: None,
            },
        )
        .await
    }

    pub fn with_secrets(mut self, secrets: Arc<dyn SecretStore>) -> Self {
        self.credentials = Arc::new(Credentials::new(self.store.clone(), secrets.clone()));
        self.secrets = secrets;
        self
    }

    /// Account and Project credentials.
    pub fn credentials(&self) -> &Arc<Credentials> {
        &self.credentials
    }

    /// Keep accounts' host tokens with `credentials`, shared with the rest
    /// of quarkd.
    pub fn with_credentials(mut self, credentials: Arc<Credentials>) -> Self {
        self.credentials = credentials;
        self
    }

    /// Keeps `token` as account `id`'s host token: what its workers sign in
    /// with on worker hosts (`HarnessInfo.host_token_env`), where its config
    /// directory does not reach. Replaces an earlier one.
    pub async fn set_host_token(&self, id: &str, token: &str) -> Result<Account> {
        let account = self.get(id).await?;
        self.host_token_harness(&account)?;
        self.credentials
            .set(credentials::ACCOUNT, id, credentials::HOST_TOKEN, token)
            .await?;
        tracing::info!(account = %id, "kept a host token for the account");
        self.announce(id, AccountChange::Updated).await;
        self.get(id).await
    }

    /// Forgets account `id`'s host token.
    pub async fn clear_host_token(&self, id: &str) -> Result<Account> {
        let account = self.get(id).await?;
        self.host_token_harness(&account)?;
        self.credentials
            .clear(credentials::ACCOUNT, id, credentials::HOST_TOKEN)
            .await?;
        self.announce(id, AccountChange::Updated).await;
        self.get(id).await
    }

    fn host_token_harness(&self, account: &Account) -> Result<()> {
        let h = self
            .harnesses
            .get(&account.harness)
            .ok_or(AccountError::NotFound)?;
        if h.host_token_env().is_none() {
            return Err(AccountError::Invalid(format!(
                "{} takes no token for worker hosts",
                h.name()
            )));
        }
        Ok(())
    }

    /// Every account: per harness, its default account (when the harness is
    /// installed or has added accounts) and then the added ones, oldest
    /// first. A harness without an account variable has only its default.
    /// Whether `harness` is installed on this machine.
    pub async fn installed(&self, harness: &str) -> bool {
        self.harnesses
            .list(false)
            .await
            .iter()
            .any(|i| i.id == harness && i.install.installed)
    }

    pub async fn list(&self) -> Result<Vec<Account>> {
        let infos = self.harnesses.list(false).await;
        let store = self.store.clone();
        let (rows, pools, quotas, leases, kept, states, owners) =
            tokio::task::spawn_blocking(move || {
                Ok::<_, StoreError>((
                    store.account_rows()?,
                    store.account_pools()?,
                    store.account_quotas()?,
                    store.active_leases()?,
                    store.default_account_keys()?,
                    store.account_states()?,
                    store.account_owners()?,
                ))
            })
            .await
            .map_err(|e| AccountError::Store(StoreError::Invalid(e.to_string())))??;
        let host_tokens = self.credentials.host_tokens()?;

        let env = self.harnesses.env();
        let mut out = Vec::new();
        for h in self.harnesses.all() {
            let var = h.account_env();
            let installed = infos.iter().any(|i| i.id == h.id() && i.install.installed);
            let added: Vec<&AccountRow> = rows.iter().filter(|r| r.harness == h.id()).collect();
            if !installed && added.is_empty() {
                continue;
            }
            let quota_for = |id: &str| {
                quotas
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| match h.quota_provider() {
                        Some(_) => AccountQuota::empty(QuotaState::Pending, None),
                        None => AccountQuota::empty(
                            QuotaState::Unsupported,
                            Some(format!("Quark has no quota reading for {}", h.name())),
                        ),
                    })
            };
            let host_token = |id: &str| {
                h.host_token_env()
                    .and_then(|_| host_tokens.get(id).cloned())
            };
            let key_place = |id: &str| self.secrets.kept(&key_service(id)).map(|k| k.place);
            let default_id = default_account_id(h.id());
            // A kept key signs the default login in wherever quarkd runs.
            let keyed = h.key_env().is_some() && kept.contains(&default_id);
            let (health, launchable) = if keyed {
                (
                    kept_key_health(key_place(&default_id)),
                    account_env(h.as_ref(), &default_id, None, true, None)
                        .iter()
                        .all(|(v, _)| self.forwarded.contains(&v.as_str())),
                )
            } else {
                (h.auth_status(env, &harness::Account::default()), true)
            };
            let (enabled, availability, removing) = standing(&states, &leases, &default_id);
            let listed = !self.on_core || keyed;
            if listed {
                out.push(Account {
                    host_token: host_token(&default_id),
                    enabled,
                    availability,
                    removing,
                    health,
                    key_kept_in: keyed.then(|| key_place(&default_id)).flatten(),
                    quota: quota_for(&default_id),
                    pools: pools.get(&default_id).cloned().unwrap_or_default(),
                    active_tasks: leases.get(&default_id).copied().unwrap_or(0),
                    id: default_id,
                    harness: h.id().into(),
                    label: "Default".into(),
                    identity: (!keyed)
                        .then(|| h.default_config_dir(env))
                        .flatten()
                        .and_then(|d| {
                            // Without a moved directory, Claude Code keeps its
                            // settings beside it, in the home folder.
                            let home = d.parent().zip(d.file_name()).map(|(p, n)| {
                                let mut n = n.to_os_string();
                                n.push(".json");
                                p.join(n)
                            });
                            crate::login_identity::of_login(h.id(), &d, home.as_deref())
                        }),
                    config_dir: h.default_config_dir(env).map(|d| d.display().to_string()),
                    api_key: keyed,
                    team_id: None,
                    default: true,
                    launchable,
                    created_at: None,
                    token: false,
                    owner: None,
                    source: (self.on_core && keyed).then_some(AccountSource::Runtime),
                });
            }
            for r in added {
                let keyed = r.key_service().is_some();
                let (config_dir, health, launchable) = if r.is_token() {
                    (
                        None,
                        token_health(host_token(&r.id).is_some()),
                        h.host_token_env().is_some_and(|v| {
                            self.forwarded.contains(
                                &format!("{}{v}", quark_supervisor::secrets::PREFIX).as_str(),
                            )
                        }),
                    )
                } else if keyed {
                    (
                        None,
                        kept_key_health(key_place(&r.id)),
                        account_env(h.as_ref(), &r.id, None, true, r.team_id.as_deref())
                            .iter()
                            .all(|(v, _)| self.forwarded.contains(&v.as_str())),
                    )
                } else if crate::person_agents::is_kiro_sso_dir(Path::new(&r.config_dir)) {
                    (
                        Some(r.config_dir.clone()),
                        quark_systems::HarnessAuth {
                            state: AuthState::Configured,
                            detail: "signs in with its owner's Builder ID".into(),
                        },
                        self.forwarded
                            .contains(&crate::person_agents::KIRO_LOGIN_ENV),
                    )
                } else {
                    let account = harness::Account {
                        config_dir: Some(PathBuf::from(&r.config_dir)),
                    };
                    (
                        Some(r.config_dir.clone()),
                        h.auth_status(env, &account),
                        var.is_some_and(|v| self.forwarded.contains(&v)),
                    )
                };
                let (enabled, availability, removing) = standing(&states, &leases, &r.id);
                let owner = owners.get(&r.id).cloned();
                let identity = config_dir
                    .as_deref()
                    .and_then(|d| crate::login_identity::of_login(h.id(), Path::new(d), None));
                let kept_by = kept_by(&r.label);
                out.push(Account {
                    enabled,
                    availability,
                    removing,
                    id: r.id.clone(),
                    harness: r.harness.clone(),
                    label: kept_by.map_or_else(
                        || r.label.clone(),
                        |by| kept_label(by, h.name(), owner.as_ref()),
                    ),
                    config_dir,
                    api_key: keyed,
                    key_kept_in: keyed.then(|| key_place(&r.id)).flatten(),
                    team_id: r.team_id.clone(),
                    default: false,
                    pools: pools.get(&r.id).cloned().unwrap_or_default(),
                    health,
                    quota: quota_for(&r.id),
                    active_tasks: leases.get(&r.id).copied().unwrap_or(0),
                    launchable,
                    created_at: Some(r.created_at.clone()),
                    host_token: host_token(&r.id),
                    token: r.is_token(),
                    identity,
                    owner,
                    source: kept_by.or_else(|| {
                        (self.on_core && (keyed || r.is_token())).then_some(AccountSource::Runtime)
                    }),
                });
            }
        }
        Ok(out)
    }

    /// This Quark's own Quark Cloud issuer, when set at start.
    pub fn own_issuer(&self) -> Option<String> {
        self.store.own_issuer()
    }

    /// Who owns the Project that work in `project`, or `task`'s Project, is
    /// for ([`usable`]).
    async fn work_owner(
        &self,
        project: Option<&str>,
        task: Option<&str>,
    ) -> Result<Option<crate::store::WorkOwner>> {
        let (store, p, t) = (
            self.store.clone(),
            project.map(str::to_string),
            task.map(str::to_string),
        );
        blocking(move || store.work_owner(p.as_deref(), t.as_deref())).await
    }

    /// Make the person who added an account its owner (on a Quark Cluster).
    pub async fn set_owner(&self, id: &str, owner: quark_systems::AccountOwner) -> Result<Account> {
        let (store, i) = (self.store.clone(), id.to_string());
        blocking(move || store.set_account_owner(&i, &owner)).await?;
        self.get(id).await
    }

    pub async fn get(&self, id: &str) -> Result<Account> {
        self.list()
            .await?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or(AccountError::NotFound)
    }

    /// Adds an account for a harness that supports more than one.
    pub async fn create(&self, input: CreateAccount) -> Result<Account> {
        let h = self
            .harnesses
            .get(input.harness.trim())
            .ok_or_else(|| AccountError::Invalid(format!("unknown harness `{}`", input.harness)))?
            .clone();
        if let Some(key) = input.api_key.as_deref() {
            return self.create_key(h.as_ref(), key, &input).await;
        }
        if let Some(token) = input.token.as_deref() {
            return self.create_token(h.as_ref(), token, &input).await;
        }
        // Kiro's placeholder Builder ID login has a directory of its own,
        // though Kiro reads its one login from the home folder
        // ([`crate::person_agents::KIRO_LOGIN_ENV`]).
        let kiro_login = h.id() == "kiro"
            && crate::person_agents::is_kiro_sso_dir(Path::new(input.config_dir.trim()));
        if h.account_env().is_none() && !kiro_login {
            return Err(AccountError::Invalid(match h.key_env() {
                Some(_) => format!(
                    "{} accounts beyond the default are API keys: give api_key, not config_dir",
                    h.name()
                ),
                None => format!("{} supports only its default account", h.name()),
            }));
        }
        let dir = config_dir(&input.config_dir)?;
        if h.default_config_dir(self.harnesses.env()).as_deref() == Some(Path::new(&dir)) {
            return Err(AccountError::Conflict(format!(
                "{dir} is {}'s default account",
                h.name()
            )));
        }
        let label = match input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            Some(l) => label(l)?,
            None => Path::new(&dir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.clone()),
        };
        let pools = pools(&input.pools)?;
        let row = AccountRow {
            id: format!("acc_{}", uuid::Uuid::now_v7().simple()),
            harness: h.id().into(),
            label,
            config_dir: dir,
            created_at: now_rfc3339(),
            team_id: None,
        };
        let (store, r) = (self.store.clone(), row.clone());
        blocking(move || store.insert_account(&r, &pools)).await?;
        self.announce(&row.id, AccountChange::Created).await;
        self.get(&row.id).await
    }

    /// Adds a token account: it signs in with `token` (the harness's
    /// `host_token_command` makes one) on this machine and on worker hosts
    /// alike, and has no config directory. A cloud data plane's core, where
    /// no one logs in, has only these.
    async fn create_token(
        &self,
        h: &dyn Harness,
        token: &str,
        input: &CreateAccount,
    ) -> Result<Account> {
        if h.host_token_env().is_none() {
            return Err(AccountError::Invalid(format!(
                "{} takes no sign-in token",
                h.name()
            )));
        }
        if !input.config_dir.trim().is_empty() {
            return Err(AccountError::Invalid(
                "give either token or config_dir, not both".into(),
            ));
        }
        let token = api_key(token).map_err(|_| {
            AccountError::Invalid("token must be one word: no spaces, quotes or backslashes".into())
        })?;
        let id = format!("acc_{}", uuid::Uuid::now_v7().simple());
        let label = match input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            Some(l) => label(l)?,
            None => format!("{} token", h.name()),
        };
        let pools = pools(&input.pools)?;
        let row = AccountRow {
            id: id.clone(),
            harness: h.id().into(),
            label,
            config_dir: TOKEN_ACCOUNT.into(),
            created_at: now_rfc3339(),
            team_id: None,
        };
        let (store, r) = (self.store.clone(), row.clone());
        blocking(move || store.insert_account(&r, &pools)).await?;
        if let Err(e) = self
            .credentials
            .set(credentials::ACCOUNT, &id, credentials::HOST_TOKEN, &token)
            .await
        {
            let (store, i) = (self.store.clone(), id.clone());
            let _ = blocking(move || store.delete_account(&i)).await;
            return Err(AccountError::Invalid(format!(
                "could not keep the token: {e}"
            )));
        }
        tracing::info!(account = %id, "added a token account");
        self.announce(&id, AccountChange::Created).await;
        self.get(&id).await
    }

    /// Adds an account that signs in with `key`, kept in the Keychain.
    async fn create_key(
        &self,
        h: &dyn Harness,
        key: &str,
        input: &CreateAccount,
    ) -> Result<Account> {
        if h.key_env().is_none() {
            return Err(AccountError::Invalid(format!(
                "{} accounts are config directories, not API keys",
                h.name()
            )));
        }
        if !input.config_dir.trim().is_empty() {
            return Err(AccountError::Invalid(
                "give either api_key or config_dir, not both".into(),
            ));
        }
        let key = api_key(key)?;
        let team_id = match input.team_id.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => {
                if h.team_env().is_none() {
                    return Err(AccountError::Invalid(format!(
                        "{} keys have no team",
                        h.name()
                    )));
                }
                Some(team(t)?)
            }
            _ => None,
        };
        let id = format!("acc_{}", uuid::Uuid::now_v7().simple());
        let label = match input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            Some(l) => label(l)?,
            None => {
                let tail: String = key
                    .chars()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                format!("API key …{tail}")
            }
        };
        let pools = pools(&input.pools)?;
        let service = key_service(&id);
        self.secrets
            .set(&service, &key)
            .await
            .map_err(|e| AccountError::Invalid(format!("could not keep the key: {e}")))?;
        let row = AccountRow {
            id: id.clone(),
            harness: h.id().into(),
            label,
            config_dir: format!("{KEYCHAIN_PREFIX}{service}"),
            created_at: now_rfc3339(),
            team_id,
        };
        let (store, r) = (self.store.clone(), row.clone());
        if let Err(e) = blocking(move || store.insert_account(&r, &pools)).await {
            let _ = self.secrets.delete(&service).await;
            return Err(e);
        }
        self.announce(&id, AccountChange::Created).await;
        self.get(&id).await
    }

    /// Keeps `key` in the Keychain as default account `id`'s API key, so
    /// its launches and quota reads sign in with it rather than with
    /// whatever quarkd's own environment has (a quarkd launchd starts has
    /// no shell profile). Replaces an earlier kept key.
    pub async fn set_default_key(&self, id: &str, key: &str) -> Result<Account> {
        let account = self.get(id).await?;
        let h = self.default_key_harness(&account)?;
        let key = api_key(key)?;
        self.secrets
            .set(&key_service(id), &key)
            .await
            .map_err(|e| AccountError::Invalid(format!("could not keep the key: {e}")))?;
        let (store, id2, at) = (self.store.clone(), id.to_string(), now_rfc3339());
        blocking(move || store.set_default_account_key(&id2, true, &at)).await?;
        tracing::info!(account = %id, harness = %h, "kept an API key for the default account");
        self.announce(id, AccountChange::Updated).await;
        self.get(id).await
    }

    /// Forgets default account `id`'s kept key: it signs in from quarkd's
    /// environment again. Returns only whether the key was really
    /// removed from where it is kept: a failed deletion leaves the
    /// value behind, and the caller must be able to tell. The caller
    /// reads the account again afterwards, so the response reflects
    /// the cleared key (and, on a core where the account then stops
    /// being listed, the outcome is still known).
    pub async fn clear_default_key(&self, id: &str) -> Result<bool> {
        let account = self.get(id).await?;
        self.default_key_harness(&account)?;
        let (store, id2, at) = (self.store.clone(), id.to_string(), now_rfc3339());
        blocking(move || store.set_default_account_key(&id2, false, &at)).await?;
        let removed = match self.secrets.delete(&key_service(id)).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(account = %id, error = %e, "could not remove the account's key from where it is kept");
                false
            }
        };
        self.announce(id, AccountChange::Updated).await;
        Ok(removed)
    }

    /// The harness of a default account that can keep a key.
    fn default_key_harness(&self, account: &Account) -> Result<String> {
        if !account.default {
            return Err(AccountError::Invalid(
                "only a default account takes a kept key; an added key account is its key".into(),
            ));
        }
        let h = self
            .harnesses
            .get(&account.harness)
            .ok_or(AccountError::NotFound)?;
        if h.key_env().is_none() {
            return Err(AccountError::Invalid(format!(
                "{} does not sign in with an API key",
                h.name()
            )));
        }
        Ok(h.id().to_string())
    }

    /// Renames an added account or replaces any account's pools.
    pub async fn update(&self, id: &str, input: UpdateAccount) -> Result<Account> {
        let account = self.get(id).await?;
        let label = match input.label.as_deref() {
            Some(_) if account.default => {
                return Err(AccountError::Invalid(
                    "a default account's label cannot change".into(),
                ))
            }
            Some(_) if account.source.is_some_and(|s| s != AccountSource::Runtime) => {
                return Err(AccountError::Invalid(
                    "a sign-in kept with your Quark Cloud account or your org is named for its agent and owner; its label cannot change".into(),
                ))
            }
            Some(l) => Some(label(l.trim())?),
            None => None,
        };
        let pools = input.pools.as_deref().map(pools).transpose()?;
        let (store, id2) = (self.store.clone(), id.to_string());
        blocking(move || store.update_account(&id2, label.as_deref(), pools.as_deref())).await?;
        self.announce(id, AccountChange::Updated).await;
        self.get(id).await
    }

    /// Removes an added account. Default accounts stay. Returns one
    /// `(kind, removed)` pair per secret that was kept.
    pub async fn delete(&self, id: &str) -> Result<Vec<(String, bool)>> {
        let account = self.get(id).await?;
        if account.default {
            return Err(AccountError::Conflict(
                "a harness's default account cannot be removed".into(),
            ));
        }
        let (store, id2) = (self.store.clone(), id.to_string());
        blocking(move || store.delete_account(&id2)).await?;
        let forgotten = self.forget_key(&account).await;
        self.forget_quota_order(id).await;
        self.announce(id, AccountChange::Removed).await;
        Ok(forgotten)
    }

    /// Enables an account for Quark again, calling off a pending removal.
    pub async fn enable(&self, id: &str) -> Result<Account> {
        self.get(id).await?;
        let (store, id2) = (self.store.clone(), id.to_string());
        blocking(move || store.set_account_enabled(&id2, true, &now_rfc3339())).await?;
        self.announce(id, AccountChange::Enabled).await;
        self.get(id).await
    }

    /// Disables an account for Quark: nothing new starts under it from now
    /// on, in any Project; work already running under it carries on.
    pub async fn disable(&self, id: &str) -> Result<Account> {
        self.get(id).await?;
        let (store, id2) = (self.store.clone(), id.to_string());
        blocking(move || store.set_account_enabled(&id2, false, &now_rfc3339())).await?;
        self.announce(id, AccountChange::Disabled).await;
        self.get(id).await
    }

    /// Disables an added account and removes it once nothing runs under it.
    /// Returns whether it is gone already, and when it is, one
    /// `(kind, removed)` pair per secret that was kept.
    pub async fn remove_when_idle(&self, id: &str) -> Result<(bool, Vec<(String, bool)>)> {
        let account = self.get(id).await?;
        if account.default {
            return Err(AccountError::Conflict(
                "a harness's default account cannot be removed; disable it instead".into(),
            ));
        }
        let (store, id2) = (self.store.clone(), id.to_string());
        let removed =
            blocking(move || store.remove_account_when_idle(&id2, &now_rfc3339())).await?;
        let forgotten = if removed {
            let forgotten = self.forget_key(&account).await;
            self.forget_quota_order(id).await;
            forgotten
        } else {
            Vec::new()
        };
        let change = if removed {
            AccountChange::Removed
        } else {
            AccountChange::Removing
        };
        self.announce(id, change).await;
        Ok((removed, forgotten))
    }

    /// Removes the accounts waiting on their work whose work has finished.
    pub async fn finish_removals(&self) -> Result<Vec<String>> {
        let rows = {
            let store = self.store.clone();
            blocking(move || store.account_rows()).await?
        };
        let store = self.store.clone();
        let done = blocking(move || store.finish_removals()).await?;
        for id in &done {
            tracing::info!(account = %id, "removed the account now that its work finished");
            // No person is known here: the removal was requested
            // earlier, and this cleanup runs on its own. Record what
            // was really removed, and what was left behind.
            self.forget_quota_order(id).await;
            self.announce(id, AccountChange::Removed).await;
            let mut outcomes: Vec<(String, bool)> = self
                .credentials
                .forget_owner(credentials::ACCOUNT, id)
                .await;
            if let Some(r) = rows
                .iter()
                .find(|r| &r.id == id && r.key_service().is_some())
            {
                let removed = match self.secrets.delete(&key_service(&r.id)).await {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!(account = %id, error = %e, "could not remove the account's key from where it is kept");
                        false
                    }
                };
                outcomes.push(("account_key".into(), removed));
            }
            for (kind, removed) in outcomes {
                let kind = if kind == credentials::HOST_TOKEN {
                    "account_host_token"
                } else {
                    "account_key"
                };
                let mut entry =
                    crate::store::AuditEntry::new(format!("{kind}.delete"), kind, id.clone())
                        .with_result(if removed {
                            crate::store::AuditResult::Done
                        } else {
                            crate::store::AuditResult::Failed
                        });
                entry.actor_kind = crate::store::AuditActorKind::Unknown;
                if let Err(e) = self.store.record_audit(&entry) {
                    tracing::error!(kind, project = "", error = %e, "could not record who changed a secret");
                }
            }
        }
        Ok(done)
    }

    /// Tells clients that account `id` changed (`account.changed`), so
    /// lists such as the menu bar's read the accounts again. A failure is
    /// only logged: the change itself stands.
    async fn announce(&self, id: &str, change: AccountChange) {
        let store = self.store.clone();
        let payload = AccountChanged {
            account_id: id.to_string(),
            change,
        };
        let res = blocking(move || {
            store.emit(
                None,
                EventType::AccountChanged,
                serde_json::to_value(payload).map_err(StoreError::from)?,
            )
        })
        .await;
        if let Err(e) = res {
            tracing::warn!(account = %id, error = %e, "could not record account.changed");
        }
    }

    /// Forgets an account's secrets as it goes away. Returns one
    /// `(kind, removed)` pair per secret that was kept, so a caller can
    /// tell what really went.
    async fn forget_key(&self, account: &Account) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = self
            .credentials
            .forget_owner(credentials::ACCOUNT, &account.id)
            .await;
        if account.api_key && !account.default {
            let removed = match self.secrets.delete(&key_service(&account.id)).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(account = %account.id, error = %e, "could not remove the account's key from where it is kept");
                    false
                }
            };
            out.push(("account_key".into(), removed));
        }
        out
    }

    /// Chooses the account `holder` starts under with `config` and records
    /// it. Sticky: the holder keeps its account while it is still a launchable
    /// account of the harness and, when `config` names a pool, in that pool.
    /// Balanced: otherwise the pool's ready account with the fewest running
    /// tasks wins, then the one with the most quota left, then the oldest.
    /// Without a pool, the default account. `None` for a harness without
    /// accounts.
    pub async fn lease(&self, holder: &Holder, config: &AgentConfig) -> Result<Option<Lease>> {
        let _guard = self.lease_lock.lock().await;
        let Some(h) = self.harnesses.resolve(&config.harness).cloned() else {
            return Ok(None);
        };
        let owner = match holder {
            Holder::Task(t) => self.work_owner(None, Some(t)).await?,
            Holder::Coordinator(p) => self.work_owner(Some(p), None).await?,
        };
        let accounts: Vec<Account> = self
            .list()
            .await?
            .into_iter()
            .filter(|a| {
                a.harness == h.id() && usable(a, owner.as_ref(), self.store.own_issuer().as_deref())
            })
            .collect();
        let pool = config.pool.as_deref();
        let in_pool = |a: &Account| pool.is_none_or(|p| a.pools.iter().any(|x| x == p));

        let (store, who) = (self.store.clone(), holder.clone());
        let current = blocking(move || match &who {
            Holder::Task(id) => store.task_account(id),
            Holder::Coordinator(id) => store.coordinator_account(id),
        })
        .await?;
        let sticky = current.and_then(|c| {
            accounts
                .iter()
                .find(|a| a.id == c && a.launchable && a.enabled && in_pool(a))
                .cloned()
        });

        // Of the owner's own, the sign-in kept with their account on Quark
        // Cloud goes before one still kept in the runtime.
        let with_account = |a: &&Account| a.source == Some(AccountSource::Account);
        let own = least_busy(
            accounts
                .iter()
                .filter(|a| owns(a, owner.as_ref(), self.store.own_issuer().as_deref()) && ready(a))
                .filter(with_account),
        )
        .or_else(|| {
            least_busy(accounts.iter().filter(|a| {
                owns(a, owner.as_ref(), self.store.own_issuer().as_deref()) && ready(a)
            }))
        });
        let chosen = match (sticky, pool) {
            (Some(a), _) => a.id.clone(),
            // The work's owner signs in as themselves: their own ready sign-in
            // goes before any account the Cluster or machine has.
            (None, None) if own.is_some() => own.map(|a| a.id.clone()).unwrap_or_default(),
            (None, None) => {
                let id = default_account_id(h.id());
                // A token account, or the org's agent on a Quark Cluster, is there
                // to sign agents in: where the default login isn't known to be
                // signed in (a cloud core, where no one logs in), a ready one
                // goes first.
                let signed_in = accounts
                    .iter()
                    .any(|a| a.id == id && a.health.state == AuthState::Configured);
                let token = least_busy(
                    accounts
                        .iter()
                        .filter(|a| (a.token || crate::org_agents::provided(a)) && ready(a)),
                );
                if let (false, Some(a)) = (signed_in, token) {
                    a.id.clone()
                } else if accounts.iter().any(|a| a.id == id && !a.enabled) {
                    return Err(AccountError::Conflict(format!(
                        "{}'s default account is disabled in Quark: name a pool with an enabled account, or enable it",
                        h.name()
                    )));
                } else {
                    id
                }
            }
            (None, Some(pool)) => {
                let members: Vec<&Account> = accounts.iter().filter(|a| in_pool(a)).collect();
                if members.is_empty() {
                    return Err(AccountError::Invalid(format!(
                        "pool `{pool}` has no {} accounts",
                        h.name()
                    )));
                }
                if !members.iter().any(|a| a.enabled) {
                    return Err(AccountError::Conflict(format!(
                        "every {} account in pool `{pool}` is disabled in Quark",
                        h.name()
                    )));
                }
                let ready = least_busy(members.iter().copied().filter(|a| ready(a)));
                let Some(a) = ready else {
                    return Err(AccountError::Conflict(format!(
                        "no account in pool `{pool}` is ready: each is logged out, out of quota, or one the engine cannot launch {} under yet",
                        h.name()
                    )));
                };
                a.id.clone()
            }
        };

        let env = accounts
            .iter()
            .find(|a| a.id == chosen)
            .map(|a| env_of(h.as_ref(), a))
            .unwrap_or_default();
        let (store, who, id) = (self.store.clone(), holder.clone(), chosen.clone());
        blocking(move || match &who {
            Holder::Task(t) => store.set_task_account(t, Some(&id)),
            Holder::Coordinator(p) => store.set_coordinator_account(p, Some(&id)),
        })
        .await?;
        Ok(Some(Lease {
            account_id: chosen,
            env,
        }))
    }

    /// The environment a Project's coordinator starts with: `lease_env` (its
    /// own account's), plus the API key Quark keeps for every other harness
    /// that signs in with one (the default account's, else the first key
    /// account's), so the CLIs workers run, such as `kiro-cli`, are signed
    /// in in the coordinator's shell too. Secret references are read from
    /// the store here, since a coordinator's window is not started by the
    /// supervisor; a key that cannot be read is left out, with a warning.
    pub async fn coordinator_env(
        &self,
        lease_env: Vec<(String, String)>,
    ) -> Result<Vec<(String, String)>> {
        use quark_supervisor::secrets::PREFIX;
        let accounts = self.list().await?;
        let mut env = lease_env;
        for h in self.harnesses.all() {
            let Some(key_env) = h.key_env() else {
                continue;
            };
            let secret_var = format!("{PREFIX}{key_env}");
            if env.iter().any(|(k, _)| k == key_env || *k == secret_var) {
                continue;
            }
            if let Some(a) = accounts.iter().find(|a| a.harness == h.id() && a.api_key) {
                env.extend(env_of(h.as_ref(), a));
            }
        }
        let mut out = Vec::with_capacity(env.len());
        for (k, v) in env {
            // The coordinator runs here: references for worker hosts are not its.
            if k.starts_with(quark_supervisor::secrets::HOST_PREFIX) {
                continue;
            }
            if !k.starts_with(PREFIX) {
                out.push((k, v));
                continue;
            }
            let one = std::collections::BTreeMap::from([(k.clone(), v)]);
            match quark_supervisor::secrets::resolve(one, Some(self.secrets.as_ref())).await {
                Ok(resolved) => out.extend(resolved),
                Err(e) => {
                    tracing::warn!(var = %k, error = %e, "the coordinator starts without a kept key")
                }
            }
        }
        Ok(out)
    }

    /// The enabled accounts of `harness` a model catalog is read as, each
    /// with the environment that signs in as it (secrets read here). An
    /// account whose key cannot be read is left out, with a warning.
    pub async fn model_accounts(&self, harness: &str) -> Result<Vec<crate::harness::ModelAccount>> {
        use quark_supervisor::secrets::{HOST_PREFIX, PREFIX};
        let Some(h) = self.harnesses.resolve(harness).cloned() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for a in self.list().await? {
            if a.harness != h.id() || !a.enabled {
                continue;
            }
            let env: std::collections::BTreeMap<String, String> = env_of(h.as_ref(), &a)
                .into_iter()
                .filter(|(k, _)| !k.starts_with(HOST_PREFIX))
                .collect();
            let needs_secret = env.keys().any(|k| k.starts_with(PREFIX));
            match quark_supervisor::secrets::resolve(
                env,
                needs_secret.then_some(self.secrets.as_ref() as _),
            )
            .await
            {
                Ok(env) => out.push(crate::harness::ModelAccount {
                    label: a.label,
                    env: env.into_iter().collect(),
                }),
                Err(e) => {
                    tracing::warn!(account = %a.id, error = %e, "listing models without this account")
                }
            }
        }
        Ok(out)
    }

    /// The accounts of `harness` (its id or engine name) as native dispatch
    /// chooses among them, default first. Empty for a harness without
    /// accounts listed. Nothing is leased.
    pub async fn pool_accounts(
        &self,
        harness: &str,
        project: Option<&str>,
    ) -> Result<Vec<quark_dispatch::PoolAccount>> {
        let Some(h) = self.harnesses.resolve(harness).cloned() else {
            return Ok(Vec::new());
        };
        let owner = self.work_owner(project, None).await?;
        Ok(self
            .list()
            .await?
            .into_iter()
            .filter(|a| {
                a.harness == h.id() && usable(a, owner.as_ref(), self.store.own_issuer().as_deref())
            })
            .map(|a| quark_dispatch::PoolAccount {
                own: owns(&a, owner.as_ref(), self.store.own_issuer().as_deref()),
                ready: ready(&a),
                disabled: !a.enabled,
                env: env_of(h.as_ref(), &a).into_iter().collect(),
                id: a.id,
                default: a.default,
                pools: a.pools,
                launchable: a.launchable,
                remaining_percent: a.quota.remaining_percent,
                active_tasks: a.active_tasks,
                token: a.token,
                signed_in: a.health.state == AuthState::Configured,
            })
            .collect())
    }

    /// The environment a launch under account `id` starts with, as a lease
    /// of it gives.
    pub async fn env_for(&self, id: &str) -> Result<Vec<(String, String)>> {
        let a = self.get(id).await?;
        let h = self
            .harnesses
            .get(&a.harness)
            .ok_or(AccountError::NotFound)?
            .clone();
        Ok(env_of(h.as_ref(), &a))
    }

    /// The account a task's worker moves to after its own reported a rate
    /// limit: the least busy ready account of `harness` in `pool`, or, with
    /// no pool named, in any pool the task's account is in. The task's own
    /// account and those in `exclude` are passed over. `None` when no such
    /// account is left. Nothing is recorded; see
    /// [`Store::record_failover`].
    pub async fn next_account(
        &self,
        task_id: &str,
        harness: &str,
        pool: Option<&str>,
        exclude: &[String],
    ) -> Result<Option<Lease>> {
        let _guard = self.lease_lock.lock().await;
        let Some(h) = self.harnesses.resolve(harness).cloned() else {
            return Ok(None);
        };
        if !h.multi_account() {
            return Ok(None);
        }
        let owner = self.work_owner(None, Some(task_id)).await?;
        let accounts: Vec<Account> = self
            .list()
            .await?
            .into_iter()
            .filter(|a| {
                a.harness == h.id() && usable(a, owner.as_ref(), self.store.own_issuer().as_deref())
            })
            .collect();
        let (store, id) = (self.store.clone(), task_id.to_string());
        let current = blocking(move || store.task_account(&id))
            .await?
            .unwrap_or_else(|| default_account_id(h.id()));
        let pools: Vec<String> = match pool {
            Some(p) => vec![p.to_string()],
            None => accounts
                .iter()
                .find(|a| a.id == current)
                .map(|a| a.pools.clone())
                .unwrap_or_default(),
        };
        let next = least_busy(accounts.iter().filter(|a| {
            a.id != current
                && !exclude.contains(&a.id)
                && a.pools.iter().any(|p| pools.contains(p))
                && ready(a)
        }));
        Ok(next.map(|a| Lease {
            account_id: a.id.clone(),
            env: env_of(h.as_ref(), a),
        }))
    }

    /// Reads quota for every account of a harness with a quota provider, or
    /// only `only`, one read per account, and stores each reading. Changed readings stream as `account.quota_changed`.
    pub async fn refresh_quota(&self, only: Option<&str>) -> Result<()> {
        self.read_quota(only, false).await
    }

    /// Reads `id`'s quota waiting on a Keychain prompt for its login, so
    /// later reads can use it, and returns the account with that reading.
    pub async fn grant_keychain(&self, id: &str) -> Result<Account> {
        let account = self.get(id).await?;
        if account.api_key {
            return Err(AccountError::Invalid(
                "a key account's quota needs no Keychain grant".into(),
            ));
        }
        self.read_quota(Some(id), true).await?;
        self.get(id).await
    }

    /// Drops `id`'s quota-order entry, when an account is removed.
    async fn forget_quota_order(&self, id: &str) {
        self.quota_order.lock().await.remove(id);
    }

    async fn read_quota(&self, only: Option<&str>, grant: bool) -> Result<()> {
        // Accounts are read side by side: one slow reader (Kiro's /usage
        // with an API key takes tens of seconds) must not hold up the rest,
        // nor an API call waiting on all of them. Reads of one account
        // also run side by side; only their stores are ordered, in
        // `read_account_quota`.
        let reads = self
            .list()
            .await?
            .into_iter()
            .filter(|a| only.is_none_or(|id| id == a.id))
            // Quark leaves a disabled login alone (a read can prompt).
            .filter(|a| only.is_some() || a.availability != AccountAvailability::Disabled)
            .map(|a| self.read_account_quota(a, grant));
        for r in futures_util::future::join_all(reads).await {
            r?;
        }
        Ok(())
    }

    async fn read_account_quota(&self, account: Account, grant: bool) -> Result<()> {
        let Some(h) = self.harnesses.get(&account.harness).cloned() else {
            return Ok(());
        };
        let Some(provider) = h.quota_provider() else {
            return Ok(());
        };
        // Number this read before taking the account's key or login, so
        // a read that starts later is always newer than this one, even
        // if it finishes first.
        let seq = {
            let mut orders = self.quota_order.lock().await;
            let order = orders.entry(account.id.clone()).or_default();
            order.next += 1;
            order.next
        };
        let var = h.account_env().unwrap_or_default();
        // A single-account harness's login is wherever the harness
        // keeps it, with or without a directory Quark knows.
        let dir = match (&account.config_dir, var.is_empty()) {
            (None, true) => Some(String::new()),
            (dir, _) => dir.clone(),
        };
        let quota = if account.token {
            match self.kept_secret(&account).await {
                Ok(Some(token)) => match self.quota.read_key(provider, &token).await {
                    Ok(json) => parse_quota(provider, &json),
                    Err(detail) => AccountQuota::empty(QuotaState::Unsupported, Some(detail)),
                },
                Ok(None) => AccountQuota::empty(
                    QuotaState::Error,
                    Some("no token is kept for the account".into()),
                ),
                Err(e) => AccountQuota::empty(QuotaState::Error, Some(e.to_string())),
            }
        } else if account.api_key {
            match self.secrets.get(&key_service(&account.id)).await {
                Ok(key) => match self.quota.read_key(provider, &key).await {
                    Ok(json) => parse_quota(provider, &json),
                    Err(detail) => AccountQuota::empty(QuotaState::Error, Some(detail)),
                },
                Err(e) => AccountQuota::empty(QuotaState::Error, Some(e)),
            }
        } else {
            match &dir {
                None => AccountQuota::empty(
                    QuotaState::Error,
                    Some("the account has no config directory".into()),
                ),
                Some(dir) => {
                    let path = Path::new(dir);
                    let read = if grant {
                        self.quota.grant(provider, var, path, account.default).await
                    } else {
                        self.quota.read(provider, var, path, account.default).await
                    };
                    match read {
                        Ok(json) => parse_quota(provider, &json),
                        Err(detail) => AccountQuota::empty(QuotaState::Error, Some(detail)),
                    }
                }
            }
        };
        let quota = AccountQuota {
            checked_at: Some(now_rfc3339()),
            ..quota
        };
        // Store under the short lock, only if no read that started
        // later has already stored one. `keep_last_reading`
        // takes the quota stored now, not the one from when this read
        // began, so a failed read keeps the newest reading, not an
        // older one this read overtook.
        let mut orders = self.quota_order.lock().await;
        if orders.get(&account.id).is_some_and(|o| o.stored > seq) {
            return Ok(());
        }
        let (store, id, harness, is_default) = (
            self.store.clone(),
            account.id.clone(),
            account.harness.clone(),
            account.default,
        );
        let (exists, current) = {
            let (store, id) = (store.clone(), id.clone());
            blocking(move || {
                let exists = match is_default {
                    true => true,
                    false => match store.account_row(&id) {
                        Ok(_) => true,
                        Err(StoreError::NotFound) => false,
                        Err(e) => return Err(e),
                    },
                };
                Ok::<_, StoreError>((exists, store.account_quota(&id)?))
            })
            .await?
        };
        if !exists {
            // Removed while this read ran: not an error, and its order
            // entry goes with it.
            orders.remove(&id);
            return Ok(());
        }
        let last = current.unwrap_or_else(|| AccountQuota::empty(QuotaState::Pending, None));
        let quota = keep_last_reading(&last, quota, OffsetDateTime::now_utc());
        blocking(move || store.set_account_quota(&id, &harness, &quota)).await?;
        if let Some(order) = orders.get_mut(&account.id) {
            order.stored = seq;
        }
        Ok(())
    }

    /// Reads quota on start and every `interval` until the task is dropped.
    pub async fn run(self: Arc<Self>, interval: Duration) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(e) = self.refresh_quota(None).await {
                tracing::warn!(error = %e, "quota refresh failed");
            }
        }
    }

    /// Removes accounts waiting on their work every `interval`, once that
    /// work has finished.
    pub async fn run_removals(self: Arc<Self>, interval: Duration) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(e) = self.finish_removals().await {
                tracing::warn!(error = %e, "finishing account removals failed");
            }
        }
    }
}

/// The environment that starts `h` under account `a`: nothing for the
/// default account, the account variable naming its directory, or a key
/// account's key reference and team.
///
/// An account with a host token also carries a reference to it for worker
/// hosts only (`QUARK_HOST_SECRET_<host_token_env>`), which a launch on a
/// worker host signs in with in place of the config directory.
fn env_of(h: &dyn Harness, a: &Account) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = account_env(
        h,
        &a.id,
        a.config_dir.as_deref(),
        a.api_key,
        a.team_id.as_deref(),
    )
    .into_iter()
    .filter(|_| !a.default || a.api_key)
    .collect();
    // Codex's placeholder ChatGPT login goes along for a worker host, whose
    // own directory the launch doesn't use.
    if let Some(login) = a
        .config_dir
        .as_deref()
        .map(Path::new)
        .filter(|d| !a.default && crate::person_agents::is_chatgpt_dir(d))
        .and_then(|d| std::fs::read(d.join("auth.json")).ok())
    {
        use base64::Engine as _;
        env.push((
            crate::person_agents::CODEX_LOGIN_ENV.to_string(),
            base64::engine::general_purpose::STANDARD.encode(login),
        ));
    }
    // So does Kiro's, which every launch writes into Kiro's store.
    if let Some(login) = a
        .config_dir
        .as_deref()
        .map(Path::new)
        .filter(|d| !a.default && crate::person_agents::is_kiro_sso_dir(d))
        .and_then(|d| std::fs::read(d.join("login.json")).ok())
    {
        use base64::Engine as _;
        env.push((
            crate::person_agents::KIRO_LOGIN_ENV.to_string(),
            base64::engine::general_purpose::STANDARD.encode(login),
        ));
    }
    if let (Some(var), Some(_)) = (h.host_token_env(), &a.host_token) {
        let service = credentials::service(credentials::ACCOUNT, &a.id, credentials::HOST_TOKEN);
        // A token account signs in with it here too: it has no directory.
        if a.token {
            env.push((
                format!("{}{var}", quark_supervisor::secrets::PREFIX),
                format!("{}{service}", quark_supervisor::secrets::KEYCHAIN),
            ));
        }
        env.push(quark_supervisor::secrets::host_reference(var, &service));
    }
    env
}

fn token_health(kept: bool) -> quark_systems::HarnessAuth {
    if kept {
        quark_systems::HarnessAuth {
            state: AuthState::Configured,
            detail: "signs in with its kept token".into(),
        }
    } else {
        quark_systems::HarnessAuth {
            state: AuthState::NotConfigured,
            detail: "no token kept: add one".into(),
        }
    }
}

fn account_env(
    h: &dyn Harness,
    id: &str,
    config_dir: Option<&str>,
    keyed: bool,
    team_id: Option<&str>,
) -> Vec<(String, String)> {
    if keyed {
        let Some(key_env) = h.key_env() else {
            return Vec::new();
        };
        let mut env = vec![quark_supervisor::secrets::reference(
            key_env,
            &key_service(id),
        )];
        // Empty, so an inherited value of another sign-in variable is
        // neither used nor checked against the key.
        env.extend(
            h.other_key_envs()
                .into_iter()
                .map(|v| (v.to_string(), String::new())),
        );
        if let (Some(var), Some(team)) = (h.team_env(), team_id) {
            env.push((var.into(), team.into()));
        }
        return env;
    }
    match (h.account_env(), config_dir) {
        (Some(var), Some(dir)) => vec![(var.into(), dir.into())],
        _ => Vec::new(),
    }
}

/// How long a reading stands in for reads that did not finish.
const KEEP_READING_FOR: time::Duration = time::Duration::hours(6);

/// `new`, or when its read did not finish (a reader that timed out or could
/// not run) the last reading with numbers, if under [`KEEP_READING_FOR`]
/// old, noting the failed read. A read that answered, such as a lapsed
/// login, always replaces it.
fn keep_last_reading(last: &AccountQuota, new: AccountQuota, now: OffsetDateTime) -> AccountQuota {
    let unfinished = new.state == QuotaState::Error
        || new
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("did not answer within") || d.contains("timed out"));
    let fresh = last
        .checked_at
        .as_deref()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .is_some_and(|t| now - t < KEEP_READING_FOR);
    if new.state == QuotaState::Known || !unfinished || last.state != QuotaState::Known || !fresh {
        return new;
    }
    let failed = new.detail.as_deref().unwrap_or("the read failed");
    // Never stack one note on another.
    let note = format!("Showing the last reading; the latest read failed: {failed}");
    AccountQuota {
        detail: Some(note.chars().take(QUOTA_DETAIL_CHARS).collect()),
        ..last.clone()
    }
}

/// The health of an account that signs in with a key Quark keeps.
fn kept_key_health(place: Option<SecretPlace>) -> quark_systems::HarnessAuth {
    let place = match place {
        Some(SecretPlace::Keyring) => " in the system keyring",
        Some(SecretPlace::File) => " in Quark's sealed file",
        Some(SecretPlace::Managed) => " in the Quark Cluster's secret store",
        Some(SecretPlace::Keychain) => " in the Keychain",
        None => "",
    };
    quark_systems::HarnessAuth {
        state: AuthState::Configured,
        detail: format!("API key kept{place}"),
    }
}

/// An API key as given: trimmed, with no spaces, quotes or backslashes.
fn api_key(raw: &str) -> Result<String> {
    let key = raw.trim();
    if key.is_empty()
        || key.chars().count() > MAX_KEY_CHARS
        || key
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
    {
        return Err(AccountError::Invalid(
            "api_key must be one word: no spaces, quotes or backslashes".into(),
        ));
    }
    Ok(key.to_string())
}

/// A team id: letters, digits, `-`, `_` and `.`.
fn team(raw: &str) -> Result<String> {
    if raw.len() > 128
        || !raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(AccountError::Invalid(
            "team_id must be letters, digits, dashes, underscores or dots".into(),
        ));
    }
    Ok(raw.to_string())
}

/// Whether an agent can start under the account now: it is enabled, the
/// engine can launch it, it is logged in, and its last quota reading has
/// quota left.
fn ready(a: &Account) -> bool {
    a.enabled && a.launchable && a.health.state != AuthState::NotConfigured && !a.quota.exhausted()
}

/// Whether an account is enabled, where it stands, and whether it waits to be
/// removed.
fn standing(
    states: &std::collections::HashMap<String, AccountState>,
    leases: &std::collections::HashMap<String, u32>,
    id: &str,
) -> (bool, AccountAvailability, bool) {
    let Some(s) = states.get(id) else {
        return (true, AccountAvailability::Enabled, false);
    };
    let availability = if s.enabled {
        AccountAvailability::Enabled
    } else if leases.get(id).copied().unwrap_or(0) > 0 {
        AccountAvailability::Draining
    } else {
        AccountAvailability::Disabled
    };
    (s.enabled, availability, s.removing)
}

/// The stored record of an account's owner: they were recorded from a
/// Quark Cloud sign-in.
fn account_owner_record(w: &quark_systems::AccountOwner) -> crate::person::StoredPerson {
    crate::person::StoredPerson {
        issuer: w.issuer.clone(),
        subject: w.user_id.clone(),
        proof: "quark_cloud".into(),
    }
}

fn owns(a: &Account, owner: Option<&crate::store::WorkOwner>, own_issuer: Option<&str>) -> bool {
    owner.is_some_and(|o| {
        a.owner.as_ref().is_some_and(|w| {
            crate::person::records_match(&account_owner_record(w), &o.record(), own_issuer)
        })
    })
}

/// Whether work in a Project owned by `owner` may run under `a`: an account
/// with no owner is for every Project, a person's own only for theirs.
fn usable(a: &Account, owner: Option<&crate::store::WorkOwner>, own_issuer: Option<&str>) -> bool {
    a.owner.as_ref().is_none_or(|w| {
        owner.is_some_and(|o| {
            crate::person::records_match(&account_owner_record(w), &o.record(), own_issuer)
        })
    })
}

/// The account with the fewest running tasks, then the most quota left, then
/// the first listed.
fn least_busy<'a>(accounts: impl Iterator<Item = &'a Account>) -> Option<&'a Account> {
    accounts
        .enumerate()
        .min_by_key(|(i, a)| {
            let left = a.quota.remaining_percent.map_or(-1, |p| (p * 100.0) as i64);
            (a.active_tasks, Reverse(left), *i)
        })
        .map(|(_, a)| a)
}

async fn blocking<T, F>(f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> std::result::Result<T, StoreError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AccountError::Store(StoreError::Invalid(e.to_string())))?
        .map_err(AccountError::from)
}

/// An absolute directory path with no trailing slash.
fn config_dir(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let dir = if raw.len() > 1 {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    if dir.is_empty() || !Path::new(dir).is_absolute() || dir.chars().any(char::is_control) {
        return Err(AccountError::Invalid(format!(
            "config_dir must be an absolute directory path, got {raw:?}"
        )));
    }
    if Path::new(dir)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(AccountError::Invalid(
            "config_dir must not contain `..`".into(),
        ));
    }
    Ok(dir.to_string())
}

/// Where a sign-in Quark keeps on a Quark Cluster for someone else is
/// kept, told by the label it was stored under: the person's account
/// ([`crate::person_agents`]) or the org ([`crate::org_agents`]). `None`
/// for any other account.
fn kept_by(stored: &str) -> Option<AccountSource> {
    if stored == crate::person_agents::LABEL {
        Some(AccountSource::Account)
    } else if stored == crate::org_agents::LABEL {
        Some(AccountSource::Org)
    } else {
        None
    }
}

/// How a message names `a`: the agent and who it signs in as for a
/// harness's own login ("Claude Code · dana@example.com"), an added
/// account's label with its login's identity, or the label alone.
pub fn display_name(a: &Account) -> String {
    let agent = quark_harness::builtin()
        .iter()
        .find(|m| m.id == a.harness)
        .map_or(a.harness.as_str(), |m| m.name.as_str());
    match (a.default, a.identity.as_deref()) {
        (true, Some(who)) => format!("{agent} · {who}"),
        (true, None) => format!("{agent}'s own sign-in"),
        (false, Some(who)) if !a.label.contains(who) => format!("{} ({who})", a.label),
        (false, _) => a.label.clone(),
    }
}

/// The name such a sign-in is shown by: its agent and whose it is, e.g.
/// "Claude Code · Dana" or "IBM Bob · your org", so a quota or health
/// message names the sign-in it is about.
pub fn kept_label(by: AccountSource, agent: &str, owner: Option<&AccountOwner>) -> String {
    let whose = match (by, owner) {
        (AccountSource::Org, _) => "your org".to_string(),
        (_, Some(o)) if !o.name.trim().is_empty() => o.name.trim().to_string(),
        _ => "your Quark Cloud account".to_string(),
    };
    format!("{agent} · {whose}")
}

fn label(l: &str) -> Result<String> {
    if l.is_empty() || l.chars().count() > MAX_LABEL_CHARS || l.chars().any(char::is_control) {
        return Err(AccountError::Invalid(format!(
            "label must be one line of 1 to {MAX_LABEL_CHARS} characters"
        )));
    }
    Ok(l.to_string())
}

fn pools(raw: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for p in raw {
        let p = p.trim();
        if !pool_name_ok(p) {
            return Err(AccountError::Invalid(format!(
                "pool `{p}` must be lowercase letters, digits and dashes"
            )));
        }
        if !out.iter().any(|x| x == p) {
            out.push(p.to_string());
        }
    }
    out.sort();
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaReport {
    #[serde(default)]
    providers: Vec<ProviderReport>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderReport {
    provider: String,
    plan: Option<String>,
    #[serde(default)]
    windows: Vec<WindowReport>,
    state: Option<StateReport>,
    quota_semantics: Option<Semantics>,
    /// The rest, where a quarkd reading keeps its provider's own detail
    /// ([`quark_dispatch::local`]).
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

/// What a quarkd reading says beside its row: the plan, the period's
/// reset, and why it is not known when it is not.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalDetail {
    plan: Option<String>,
    allowance_coins: Option<f64>,
    /// Bob's coins spent this month.
    estimated_used_coins: Option<f64>,
    /// Kiro's credits spent and covered this month.
    used_credits: Option<f64>,
    plan_credits: Option<f64>,
    resets_at: Option<String>,
    period_end: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowReport {
    id: String,
    label: Option<String>,
    kind: Option<String>,
    resets_at: Option<String>,
    percent_remaining: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateReport {
    status: Option<String>,
    error: Option<String>,
    /// Why, e.g. `keychain_access_required`.
    reason: Option<String>,
    /// The command that fixes it, such as a one-time Keychain grant.
    remedy_command: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Semantics {
    #[serde(default)]
    effective_availability: Vec<Availability>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Availability {
    scope: Option<String>,
    status: Option<String>,
    effective_percent_remaining: Option<f64>,
}

/// One account's reading from a schema-5 report. What limits the account
/// is the effective availability across all models, else the tightest
/// session or weekly window.
pub fn parse_quota(provider: &str, json: &str) -> AccountQuota {
    let report: QuotaReport = match serde_json::from_str(json) {
        Ok(r) => r,
        Err(e) => {
            return AccountQuota::empty(
                QuotaState::Error,
                Some(format!("could not read the quota report: {e}")),
            )
        }
    };
    let label = |p: &ProviderReport| {
        p.rest
            .get("label")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let mut providers = report.providers;
    if let Some(i) = providers.iter().position(|p| p.provider == provider) {
        return provider_quota(provider, providers.swap_remove(i));
    }
    // A multi-provider login (Pi, OpenCode): one labelled row per provider.
    providers.retain(|p| label(p).is_some());
    if providers.is_empty() {
        return AccountQuota::empty(
            QuotaState::Unavailable,
            Some(format!("the reader reported nothing for {provider}")),
        );
    }
    let rows: Vec<ProviderQuota> = providers
        .into_iter()
        .map(|p| {
            let (id, name) = (p.provider.clone(), label(&p).unwrap_or_default());
            let q = provider_quota(&id, p);
            ProviderQuota {
                provider: id,
                label: name,
                state: q.state,
                remaining_percent: q.remaining_percent,
                plan: q.plan,
                windows: q.windows,
                detail: q.detail,
            }
        })
        .collect();
    let known = rows.iter().filter(|r| r.state == QuotaState::Known).count();
    let n = rows.len();
    AccountQuota {
        state: if known > 0 {
            QuotaState::Known
        } else {
            QuotaState::Unavailable
        },
        detail: Some(match (known, n) {
            (_, 1) => "1 provider login".into(),
            (k, n) if k == n => format!("{n} provider logins"),
            (k, n) => format!("{n} provider logins, {k} measured"),
        }),
        providers: rows,
        ..AccountQuota::empty(QuotaState::Unavailable, None)
    }
}

/// One provider's reading from its row of a schema-5 report.
fn provider_quota(provider: &str, p: ProviderReport) -> AccountQuota {
    let local: LocalDetail = p
        .rest
        .get(provider)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let effective = p
        .quota_semantics
        .iter()
        .flat_map(|s| &s.effective_availability)
        .find(|a| a.scope.as_deref() == Some("all_models") && a.status.as_deref() == Some("known"))
        .and_then(|a| a.effective_percent_remaining);
    let tightest = |pred: &dyn Fn(&WindowReport) -> bool| {
        p.windows
            .iter()
            .filter(|w| pred(w))
            .filter_map(|w| w.percent_remaining)
            .reduce(f64::min)
    };
    let remaining = effective
        .or_else(|| tightest(&|w| matches!(w.kind.as_deref(), Some("session" | "weekly"))))
        .or_else(|| tightest(&|_| true));
    let mut windows: Vec<QuotaWindow> = p
        .windows
        .iter()
        .map(|w| QuotaWindow {
            id: w.id.clone(),
            label: w.label.clone().unwrap_or_else(|| w.id.clone()),
            percent_remaining: w.percent_remaining,
            resets_at: w.resets_at.clone(),
            used: None,
            limit: None,
            unit: None,
            overage: None,
        })
        .collect();
    // A quarkd reading is one monthly allowance.
    let resets_at = local.resets_at.or(local.period_end);
    if windows.is_empty() && remaining.is_some() && resets_at.is_some() {
        let (used, limit, unit) = match (local.used_credits, local.plan_credits) {
            (Some(u), Some(l)) => (Some(u), Some(l), Some("credits")),
            _ => match (local.estimated_used_coins, local.allowance_coins) {
                (Some(u), Some(l)) => (Some(u), Some(l), Some("Bobcoins")),
                _ => (None, None, None),
            },
        };
        windows.push(QuotaWindow {
            id: "monthly".into(),
            label: "month".into(),
            percent_remaining: remaining,
            resets_at,
            used,
            limit,
            unit: unit.map(Into::into),
            overage: used.zip(limit).map(|(u, l)| u - l).filter(|o| *o > 0.0),
        });
    }
    let plan = p.plan.or(local.plan).or_else(|| {
        local
            .allowance_coins
            .map(|c| format!("{} Bobcoins a month", c.round()))
    });
    let keychain_grant = p
        .state
        .as_ref()
        .is_some_and(|s| s.reason.as_deref() == Some("keychain_access_required"));
    let error = p.state.as_ref().and_then(|s| {
        let error = s.error.clone()?;
        Some(match s.remedy_command.as_deref() {
            Some(fix) => format!("{error}; run `{fix}` once"),
            None => error,
        })
    });
    let detail = match remaining {
        Some(_) => error,
        None => error
            .or(local.reason)
            .or_else(|| {
                let status = p.state.as_ref()?.status.clone()?;
                (status != "fresh").then_some(status)
            })
            .or_else(|| Some("no quota windows reported".into())),
    };
    AccountQuota {
        state: if remaining.is_some() {
            QuotaState::Known
        } else {
            QuotaState::Unavailable
        },
        remaining_percent: remaining,
        plan,
        windows,
        detail,
        checked_at: None,
        keychain_grant: keychain_grant && remaining.is_none(),
        providers: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(harness: &str, label: &str, default: bool, identity: Option<&str>) -> String {
        let a: Account = serde_json::from_value(serde_json::json!({
            "id": "acc_1", "harness": harness, "label": label, "config_dir": null,
            "default": default, "pools": [], "health": {"state": "configured", "detail": ""},
            "quota": {"state": "pending", "remaining_percent": null, "plan": null, "windows": [], "detail": null, "checked_at": null}, "active_tasks": 0, "launchable": true,
            "created_at": null, "identity": identity,
        }))
        .unwrap();
        display_name(&a)
    }

    #[test]
    fn messages_name_the_agent_and_who_it_signs_in_as() {
        assert_eq!(
            named("claude-code", "Default", true, Some("dana@example.com")),
            "Claude Code · dana@example.com"
        );
        assert_eq!(
            named("claude-code", "Default", true, None),
            "Claude Code's own sign-in"
        );
        assert_eq!(
            named("codex", "Work", false, Some("dev@example.com")),
            "Work (dev@example.com)"
        );
        assert_eq!(named("kiro", "Kiro · Dana", false, None), "Kiro · Dana");
    }

    const CODEX: &str = r#"{"schemaVersion":5,"providers":[{"provider":"codex","plan":"plus",
        "windows":[{"id":"five_hour","label":"session","kind":"session","resetsAt":"2026-10-03T02:22:10.000Z","percentRemaining":80},
                   {"id":"weekly","label":"week","kind":"weekly","resetsAt":"2026-10-09T21:22:10.000Z","percentRemaining":64.5}],
        "state":{"status":"fresh","stale":false},
        "quotaSemantics":{"status":"known","effectiveAvailability":[{"scope":"all_models","status":"known","effectivePercentRemaining":64.5}]}}]}"#;

    #[test]
    fn parses_a_login_per_provider() {
        let json = r#"{"schemaVersion":5,"providers":[
            {"provider":"openrouter","label":"OpenRouter","plan":"$4.00 of $10.00 key cap left",
             "windows":[{"id":"key_limit","label":"key cap","kind":"credits","percentRemaining":40}],
             "state":{"status":"fresh"},
             "quotaSemantics":{"status":"known","effectiveAvailability":[{"scope":"all_models","status":"known","effectivePercentRemaining":40}]}},
            {"provider":"claude","label":"Claude","windows":[],
             "state":{"status":"auth_required","error":"Pi's Claude sign-in expired"}}]}"#;
        let q = parse_quota("pi", json);
        assert_eq!(q.state, QuotaState::Known);
        assert_eq!(q.remaining_percent, None);
        assert_eq!(q.detail.as_deref(), Some("2 provider logins, 1 measured"));
        assert_eq!(q.providers.len(), 2);
        assert_eq!(q.providers[0].label, "OpenRouter");
        assert_eq!(q.providers[0].remaining_percent, Some(40.0));
        assert_eq!(q.providers[1].state, QuotaState::Unavailable);
        assert!(q.providers[1]
            .detail
            .as_deref()
            .unwrap()
            .contains("expired"));
        assert_eq!(parse_quota("pi", CODEX).state, QuotaState::Unavailable);
    }

    #[test]
    fn parses_a_reading() {
        let q = parse_quota("codex", CODEX);
        assert_eq!(q.state, QuotaState::Known);
        assert_eq!(q.remaining_percent, Some(64.5));
        assert_eq!(q.plan.as_deref(), Some("plus"));
        assert_eq!(q.windows.len(), 2);
        assert_eq!(q.windows[0].label, "session");
        assert_eq!(q.detail, None);
    }

    #[test]
    fn bob_and_kiro_months_say_how_much_is_used() {
        let kiro = r#"{"schemaVersion":5,"providers":[{"provider":"kiro","state":{"status":"fresh"},
            "quotaSemantics":{"status":"known","effectiveAvailability":[{"scope":"all_models","status":"known","effectivePercentRemaining":99.63}]},
            "kiro":{"usedCredits":3.69,"planCredits":1000,"plan":"KIRO PRO","resetsAt":"2026-11-01T00:00:00Z"}}]}"#;
        let w = &parse_quota("kiro", kiro).windows[0];
        assert_eq!((w.used, w.limit), (Some(3.69), Some(1000.0)));
        assert_eq!(w.unit.as_deref(), Some("credits"));
        assert_eq!(w.overage, None);
        let over = kiro.replace("3.69", "1100");
        assert_eq!(parse_quota("kiro", &over).windows[0].overage, Some(100.0));

        let bob = r#"{"schemaVersion":5,"providers":[{"provider":"bob","state":{"status":"fresh"},
            "quotaSemantics":{"status":"known","effectiveAvailability":[{"scope":"all_models","status":"known","effectivePercentRemaining":75}]},
            "bob":{"estimatedUsedCoins":375,"allowanceCoins":1500,"periodEnd":"2026-11-01T00:00:00Z"}}]}"#;
        let q = parse_quota("bob", bob);
        let w = &q.windows[0];
        assert_eq!((w.used, w.limit), (Some(375.0), Some(1500.0)));
        assert_eq!(w.unit.as_deref(), Some("Bobcoins"));
        assert_eq!(q.plan.as_deref(), Some("1500 Bobcoins a month"));

        assert_eq!(parse_quota("codex", CODEX).windows[0].used, None);
    }

    #[test]
    fn falls_back_to_the_tightest_window() {
        let json = CODEX.replace("\"all_models\"", "\"other\"");
        assert_eq!(parse_quota("codex", &json).remaining_percent, Some(64.5));
    }

    #[test]
    fn no_windows_is_unavailable_with_the_reason() {
        let json = r#"{"providers":[{"provider":"claude","windows":[],
            "state":{"status":"auth_required","error":"Claude sign-in required"}}]}"#;
        let q = parse_quota("claude", json);
        assert_eq!(q.state, QuotaState::Unavailable);
        assert_eq!(q.detail.as_deref(), Some("Claude sign-in required"));
        assert_eq!(parse_quota("claude", "not json").state, QuotaState::Error);
    }

    #[test]
    fn a_withheld_keychain_offers_a_grant() {
        let q = parse_quota(
            "claude",
            r#"{"schemaVersion":5,"providers":[{"provider":"claude","windows":[],
                "state":{"status":"unavailable","stale":false,"error":"Keychain access needed",
                  "reason":"keychain_access_required"}}]}"#,
        );
        assert_eq!(q.state, QuotaState::Unavailable);
        assert_eq!(q.detail.as_deref(), Some("Keychain access needed"));
        assert!(q.keychain_grant);
    }

    struct Seen(std::sync::Mutex<Vec<(Option<PathBuf>, bool)>>);

    #[async_trait]
    impl LocalReading for Seen {
        fn provider(&self) -> &str {
            "claude"
        }
        async fn read(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        async fn read_account(
            &self,
            config_dir: Option<&Path>,
            grant: bool,
        ) -> Option<serde_json::Value> {
            self.0
                .lock()
                .unwrap()
                .push((config_dir.map(Path::to_path_buf), grant));
            Some(serde_json::json!({"ok": true}))
        }
    }

    #[tokio::test]
    async fn each_account_is_read_from_its_own_login() {
        let seen = Arc::new(Seen(Default::default()));
        let q = LocalReaders {
            readers: vec![seen.clone()],
        };
        let work = Path::new("/Users/m/.claude-work");
        q.read("claude", "CLAUDE_CONFIG_DIR", work, false)
            .await
            .unwrap();
        q.grant("claude", "CLAUDE_CONFIG_DIR", work, false)
            .await
            .unwrap();
        q.read("claude", "CLAUDE_CONFIG_DIR", Path::new("/ignored"), true)
            .await
            .unwrap();
        assert!(q.read("grok", "", work, false).await.is_err());
        assert_eq!(
            *seen.0.lock().unwrap(),
            [
                (Some(work.to_path_buf()), false),
                (Some(work.to_path_buf()), true),
                (None, false)
            ]
        );
    }

    #[test]
    fn config_dirs_and_pools_are_checked() {
        assert_eq!(config_dir(" /a/b/ ").unwrap(), "/a/b");
        assert!(config_dir("rel/dir").is_err());
        assert!(config_dir("/a/../b").is_err());
        assert_eq!(
            pools(&["b".into(), "a".into(), "b".into()]).unwrap(),
            ["a", "b"]
        );
        assert!(pools(&["Bad Pool".into()]).is_err());
    }
}
