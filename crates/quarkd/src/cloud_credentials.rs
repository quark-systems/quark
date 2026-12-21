//! AWS credentials for a Project's workers on a Quark Cluster, from the cloud
//! account the Project chose (one of its owner's org's accounts on Quark
//! Cloud).
//!
//! AWS SDKs and the CLI take credentials from a container-credentials
//! endpoint (`AWS_CONTAINER_CREDENTIALS_FULL_URI`), which over plain http
//! must be on loopback. This core serves one on 127.0.0.1: a worker's
//! request carries its Project's own token (`AWS_CONTAINER_AUTHORIZATION_TOKEN`),
//! so one Project's workers can't take another's credentials, and the core
//! asks Quark Cloud for an hour's credentials for that Project's account,
//! kept in memory until 15 minutes before they expire (when AWS's own
//! clients start asking again), or until Quark Cloud says the account's
//! roles to pass changed: those ride on the session, so credentials from
//! before the change can't pass the new roles. The port and the secret the tokens come
//! from outlast a restart, so a resumed worker's environment still works.
//!
//! Workers on worker hosts can't reach this core's loopback port. The same
//! answer is also served on quarkd's own API under [`PREFIX`], which a
//! worker host's relay forwards from its own loopback, so their environment
//! names that instead ([`host_uri`]).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::sync::Mutex;

use crate::store::Store;

/// The variables a worker's AWS SDK reads.
pub const FULL_URI_ENV: &str = "AWS_CONTAINER_CREDENTIALS_FULL_URI";
pub const TOKEN_ENV: &str = "AWS_CONTAINER_AUTHORIZATION_TOKEN";

/// Credentials this close to expiring are asked for again: botocore
/// refreshes from 15 minutes before expiry.
const RENEW_BEFORE: Duration = Duration::from_secs(15 * 60);

/// The loopback port credentials are served on; `QUARK_AWS_CREDENTIALS_PORT`
/// sets another.
pub const DEFAULT_PORT: u16 = 47181;

/// Where quarkd's own API serves the same answer, for worker hosts.
pub const PREFIX: &str = "/v1/cloud-credentials";

/// Where credentials come from: Quark Cloud, for this runtime's owner.
#[async_trait::async_trait]
pub trait CredentialSource: Send + Sync {
    /// The container-credentials answer for `account`; `None` when Quark
    /// Cloud refuses.
    async fn credentials(&self, account: &str) -> anyhow::Result<Option<serde_json::Value>>;
}

#[async_trait::async_trait]
impl CredentialSource for crate::remote_core::Core {
    async fn credentials(&self, account: &str) -> anyhow::Result<Option<serde_json::Value>> {
        self.cloud_credentials(account).await
    }
}

pub struct CloudCredentials {
    store: Arc<Store>,
    source: Arc<dyn CredentialSource>,
    secret: [u8; 32],
    port: u16,
    /// Per account: the credentials, when they are asked for again, and the
    /// roles to pass Quark Cloud last listed when they were got (`None`: not
    /// listed then).
    cache: Mutex<HashMap<String, Cached>>,
}

type Cached = (serde_json::Value, OffsetDateTime, Option<Vec<String>>);

/// The roles to pass Quark Cloud last listed for `account`; `None` while it
/// lists no such account.
fn pass_roles(account: &str) -> Option<Vec<String>> {
    crate::person_agents::cloud_accounts()
        .into_iter()
        .find(|a| a.id == account)
        .map(|a| a.pass_roles)
}

static SERVING: OnceLock<Arc<CloudCredentials>> = OnceLock::new();

impl CloudCredentials {
    pub fn new(
        store: Arc<Store>,
        source: Arc<dyn CredentialSource>,
        port: u16,
        secret: [u8; 32],
    ) -> Self {
        Self {
            store,
            source,
            secret,
            port,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// The token a Project's workers present.
    fn token(&self, project: &str) -> String {
        let mut h = Sha256::new();
        h.update(self.secret);
        h.update(project.as_bytes());
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The environment a Project's agents start with: the endpoint and the
    /// Project's token. Every Project gets them, account or not, so an agent
    /// started before the Project chose an account (or that outlives a
    /// change) asks for whatever it uses now; the endpoint answers 404 while
    /// it uses none. (Whether its owner may still use it is Quark Cloud's to
    /// say, when credentials are asked for.)
    pub fn env_for(&self, project: &str) -> Vec<(String, String)> {
        let mut env = vec![
            (
                FULL_URI_ENV.into(),
                format!("http://127.0.0.1:{}/aws/{project}", self.port),
            ),
            (TOKEN_ENV.into(), self.token(project)),
        ];
        // AWS's SDKs and CLI need a region: the one the Project chose, else
        // its account's default (set when the agent starts).
        if let Some(r) = region_for(&self.store, project) {
            env.push(("AWS_REGION".into(), r.clone()));
            env.push(("AWS_DEFAULT_REGION".into(), r));
        }
        env
    }

    async fn credentials_for(&self, project: &str) -> Result<serde_json::Value, StatusCode> {
        let account = self
            .store
            .project_cloud_account(project)
            .ok()
            .flatten()
            .ok_or(StatusCode::NOT_FOUND)?;
        let mut cache = self.cache.lock().await;
        let now = OffsetDateTime::now_utc();
        let listed = pass_roles(&account);
        if let Some((c, until, kept)) = cache.get(&account) {
            // Roles to pass changed since: ask again. An account Quark Cloud
            // doesn't list (yet) keeps what it has; Quark Cloud decides.
            let changed = listed.is_some() && listed != *kept;
            if *until - RENEW_BEFORE > now && !changed {
                return Ok(c.clone());
            }
        }
        match self.source.credentials(&account).await {
            Ok(Some(c)) => {
                let until = c["Expiration"]
                    .as_str()
                    .and_then(|e| {
                        OffsetDateTime::parse(e, &time::format_description::well_known::Rfc3339)
                            .ok()
                    })
                    .unwrap_or(now + RENEW_BEFORE);
                cache.insert(account, (c.clone(), until, listed));
                Ok(c)
            }
            Ok(None) => {
                cache.remove(&account);
                Err(StatusCode::FORBIDDEN)
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "asking Quark Cloud for AWS credentials");
                Err(StatusCode::BAD_GATEWAY)
            }
        }
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/aws/{project}", get(answer))
            .with_state(self)
    }
}

async fn answer(
    State(c): State<Arc<CloudCredentials>>,
    Path(project): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    let want = c.token(&project);
    let got = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let same = got.len() == want.len()
        && got
            .bytes()
            .zip(want.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if !same {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match c.credentials_for(&project).await {
        Ok(v) => Json(v).into_response(),
        Err(s) => s.into_response(),
    }
}

/// The AWS region a Project's agents use: the one it chose, else its
/// chosen account's default as Quark Cloud last said; `None` without either.
pub fn region_for(store: &Store, project: &str) -> Option<String> {
    let account = store.project_cloud_account(project).ok().flatten()?;
    if let Some(r) = store.project_cloud_region(project).ok().flatten() {
        return Some(r);
    }
    crate::person_agents::cloud_accounts()
        .into_iter()
        .find(|a| a.id == account)
        .and_then(|a| a.default_region)
}

/// The secret Projects' tokens come from, kept in `<home>/remote`.
fn secret(home: &std::path::Path) -> anyhow::Result<[u8; 32]> {
    let path = home.join("remote").join("aws-credentials.key");
    if let Ok(b) = std::fs::read(&path) {
        if let Ok(k) = <[u8; 32]>::try_from(b.as_slice()) {
            return Ok(k);
        }
    }
    let mut k = [0u8; 32];
    k[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    k[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    std::fs::create_dir_all(path.parent().unwrap_or(home))?;
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(&tmp)?.write_all(&k)?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(k)
}

/// Makes this core's credentials known to the agents it starts from now
/// on; [`serve`] answers them. Before anything launches an agent.
pub fn prepare(
    home: &std::path::Path,
    store: Arc<Store>,
    source: Arc<dyn CredentialSource>,
) -> anyhow::Result<Arc<CloudCredentials>> {
    let port = std::env::var("QUARK_AWS_CREDENTIALS_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let c = Arc::new(CloudCredentials::new(store, source, port, secret(home)?));
    let _ = SERVING.set(c.clone());
    Ok(c)
}

/// Serves credentials on loopback.
pub async fn serve(c: Arc<CloudCredentials>) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", c.port)).await?;
    tracing::info!(
        port = c.port,
        "serving AWS credentials to Projects' workers"
    );
    Ok(tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, c.router()).await {
            tracing::error!(error = %e, "AWS credentials endpoint stopped");
        }
    }))
}

/// The credentials URI for a Project's workers on a worker host whose relay
/// forwards its loopback `port` to quarkd's API; `None` where this core
/// serves no credentials.
pub fn host_uri(project: &str, port: u16) -> Option<String> {
    SERVING
        .get()
        .map(|_| format!("http://127.0.0.1:{port}{PREFIX}/aws/{project}"))
}

/// The AWS environment a Project's agents start with, on a core serving
/// credentials; none elsewhere.
pub fn env_for(project: &str) -> Vec<(String, String)> {
    SERVING
        .get()
        .map(|c| c.env_for(project))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(std::sync::Mutex<u32>);

    #[async_trait::async_trait]
    impl CredentialSource for Fake {
        async fn credentials(&self, account: &str) -> anyhow::Result<Option<serde_json::Value>> {
            *self.0.lock().unwrap() += 1;
            Ok(account.starts_with("aws_dev").then(|| {
                serde_json::json!({"AccessKeyId": "ASIA", "SecretAccessKey": "s", "Token": "t",
                    "Expiration": (OffsetDateTime::now_utc() + Duration::from_secs(3600))
                        .format(&time::format_description::well_known::Rfc3339).unwrap()})
            }))
        }
    }

    #[tokio::test]
    async fn a_projects_workers_get_its_accounts_credentials_only() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let fake = Arc::new(Fake(std::sync::Mutex::new(0)));
        let home = tempfile::tempdir().unwrap();
        let key = secret(home.path()).unwrap();
        let c = Arc::new(CloudCredentials::new(
            store.clone(),
            fake.clone(),
            4242,
            key,
        ));
        // Before the Project chooses an account its agents already have the
        // endpoint, which answers 404 until it does.
        let early = c.env_for("p1");
        assert_eq!(early[0].1, "http://127.0.0.1:4242/aws/p1");
        {
            use tower::ServiceExt;
            let res = c
                .clone()
                .router()
                .oneshot(
                    axum::http::Request::get("/aws/p1")
                        .header("Authorization", &early[1].1)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "no account chosen");
        }
        store
            .set_project_cloud_account("p1", Some("aws_dev"))
            .unwrap();
        store
            .set_project_cloud_account("p2", Some("aws_gone"))
            .unwrap();
        let env = c.env_for("p1");
        assert_eq!(env, early, "the same environment once it chooses one");
        // After a restart: the same secret, so a resumed worker's token works.
        let again = secret(home.path()).unwrap();
        let c = Arc::new(CloudCredentials::new(
            store.clone(),
            fake.clone(),
            4242,
            again,
        ));
        assert_eq!(c.env_for("p1"), env);
        let app = c.clone().router();
        let ask = |project: &str, token: &str| {
            axum::http::Request::get(format!("/aws/{project}"))
                .header("Authorization", token)
                .body(axum::body::Body::empty())
                .unwrap()
        };
        use tower::ServiceExt;
        let res = app.clone().oneshot(ask("p1", &env[1].1)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let res = app.clone().oneshot(ask("p2", &env[1].1)).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::UNAUTHORIZED,
            "p1's token is p1's only"
        );
        let res = app.clone().oneshot(ask("p1", "nope")).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let res = app.clone().oneshot(ask("p1", &env[1].1)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(*fake.0.lock().unwrap(), 1, "kept until near expiry");
        let res = app.oneshot(ask("p2", &c.token("p2"))).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "Quark Cloud refused");
    }

    /// Roles to pass ride on the AWS session, so when Quark Cloud lists
    /// different ones for an account, credentials kept from before are asked
    /// for again instead of waiting out the hour.
    #[tokio::test]
    async fn new_roles_to_pass_drop_the_kept_credentials() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let fake = Arc::new(Fake(std::sync::Mutex::new(0)));
        let home = tempfile::tempdir().unwrap();
        let c = Arc::new(CloudCredentials::new(
            store.clone(),
            fake.clone(),
            4243,
            secret(home.path()).unwrap(),
        ));
        store
            .set_project_cloud_account("p1", Some("aws_dev_pass"))
            .unwrap();
        let listed = |roles: &[&str]| {
            crate::person_agents::set_cloud_accounts(vec![
                crate::person_agents::OwnerCloudAccount {
                    id: "aws_dev_pass".into(),
                    name: "Dev".into(),
                    account: "022707028066".into(),
                    provider: "aws".into(),
                    default_region: None,
                    pass_roles: roles.iter().map(|r| r.to_string()).collect(),
                },
            ])
        };
        listed(&[]);
        let asks = || *fake.0.lock().unwrap();
        c.credentials_for("p1").await.unwrap();
        c.credentials_for("p1").await.unwrap();
        assert_eq!(asks(), 1, "kept");
        listed(&["arn:aws:iam::022707028066:role/sandbox-cfn"]);
        c.credentials_for("p1").await.unwrap();
        assert_eq!(asks(), 2, "asked again for the new roles");
        c.credentials_for("p1").await.unwrap();
        assert_eq!(asks(), 2, "then kept again");
    }
}
