//! A Project's custom secrets: keys its tools read from a variable, such as
//! `HF_TOKEN`, for services Quark has no connection for. Each Project keeps
//! its own, so two Projects can hold different values for the same variable.
//! The app manages them in project Settings > Connections > Secrets
//! ([`crate::api`]'s `/v1/projects/{id}/secrets`).
//!
//! Where the value lives decides what a worker gets:
//!
//! - On this machine (no Quark Cluster) the value is in quarkd's secret
//!   store ([`crate::secrets`]: the Keychain, or on Linux the system keyring
//!   or a sealed file), and a worker starts with the real value (mode `value`; the app says so).
//! - On a core of a Quark Cluster, a secret at the edge (mode `edge`, the
//!   default) goes through Quark Cloud to the Quark Cluster, which seals it.
//!   A worker gets a stand-in, and the edge puts the real value in the
//!   secret's header on requests to its hosts. The edge decides per worker
//!   host, so such a Project runs its workers on worker hosts of its own
//!   ([`ProjectHosts`]). Its org may allow the real value too (mode `value`),
//!   kept in the core's secret store.
//!
//! Quark Cloud checks each secret against the org's policy ([`Rules`]) and
//! keeps only its shape.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::store::{ProjectSecretRow, Store};

/// Where `project`'s secret `id` is kept on this machine (mode `value`).
pub fn service(project: &str, id: &str) -> String {
    format!("quark/projects/{project}/secrets/{id}")
}

/// What a worker holds for a secret at the edge. Any text does: the edge
/// replaces the whole header.
pub fn placeholder(id: &str) -> String {
    format!("quark-edge-secret-{id}")
}

/// The most a value may be.
pub const VALUE_MAX: usize = 8 * 1024;
/// The most hosts one secret may go to.
pub const HOSTS_MAX: usize = 16;

/// A new secret's id.
pub fn new_id() -> String {
    format!("sec_{}", &uuid::Uuid::new_v4().simple().to_string()[..16])
}

/// Whether `id` is a secret id ([`new_id`]).
pub fn id_ok(id: &str) -> bool {
    id.strip_prefix("sec_").is_some_and(|r| {
        (6..=40).contains(&r.len())
            && r.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

/// Variables Quark sets itself, which a secret can't take over (the app's
/// `RESERVED`, src/secrets.ts).
const RESERVED_PREFIXES: &[&str] = &[
    "QUARK_",
    "AWS_",
    "CLAUDE_",
    "ANTHROPIC_",
    "CODEX_",
    "KIRO_",
    "BOB_",
    "GIT_",
    "LD_",
    "DYLD_",
];
const RESERVED_VARS: &[&str] = &[
    "OPENAI_BASE_URL",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "PATH",
    "HOME",
    "USER",
    "SHELL",
    "LANG",
    "TERM",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "CURL_CA_BUNDLE",
];

/// Why `env` can't be a secret's variable, or `None`.
pub fn env_problem(env: &str) -> Option<String> {
    let b = env.as_bytes();
    let shaped = !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_uppercase() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_');
    if !shaped {
        return Some("use capital letters, digits and _, starting with a letter or _".into());
    }
    if RESERVED_VARS.contains(&env) || RESERVED_PREFIXES.iter().any(|p| env.starts_with(p)) {
        return Some(format!("Quark sets {env} itself"));
    }
    None
}

/// Hosts Quark already signs in to, which a secret must not take over
/// (workspace-gateway's reservedSecretHosts).
const RESERVED_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "githubusercontent.com",
    "api.anthropic.com",
    "anthropic.com",
    "api.openai.com",
    "openai.com",
    "chatgpt.com",
    "auth.openai.com",
    "api.us-east.bob.ibm.com",
    "atlassian.net",
    "api.linear.app",
    "amazonaws.com",
    "kiro.dev",
    "quark8s.internal",
    "quark-systems.cloud",
];

/// Whether `h` is a lowercase DNS name with at least two labels, or one
/// with `*` as its whole leftmost label and at least two after.
fn host_shaped(h: &str) -> bool {
    let bare = h.strip_prefix("*.").unwrap_or(h);
    let labels: Vec<&str> = bare.split('.').collect();
    if h.len() > 253 || labels.len() < 2 {
        return false;
    }
    let tld = labels[labels.len() - 1];
    (2..=63).contains(&tld.len())
        && tld.bytes().all(|c| c.is_ascii_lowercase())
        && labels.iter().all(|l| {
            let b = l.as_bytes();
            !b.is_empty()
                && b.len() <= 63
                && b.iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}

/// Why `host` can't carry a secret, or `None`.
pub fn host_problem(host: &str) -> Option<String> {
    if !host_shaped(host) {
        return Some(format!("{host} is not a host name"));
    }
    let bare = host.strip_prefix("*.").unwrap_or(host);
    RESERVED_HOSTS
        .iter()
        .find(|r| {
            bare == **r || bare.ends_with(&format!(".{r}")) || r.ends_with(&format!(".{bare}"))
        })
        .map(|r| format!("Quark already signs in to {r}"))
}

/// Headers a secret must not replace.
const RESERVED_HEADERS: &[&str] = &[
    "host",
    "cookie",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
];

/// Why `header` can't carry a secret, or `None`.
pub fn header_problem(header: &str) -> Option<String> {
    let b = header.as_bytes();
    let shaped = !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-');
    if !shaped || RESERVED_HEADERS.contains(&header.to_ascii_lowercase().as_str()) {
        return Some(format!("{header:?} is not a header a secret can travel in"));
    }
    None
}

/// What the Project's org allows: hosts `None` is any host; a listed name
/// covers its subdomains, `*.name` only its subdomains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Rules {
    pub allowed: bool,
    pub value_mode: bool,
    pub hosts: Option<Vec<String>>,
    #[serde(default)]
    pub blocked: Vec<String>,
}

impl Rules {
    /// Off a Quark Cluster: the person's own machine, so anything.
    pub fn local() -> Self {
        Self {
            allowed: true,
            value_mode: true,
            hosts: None,
            blocked: vec![],
        }
    }
}

/// Whether policy entry `d` covers host pattern `h` (quark-control's
/// `secrets::covers`).
fn covers(d: &str, h: &str) -> bool {
    let bare = h.strip_prefix("*.").unwrap_or(h);
    match d.strip_prefix("*.") {
        Some(sub) => h == d || bare.ends_with(&format!(".{sub}")),
        None => bare == d || bare.ends_with(&format!(".{d}")),
    }
}

impl Rules {
    pub fn allows(&self, host: &str) -> bool {
        self.allowed
            && !self.blocked.iter().any(|b| covers(b, host))
            && self
                .hosts
                .as_ref()
                .is_none_or(|hs| hs.iter().any(|d| covers(d, host)))
    }
}

/// What the Project's runtime offers: the org's rules, and whether secrets
/// can be kept at a Quark Cluster's edge.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CloudRules {
    #[serde(flatten)]
    pub rules: Rules,
    #[serde(default)]
    pub edge: bool,
}

/// Why Quark Cloud refused a secret.
#[derive(Debug)]
pub enum Refused {
    /// The org's policy (403 `policy`).
    Policy(String),
    /// The secret itself (422, or 400).
    Invalid(String),
    Unavailable(anyhow::Error),
}

/// Quark Cloud, as a core of a Quark Cluster reaches it ([`crate::remote_core::Core`]).
#[async_trait]
pub trait Cloud: Send + Sync {
    /// The org's rules; `None` from an older Quark Cloud.
    async fn rules(&self) -> anyhow::Result<Option<CloudRules>>;
    /// Add or change a secret: `body` is `{mode, hosts, header, prefix,
    /// value?}`, with a value only at the edge.
    async fn put(&self, project: &str, id: &str, body: serde_json::Value) -> Result<(), Refused>;
    async fn remove(&self, project: &str, id: &str) -> anyhow::Result<()>;
}

static CLOUD: OnceLock<Arc<dyn Cloud>> = OnceLock::new();

/// Set once by a core whose Quark Cloud keeps its org's policy.
pub fn set_cloud(c: Arc<dyn Cloud>) {
    let _ = CLOUD.set(c);
}

pub fn cloud() -> Option<Arc<dyn Cloud>> {
    CLOUD.get().cloned()
}

/// Makes worker hosts that run one Project's workers alone, so their egress
/// can carry its secrets ([`crate::worker_hosts`]).
pub trait ProjectHosts: Send + Sync {
    /// Gives `project` a worker host of its own, if it has none yet.
    fn ensure(&self, project: &str);
}

static HOSTS: OnceLock<Arc<dyn ProjectHosts>> = OnceLock::new();

/// Set once by a core with Quark Cluster worker hosts.
pub fn set_hosts(h: Arc<dyn ProjectHosts>) {
    let _ = HOSTS.set(h);
}

/// `project` keeps a secret at the edge: it needs a worker host of its own.
pub fn ensure_host(project: &str) {
    if let Some(h) = HOSTS.get() {
        h.ensure(project);
    }
}

static STORE: OnceLock<Arc<Store>> = OnceLock::new();

/// Lets [`env_for`] read the Projects' secrets.
pub fn serve(store: Arc<Store>) {
    let _ = STORE.set(store);
}

/// Reads every Project's real-value secret once, so that its value is
/// hidden ([`quark_redact::remember`]) from the first transcript line or
/// screen a running worker shows after quarkd starts, not only from the
/// next launch. Values are read and dropped; nothing is logged but counts.
pub async fn remember_values(store: &Store, secrets: &dyn quark_supervisor::Secrets) {
    let rows = match store.project_secrets_with_values() {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "could not list the Projects' secrets");
            return;
        }
    };
    let mut missing = 0;
    for (project, id) in &rows {
        if !matches!(
            secrets.lookup(&service(project, id)).await,
            quark_supervisor::Lookup::Found(_)
        ) {
            missing += 1;
        }
    }
    if missing > 0 {
        tracing::warn!(
            secrets = rows.len(),
            missing,
            "some Project secrets could not be read"
        );
    }
}

/// The variables `rows` give a worker: a stand-in for a secret at the edge,
/// a secret reference the supervisor resolves for one with the real value.
pub fn env_of(rows: &[ProjectSecretRow]) -> Vec<(String, String)> {
    rows.iter()
        .map(|r| match r.mode.as_str() {
            "edge" => (r.env.clone(), placeholder(&r.id)),
            _ => quark_supervisor::secrets::reference(&r.env, &service(&r.project_id, &r.id)),
        })
        .collect()
}

/// The environment `project`'s workers start with for its secrets.
/// A launch that really starts is stamped by [`LaunchedSecrets`].
pub fn env_for(project: &str) -> Vec<(String, String)> {
    let Some(store) = STORE.get() else {
        return vec![];
    };
    match store.project_secrets(project) {
        Ok(rows) => env_of(&rows),
        Err(e) => {
            tracing::warn!(%project, error = %e, "could not read the Project's secrets");
            vec![]
        }
    }
}

/// Stamps `ids` of `project` as given to a worker, at the current time.
/// Best effort: a failure is logged (ids and project only, never a
/// value) and never stops or delays the launch that just started.
/// Call only once the launch is known to have started.
pub fn record_used(project: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let Some(store) = STORE.get() else {
        return;
    };
    if let Err(e) = store.mark_project_secrets_used(project, ids, &crate::now_rfc3339()) {
        tracing::warn!(%project, secrets = ids.len(), error = %e, "could not record that a worker received a secret");
    }
}

/// The supervisor's [`quark_supervisor::Launched`] hook: a worker just
/// started with `env` (pre-resolution, so secret references and edge
/// stand-ins are still named, never values). Stamps the Project's
/// secrets that env names, for every launch kind the supervisor makes:
/// spawn, relaunch, wake and recovery.
pub struct LaunchedSecrets;

impl quark_supervisor::Launched for LaunchedSecrets {
    fn launched(
        &self,
        project: &quark_core::ProjectId,
        env: &std::collections::BTreeMap<String, String>,
    ) {
        let project = project.as_str();
        let prefix = format!("keychain:quark/projects/{project}/secrets/");
        let ids: Vec<String> = env
            .values()
            .filter_map(|v| {
                v.strip_prefix(&prefix)
                    .filter(|id| !id.is_empty() && !id.contains('/'))
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        v.strip_prefix("quark-edge-secret-")
                            .filter(|id| !id.is_empty())
                            .map(ToOwned::to_owned)
                    })
            })
            .collect();
        record_used(project, &ids);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        assert_eq!(env_problem("HF_TOKEN"), None);
        assert_eq!(env_problem("_X1"), None);
        for bad in [
            "",
            "hf_token",
            "1X",
            "HF-TOKEN",
            "QUARK_X",
            "AWS_SECRET_ACCESS_KEY",
            "GH_TOKEN",
            "PATH",
            "LD_PRELOAD",
        ] {
            assert!(env_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn hosts() {
        for ok in ["huggingface.co", "*.huggingface.co", "api.groq.com"] {
            assert_eq!(host_problem(ok), None, "{ok}");
        }
        for bad in [
            "*",
            "*.co",
            "localhost",
            "HF.co",
            "https://huggingface.co",
            "github.com",
            "api.github.com",
            "x.atlassian.net",
            "*.amazonaws.com",
            "s3.amazonaws.com",
        ] {
            assert!(host_problem(bad).is_some(), "{bad}");
        }
        // A broader name that holds a reserved one.
        assert!(host_problem("*.github.com").is_some());
    }

    #[test]
    fn headers() {
        assert_eq!(header_problem("Authorization"), None);
        assert_eq!(header_problem("X-API-Key"), None);
        for bad in ["", "Host", "cookie", "X API", "X:Y"] {
            assert!(header_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn rules() {
        let r = Rules {
            allowed: true,
            value_mode: false,
            hosts: Some(vec!["huggingface.co".into(), "*.groq.com".into()]),
            blocked: vec!["cdn.huggingface.co".into()],
        };
        for (h, ok) in [
            ("huggingface.co", true),
            ("*.huggingface.co", true),
            ("cdn.huggingface.co", false),
            ("api.groq.com", true),
            ("groq.com", false),
            ("evilhuggingface.co", false),
        ] {
            assert_eq!(r.allows(h), ok, "{h}");
        }
        assert!(Rules::local().allows("anything.example"));
    }

    #[test]
    fn a_worker_gets_a_stand_in_or_a_reference() {
        let row = |id: &str, env: &str, mode: &str| ProjectSecretRow {
            id: id.into(),
            project_id: "p1".into(),
            name: env.into(),
            env: env.into(),
            hosts: vec![],
            header: "Authorization".into(),
            prefix: "Bearer ".into(),
            mode: mode.into(),
            hint: "abcd".into(),
            set_at: String::new(),
            last_used: None,
        };
        let env = env_of(&[
            row("sec_a00001", "HF_TOKEN", "edge"),
            row("sec_b00001", "COSIGN_PASSWORD", "value"),
        ]);
        assert_eq!(
            env[0],
            ("HF_TOKEN".into(), "quark-edge-secret-sec_a00001".into())
        );
        assert_eq!(
            env[1],
            (
                "QUARK_SECRET_COSIGN_PASSWORD".into(),
                "keychain:quark/projects/p1/secrets/sec_b00001".into()
            )
        );
        assert!(id_ok(&new_id()));
        assert!(!id_ok("sec_A"));
    }

    #[test]
    fn a_launched_worker_stamps_the_secrets_its_env_names() {
        use quark_supervisor::Launched;
        use std::collections::BTreeMap;
        let store = std::sync::Arc::new(crate::store::Store::open_in_memory().unwrap());
        serve(store.clone());
        let row = |id: &str, project: &str, env: &str, mode: &str| ProjectSecretRow {
            id: id.into(),
            project_id: project.into(),
            name: env.into(),
            env: env.into(),
            hosts: vec![],
            header: "Authorization".into(),
            prefix: "Bearer ".into(),
            mode: mode.into(),
            hint: "abcd".into(),
            set_at: String::new(),
            last_used: None,
        };
        store
            .put_project_secret(&row("sec_a00001", "p1", "HF_TOKEN", "value"))
            .unwrap();
        store
            .put_project_secret(&row("sec_b00001", "p1", "GROQ_API_KEY", "edge"))
            .unwrap();
        store
            .put_project_secret(&row("sec_c00001", "p2", "HF_TOKEN", "value"))
            .unwrap();
        let env: BTreeMap<String, String> = [
            (
                "QUARK_SECRET_HF_TOKEN".into(),
                "keychain:quark/projects/p1/secrets/sec_a00001".into(),
            ),
            ("GROQ_API_KEY".into(), "quark-edge-secret-sec_b00001".into()),
            // Another project's secret, and a plain account key: ignored.
            (
                "QUARK_SECRET_OTHER".into(),
                "keychain:quark/projects/p2/secrets/sec_c00001".into(),
            ),
            (
                "QUARK_SECRET_API_KEY".into(),
                "keychain:quark/accounts/acc_1".into(),
            ),
        ]
        .into_iter()
        .collect();
        LaunchedSecrets.launched(&quark_core::ProjectId::from("p1"), &env);
        let used = |id: &str, project: &str| {
            store
                .project_secret(project, id)
                .unwrap()
                .unwrap()
                .last_used
                .is_some()
        };
        assert!(used("sec_a00001", "p1"));
        assert!(used("sec_b00001", "p1"));
        assert!(!used("sec_c00001", "p2"));
    }
}
