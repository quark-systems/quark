//! Credentials Quark keeps for accounts and Projects, in the macOS Keychain.
//!
//! Each credential belongs to one owner: an account's host token (the
//! token its workers sign in with on worker hosts, such as a Claude Code
//! setup-token) or a Project's GitHub token (what its workers on worker
//! hosts clone, push and open pull requests with). The secret is kept in
//! the Keychain under [`service`]; the store records only that one is kept
//! ([`crate::store::CredentialRow`]), and a worker's environment carries a
//! reference the supervisor resolves at launch
//! ([`quark_supervisor::secrets`]).

use std::sync::Arc;

use quark_systems::KeptCredential;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::secrets::SecretStore;
use crate::store::{CredentialRow, Result, Store, StoreError};

/// A credential owned by an account.
pub const ACCOUNT: &str = "account";
/// A credential owned by a Project.
pub const PROJECT: &str = "project";
/// An account's token for worker hosts.
pub const HOST_TOKEN: &str = "host-token";
/// A Project's GitHub token.
pub const GITHUB_TOKEN: &str = "github-token";
/// A Project's Jira API token, for its Jira issue tracker.
pub const JIRA_TOKEN: &str = "jira-token";
/// A Project's Linear API key, for its Linear issue tracker.
pub const LINEAR_TOKEN: &str = "linear-token";

/// The prefix of a launch variable whose secret reference applies only on
/// a worker host: `QUARK_HOST_SECRET_<VAR>=keychain:<service>` becomes
/// `QUARK_SECRET_<VAR>` there and is dropped on this machine.
pub use quark_supervisor::secrets::HOST_PREFIX;

/// The Keychain services earlier builds read for every worker host
/// (quark#349), migrated by [`Credentials::migrate_host_globals`].
pub const OLD_CLAUDE_TOKEN: &str = "quark/hosts/claude-token";
pub const OLD_GITHUB_TOKEN: &str = "quark/hosts/github-token";

/// Where a data-plane core keeps its org's GitHub App installation token,
/// refreshed by [`crate::remote_core`]: what a Project with no GitHub token
/// of its own clones, pushes and opens pull requests with there.
pub const CORE_GITHUB_TOKEN: &str = "quark/core/github-token";

static CORE_GITHUB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this core holds a live installation token.
pub fn core_github() -> bool {
    CORE_GITHUB.load(std::sync::atomic::Ordering::Relaxed)
}

/// Set by the core once it keeps an installation token, cleared when its
/// org unlinks GitHub.
pub fn set_core_github(on: bool) {
    CORE_GITHUB.store(on, std::sync::atomic::Ordering::Relaxed);
}

static ORG_GITHUB_UNLINKED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether Quark Cloud said this core's org has no GitHub linked: only a
/// Cluster's core asks, so it is false everywhere else.
pub fn org_github_unlinked() -> bool {
    ORG_GITHUB_UNLINKED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Set by a Cluster's core from each answer about its org's GitHub.
pub fn set_org_github_unlinked(unlinked: bool) {
    ORG_GITHUB_UNLINKED.store(unlinked, std::sync::atomic::Ordering::Relaxed);
}

static CORE_GIT_IDENTITY: std::sync::RwLock<Option<(String, String)>> =
    std::sync::RwLock::new(None);

/// The `(name, email)` this core's commits carry: its org's GitHub App bot,
/// once the control plane has named it.
pub fn core_git_identity() -> Option<(String, String)> {
    CORE_GIT_IDENTITY.read().ok()?.clone()
}

/// Set by the core with each installation token that names the App's bot.
pub fn set_core_git_identity(identity: Option<(String, String)>) {
    if let Ok(mut g) = CORE_GIT_IDENTITY.write() {
        *g = identity;
    }
}

/// Who `project`'s agents commit as: its accountable owner, else this
/// core's GitHub App bot. `None` off a data plane, where the person's own
/// git config applies.
pub fn git_identity(store: &Store, project: &str) -> Option<(String, String)> {
    match store.project_owner(project) {
        Ok(Some(o)) if !o.email.is_empty() => Some((o.name, o.email)),
        Ok(_) => core_git_identity(),
        Err(e) => {
            tracing::warn!(%project, error = %e, "reading the Project's owner; committing as the App");
            core_git_identity()
        }
    }
}

/// [`git_identity`] as the variables an agent starts with. They win over
/// any git config, so a Project's commits carry its owner even where
/// another Project's agents share the machine.
pub fn git_env(store: &Store, project: &str) -> Vec<(String, String)> {
    git_identity(store, project)
        .map(|id| git_identity_env(&id).to_vec())
        .unwrap_or_default()
}

/// Git's author and committer variables for `(name, email)`.
pub fn git_identity_env((name, email): &(String, String)) -> [(String, String); 4] {
    [
        ("GIT_AUTHOR_NAME".into(), name.clone()),
        ("GIT_AUTHOR_EMAIL".into(), email.clone()),
        ("GIT_COMMITTER_NAME".into(), name.clone()),
        ("GIT_COMMITTER_EMAIL".into(), email.clone()),
    ]
}

/// The Keychain service `owner`'s `kind` credential is kept under.
pub fn service(scope: &str, owner: &str, kind: &str) -> String {
    match scope {
        ACCOUNT => format!("quark/accounts/{owner}/{kind}"),
        _ => format!("quark/projects/{owner}/{kind}"),
    }
}

/// Kept credentials: the Keychain plus the store's record of them.
pub struct Credentials {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").finish_non_exhaustive()
    }
}

impl Credentials {
    pub fn new(store: Arc<Store>, secrets: Arc<dyn SecretStore>) -> Self {
        Self { store, secrets }
    }

    /// [`git_env`] for `project`.
    pub fn git_env(&self, project: &str) -> Vec<(String, String)> {
        git_env(&self.store, project)
    }

    /// `owner`'s `kind` credential, when one is kept.
    pub fn kept(&self, scope: &str, owner: &str, kind: &str) -> Result<Option<KeptCredential>> {
        Ok(self.store.credential(scope, owner, kind)?.map(kept))
    }

    /// Every account with a kept host token, by id.
    pub fn host_tokens(&self) -> Result<std::collections::HashMap<String, KeptCredential>> {
        Ok(self
            .store
            .credentials()?
            .into_iter()
            .filter(|r| r.scope == ACCOUNT && r.kind == HOST_TOKEN)
            .map(|r| (r.owner.clone(), kept(r)))
            .collect())
    }

    /// Keep `secret` as `owner`'s `kind` credential, replacing any earlier
    /// one.
    pub async fn set(
        &self,
        scope: &str,
        owner: &str,
        kind: &str,
        secret: &str,
    ) -> Result<KeptCredential> {
        let secret = token(secret)?;
        self.secrets
            .set(&service(scope, owner, kind), &secret)
            .await
            .map_err(|e| {
                StoreError::Invalid(format!("could not keep the token in the Keychain: {e}"))
            })?;
        let row = CredentialRow {
            scope: scope.into(),
            owner: owner.into(),
            kind: kind.into(),
            hint: hint(&secret),
            set_at: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .unwrap_or_default(),
        };
        self.store.put_credential(&row)?;
        Ok(kept(row))
    }

    /// Forget `owner`'s `kind` credential, from the Keychain too.
    pub async fn clear(&self, scope: &str, owner: &str, kind: &str) -> Result<()> {
        self.secrets
            .delete(&service(scope, owner, kind))
            .await
            .map_err(|e| {
                StoreError::Invalid(format!("could not remove the token from the Keychain: {e}"))
            })?;
        self.store.delete_credential(scope, owner, kind)
    }

    /// Forget every credential `owner` has, as it goes away. Failures are
    /// logged: the owner is gone either way.
    pub async fn forget_owner(&self, scope: &str, owner: &str) {
        let rows = match self.store.credentials() {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(%owner, error = %e, "could not list credentials to forget");
                return;
            }
        };
        for r in rows.iter().filter(|r| r.scope == scope && r.owner == owner) {
            if let Err(e) = self.clear(scope, owner, &r.kind).await {
                tracing::warn!(%owner, kind = %r.kind, error = %e, "could not forget a credential");
            }
        }
    }

    /// The reference variable for `owner`'s `kind` credential as `var`, for
    /// a worker host only ([`HOST_PREFIX`]); `None` when none is kept.
    pub fn host_reference(
        &self,
        scope: &str,
        owner: &str,
        kind: &str,
        var: &str,
    ) -> Option<(String, String)> {
        match self.store.credential(scope, owner, kind) {
            Ok(Some(_)) => Some(quark_supervisor::secrets::host_reference(
                var,
                &service(scope, owner, kind),
            )),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(%owner, %kind, error = %e, "could not read credentials");
                None
            }
        }
    }

    /// Where a Project's GitHub token is: its own, or on a data-plane core
    /// the org's installation token. `None` when there is neither.
    pub fn github_service(&self, project: &str) -> Option<String> {
        let own = matches!(
            self.store.credential(PROJECT, project, GITHUB_TOKEN),
            Ok(Some(_))
        );
        github_service_of(project, own, core_github())
    }

    /// A Project's GitHub token, read from the Keychain (see
    /// [`Self::github_service`]); `None` when none is kept or it cannot be
    /// read.
    pub async fn github_token(&self, project: &str) -> Option<String> {
        let service = self.github_service(project)?;
        match self.secrets.get(&service).await {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!(%project, error = %e, "could not read the Project's GitHub token");
                None
            }
        }
    }

    /// A Project's `kind` token (its Jira or Linear one) from the
    /// Keychain; `None` when none is kept or it cannot be read.
    pub async fn project_token(&self, project: &str, kind: &str) -> Option<String> {
        if !matches!(self.store.credential(PROJECT, project, kind), Ok(Some(_))) {
            return None;
        }
        match self.secrets.get(&service(PROJECT, project, kind)).await {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!(%project, %kind, error = %e, "could not read the Project's token");
                None
            }
        }
    }

    /// Move the one-for-every-host Keychain items earlier builds used
    /// (`quark/hosts/claude-token`, `quark/hosts/github-token`) to their
    /// owners: the Claude token to `claude_account` (the default Claude
    /// account) and the GitHub token to every Project in `projects`, each
    /// only where none is kept yet. The old item is removed once moved.
    pub async fn migrate_host_globals(&self, claude_account: &str, projects: &[String]) {
        if let Ok(token) = self.secrets.get(OLD_CLAUDE_TOKEN).await {
            let moved = match self.kept(ACCOUNT, claude_account, HOST_TOKEN) {
                Ok(Some(_)) => true,
                Ok(None) => self
                    .set(ACCOUNT, claude_account, HOST_TOKEN, &token)
                    .await
                    .inspect_err(|e| tracing::warn!(error = %e, "could not move the worker host Claude token"))
                    .is_ok(),
                Err(_) => false,
            };
            if moved {
                tracing::info!(account = %claude_account, "moved {OLD_CLAUDE_TOKEN} to the account's host token");
                let _ = self.secrets.delete(OLD_CLAUDE_TOKEN).await;
            }
        }
        if let Ok(token) = self.secrets.get(OLD_GITHUB_TOKEN).await {
            let mut moved = true;
            for p in projects {
                if matches!(self.kept(PROJECT, p, GITHUB_TOKEN), Ok(Some(_))) {
                    continue;
                }
                if let Err(e) = self.set(PROJECT, p, GITHUB_TOKEN, &token).await {
                    tracing::warn!(project = %p, error = %e, "could not move the worker host GitHub token");
                    moved = false;
                }
            }
            if moved {
                tracing::info!(
                    projects = projects.len(),
                    "moved {OLD_GITHUB_TOKEN} to each Project's GitHub token"
                );
                let _ = self.secrets.delete(OLD_GITHUB_TOKEN).await;
            }
        }
    }
}

#[async_trait::async_trait]
impl quark_runtime::CloneCredentials for Credentials {
    async fn github_token(&self, project: &quark_core::ProjectId) -> Option<String> {
        Credentials::github_token(self, project.as_str()).await
    }
}

/// A Project's own GitHub token first, then the core's installation token.
fn github_service_of(project: &str, own: bool, core: bool) -> Option<String> {
    match (own, core) {
        (true, _) => Some(service(PROJECT, project, GITHUB_TOKEN)),
        (false, true) => Some(CORE_GITHUB_TOKEN.to_string()),
        (false, false) => None,
    }
}

fn kept(r: CredentialRow) -> KeptCredential {
    KeptCredential {
        hint: r.hint,
        set_at: r.set_at,
    }
}

/// A token as it is kept: trimmed, one word.
fn token(raw: &str) -> Result<String> {
    let t = raw.trim();
    if t.is_empty()
        || t.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
    {
        return Err(StoreError::Invalid(
            "the token must be one word: no spaces, quotes or backslashes".into(),
        ));
    }
    Ok(t.to_string())
}

/// The last four characters, enough to recognise a token.
fn hint(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    chars[chars.len().saturating_sub(4)..].iter().collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_projects_own_github_token_comes_before_the_cores() {
        assert_eq!(
            github_service_of("p", true, true).as_deref(),
            Some("quark/projects/p/github-token")
        );
        assert_eq!(
            github_service_of("p", false, true).as_deref(),
            Some(CORE_GITHUB_TOKEN)
        );
        assert_eq!(github_service_of("p", false, false), None);
    }

    use super::*;
    use crate::secrets::MemorySecrets;
    use quark_supervisor::Secrets;

    fn creds() -> (Credentials, Arc<MemorySecrets>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let secrets = Arc::new(MemorySecrets::new());
        (Credentials::new(store, secrets.clone()), secrets)
    }

    #[tokio::test]
    async fn a_credential_is_kept_in_the_keychain_and_only_its_hint_in_the_store() {
        let (c, secrets) = creds();
        let k = c
            .set(PROJECT, "prj_1", GITHUB_TOKEN, " github_pat_abcd1234 ")
            .await
            .unwrap();
        assert_eq!(k.hint, "1234");
        assert_eq!(
            secrets
                .get("quark/projects/prj_1/github-token")
                .await
                .unwrap(),
            "github_pat_abcd1234"
        );
        assert_eq!(
            c.github_token("prj_1").await.as_deref(),
            Some("github_pat_abcd1234")
        );
        assert_eq!(c.github_token("prj_2").await, None);
        assert!(c.set(PROJECT, "prj_1", GITHUB_TOKEN, "a b").await.is_err());

        c.forget_owner(PROJECT, "prj_1").await;
        assert!(secrets.services().is_empty());
        assert_eq!(c.kept(PROJECT, "prj_1", GITHUB_TOKEN).unwrap(), None);
    }

    #[tokio::test]
    async fn host_references_name_the_owners_item_for_worker_hosts_only() {
        let (c, _) = creds();
        assert_eq!(
            c.host_reference(ACCOUNT, "acc_1", HOST_TOKEN, "CLAUDE_CODE_OAUTH_TOKEN"),
            None
        );
        c.set(ACCOUNT, "acc_1", HOST_TOKEN, "sk-ant-oat01-xyz")
            .await
            .unwrap();
        assert_eq!(
            c.host_reference(ACCOUNT, "acc_1", HOST_TOKEN, "CLAUDE_CODE_OAUTH_TOKEN"),
            Some((
                "QUARK_HOST_SECRET_CLAUDE_CODE_OAUTH_TOKEN".into(),
                "keychain:quark/accounts/acc_1/host-token".into()
            ))
        );
        assert_eq!(c.host_tokens().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_global_host_items_move_to_their_owners_once() {
        let (c, secrets) = creds();
        secrets
            .set(OLD_CLAUDE_TOKEN, "sk-ant-oat01-old")
            .await
            .unwrap();
        secrets.set(OLD_GITHUB_TOKEN, "ghp_old").await.unwrap();
        c.set(PROJECT, "prj_b", GITHUB_TOKEN, "ghp_mine")
            .await
            .unwrap();

        let projects = vec!["prj_a".to_string(), "prj_b".to_string()];
        c.migrate_host_globals("default-claude-code", &projects)
            .await;

        assert_eq!(
            secrets
                .get("quark/accounts/default-claude-code/host-token")
                .await
                .unwrap(),
            "sk-ant-oat01-old"
        );
        assert_eq!(c.github_token("prj_a").await.as_deref(), Some("ghp_old"));
        // A Project's own token is kept.
        assert_eq!(c.github_token("prj_b").await.as_deref(), Some("ghp_mine"));
        assert!(secrets.get(OLD_CLAUDE_TOKEN).await.is_err());
        assert!(secrets.get(OLD_GITHUB_TOKEN).await.is_err());

        // Nothing left to move: a second run changes nothing.
        c.migrate_host_globals("default-claude-code", &projects)
            .await;
        assert_eq!(c.github_token("prj_a").await.as_deref(), Some("ghp_old"));
    }
}
