//! Postgres: the pool, migrations and every query the API makes.

use std::time::Duration;

use anyhow::Context;
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use quark_auth::{Jwks, Role};
use serde::Serialize;
use time::OffsetDateTime;
use tokio_postgres::Row;

use crate::secret;

const MIGRATIONS: &[(&str, &str)] = &[
    ("001_initial", include_str!("../migrations/001_initial.sql")),
    ("002_github", include_str!("../migrations/002_github.sql")),
    (
        "003_device_codes",
        include_str!("../migrations/003_device_codes.sql"),
    ),
    (
        "004_org_agents",
        include_str!("../migrations/004_org_agents.sql"),
    ),
    (
        "005_failed_clusters",
        include_str!("../migrations/005_failed_clusters.sql"),
    ),
    (
        "006_cluster_owner",
        include_str!("../migrations/006_cluster_owner.sql"),
    ),
    (
        "007_agent_policies",
        include_str!("../migrations/007_agent_policies.sql"),
    ),
    (
        "008_cluster_owner_backfill",
        include_str!("../migrations/008_cluster_owner_backfill.sql"),
    ),
    (
        "009_cluster_usage",
        include_str!("../migrations/009_cluster_usage.sql"),
    ),
    (
        "010_org_owners",
        include_str!("../migrations/010_org_owners.sql"),
    ),
    (
        "011_person_agents",
        include_str!("../migrations/011_person_agents.sql"),
    ),
    (
        "012_runtime_projects",
        include_str!("../migrations/012_runtime_projects.sql"),
    ),
    (
        "013_agent_consents",
        include_str!("../migrations/013_agent_consents.sql"),
    ),
    (
        "014_org_setup",
        include_str!("../migrations/014_org_setup.sql"),
    ),
    (
        "015_people_and_projects",
        include_str!("../migrations/015_people_and_projects.sql"),
    ),
    (
        "016_github_detail",
        include_str!("../migrations/016_github_detail.sql"),
    ),
    (
        "017_refused_sign_ins",
        include_str!("../migrations/017_refused_sign_ins.sql"),
    ),
    (
        "018_trackers",
        include_str!("../migrations/018_trackers.sql"),
    ),
    (
        "019_cloud_accounts",
        include_str!("../migrations/019_cloud_accounts.sql"),
    ),
    (
        "020_telemetry",
        include_str!("../migrations/020_telemetry.sql"),
    ),
    (
        "021_sign_in_allowlist",
        include_str!("../migrations/021_sign_in_allowlist.sql"),
    ),
    (
        "022_releases",
        include_str!("../migrations/022_releases.sql"),
    ),
    (
        "023_update_policy",
        include_str!("../migrations/023_update_policy.sql"),
    ),
    (
        "024_cloud_account_pass_roles",
        include_str!("../migrations/024_cloud_account_pass_roles.sql"),
    ),
    (
        "025_instance_alarms",
        include_str!("../migrations/025_instance_alarms.sql"),
    ),
    (
        "026_instance_settings",
        include_str!("../migrations/026_instance_settings.sql"),
    ),
    (
        "027_sign_in_quota",
        include_str!("../migrations/027_sign_in_quota.sql"),
    ),
    (
        "028_person_agent_method",
        include_str!("../migrations/028_person_agent_method.sql"),
    ),
    (
        "029_project_secrets",
        include_str!("../migrations/029_project_secrets.sql"),
    ),
    (
        "030_refresh_parent",
        include_str!("../migrations/030_refresh_parent.sql"),
    ),
    (
        "031_runtime_fleet",
        include_str!("../migrations/031_runtime_fleet.sql"),
    ),
    ("032_devices", include_str!("../migrations/032_devices.sql")),
    (
        "033_deleting_clusters",
        include_str!("../migrations/033_deleting_clusters.sql"),
    ),
    (
        "034_deleting_since",
        include_str!("../migrations/034_deleting_since.sql"),
    ),
];

/// The most one heartbeat adds to a Cluster's awake time: a little over the
/// core's minute between beats, so a missed beat still counts but the first
/// beat after a long sleep adds no more than one.
const MAX_AWAKE_PER_BEAT: f64 = 90.0;
/// Held while migrating, so two tasks starting together don't race.
const MIGRATION_LOCK: i64 = 0x5155_4152_4b43_5031; // "QUARKCP1"

/// What polling a device code finds.
pub enum DevicePoll {
    /// Not approved yet.
    Pending,
    /// Approved: the device gets a sign-in for this person.
    Approved { user_id: String, device: String },
    /// Expired, spent or never issued.
    Unknown,
}

#[derive(Clone)]
pub struct Db {
    pool: Pool,
}

/// How to reach Postgres. `tls` is required for anything but a local test
/// database; `ca_pem` adds roots (RDS signs with its own CA).
pub struct DbConfig {
    /// A `postgres://` URL or a `key=value` connection string.
    pub url: String,
    pub tls: bool,
    pub ca_pem: Option<String>,
}

impl DbConfig {
    /// A `key=value` connection string from its parts, as RDS hands them
    /// out (the password from its managed secret). Values are quoted, so a
    /// password may hold any character.
    pub fn conninfo(host: &str, port: u16, dbname: &str, user: &str, password: &str) -> String {
        let q = |v: &str| format!("'{}'", v.replace('\\', "\\\\").replace('\'', "\\'"));
        format!(
            "host={} port={port} dbname={} user={} password={}",
            q(host),
            q(dbname),
            q(user),
            q(password)
        )
    }
}

impl Db {
    pub async fn connect(cfg: &DbConfig) -> anyhow::Result<Self> {
        let pg: tokio_postgres::Config = cfg.url.parse().context("parsing the database URL")?;
        let mgr_cfg = ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        };
        let mgr = if cfg.tls {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            if let Some(pem) = &cfg.ca_pem {
                use rustls::pki_types::pem::PemObject;
                for c in rustls::pki_types::CertificateDer::pem_slice_iter(pem.as_bytes()) {
                    roots
                        .add(c.context("reading the database CA bundle")?)
                        .context("adding a database CA")?;
                }
            }
            let tls = rustls::ClientConfig::builder_with_provider(
                rustls::crypto::aws_lc_rs::default_provider().into(),
            )
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
            Manager::from_config(
                pg,
                tokio_postgres_rustls::MakeRustlsConnect::new(tls),
                mgr_cfg,
            )
        } else {
            Manager::from_config(pg, tokio_postgres::NoTls, mgr_cfg)
        };
        let pool = Pool::builder(mgr)
            .max_size(8)
            .wait_timeout(Some(Duration::from_secs(10)))
            .runtime(deadpool_postgres::Runtime::Tokio1)
            .build()?;
        let db = Self { pool };
        db.migrate().await?;
        Ok(db)
    }

    async fn migrate(&self) -> anyhow::Result<()> {
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        tx.execute("SELECT pg_advisory_xact_lock($1)", &[&MIGRATION_LOCK])
            .await?;
        tx.batch_execute(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                name TEXT PRIMARY KEY,
                applied_at TIMESTAMPTZ NOT NULL DEFAULT now())",
        )
        .await?;
        for (name, sql) in MIGRATIONS {
            let done = tx
                .query_opt("SELECT 1 FROM schema_migrations WHERE name = $1", &[name])
                .await?
                .is_some();
            if !done {
                tx.batch_execute(sql)
                    .await
                    .with_context(|| format!("migration {name}"))?;
                tx.execute("INSERT INTO schema_migrations (name) VALUES ($1)", &[name])
                    .await?;
                tracing::info!(migration = name, "applied");
            }
        }
        tx.commit().await?;
        Ok(())
    }

    async fn conn(&self) -> anyhow::Result<deadpool_postgres::Object> {
        Ok(self.pool.get().await?)
    }

    pub async fn ping(&self) -> anyhow::Result<()> {
        self.conn().await?.execute("SELECT 1", &[]).await?;
        Ok(())
    }

    // ---- update policy ------------------------------------------------

    /// The org's update policy, if an admin set one.
    pub async fn update_policy(&self, org_id: &str) -> anyhow::Result<Option<UpdatePolicyRow>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT p.mode, p.day, p.hour, p.set_by, u.name, p.set_at
                 FROM org_updates p LEFT JOIN users u ON u.id = p.set_by
                 WHERE p.org_id = $1",
                &[&org_id],
            )
            .await?;
        Ok(row.map(|r| UpdatePolicyRow {
            org_id: org_id.to_string(),
            mode: r.get(0),
            day: r.get(1),
            hour: r.get(2),
            set_by: r.get(3),
            set_by_name: r.get(4),
            set_at: r.get(5),
        }))
    }

    pub async fn set_update_policy(
        &self,
        org_id: &str,
        mode: &str,
        day: i16,
        hour: i16,
        by: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO org_updates (org_id, mode, day, hour, set_by)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (org_id) DO UPDATE
                    SET mode = EXCLUDED.mode, day = EXCLUDED.day, hour = EXCLUDED.hour,
                        set_by = EXCLUDED.set_by, set_at = now()",
                &[&org_id, &mode, &day, &hour, &by],
            )
            .await?;
        Ok(())
    }

    /// The org's stored custom secrets policy (src/secrets.rs), if one was set.
    pub async fn secret_policy(&self, org_id: &str) -> anyhow::Result<Option<SecretPolicyRow>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT p.allowed, p.value_mode, p.hosts, p.blocked, u.name, p.set_at
                 FROM org_secret_policy p LEFT JOIN users u ON u.id = p.set_by
                 WHERE p.org_id = $1",
                &[&org_id],
            )
            .await?;
        Ok(row.map(|r| SecretPolicyRow {
            allowed: r.get(0),
            value_mode: r.get(1),
            hosts: r.get(2),
            blocked: r.get(3),
            set_by_name: r.get(4),
            set_at: r.get(5),
        }))
    }

    pub async fn set_secret_policy(
        &self,
        org_id: &str,
        allowed: bool,
        value_mode: bool,
        hosts: Option<&[String]>,
        blocked: &[String],
        by: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO org_secret_policy (org_id, allowed, value_mode, hosts, blocked, set_by)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (org_id) DO UPDATE
                    SET allowed = EXCLUDED.allowed, value_mode = EXCLUDED.value_mode,
                        hosts = EXCLUDED.hosts, blocked = EXCLUDED.blocked,
                        set_by = EXCLUDED.set_by, set_at = now()",
                &[&org_id, &allowed, &value_mode, &hosts, &blocked, &by],
            )
            .await?;
        Ok(())
    }

    /// Records what a runtime's project keeps for a secret: its mode and hosts, never its value.
    pub async fn put_project_secret(
        &self,
        data_plane: &str,
        project: &str,
        secret: &str,
        mode: &str,
        hosts: &[String],
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO project_secrets (data_plane_id, project_id, secret_id, mode, hosts)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (data_plane_id, project_id, secret_id) DO UPDATE
                    SET mode = EXCLUDED.mode, hosts = EXCLUDED.hosts, set_at = now()",
                &[&data_plane, &project, &secret, &mode, &hosts],
            )
            .await?;
        Ok(())
    }

    pub async fn remove_project_secret(
        &self,
        data_plane: &str,
        project: &str,
        secret: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM project_secrets
                 WHERE data_plane_id = $1 AND project_id = $2 AND secret_id = $3",
                &[&data_plane, &project, &secret],
            )
            .await?;
        Ok(())
    }

    /// The org's projects' secrets: how many, in how many projects, and how many keep the real value.
    pub async fn project_secret_counts(&self, org_id: &str) -> anyhow::Result<(i64, i64, i64)> {
        let r = self
            .conn()
            .await?
            .query_one(
                "SELECT count(*), count(DISTINCT (s.data_plane_id, s.project_id)),
                        count(*) FILTER (WHERE s.mode = 'value')
                 FROM project_secrets s JOIN data_planes d ON d.id = s.data_plane_id
                 WHERE d.org_id = $1",
                &[&org_id],
            )
            .await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    }

    /// Every org whose runtimes Quark Cloud upgrades on its own.
    pub async fn automatic_update_policies(&self) -> anyhow::Result<Vec<UpdatePolicyRow>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT p.org_id, p.mode, p.day, p.hour, p.set_by, u.name, p.set_at
                 FROM org_updates p LEFT JOIN users u ON u.id = p.set_by
                 WHERE p.mode <> 'manual' ORDER BY p.org_id",
                &[],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| UpdatePolicyRow {
                org_id: r.get(0),
                mode: r.get(1),
                day: r.get(2),
                hour: r.get(3),
                set_by: r.get(4),
                set_by_name: r.get(5),
                set_at: r.get(6),
            })
            .collect())
    }

    // ---- releases -----------------------------------------------------

    /// Records a release once; a release already recorded stays as it was.
    pub async fn record_release(&self, r: &crate::releases::Release) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO cloud_releases (id, version, commit, previous, deployed_at, deployed_by, hotfix,
                    changes, images)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT (id) DO NOTHING",
                &[
                    &r.id,
                    &r.version,
                    &r.commit,
                    &r.previous,
                    &r.deployed_at,
                    &r.deployed_by,
                    &r.hotfix,
                    &serde_json::to_value(&r.changes)?,
                    &serde_json::to_value(&r.images)?,
                ],
            )
            .await?;
        Ok(())
    }

    /// Releases, newest first.
    pub async fn releases(&self, limit: i64) -> anyhow::Result<Vec<crate::releases::Release>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT id, version, commit, previous, deployed_at, deployed_by, hotfix, changes, images
                 FROM cloud_releases ORDER BY deployed_at DESC, id DESC LIMIT $1",
                &[&limit],
            )
            .await?;
        rows.iter()
            .map(|r| {
                Ok(crate::releases::Release {
                    id: r.get(0),
                    version: r.get(1),
                    commit: r.get(2),
                    previous: r.get(3),
                    deployed_at: r.get(4),
                    deployed_by: r.get(5),
                    hotfix: r.get(6),
                    changes: serde_json::from_value(r.get(7))?,
                    images: serde_json::from_value(r.get(8))?,
                })
            })
            .collect()
    }

    // ---- sign-in ------------------------------------------------------

    pub async fn put_login_state(&self, s: &LoginState) -> anyhow::Result<()> {
        let c = self.conn().await?;
        c.execute("DELETE FROM login_states WHERE expires_at < now()", &[])
            .await?;
        c.execute(
            "INSERT INTO login_states
               (state_hash, provider, redirect_uri, app_state, code_challenge, device, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            &[
                &s.state_hash,
                &s.provider,
                &s.redirect_uri,
                &s.app_state,
                &s.code_challenge,
                &s.device,
                &s.expires_at,
            ],
        )
        .await?;
        Ok(())
    }

    /// Take (and delete) an unexpired login state.
    pub async fn take_login_state(&self, state_hash: &str) -> anyhow::Result<Option<LoginState>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "DELETE FROM login_states WHERE state_hash = $1 AND expires_at > now()
                 RETURNING state_hash, provider, redirect_uri, app_state, code_challenge, device, expires_at",
                &[&state_hash],
            )
            .await?;
        Ok(row.map(|r| LoginState {
            state_hash: r.get(0),
            provider: r.get(1),
            redirect_uri: r.get(2),
            app_state: r.get(3),
            code_challenge: r.get(4),
            device: r.get(5),
            expires_at: r.get(6),
        }))
    }

    /// The user an identity belongs to, made on first sign-in.
    pub async fn upsert_identity(
        &self,
        provider: &str,
        subject: &str,
        login: Option<&str>,
        name: &str,
    ) -> anyhow::Result<User> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let existing = tx
            .query_opt(
                "SELECT user_id FROM identities WHERE provider = $1 AND subject = $2 FOR UPDATE",
                &[&provider, &subject],
            )
            .await?;
        let user_id: String = match existing {
            Some(r) => {
                let id: String = r.get(0);
                tx.execute(
                    "UPDATE identities SET login = $3 WHERE provider = $1 AND subject = $2",
                    &[&provider, &subject, &login],
                )
                .await?;
                tx.execute(
                    "UPDATE users SET name = $2, login = $3 WHERE id = $1",
                    &[&id, &name, &login],
                )
                .await?;
                id
            }
            None => {
                let id = secret::id("usr");
                tx.execute(
                    "INSERT INTO users (id, name, login) VALUES ($1, $2, $3)",
                    &[&id, &name, &login],
                )
                .await?;
                tx.execute(
                    "INSERT INTO identities (provider, subject, user_id, login) VALUES ($1, $2, $3, $4)",
                    &[&provider, &subject, &id, &login],
                )
                .await?;
                id
            }
        };
        tx.commit().await?;
        self.user(&user_id)
            .await?
            .context("user vanished after sign-in")
    }

    /// The person's identity with `provider`: (subject, login).
    pub async fn identity_of(
        &self,
        user_id: &str,
        provider: &str,
    ) -> anyhow::Result<Option<(String, Option<String>)>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT subject, login FROM identities WHERE user_id = $1 AND provider = $2",
                &[&user_id, &provider],
            )
            .await?;
        Ok(row.map(|r| (r.get(0), r.get(1))))
    }

    /// Every way `user_id` signs in, oldest first.
    pub async fn identities(&self, user_id: &str) -> anyhow::Result<Vec<Identity>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT provider, login, created_at FROM identities WHERE user_id = $1 ORDER BY created_at",
                &[&user_id],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| Identity {
                provider: r.get(0),
                login: r.get(1),
                since: r.get(2),
            })
            .collect())
    }

    /// The GitHub App installation `org` links, if any.
    pub async fn org_github(&self, org_id: &str) -> anyhow::Result<Option<(i64, String)>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT github_installation, github_account FROM orgs
                  WHERE id = $1 AND github_installation IS NOT NULL",
                &[&org_id],
            )
            .await?;
        Ok(row.map(|r| (r.get(0), r.get::<_, Option<String>>(1).unwrap_or_default())))
    }

    /// Link `org` to an installation, or unlink it with `None`. `false`
    /// when another org already links that installation.
    pub async fn set_org_github(
        &self,
        org_id: &str,
        link: Option<GitHubLink<'_>>,
    ) -> anyhow::Result<bool> {
        let (id, account, kind, by) = match link {
            Some(l) => (
                Some(l.installation),
                Some(l.account),
                Some(l.kind),
                Some(l.by),
            ),
            None => (None, None, None, None),
        };
        match self
            .conn()
            .await?
            .execute(
                "UPDATE orgs SET github_installation = $2, github_account = $3, github_account_kind = $4,
                        github_linked_by = $5, github_linked_at = CASE WHEN $2::bigint IS NULL THEN NULL ELSE now() END
                  WHERE id = $1",
                &[&org_id, &id, &account, &kind, &by],
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Who linked the org's installation, when, and the account's kind.
    pub async fn org_github_detail(
        &self,
        org_id: &str,
    ) -> anyhow::Result<Option<(Option<String>, Option<User>, Option<OffsetDateTime>)>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                &format!(
                    "SELECT o.github_account_kind, u.id, u.name, u.login, {}, o.github_linked_at
                       FROM orgs o LEFT JOIN users u ON u.id = o.github_linked_by
                      WHERE o.id = $1 AND o.github_installation IS NOT NULL",
                    avatar_sql("u.id")
                ),
                &[&org_id],
            )
            .await?;
        Ok(row.map(|r| {
            let by = r.get::<_, Option<String>>(1).map(|id| User {
                id,
                name: r.get(2),
                login: r.get(3),
                avatar_url: r.get(4),
            });
            (r.get(0), by, r.get(5))
        }))
    }

    /// Each agent kind's members of `org` who signed in to it themselves:
    /// (kind, user, set_at), by kind then name. Codex signed in with a
    /// ChatGPT plan is kind `codex:chatgpt`, Claude with an Anthropic API
    /// key `claude:api_key`, Kiro with a Builder ID `kiro:sso`.
    pub async fn org_person_agents(
        &self,
        org_id: &str,
    ) -> anyhow::Result<Vec<(String, User, OffsetDateTime)>> {
        Ok(self
            .conn()
            .await?
            .query(
                &format!(
                    "SELECT CASE WHEN a.method IN ('chatgpt', 'api_key', 'sso') THEN a.kind || ':' || a.method ELSE a.kind END,
                            u.id, u.name, u.login, {}, a.set_at
                       FROM person_agents a JOIN memberships m ON m.user_id = a.user_id AND m.org_id = $1
                       JOIN users u ON u.id = a.user_id
                      ORDER BY a.kind, lower(u.name)",
                    avatar_sql("u.id")
                ),
                &[&org_id],
            )
            .await?
            .iter()
            .map(|r| {
                (
                    r.get(0),
                    User {
                        id: r.get(1),
                        name: r.get(2),
                        login: r.get(3),
                        avatar_url: r.get(4),
                    },
                    r.get(5),
                )
            })
            .collect())
    }

    /// The agents `org` provides: (kind, hint), by kind.
    pub async fn org_agents(&self, org_id: &str) -> anyhow::Result<Vec<(String, String)>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT kind, hint FROM org_agents WHERE org_id = $1 ORDER BY kind",
                &[&org_id],
            )
            .await?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// The org's agent policies that differ from the default (allowed, either way).
    pub async fn agent_policies(&self, org_id: &str) -> anyhow::Result<Vec<AgentPolicy>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT harness, allowed, subscription, api_key FROM org_agent_policies
                 WHERE org_id = $1 ORDER BY harness",
                &[&org_id],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| AgentPolicy {
                harness: r.get(0),
                allowed: r.get(1),
                subscription: r.get(2),
                api_key: r.get(3),
            })
            .collect())
    }

    pub async fn set_agent_policy(
        &self,
        org_id: &str,
        p: &AgentPolicy,
        set_by: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO org_agent_policies (org_id, harness, allowed, subscription, api_key, set_by)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (org_id, harness) DO UPDATE
                    SET allowed = EXCLUDED.allowed, subscription = EXCLUDED.subscription,
                        api_key = EXCLUDED.api_key, set_by = EXCLUDED.set_by, set_at = now()",
                &[&org_id, &p.harness, &p.allowed, &p.subscription, &p.api_key, &set_by],
            )
            .await?;
        Ok(())
    }

    /// The org's telemetry policy, if an admin set one.
    pub async fn telemetry_policy(
        &self,
        org_id: &str,
    ) -> anyhow::Result<Option<TelemetryPolicyRow>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT t.default_level, t.floor, t.max, t.set_by, u.name, t.set_at
                 FROM org_telemetry t LEFT JOIN users u ON u.id = t.set_by
                 WHERE t.org_id = $1",
                &[&org_id],
            )
            .await?;
        Ok(row.map(|r| TelemetryPolicyRow {
            default_level: r.get(0),
            floor: r.get(1),
            max: r.get(2),
            set_by: r.get(3),
            set_by_name: r.get(4),
            set_at: r.get(5),
        }))
    }

    pub async fn set_telemetry_policy(
        &self,
        org_id: &str,
        default_level: &str,
        floor: &str,
        max: &str,
        by: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO org_telemetry (org_id, default_level, floor, max, set_by)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (org_id) DO UPDATE
                    SET default_level = EXCLUDED.default_level, floor = EXCLUDED.floor,
                        max = EXCLUDED.max, set_by = EXCLUDED.set_by, set_at = now()",
                &[&org_id, &default_level, &floor, &max, &by],
            )
            .await?;
        Ok(())
    }

    /// A member's own telemetry level and the notice they agreed to.
    pub async fn member_telemetry(
        &self,
        org_id: &str,
        user_id: &str,
    ) -> anyhow::Result<Option<MemberTelemetry>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT telemetry_level, telemetry_agreed, telemetry_agreed_at FROM memberships
                 WHERE org_id = $1 AND user_id = $2",
                &[&org_id, &user_id],
            )
            .await?;
        Ok(row.map(|r| MemberTelemetry {
            level: r.get(0),
            agreed: r.get(1),
            agreed_at: r.get(2),
        }))
    }

    /// Sets a member's own level; `None` goes back to the org's default.
    pub async fn set_member_telemetry(
        &self,
        org_id: &str,
        user_id: &str,
        level: Option<&str>,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE memberships SET telemetry_level = $3 WHERE org_id = $1 AND user_id = $2",
                &[&org_id, &user_id, &level],
            )
            .await?;
        Ok(())
    }

    /// Records that a member read the org's telemetry notice and agreed to
    /// the required level it named.
    pub async fn agree_telemetry(
        &self,
        org_id: &str,
        user_id: &str,
        floor: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE memberships SET telemetry_agreed = $3, telemetry_agreed_at = now()
                 WHERE org_id = $1 AND user_id = $2",
                &[&org_id, &user_id, &floor],
            )
            .await?;
        Ok(())
    }

    /// The org's setup as Home shows it.
    pub async fn org_setup(&self, org_id: &str) -> anyhow::Result<OrgSetup> {
        let r = self
            .conn()
            .await?
            .query_one(
                "SELECT
                   EXISTS (SELECT 1 FROM orgs o WHERE o.id = $1 AND o.github_installation IS NOT NULL),
                   COALESCE((SELECT agents_chosen FROM org_setup WHERE org_id = $1), false)
                     OR EXISTS (SELECT 1 FROM org_agent_policies p WHERE p.org_id = $1),
                   EXISTS (SELECT 1 FROM invitations i WHERE i.org_id = $1)
                     OR (SELECT count(*) FROM memberships m WHERE m.org_id = $1) > 1,
                   COALESCE((SELECT invite_skipped FROM org_setup WHERE org_id = $1), false),
                   (SELECT count(*) FROM runtime_projects p JOIN data_planes d ON d.id = p.data_plane_id
                     WHERE d.org_id = $1),
                   (SELECT count(*) FROM data_planes WHERE org_id = $1 AND status IN ('pending', 'active'))",
                &[&org_id],
            )
            .await?;
        Ok(OrgSetup {
            github_connected: r.get(0),
            agents_chosen: r.get(1),
            invited: r.get(2),
            invite_skipped: r.get(3),
            projects: r.get(4),
        })
    }

    /// Marks a setup step done: `agents_chosen` or `invite_skipped`.
    pub async fn mark_setup(&self, org_id: &str, step: SetupStep) -> anyhow::Result<()> {
        let sql = match step {
            SetupStep::AgentsChosen => {
                "INSERT INTO org_setup (org_id, agents_chosen) VALUES ($1, true)
                 ON CONFLICT (org_id) DO UPDATE SET agents_chosen = true"
            }
            SetupStep::InviteSkipped => {
                "INSERT INTO org_setup (org_id, invite_skipped) VALUES ($1, true)
                 ON CONFLICT (org_id) DO UPDATE SET invite_skipped = true"
            }
        };
        self.conn().await?.execute(sql, &[&org_id]).await?;
        Ok(())
    }

    /// The org at a glance for any member: its admins, and how many people,
    /// open invitations, people with a sign-in of their own, and projects.
    pub async fn org_summary(&self, org_id: &str) -> anyhow::Result<OrgSummary> {
        let admins = self
            .members(org_id)
            .await?
            .into_iter()
            .filter(|m| m.role == Role::Admin)
            .map(|m| m.user)
            .collect();
        let r = self
            .conn()
            .await?
            .query_one(
                "SELECT
                   (SELECT count(*) FROM memberships WHERE org_id = $1),
                   (SELECT count(*) FROM invitations WHERE org_id = $1 AND accepted_at IS NULL AND expires_at > now()),
                   (SELECT count(DISTINCT m.user_id) FROM memberships m JOIN person_agents a ON a.user_id = m.user_id
                     WHERE m.org_id = $1),
                   (SELECT count(*) FROM runtime_projects p JOIN data_planes d ON d.id = p.data_plane_id
                     WHERE d.org_id = $1),
                   (SELECT count(*) FROM data_planes WHERE org_id = $1 AND status IN ('pending', 'active'))",
                &[&org_id],
            )
            .await?;
        Ok(OrgSummary {
            admins,
            people: r.get(0),
            invited: r.get(1),
            connected_people: r.get(2),
            projects: r.get(3),
            runtimes: r.get(4),
        })
    }

    /// The one-time agreements the org's admins accepted, first given first.
    pub async fn agent_consents(&self, org_id: &str) -> anyhow::Result<Vec<AgentConsent>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT c.harness, c.consent, c.given_by, u.name, c.given_at
                 FROM org_agent_consents c JOIN users u ON u.id = c.given_by
                 WHERE c.org_id = $1 ORDER BY c.given_at",
                &[&org_id],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| AgentConsent {
                harness: r.get(0),
                consent: r.get(1),
                by: r.get(2),
                by_name: r.get(3),
                at: r.get(4),
            })
            .collect())
    }

    /// Records that `by` accepted it for the org. Accepting again keeps the first.
    pub async fn give_agent_consent(
        &self,
        org_id: &str,
        harness: &str,
        consent: &str,
        by: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO org_agent_consents (org_id, harness, consent, given_by)
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
                &[&org_id, &harness, &consent, &by],
            )
            .await?;
        Ok(())
    }

    pub async fn set_org_agent(
        &self,
        org_id: &str,
        kind: &str,
        hint: &str,
        set_by: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO org_agents (org_id, kind, hint, set_by) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (org_id, kind) DO UPDATE
                    SET hint = EXCLUDED.hint, set_by = EXCLUDED.set_by, set_at = now()",
                &[&org_id, &kind, &hint, &set_by],
            )
            .await?;
        Ok(())
    }

    /// A person's own agent sign-ins: (kind, hint, since).
    pub async fn person_agents(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<(String, String, OffsetDateTime)>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT kind, hint, set_at FROM person_agents WHERE user_id = $1 ORDER BY kind",
                &[&user_id],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }

    /// The latest quota reading of each of `user_id`'s own sign-ins, by
    /// kind, from whichever of their runtimes reported last.
    pub async fn sign_in_quota(
        &self,
        user_id: &str,
    ) -> anyhow::Result<std::collections::HashMap<String, serde_json::Value>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT DISTINCT ON (q.kind) q.kind, q.quota FROM runtime_sign_in_quota q
                   JOIN data_planes d ON d.id = q.data_plane_id
                  WHERE d.created_by = $1 AND d.status = 'active'
                  ORDER BY q.kind, q.checked_at DESC",
                &[&user_id],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    }

    /// The kinds of `user_id`'s own sign-ins that an agent in one of their
    /// runtimes refused after the sign-in was last saved.
    pub async fn refused_sign_ins(&self, user_id: &str) -> anyhow::Result<Vec<String>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT DISTINCT r.kind FROM runtime_refused_sign_ins r
                   JOIN data_planes d ON d.id = r.data_plane_id
                   JOIN person_agents a ON a.user_id = d.created_by AND a.kind = r.kind
                  WHERE d.created_by = $1 AND d.status = 'active' AND r.since > a.set_at",
                &[&user_id],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }

    /// How many projects in `user_id`'s runtimes use `harness`.
    pub async fn projects_using(&self, user_id: &str, harness: &str) -> anyhow::Result<i64> {
        Ok(self
            .conn()
            .await?
            .query_one(
                "SELECT count(*) FROM runtime_projects p JOIN data_planes d ON d.id = p.data_plane_id
                  WHERE d.created_by = $1 AND d.status = 'active' AND $2 = ANY(p.agents)",
                &[&user_id, &harness],
            )
            .await?
            .get(0))
    }

    /// Whether an org slug is free.
    pub async fn slug_free(&self, slug: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .await?
            .query_opt("SELECT 1 FROM orgs WHERE slug = $1", &[&slug])
            .await?
            .is_none())
    }

    pub async fn set_person_agent(
        &self,
        user_id: &str,
        kind: &str,
        hint: &str,
    ) -> anyhow::Result<()> {
        self.set_person_agent_as(user_id, kind, hint, "key").await
    }

    /// [`Self::set_person_agent`], signed in by `method`: `key` (a key or a
    /// token) or, for Claude, `api_key` (an Anthropic API key rather than a
    /// subscription's token).
    pub async fn set_person_agent_as(
        &self,
        user_id: &str,
        kind: &str,
        hint: &str,
        method: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO person_agents (user_id, kind, hint, method) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (user_id, kind) DO UPDATE SET hint = EXCLUDED.hint, set_at = now(),
                   method = EXCLUDED.method, account = NULL, plan = NULL",
                &[&user_id, &kind, &hint, &method],
            )
            .await?;
        Ok(())
    }

    /// How `user_id` signed in to `kind` (`key`, `api_key` or `chatgpt`),
    /// if they did.
    pub async fn person_agent_method(
        &self,
        user_id: &str,
        kind: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT method FROM person_agents WHERE user_id = $1 AND kind = $2",
                &[&user_id, &kind],
            )
            .await?
            .map(|r| r.get(0)))
    }

    /// Keeps `user_id`'s Codex sign-in as their ChatGPT plan: `hint` is the
    /// account's email, `account` its ChatGPT account id.
    pub async fn set_person_chatgpt(
        &self,
        user_id: &str,
        hint: &str,
        account: &str,
        plan: Option<&str>,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO person_agents (user_id, kind, hint, method, account, plan)
                 VALUES ($1, 'codex', $2, 'chatgpt', $3, $4)
                 ON CONFLICT (user_id, kind) DO UPDATE SET hint = EXCLUDED.hint, set_at = now(),
                   method = 'chatgpt', account = EXCLUDED.account, plan = EXCLUDED.plan",
                &[&user_id, &hint, &account, &plan],
            )
            .await?;
        Ok(())
    }

    /// Keeps `user_id`'s Kiro sign-in as their AWS Builder ID: `hint` names
    /// it, `start_url` and `region` are where it signs in (not secret: a
    /// runtime's placeholder login carries them).
    pub async fn set_person_kiro_sso(
        &self,
        user_id: &str,
        hint: &str,
        start_url: &str,
        region: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO person_agents (user_id, kind, hint, method, account, plan)
                 VALUES ($1, 'kiro', $2, 'sso', $3, $4)
                 ON CONFLICT (user_id, kind) DO UPDATE SET hint = EXCLUDED.hint, set_at = now(),
                   method = 'sso', account = EXCLUDED.account, plan = EXCLUDED.plan",
                &[&user_id, &hint, &start_url, &region],
            )
            .await?;
        Ok(())
    }

    /// Where `user_id`'s Kiro signs in (start URL, region), when they signed
    /// in with a Builder ID rather than a key.
    pub async fn person_kiro_sso(&self, user_id: &str) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT account, plan FROM person_agents
                  WHERE user_id = $1 AND kind = 'kiro' AND method = 'sso'
                    AND account IS NOT NULL AND plan IS NOT NULL",
                &[&user_id],
            )
            .await?
            .map(|r| (r.get(0), r.get(1))))
    }

    /// The ChatGPT account (id, plan) `user_id`'s Codex signs in with, when
    /// they signed in with their plan rather than a key.
    pub async fn person_chatgpt(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Option<(String, Option<String>)>> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT account, plan FROM person_agents
                  WHERE user_id = $1 AND kind = 'codex' AND method = 'chatgpt' AND account IS NOT NULL",
                &[&user_id],
            )
            .await?
            .map(|r| (r.get(0), r.get(1))))
    }

    pub async fn delete_person_agent(&self, user_id: &str, kind: &str) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM person_agents WHERE user_id = $1 AND kind = $2",
                &[&user_id, &kind],
            )
            .await?;
        Ok(())
    }

    /// How many people belong to the org.
    pub async fn member_count(&self, org_id: &str) -> anyhow::Result<i64> {
        Ok(self
            .conn()
            .await?
            .query_one(
                "SELECT count(*) FROM memberships WHERE org_id = $1",
                &[&org_id],
            )
            .await?
            .get(0))
    }

    /// The org's trackers that are on: `(kind, site, set_at)`.
    pub async fn org_trackers(
        &self,
        org_id: &str,
    ) -> anyhow::Result<Vec<(String, String, OffsetDateTime)>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT kind, site, set_at FROM org_trackers WHERE org_id = $1 ORDER BY kind",
                &[&org_id],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }

    /// Turns the org's tracker of `kind` on at `site`, or off (`None`).
    pub async fn set_org_tracker(
        &self,
        org_id: &str,
        kind: &str,
        site: Option<&str>,
        by: &str,
    ) -> anyhow::Result<()> {
        let c = self.conn().await?;
        match site {
            Some(site) => {
                c.execute(
                    "INSERT INTO org_trackers (org_id, kind, site, set_by) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (org_id, kind) DO UPDATE
                        SET site = EXCLUDED.site, set_by = EXCLUDED.set_by, set_at = now()",
                    &[&org_id, &kind, &site, &by],
                )
                .await?
            }
            None => {
                c.execute(
                    "DELETE FROM org_trackers WHERE org_id = $1 AND kind = $2",
                    &[&org_id, &kind],
                )
                .await?
            }
        };
        Ok(())
    }

    /// How many of the org's members signed in to each tracker, and how
    /// many of its projects use each: `kind -> (people, projects)`.
    pub async fn org_tracker_use(
        &self,
        org_id: &str,
    ) -> anyhow::Result<std::collections::HashMap<String, (i64, i64)>> {
        let c = self.conn().await?;
        let mut out = std::collections::HashMap::new();
        for r in c
            .query(
                "SELECT t.kind, count(*) FROM person_trackers t
                   JOIN memberships m ON m.user_id = t.user_id AND m.org_id = $1
                  GROUP BY t.kind",
                &[&org_id],
            )
            .await?
        {
            out.entry(r.get::<_, String>(0)).or_insert((0, 0)).0 = r.get(1);
        }
        for r in c
            .query(
                "SELECT p.tracker, count(*) FROM runtime_projects p
                   JOIN data_planes d ON d.id = p.data_plane_id
                  WHERE d.org_id = $1 AND d.status = 'active' AND p.tracker IS NOT NULL
                  GROUP BY p.tracker",
                &[&org_id],
            )
            .await?
        {
            out.entry(r.get::<_, String>(0)).or_insert((0, 0)).1 = r.get(1);
        }
        Ok(out)
    }

    /// The external id the org's AWS roles trust, made on first ask.
    pub async fn org_external_id(&self, org_id: &str) -> anyhow::Result<String> {
        let c = self.conn().await?;
        let made = format!(
            "quark-{org_id}-{}",
            crate::secret::token("x")
                .trim_start_matches("x_")
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(20)
                .collect::<String>()
        );
        c.execute(
            "INSERT INTO org_aws (org_id, external_id) VALUES ($1, $2) ON CONFLICT (org_id) DO NOTHING",
            &[&org_id, &made],
        )
        .await?;
        Ok(c.query_one(
            "SELECT external_id FROM org_aws WHERE org_id = $1",
            &[&org_id],
        )
        .await?
        .get(0))
    }

    /// The org's cloud accounts, oldest first.
    pub async fn cloud_accounts(&self, org_id: &str) -> anyhow::Result<Vec<CloudAccount>> {
        let c = self.conn().await?;
        let rows = c
            .query(
                "SELECT a.id, a.org_id, a.provider, a.name, a.account, a.role_arn, a.everyone, a.state,
                        a.checked_at, a.created_at,
                        COALESCE(array_agg(p.user_id) FILTER (WHERE p.user_id IS NOT NULL), '{}'),
                        a.pass_roles
                   FROM cloud_accounts a LEFT JOIN cloud_account_people p ON p.account_id = a.id
                  WHERE a.org_id = $1
                  GROUP BY a.id ORDER BY a.created_at",
                &[&org_id],
            )
            .await?;
        Ok(rows.iter().map(CloudAccount::from_row).collect())
    }

    pub async fn cloud_account(
        &self,
        org_id: &str,
        id: &str,
    ) -> anyhow::Result<Option<CloudAccount>> {
        Ok(self
            .cloud_accounts(org_id)
            .await?
            .into_iter()
            .find(|a| a.id == id))
    }

    /// Adds an org's cloud account; `None` when its name or role is already
    /// one of the org's.
    pub async fn add_cloud_account(
        &self,
        org_id: &str,
        a: &NewCloudAccount<'_>,
        by: &str,
    ) -> anyhow::Result<Option<String>> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let id = crate::secret::id("aws");
        let n = tx
            .execute(
                "INSERT INTO cloud_accounts (id, org_id, provider, name, account, role_arn, everyone, created_by, pass_roles)
                 VALUES ($1, $2, 'aws', $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING",
                &[&id, &org_id, &a.name, &a.account, &a.role_arn, &a.everyone, &by, &a.pass_roles],
            )
            .await?;
        if n == 0 {
            return Ok(None);
        }
        for u in a.people {
            tx.execute(
                "INSERT INTO cloud_account_people (account_id, user_id)
                 SELECT $1, user_id FROM memberships WHERE org_id = $2 AND user_id = $3
                 ON CONFLICT DO NOTHING",
                &[&id, &org_id, u],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(Some(id))
    }

    /// Changes who may use an account, or its name. False when the name is
    /// another of the org's accounts'.
    pub async fn update_cloud_account(
        &self,
        org_id: &str,
        id: &str,
        name: Option<&str>,
        access: Option<(bool, &[String])>,
        pass_roles: Option<&[String]>,
    ) -> anyhow::Result<bool> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        if let Some(name) = name {
            let taken = tx
                .query_opt(
                    "SELECT 1 FROM cloud_accounts WHERE org_id = $1 AND name = $2 AND id <> $3",
                    &[&org_id, &name, &id],
                )
                .await?
                .is_some();
            if taken {
                return Ok(false);
            }
            tx.execute(
                "UPDATE cloud_accounts SET name = $3 WHERE org_id = $1 AND id = $2",
                &[&org_id, &id, &name],
            )
            .await?;
        }
        if let Some(roles) = pass_roles {
            tx.execute(
                "UPDATE cloud_accounts SET pass_roles = $3 WHERE org_id = $1 AND id = $2",
                &[&org_id, &id, &roles],
            )
            .await?;
        }
        if let Some((everyone, people)) = access {
            tx.execute(
                "UPDATE cloud_accounts SET everyone = $3 WHERE org_id = $1 AND id = $2",
                &[&org_id, &id, &everyone],
            )
            .await?;
            tx.execute(
                "DELETE FROM cloud_account_people WHERE account_id = $1",
                &[&id],
            )
            .await?;
            for u in people {
                tx.execute(
                    "INSERT INTO cloud_account_people (account_id, user_id)
                     SELECT $1, user_id FROM memberships WHERE org_id = $2 AND user_id = $3
                     ON CONFLICT DO NOTHING",
                    &[&id, &org_id, u],
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn delete_cloud_account(&self, org_id: &str, id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .await?
            .execute(
                "DELETE FROM cloud_accounts WHERE org_id = $1 AND id = $2",
                &[&org_id, &id],
            )
            .await?
            > 0)
    }

    /// Records whether AWS last let Quark assume the account's role.
    pub async fn set_cloud_account_state(&self, id: &str, working: bool) -> anyhow::Result<()> {
        let state = if working { "working" } else { "refused" };
        self.conn()
            .await?
            .execute(
                "UPDATE cloud_accounts SET state = $2, checked_at = now() WHERE id = $1",
                &[&id, &state],
            )
            .await?;
        Ok(())
    }

    /// Who in the org signed in to each tracker: `(kind, user id, set_at)`.
    pub async fn org_person_trackers(
        &self,
        org_id: &str,
    ) -> anyhow::Result<Vec<(String, String, OffsetDateTime)>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT t.kind, t.user_id, t.set_at FROM person_trackers t
                   JOIN memberships m ON m.user_id = t.user_id AND m.org_id = $1
                  ORDER BY t.set_at",
                &[&org_id],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }

    /// The trackers `user_id` signed in to: `(kind, hint, email, set_at)`.
    pub async fn person_trackers(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<(String, String, Option<String>, OffsetDateTime)>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT kind, hint, email, set_at FROM person_trackers WHERE user_id = $1 ORDER BY kind",
                &[&user_id],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect())
    }

    pub async fn set_person_tracker(
        &self,
        user_id: &str,
        kind: &str,
        hint: &str,
        email: Option<&str>,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO person_trackers (user_id, kind, hint, email) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (user_id, kind) DO UPDATE
                    SET hint = EXCLUDED.hint, email = EXCLUDED.email, set_at = now()",
                &[&user_id, &kind, &hint, &email],
            )
            .await?;
        Ok(())
    }

    pub async fn delete_person_tracker(&self, user_id: &str, kind: &str) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM person_trackers WHERE user_id = $1 AND kind = $2",
                &[&user_id, &kind],
            )
            .await?;
        Ok(())
    }

    /// The project runtimes on the Quark Cluster that `user_id` owns, in the
    /// orgs they still belong to (in `org_id` only, when given). A deleted
    /// runtime is only a soft-deleted row: it doesn't count, so its owner can
    /// start a new one.
    pub async fn runtimes_of(
        &self,
        user_id: &str,
        org_id: Option<&str>,
    ) -> anyhow::Result<Vec<String>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT d.id FROM data_planes d
                   JOIN memberships m ON m.org_id = d.org_id AND m.user_id = d.created_by
                  WHERE d.created_by = $1 AND d.region = 'cluster'
                    -- A Cluster being deleted no longer counts: a new one
                    -- may start while the old one is still being taken away.
                    AND d.status NOT IN ('deleted', 'deleting')
                    AND ($2::TEXT IS NULL OR d.org_id = $2)
                  ORDER BY d.id",
                &[&user_id, &org_id],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }

    /// Like [`runtimes_of`], but a `deleting` Cluster counts too: when a
    /// member is removed, its sign-ins must stop going into a Cluster
    /// that is still being taken away, and it must be stopped.
    pub async fn runtimes_of_including_deleting(
        &self,
        user_id: &str,
        org_id: Option<&str>,
    ) -> anyhow::Result<Vec<String>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT d.id FROM data_planes d
                   JOIN memberships m ON m.org_id = d.org_id AND m.user_id = d.created_by
                  WHERE d.created_by = $1 AND d.region = 'cluster'
                    AND d.status <> 'deleted'
                    AND ($2::TEXT IS NULL OR d.org_id = $2)
                  ORDER BY d.id",
                &[&user_id, &org_id],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }

    pub async fn delete_org_agent(&self, org_id: &str, kind: &str) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM org_agents WHERE org_id = $1 AND kind = $2",
                &[&org_id, &kind],
            )
            .await?;
        Ok(())
    }

    pub async fn user(&self, id: &str) -> anyhow::Result<Option<User>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                &format!(
                    "SELECT id, name, login, {} FROM users WHERE id = $1",
                    avatar_sql("users.id")
                ),
                &[&id],
            )
            .await?;
        Ok(row.map(|r| User {
            id: r.get(0),
            name: r.get(1),
            login: r.get(2),
            avatar_url: r.get(3),
        }))
    }

    pub async fn put_login_code(
        &self,
        code_hash: &str,
        user_id: &str,
        challenge: &str,
        device: &str,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<()> {
        let c = self.conn().await?;
        c.execute("DELETE FROM login_codes WHERE expires_at < now()", &[])
            .await?;
        c.execute(
            "INSERT INTO login_codes (code_hash, user_id, code_challenge, device, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
            &[&code_hash, &user_id, &challenge, &device, &expires_at],
        )
        .await?;
        Ok(())
    }

    /// Take (and delete) an unexpired login code: `(user, challenge, device)`.
    pub async fn take_login_code(
        &self,
        code_hash: &str,
    ) -> anyhow::Result<Option<(String, String, String)>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "DELETE FROM login_codes WHERE code_hash = $1 AND expires_at > now()
                 RETURNING user_id, code_challenge, device",
                &[&code_hash],
            )
            .await?;
        Ok(row.map(|r| (r.get(0), r.get(1), r.get(2))))
    }

    // ---- device sign-in (RFC 8628) -------------------------------------

    pub async fn put_device_code(
        &self,
        device_hash: &str,
        user_hash: &str,
        device: &str,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<()> {
        let c = self.conn().await?;
        c.execute("DELETE FROM device_codes WHERE expires_at < now()", &[])
            .await?;
        c.execute(
            "INSERT INTO device_codes (device_hash, user_hash, device, expires_at)
             VALUES ($1, $2, $3, $4)",
            &[&device_hash, &user_hash, &device, &expires_at],
        )
        .await?;
        Ok(())
    }

    /// The device waiting on an unexpired, unapproved user code, and how
    /// long it has left.
    pub async fn pending_device(
        &self,
        user_hash: &str,
    ) -> anyhow::Result<Option<(String, OffsetDateTime)>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT device, expires_at FROM device_codes
                 WHERE user_hash = $1 AND user_id IS NULL AND expires_at > now()",
                &[&user_hash],
            )
            .await?;
        Ok(row.map(|r| (r.get(0), r.get(1))))
    }

    /// Approves a pending user code for `user_id`; returns the device's name.
    pub async fn approve_device(
        &self,
        user_hash: &str,
        user_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "UPDATE device_codes SET user_id = $2, approved_at = now()
                 WHERE user_hash = $1 AND user_id IS NULL AND expires_at > now()
                 RETURNING device",
                &[&user_hash, &user_id],
            )
            .await?;
        Ok(row.map(|r| r.get(0)))
    }

    /// Where a device code stands; an approved one is spent by this call.
    pub async fn take_device_code(&self, device_hash: &str) -> anyhow::Result<DevicePoll> {
        let c = self.conn().await?;
        if let Some(r) = c
            .query_opt(
                "DELETE FROM device_codes
                 WHERE device_hash = $1 AND user_id IS NOT NULL AND expires_at > now()
                 RETURNING user_id, device",
                &[&device_hash],
            )
            .await?
        {
            return Ok(DevicePoll::Approved {
                user_id: r.get(0),
                device: r.get(1),
            });
        }
        let pending = c
            .query_opt(
                "SELECT 1 FROM device_codes WHERE device_hash = $1 AND expires_at > now()",
                &[&device_hash],
            )
            .await?
            .is_some();
        Ok(if pending {
            DevicePoll::Pending
        } else {
            DevicePoll::Unknown
        })
    }

    // ---- refresh tokens -------------------------------------------------

    pub async fn put_refresh(
        &self,
        token_hash: &str,
        family: &str,
        user_id: &str,
        device: &str,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO refresh_tokens (token_hash, family, user_id, device, expires_at)
                 VALUES ($1, $2, $3, $4, $5)",
                &[&token_hash, &family, &user_id, &device, &expires_at],
            )
            .await?;
        Ok(())
    }

    /// The person a refresh token signs in, without spending it: a browser
    /// session (web.rs) keeps one token for its life.
    pub async fn peek_refresh(&self, token_hash: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT user_id FROM refresh_tokens
                  WHERE token_hash = $1 AND revoked_at IS NULL AND spent_at IS NULL
                    AND expires_at > now()",
                &[&token_hash],
            )
            .await?
            .map(|r| r.get(0)))
    }

    /// Spends a refresh token and stores its replacement, `new_hash`, in one
    /// step, so a token is never spent without one.
    ///
    /// The replacement can be lost on its way to the device (a phone that
    /// loses its network), which then has only the spent token. So the last
    /// spent token still works while its replacement is unused, for up to
    /// `retry_for`: the lost replacement is spent in its place. Any other
    /// spent token was stolen or replayed, and revokes its whole family. That
    /// includes a replacement given up this way, so if a thief is the one who
    /// retried, the device's next refresh signs both out.
    pub async fn rotate_refresh(
        &self,
        token_hash: &str,
        new_hash: &str,
        new_expires_at: OffsetDateTime,
        retry_for: std::time::Duration,
    ) -> anyhow::Result<Spend> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        // One at a time per family: this touches several of its rows.
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtextextended(family, 0))
               FROM refresh_tokens WHERE token_hash = $1",
            &[&token_hash],
        )
        .await?;
        let Some(r) = tx
            .query_opt(
                "SELECT family, user_id, device, expires_at, spent_at, revoked_at
                   FROM refresh_tokens WHERE token_hash = $1 FOR UPDATE",
                &[&token_hash],
            )
            .await?
        else {
            return Ok(Spend::Unknown);
        };
        let family: String = r.get(0);
        let user_id: String = r.get(1);
        let device: String = r.get(2);
        let expires_at: OffsetDateTime = r.get(3);
        let spent: Option<OffsetDateTime> = r.get(4);
        let revoked: Option<OffsetDateTime> = r.get(5);
        let now = OffsetDateTime::now_utc();
        if revoked.is_some() || expires_at < now {
            return Ok(Spend::Unknown);
        }
        if let Some(spent) = spent {
            let retried = now < spent + retry_for
                && tx
                    .execute(
                        "UPDATE refresh_tokens SET spent_at = now()
                          WHERE parent_hash = $1 AND spent_at IS NULL AND revoked_at IS NULL",
                        &[&token_hash],
                    )
                    .await?
                    > 0;
            if !retried {
                tx.execute(
                    "UPDATE refresh_tokens SET revoked_at = now() WHERE family = $1 AND revoked_at IS NULL",
                    &[&family],
                )
                .await?;
                tx.commit().await?;
                return Ok(Spend::Replayed);
            }
        } else {
            tx.execute(
                "UPDATE refresh_tokens SET spent_at = now() WHERE token_hash = $1",
                &[&token_hash],
            )
            .await?;
        }
        tx.execute(
            "INSERT INTO refresh_tokens (token_hash, family, user_id, device, expires_at, parent_hash)
             VALUES ($1, $2, $3, $4, $5, $6)",
            &[&new_hash, &family, &user_id, &device, &new_expires_at, &token_hash],
        )
        .await?;
        tx.commit().await?;
        Ok(Spend::Ok { user_id })
    }

    /// Where `user_id` is signed in: one per sign-in (a refresh token family)
    /// that can still be used, most recently used first.
    pub async fn sessions(&self, user_id: &str) -> anyhow::Result<Vec<SignedIn>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT family, (array_agg(device ORDER BY created_at))[1], min(created_at), max(created_at),
                        EXISTS (SELECT 1 FROM devices d WHERE d.family = refresh_tokens.family)
                   FROM refresh_tokens WHERE user_id = $1
                  GROUP BY family
                 HAVING bool_or(revoked_at IS NULL AND spent_at IS NULL AND expires_at > now())
                  ORDER BY max(created_at) DESC",
                &[&user_id],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| SignedIn {
                id: r.get(0),
                device: r.get(1),
                since: r.get(2),
                last: r.get(3),
                notifications: r.get(4),
            })
            .collect())
    }

    /// Signs `user_id` out of one sign-in. False when it isn't theirs or is
    /// already over.
    pub async fn revoke_session(&self, user_id: &str, family: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE refresh_tokens SET revoked_at = now()
                  WHERE user_id = $1 AND family = $2 AND revoked_at IS NULL",
                &[&user_id, &family],
            )
            .await?;
        Ok(n > 0)
    }

    /// The sign-in a refresh token belongs to.
    pub async fn family_of(&self, token_hash: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT family FROM refresh_tokens WHERE token_hash = $1",
                &[&token_hash],
            )
            .await?
            .map(|r| r.get(0)))
    }

    pub async fn revoke_family_of(&self, token_hash: &str) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE refresh_tokens SET revoked_at = now()
                  WHERE family = (SELECT family FROM refresh_tokens WHERE token_hash = $1)
                    AND revoked_at IS NULL",
                &[&token_hash],
            )
            .await?;
        Ok(())
    }

    // ---- devices that get notifications ----------------------------------

    /// Registers the device holding this refresh token, or updates it, and
    /// returns its id. `None` when the sign-in isn't theirs or is over. The app
    /// signed in anew keeps its push token, which then belongs to that sign-in.
    pub async fn register_device(
        &self,
        user_id: &str,
        token_hash: &str,
        push_token: &str,
        sandbox: bool,
        public_key: &str,
    ) -> anyhow::Result<Option<String>> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let Some(sign_in) = tx
            .query_opt(
                "SELECT t.family, t.device FROM refresh_tokens t
                  WHERE t.token_hash = $1 AND t.user_id = $2 AND EXISTS (
                        SELECT 1 FROM refresh_tokens l WHERE l.family = t.family
                           AND l.revoked_at IS NULL AND l.spent_at IS NULL AND l.expires_at > now())",
                &[&token_hash, &user_id],
            )
            .await?
        else {
            return Ok(None);
        };
        let family: String = sign_in.get(0);
        let name: String = sign_in.get(1);
        // One at a time per push token and sign-in, whichever comes first.
        tx.execute("LOCK TABLE devices IN SHARE ROW EXCLUSIVE MODE", &[])
            .await?;
        tx.execute(
            "DELETE FROM devices WHERE push_token = $1 AND family <> $2",
            &[&push_token, &family],
        )
        .await?;
        let row = tx
            .query_one(
                "INSERT INTO devices (id, user_id, family, name, push_token, sandbox, public_key)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (family) DO UPDATE SET push_token = EXCLUDED.push_token,
                    sandbox = EXCLUDED.sandbox, public_key = EXCLUDED.public_key, updated_at = now()
                 RETURNING id",
                &[
                    &crate::secret::id("dev"),
                    &user_id,
                    &family,
                    &name,
                    &push_token,
                    &sandbox,
                    &public_key,
                ],
            )
            .await?;
        tx.commit().await?;
        Ok(Some(row.get(0)))
    }

    /// Where `user_id` gets notifications: their devices still signed in.
    pub async fn devices_of(&self, user_id: &str) -> anyhow::Result<Vec<crate::push::Device>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT id, push_token, sandbox, public_key FROM devices d
                  WHERE user_id = $1 AND EXISTS (
                        SELECT 1 FROM refresh_tokens t WHERE t.family = d.family
                           AND t.revoked_at IS NULL AND t.spent_at IS NULL AND t.expires_at > now())
                  ORDER BY created_at",
                &[&user_id],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| crate::push::Device {
                id: r.get(0),
                push_token: r.get(1),
                sandbox: r.get(2),
                public_key: r.get(3),
            })
            .collect())
    }

    pub async fn forget_device(&self, user_id: &str, id: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "DELETE FROM devices WHERE user_id = $1 AND id = $2",
                &[&user_id, &id],
            )
            .await?;
        Ok(n > 0)
    }

    /// Forgets a device Apple no longer reaches, unless it registered again
    /// at another token meanwhile.
    pub async fn drop_device(&self, id: &str, push_token: &str) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM devices WHERE id = $1 AND push_token = $2",
                &[&id, &push_token],
            )
            .await?;
        Ok(())
    }

    // ---- orgs and members ----------------------------------------------

    /// Make an org with `owner` as its first member and owner. Its slug comes
    /// from its name, with a short suffix when another org has it.
    pub async fn create_org(&self, name: &str, owner: &str) -> anyhow::Result<Org> {
        let id = secret::id("org");
        let base = slug_from(name);
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        // Asking first whether the slug is free would let two orgs made at once
        // both pick it, so the insert itself decides.
        let insert = "INSERT INTO orgs (id, name, slug) VALUES ($1, $2, $3)";
        let made = tx
            .execute(
                &format!("{insert} ON CONFLICT (slug) DO NOTHING"),
                &[&id, &name, &base],
            )
            .await?;
        let slug = if made == 0 {
            let tail: String = id
                .chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let slug = format!("{}-{tail}", base.chars().take(32).collect::<String>());
            tx.execute(insert, &[&id, &name, &slug]).await?;
            slug
        } else {
            base
        };
        tx.execute(
            "INSERT INTO memberships (org_id, user_id, role, owner) VALUES ($1, $2, 'admin', true)",
            &[&id, &owner],
        )
        .await?;
        tx.commit().await?;
        Ok(Org {
            id,
            name: name.into(),
            slug,
            role: Role::Admin,
            owner: true,
        })
    }

    /// A free slug like `slug`: it with `-2`, `-3`, … added. None when none
    /// of the first few is free.
    pub async fn free_slug(&self, slug: &str) -> anyhow::Result<Option<String>> {
        let c = self.conn().await?;
        for n in 2..=20 {
            let base: String = slug.chars().take(39 - 1 - n.to_string().len()).collect();
            let candidate = format!("{}-{n}", base.trim_end_matches('-'));
            if !slug_ok(&candidate) {
                continue;
            }
            if c.query_opt("SELECT 1 FROM orgs WHERE slug = $1", &[&candidate])
                .await?
                .is_none()
            {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    /// Rename an org or change its slug.
    pub async fn update_org(
        &self,
        org_id: &str,
        name: Option<&str>,
        slug: Option<&str>,
    ) -> anyhow::Result<OrgUpdate> {
        let c = self.conn().await?;
        if let Some(slug) = slug {
            let other = c
                .query_opt(
                    "SELECT 1 FROM orgs WHERE slug = $1 AND id <> $2",
                    &[&slug, &org_id],
                )
                .await?;
            if other.is_some() {
                return Ok(OrgUpdate::SlugTaken);
            }
        }
        let n = c
            .execute(
                "UPDATE orgs SET name = COALESCE($2, name), slug = COALESCE($3, slug) WHERE id = $1",
                &[&org_id, &name, &slug],
            )
            .await;
        match n {
            Ok(0) => Ok(OrgUpdate::NotFound),
            Ok(_) => Ok(OrgUpdate::Done),
            // Another org took the slug between the check and the update.
            Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {
                Ok(OrgUpdate::SlugTaken)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Delete an org and everything it holds. Refused while it still has a
    /// Cluster that isn't deleted: those are torn down first, one by one.
    /// The org's row is locked first, so a Cluster inserted meanwhile
    /// cannot slip past the check; a Cluster made after the org was
    /// marked as being deleted clears the mark and leaves the org.
    pub async fn delete_org(&self, org_id: &str) -> anyhow::Result<OrgUpdate> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let Some(marked) = tx
            .query_opt(
                "SELECT deleting_since FROM orgs WHERE id = $1 FOR UPDATE",
                &[&org_id],
            )
            .await?
        else {
            tx.rollback().await?;
            return Ok(OrgUpdate::NotFound);
        };
        let marked: Option<OffsetDateTime> = marked.get(0);
        if let Some(since) = marked {
            // Any Cluster made after the mark, whatever its status
            // now: no Cluster can be made while the mark stands, so a
            // newer row, even one since deleted, shows the
            // organisation was used again after the mark. The `live`
            // query below still counts only Clusters not deleted.
            let newer = tx
                .query_opt(
                    "SELECT 1 FROM data_planes WHERE org_id = $1
                      AND created_at > $2 LIMIT 1",
                    &[&org_id, &since],
                )
                .await?;
            if newer.is_some() {
                tx.execute(
                    "UPDATE orgs SET deleting_since = NULL WHERE id = $1",
                    &[&org_id],
                )
                .await?;
                tx.commit().await?;
                return Ok(OrgUpdate::Superseded);
            }
        }
        let live = tx
            .query_opt(
                "SELECT 1 FROM data_planes WHERE org_id = $1 AND status <> 'deleted' LIMIT 1",
                &[&org_id],
            )
            .await?;
        if live.is_some() {
            tx.rollback().await?;
            return Ok(OrgUpdate::HasClusters);
        }
        tx.execute("DELETE FROM orgs WHERE id = $1", &[&org_id])
            .await?;
        tx.commit().await?;
        Ok(OrgUpdate::Done)
    }

    /// The orgs a user belongs to, with their role in each.
    pub async fn orgs_of(&self, user_id: &str) -> anyhow::Result<Vec<Org>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT o.id, o.name, m.role, o.slug, m.owner FROM memberships m JOIN orgs o ON o.id = m.org_id
                  WHERE m.user_id = $1 ORDER BY o.created_at",
                &[&user_id],
            )
            .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Org {
                    id: r.get(0),
                    name: r.get(1),
                    role: role_of(&r, 2)?,
                    slug: r.get(3),
                    owner: r.get(4),
                })
            })
            .collect()
    }

    /// Whether `user_id` is one of `org_id`'s owners.
    pub async fn is_owner(&self, org_id: &str, user_id: &str) -> anyhow::Result<bool> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT owner FROM memberships WHERE org_id = $1 AND user_id = $2",
                &[&org_id, &user_id],
            )
            .await?;
        Ok(row.is_some_and(|r| r.get(0)))
    }

    pub async fn role_in(&self, org_id: &str, user_id: &str) -> anyhow::Result<Option<Role>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT role FROM memberships WHERE org_id = $1 AND user_id = $2",
                &[&org_id, &user_id],
            )
            .await?;
        row.map(|r| role_of(&r, 0)).transpose()
    }

    pub async fn members(&self, org_id: &str) -> anyhow::Result<Vec<Member>> {
        let rows = self
            .conn()
            .await?
            .query(
                &format!(
                    "SELECT u.id, u.name, u.login, m.role, m.owner, {},
                            ARRAY(SELECT CASE a.kind WHEN 'claude' THEN 'claude-code' ELSE a.kind END
                                    FROM person_agents a WHERE a.user_id = u.id ORDER BY a.kind),
                            (SELECT count(*) FROM runtime_projects p JOIN data_planes d ON d.id = p.data_plane_id
                              WHERE d.org_id = $1 AND d.created_by = u.id),
                            (SELECT max(t.created_at) FROM refresh_tokens t WHERE t.user_id = u.id)
                       FROM memberships m JOIN users u ON u.id = m.user_id
                      WHERE m.org_id = $1 ORDER BY m.created_at",
                    avatar_sql("u.id")
                ),
                &[&org_id],
            )
            .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Member {
                    user: User {
                        id: r.get(0),
                        name: r.get(1),
                        login: r.get(2),
                        avatar_url: r.get(5),
                    },
                    role: role_of(&r, 3)?,
                    owner: r.get(4),
                    agents: Some(r.get(6)),
                    projects: Some(r.get(7)),
                    last_active: r.get(8),
                })
            })
            .collect()
    }

    /// Change a member's role, refusing to leave the org with no admin or no
    /// owner. Only an owner (`by_owner`) changes an owner's role; one who
    /// stops being an admin stops being an owner.
    pub async fn set_role(
        &self,
        org_id: &str,
        user_id: &str,
        role: Role,
        by_owner: bool,
    ) -> anyhow::Result<MemberChange> {
        self.change_member(org_id, user_id, Some(role), by_owner)
            .await
    }

    /// Remove a member. Removing an owner takes an owner (`by_owner`), or the
    /// owner leaving themself; the last owner can't go.
    pub async fn remove_member(
        &self,
        org_id: &str,
        user_id: &str,
        by_owner: bool,
    ) -> anyhow::Result<MemberChange> {
        let done = self.change_member(org_id, user_id, None, by_owner).await?;
        if matches!(done, MemberChange::Done) {
            // Their runtimes here are kept for 30 days, then may be deleted.
            self.conn()
                .await?
                .execute(
                    "UPDATE data_planes SET kept_until = now() + interval '30 days'
                      WHERE org_id = $1 AND created_by = $2 AND status <> 'deleted'",
                    &[&org_id, &user_id],
                )
                .await?;
        }
        Ok(done)
    }

    /// Make a member an owner (and so an admin), or stop them being one.
    pub async fn set_owner(
        &self,
        org_id: &str,
        user_id: &str,
        owner: bool,
    ) -> anyhow::Result<MemberChange> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let rows = tx
            .query(
                "SELECT user_id, owner FROM memberships WHERE org_id = $1 FOR UPDATE",
                &[&org_id],
            )
            .await?;
        let Some(current) = rows.iter().find(|r| r.get::<_, String>(0) == user_id) else {
            return Ok(MemberChange::NotFound);
        };
        let owners = rows.iter().filter(|r| r.get::<_, bool>(1)).count();
        if current.get::<_, bool>(1) && !owner && owners == 1 {
            return Ok(MemberChange::LastOwner);
        }
        tx.execute(
            "UPDATE memberships SET owner = $3, role = CASE WHEN $3 THEN 'admin' ELSE role END
              WHERE org_id = $1 AND user_id = $2",
            &[&org_id, &user_id, &owner],
        )
        .await?;
        tx.commit().await?;
        Ok(MemberChange::Done)
    }

    async fn change_member(
        &self,
        org_id: &str,
        user_id: &str,
        role: Option<Role>,
        by_owner: bool,
    ) -> anyhow::Result<MemberChange> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        // Lock the org's memberships so two demotions can't both pass.
        let rows = tx
            .query(
                "SELECT user_id, role, owner FROM memberships WHERE org_id = $1 FOR UPDATE",
                &[&org_id],
            )
            .await?;
        let Some(current) = rows.iter().find(|r| r.get::<_, String>(0) == user_id) else {
            return Ok(MemberChange::NotFound);
        };
        let was_owner: bool = current.get(2);
        let stays_admin = role == Some(Role::Admin);
        if was_owner && !stays_admin {
            if !by_owner {
                return Ok(MemberChange::OwnerOnly);
            }
            if rows.iter().filter(|r| r.get::<_, bool>(2)).count() == 1 {
                return Ok(MemberChange::LastOwner);
            }
        }
        let was_admin = role_of(current, 1)? == Role::Admin;
        let admins = rows
            .iter()
            .filter(|r| role_of(r, 1).ok() == Some(Role::Admin))
            .count();
        if was_admin && admins == 1 && !stays_admin {
            return Ok(MemberChange::LastAdmin);
        }
        match role {
            Some(role) => {
                tx.execute(
                    "UPDATE memberships SET role = $3, owner = owner AND $3 = 'admin'
                      WHERE org_id = $1 AND user_id = $2",
                    &[&org_id, &user_id, &role.as_str()],
                )
                .await?
            }
            None => {
                // Someone who leaves loses the org's accounts kept for them:
                // rejoining doesn't bring a chosen few's access back.
                tx.execute(
                    "DELETE FROM cloud_account_people p USING cloud_accounts a
                      WHERE p.account_id = a.id AND a.org_id = $1 AND p.user_id = $2",
                    &[&org_id, &user_id],
                )
                .await?;
                tx.execute(
                    "DELETE FROM memberships WHERE org_id = $1 AND user_id = $2",
                    &[&org_id, &user_id],
                )
                .await?
            }
        };
        tx.commit().await?;
        Ok(MemberChange::Done)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_invitation(
        &self,
        org_id: &str,
        role: Role,
        login: Option<&str>,
        email: Option<&str>,
        code_hash: &str,
        created_by: &str,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<String> {
        let id = secret::id("inv");
        self.conn()
            .await?
            .execute(
                "INSERT INTO invitations (id, org_id, role, login, email, code_hash, created_by, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                &[&id, &org_id, &role.as_str(), &login, &email, &code_hash, &created_by, &expires_at],
            )
            .await?;
        Ok(id)
    }

    /// Gives an unaccepted invitation a new code and a new expiry; the old
    /// code stops working. False when there is no such invitation.
    pub async fn renew_invitation(
        &self,
        org_id: &str,
        id: &str,
        code_hash: &str,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .await?
            .execute(
                "UPDATE invitations SET code_hash = $3, expires_at = $4
                  WHERE org_id = $1 AND id = $2 AND accepted_at IS NULL",
                &[&org_id, &id, &code_hash, &expires_at],
            )
            .await?
            == 1)
    }

    /// The org's invitations that nobody has accepted: open ones, and those
    /// that expired in the last 30 days. Newest first.
    pub async fn invitations(&self, org_id: &str) -> anyhow::Result<Vec<Invitation>> {
        let rows = self
            .conn()
            .await?
            .query(
                &format!(
                    "SELECT i.id, i.role, i.login, u.id, u.name, u.login, i.expires_at, {}, i.email,
                            i.expires_at <= now()
                       FROM invitations i JOIN users u ON u.id = i.created_by
                      WHERE i.org_id = $1 AND i.accepted_at IS NULL
                        AND i.expires_at > now() - interval '30 days'
                      ORDER BY i.expires_at DESC",
                    avatar_sql("u.id")
                ),
                &[&org_id],
            )
            .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Invitation {
                    id: r.get(0),
                    role: role_of(&r, 1)?,
                    login: r.get(2),
                    invited_by: User {
                        id: r.get(3),
                        name: r.get(4),
                        login: r.get(5),
                        avatar_url: r.get(7),
                    },
                    expires_at: r.get(6),
                    email: r.get(8),
                    state: if r.get::<_, bool>(9) {
                        "expired"
                    } else {
                        "invited"
                    },
                })
            })
            .collect()
    }

    /// What an open invitation offers, by its code: the org's name, the role,
    /// the login it is for and who sent it. None when it is unknown, used or
    /// expired.
    pub async fn invitation_offer(&self, code_hash: &str) -> anyhow::Result<Option<Offer>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT o.name, i.role, i.login, u.name, o.id, i.expires_at
                   FROM invitations i JOIN orgs o ON o.id = i.org_id JOIN users u ON u.id = i.created_by
                  WHERE i.code_hash = $1 AND i.accepted_at IS NULL AND i.expires_at > now()",
                &[&code_hash],
            )
            .await?;
        row.map(|r| {
            Ok(Offer {
                org_id: r.get(4),
                org_name: r.get(0),
                role: role_of(&r, 1)?,
                login: r.get(2),
                invited_by: r.get(3),
                expires_at: r.get(5),
            })
        })
        .transpose()
    }

    /// Withdraw an invitation nobody has accepted yet. False when there is
    /// no such open invitation in the org.
    pub async fn revoke_invitation(&self, org_id: &str, id: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "DELETE FROM invitations WHERE org_id = $1 AND id = $2 AND accepted_at IS NULL",
                &[&org_id, &id],
            )
            .await?;
        Ok(n > 0)
    }

    /// Accept an invitation for `user`. An existing member keeps the higher
    /// of their role and the invitation's.
    pub async fn accept_invitation(&self, code_hash: &str, user: &User) -> anyhow::Result<Accept> {
        self.accept_where("code_hash = $1", code_hash, user).await
    }

    /// Accept an invitation by its id: only one that names `user`'s GitHub
    /// login, so a person can join from Quark Cloud without the link.
    pub async fn accept_invitation_for_me(&self, id: &str, user: &User) -> anyhow::Result<Accept> {
        if user.login.is_none() {
            return Ok(Accept::NotForYou);
        }
        self.accept_where("id = $1 AND login IS NOT NULL", id, user)
            .await
    }

    /// An instance setting's value, when one is stored.
    pub async fn instance_setting(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT value FROM instance_settings WHERE key = $1",
                &[&key],
            )
            .await?
            .map(|r| r.get(0)))
    }

    /// Stores an instance setting's first value; one already stored stays.
    pub async fn seed_instance_setting(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO instance_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING",
                &[&key, &value],
            )
            .await?;
        Ok(())
    }

    /// Sets an instance setting, recording who set it.
    pub async fn set_instance_setting(
        &self,
        key: &str,
        value: &str,
        by: &str,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO instance_settings (key, value, set_by) VALUES ($1, $2, $3)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, set_by = EXCLUDED.set_by, set_at = now()",
                &[&key, &value, &by],
            )
            .await?;
        Ok(())
    }

    /// Whether the GitHub account `github_id` is on the sign-in allowlist.
    pub async fn sign_in_allowed(&self, github_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT 1 FROM sign_in_allowlist WHERE github_id = $1",
                &[&github_id],
            )
            .await?
            .is_some())
    }

    /// Puts a GitHub account on the sign-in allowlist (`via` admin or
    /// invitation); already there: its login is brought up to date.
    pub async fn allow_sign_in(
        &self,
        github_id: &str,
        login: Option<&str>,
        via: &str,
        added_by: Option<&str>,
    ) -> anyhow::Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO sign_in_allowlist (github_id, login, via, added_by) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (github_id) DO UPDATE SET login = COALESCE(EXCLUDED.login, sign_in_allowlist.login)",
                &[&github_id, &login, &via, &added_by],
            )
            .await?;
        Ok(())
    }

    /// Takes a GitHub account off the allowlist, ends its sign-ins and
    /// withdraws the invitations waiting for its login. False when it
    /// wasn't on it.
    pub async fn disallow_sign_in(&self, provider: &str, github_id: &str) -> anyhow::Result<bool> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let gone = tx
            .query_opt(
                "DELETE FROM sign_in_allowlist WHERE github_id = $1 RETURNING login",
                &[&github_id],
            )
            .await?;
        let Some(gone) = gone else {
            return Ok(false);
        };
        let listed: Option<String> = gone.get(0);
        let identity = tx
            .query_opt(
                "SELECT user_id, login FROM identities WHERE provider = $1 AND subject = $2",
                &[&provider, &github_id],
            )
            .await?;
        let mut logins: Vec<String> = listed.into_iter().collect();
        if let Some(r) = &identity {
            let user: String = r.get(0);
            tx.execute(
                "UPDATE refresh_tokens SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
                &[&user],
            )
            .await?;
            if let Some(l) = r.get::<_, Option<String>>(1) {
                logins.push(l);
            }
        }
        for l in logins {
            tx.execute(
                "DELETE FROM invitations WHERE lower(login) = lower($1) AND accepted_at IS NULL",
                &[&l],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Everyone on the sign-in allowlist, newest first.
    pub async fn sign_in_allowlist(&self) -> anyhow::Result<Vec<AllowedPerson>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT a.github_id, a.login, a.via, u.name, a.added_at FROM sign_in_allowlist a
                   LEFT JOIN users u ON u.id = a.added_by
                  ORDER BY a.added_at DESC",
                &[],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| AllowedPerson {
                github_id: r.get(0),
                login: r.get(1),
                via: r.get(2),
                added_by: r.get(3),
                added_at: r.get(4),
            })
            .collect())
    }

    /// The invitations still waiting that name `login`, newest first.
    pub async fn invitations_for_login(&self, login: &str) -> anyhow::Result<Vec<Waiting>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT i.id, o.id, o.name, i.role, u.name FROM invitations i
                   JOIN orgs o ON o.id = i.org_id JOIN users u ON u.id = i.created_by
                  WHERE lower(i.login) = lower($1) AND i.accepted_at IS NULL AND i.expires_at > now()
                  ORDER BY i.expires_at DESC",
                &[&login],
            )
            .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Waiting {
                    id: r.get(0),
                    org_id: r.get(1),
                    org_name: r.get(2),
                    role: role_of(&r, 3)?,
                    invited_by: r.get(4),
                })
            })
            .collect()
    }

    async fn accept_where(&self, which: &str, key: &str, user: &User) -> anyhow::Result<Accept> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let Some(r) = tx
            .query_opt(
                &format!(
                    "SELECT id, org_id, role, login FROM invitations
                      WHERE {which} AND accepted_at IS NULL AND expires_at > now() FOR UPDATE"
                ),
                &[&key],
            )
            .await?
        else {
            return Ok(Accept::Unknown);
        };
        let inv_id: String = r.get(0);
        let org_id: String = r.get(1);
        let role = role_of(&r, 2)?;
        let for_login: Option<String> = r.get(3);
        if let Some(want) = for_login {
            let matches = user
                .login
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(&want));
            if !matches {
                return Ok(Accept::NotForYou);
            }
        }
        tx.execute(
            "INSERT INTO memberships (org_id, user_id, role) VALUES ($1, $2, $3)
             ON CONFLICT (org_id, user_id) DO UPDATE SET role =
               CASE WHEN array_position(ARRAY['viewer','member','admin'], EXCLUDED.role)
                       > array_position(ARRAY['viewer','member','admin'], memberships.role)
                    THEN EXCLUDED.role ELSE memberships.role END",
            &[&org_id, &user.id, &role.as_str()],
        )
        .await?;
        tx.execute(
            "UPDATE invitations SET accepted_by = $2, accepted_at = now() WHERE id = $1",
            &[&inv_id, &user.id],
        )
        .await?;
        // Someone who comes back gets their kept runtime back.
        tx.execute(
            "UPDATE data_planes SET kept_until = NULL WHERE org_id = $1 AND created_by = $2",
            &[&org_id, &user.id],
        )
        .await?;
        tx.commit().await?;
        Ok(Accept::Joined { org_id })
    }

    // ---- data planes ----------------------------------------------------

    /// Makes a data plane, in one transaction under the org's row
    /// lock: no Cluster can be inserted after the org was marked as
    /// being deleted, and a person gets one live managed Cluster at a
    /// time. The caller turns the result into its answer.
    pub async fn create_data_plane(
        &self,
        org_id: &str,
        name: &str,
        region: &str,
        registration_hash: &str,
        created_by: Option<&str>,
    ) -> anyhow::Result<CreateDataPlane> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let Some(row) = tx
            .query_opt(
                "SELECT deleting_since FROM orgs WHERE id = $1 FOR UPDATE",
                &[&org_id],
            )
            .await?
        else {
            tx.rollback().await?;
            return Ok(CreateDataPlane::NoSuchOrg);
        };
        if row.get::<_, Option<OffsetDateTime>>(0).is_some() {
            tx.rollback().await?;
            return Ok(CreateDataPlane::BeingDeleted);
        }
        if region == "cluster" {
            if let Some(by) = created_by {
                // `failed` counts too: the undo of a failed start is
                // asked only once, so a failed Cluster can still hold
                // something in the Quark Cluster, and repeated calls
                // would leave several side by side. `deleting` does
                // not count: start-again marks failed ones deleting
                // first, then makes a new one.
                let one = tx
                    .query_opt(
                        "SELECT 1 FROM data_planes WHERE org_id = $1 AND created_by = $2
                          AND region = 'cluster' AND status IN ('pending', 'active', 'failed') LIMIT 1",
                        &[&org_id, &by],
                    )
                    .await?;
                if one.is_some() {
                    tx.rollback().await?;
                    return Ok(CreateDataPlane::HasOneAlready);
                }
            }
        }
        let id = secret::id("dp");
        tx.execute(
            "INSERT INTO data_planes (id, org_id, name, region, status, registration_hash, created_by)
              VALUES ($1, $2, $3, $4, 'pending', $5, $6)",
            &[&id, &org_id, &name, &region, &registration_hash, &created_by],
        )
        .await?;
        // Read the row back in this same transaction, before the
        // commit: a second connection would wait on this one.
        let row = tx
            .query_opt(&format!("{DP_SELECT} WHERE id = $1"), &[&id])
            .await?
            .context("data plane vanished")?;
        let dp = data_plane_of(&row)?;
        tx.commit().await?;
        Ok(CreateDataPlane::Created(Box::new(dp)))
    }

    /// A new registration code for a data plane that has not registered.
    /// `false` when it already has.
    pub async fn renew_registration(
        &self,
        id: &str,
        registration_hash: &str,
    ) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes SET registration_hash = $2
                  WHERE id = $1 AND status = 'pending'",
                &[&id, &registration_hash],
            )
            .await?;
        Ok(n == 1)
    }

    pub async fn data_plane(&self, id: &str) -> anyhow::Result<Option<DataPlane>> {
        let row = self
            .conn()
            .await?
            .query_opt(&format!("{DP_SELECT} WHERE id = $1"), &[&id])
            .await?;
        row.map(|r| data_plane_of(&r)).transpose()
    }

    pub async fn data_planes_of(&self, org_id: &str) -> anyhow::Result<Vec<DataPlane>> {
        let rows = self
            .conn()
            .await?
            .query(
                &format!(
                    "{DP_SELECT} WHERE org_id = $1 AND status <> 'deleted' ORDER BY created_at"
                ),
                &[&org_id],
            )
            .await?;
        rows.iter().map(data_plane_of).collect()
    }

    /// A pending data plane the Quark Cluster couldn't make. It keeps its row
    /// so the welcome page can say so, and stops counting as starting.
    /// `false` when it wasn't pending any more: its core registered after all.
    pub async fn fail_data_plane(&self, id: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes SET status = 'failed', registration_hash = NULL
                  WHERE id = $1 AND status = 'pending'",
                &[&id],
            )
            .await?;
        Ok(n == 1)
    }

    /// Marks a live Cluster `deleting`, before the Quark Cluster is asked
    /// to take it away: its keys and registration code go now, so nothing
    /// can sign in or register as it while it is taken away. `false` when
    /// it was already `deleting` or `deleted`. Never goes back to `active`:
    /// the only way out of `deleting` is [`finish_deleting`].
    pub async fn begin_deleting(&self, id: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes SET status = 'deleting', registration_hash = NULL, jwks = NULL,
                        delete_attempts = 0, last_delete_attempt_at = now(), deleting_since = now(),
                        delete_claimed_until = NULL
                  WHERE id = $1 AND status IN ('pending', 'active', 'failed')",
                &[&id],
            )
            .await?;
        Ok(n == 1)
    }

    /// Claims a `deleting` Cluster for one ask, for 360 seconds: only
    /// when nobody holds it and it is not claimed any more. For the
    /// background round, also only when its wait has passed, by the
    /// database's clock. `false` when someone else holds it, or it is
    /// not `deleting`.
    pub async fn claim_delete(&self, id: &str, due_only: bool) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes SET delete_claimed_until = now() + interval '360 seconds'
                  WHERE id = $1 AND status = 'deleting'
                    AND (delete_claimed_until IS NULL OR delete_claimed_until <= now())
                    AND ($2::bool = false OR last_delete_attempt_at IS NULL
                         OR last_delete_attempt_at <= now() - (
                            CASE WHEN delete_attempts <= 0 THEN interval '360 seconds'
                                 WHEN delete_attempts >= 7 THEN interval '3600 seconds'
                                 ELSE interval '1 minute' * (1 << (delete_attempts - 1)) END))",
                &[&id, &due_only],
            )
            .await?;
        Ok(n == 1)
    }

    /// The Quark Cluster was asked to take a `deleting` Cluster away and
    /// did not confirm it: count the try and stamp it, so the next ask
    /// waits longer and an instance administrator can tell a try failed.
    /// Clears the claim. `false` when it is no longer `deleting`.
    pub async fn record_delete_attempt(&self, id: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes SET delete_attempts = delete_attempts + 1,
                        last_delete_attempt_at = now(), delete_claimed_until = NULL,
                        deleting_since = COALESCE(deleting_since, now())
                  WHERE id = $1 AND status = 'deleting'",
                &[&id],
            )
            .await?;
        Ok(n == 1)
    }

    /// The Quark Cluster is busy (409): stamp the try, so the next ask
    /// waits, but do not count it as a failed try. Clears the claim.
    /// `false` when it is no longer `deleting`.
    pub async fn record_delete_busy(&self, id: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes SET last_delete_attempt_at = now(),
                        delete_claimed_until = NULL,
                        deleting_since = COALESCE(deleting_since, now())
                  WHERE id = $1 AND status = 'deleting'",
                &[&id],
            )
            .await?;
        Ok(n == 1)
    }

    /// The Quark Cluster confirmed a `deleting` Cluster is gone: only now
    /// is it `deleted`. Clears the claim. `false` when it was not
    /// `deleting`.
    pub async fn finish_deleting(&self, id: &str) -> anyhow::Result<bool> {
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes SET status = 'deleted', registration_hash = NULL, jwks = NULL,
                        delete_claimed_until = NULL
                  WHERE id = $1 AND status = 'deleting'",
                &[&id],
            )
            .await?;
        Ok(n == 1)
    }

    /// Every Cluster still `deleting`, oldest ask first: the background
    /// round asks the Quark Cluster again for these.
    pub async fn deleting_clusters(&self) -> anyhow::Result<Vec<DataPlane>> {
        let rows = self
            .conn()
            .await?
            .query(
                &format!(
                    "{DP_SELECT} WHERE status = 'deleting'
                     ORDER BY last_delete_attempt_at NULLS FIRST, created_at"
                ),
                &[],
            )
            .await?;
        rows.iter().map(data_plane_of).collect()
    }

    /// Whether the organisation exists at all.
    pub async fn org_exists(&self, org_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .await?
            .query_opt("SELECT 1 FROM orgs WHERE id = $1", &[&org_id])
            .await?
            .is_some())
    }

    /// Whether the organisation's deletion was asked for.
    pub async fn org_deleting(&self, org_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT deleting_since IS NOT NULL FROM orgs WHERE id = $1",
                &[&org_id],
            )
            .await?
            .is_some_and(|r| r.get(0)))
    }

    /// Records that the organisation's deletion was asked for, under
    /// the org's row lock, writing the time again every time: a new
    /// confirmed deletion supersedes an old mark, and a Cluster made
    /// before this mark never looks newer than it. `false` when there
    /// is no such org.
    pub async fn mark_org_deleting(&self, org_id: &str) -> anyhow::Result<bool> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let Some(_row) = tx
            .query_opt(
                "SELECT deleting_since FROM orgs WHERE id = $1 FOR UPDATE",
                &[&org_id],
            )
            .await?
        else {
            tx.rollback().await?;
            return Ok(false);
        };
        tx.execute(
            "UPDATE orgs SET deleting_since = clock_timestamp() WHERE id = $1",
            &[&org_id],
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Organisations whose deletion was asked for and not finished yet.
    pub async fn deleting_orgs(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT id FROM orgs WHERE deleting_since IS NOT NULL ORDER BY created_at",
                &[],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }

    /// Whether the org still has a Cluster that is not `deleted`.
    pub async fn has_live_clusters(&self, org_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT 1 FROM data_planes WHERE org_id = $1 AND status <> 'deleted' LIMIT 1",
                &[&org_id],
            )
            .await?
            .is_some())
    }

    /// An instance administrator removing a `deleting` Cluster from
    /// Quark Cloud anyway, in one transaction: the Cluster is marked
    /// `deleted` and the record (kept apart from `data_planes`, so it
    /// outlives the organisation) is written together, from the same
    /// row. Only a `deleting` Cluster with at least one failed try
    /// qualifies. Returns `(org_id, delete_attempts)`, or `None` when
    /// it did not qualify.
    pub async fn remove_deleting_cluster(
        &self,
        data_plane: &str,
        removed_by: &str,
    ) -> anyhow::Result<Option<(String, i32)>> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let row = tx
            .query_opt(
                "UPDATE data_planes SET status = 'deleted', registration_hash = NULL, jwks = NULL
                  WHERE id = $1 AND status = 'deleting' AND delete_attempts >= 1
                  RETURNING org_id, delete_attempts",
                &[&data_plane],
            )
            .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(None);
        };
        let (org_id, attempts): (String, i32) = (row.get(0), row.get(1));
        tx.execute(
            "INSERT INTO removed_clusters (data_plane, org_id, removed_by, delete_attempts)
              VALUES ($1, $2, $3, $4)
             ON CONFLICT (data_plane) DO UPDATE SET
                org_id = EXCLUDED.org_id, removed_by = EXCLUDED.removed_by,
                delete_attempts = EXCLUDED.delete_attempts, removed_at = now()",
            &[&data_plane, &org_id, &removed_by, &attempts],
        )
        .await?;
        tx.commit().await?;
        Ok(Some((org_id, attempts)))
    }

    /// Marks every Cluster that is neither `deleting` nor `deleted` in
    /// an organisation whose deletion was asked for, and returns their
    /// ids: a stop between marking the organisation and marking its
    /// Clusters, or a Cluster inserted meanwhile, is recovered here.
    pub async fn begin_deleting_in_deleting_orgs(&self) -> anyhow::Result<Vec<String>> {
        let rows = self
            .conn()
            .await?
            .query(
                "UPDATE data_planes d SET status = 'deleting', registration_hash = NULL, jwks = NULL,
                        delete_attempts = 0, last_delete_attempt_at = now(), deleting_since = now(),
                        delete_claimed_until = NULL
                  FROM orgs o
                  WHERE o.id = d.org_id AND o.deleting_since IS NOT NULL
                    AND d.status NOT IN ('deleting', 'deleted')
                    -- An organisation with a Cluster made after the
                    -- mark is no longer being deleted: leave it alone.
                    -- Any newer Cluster counts, whatever its status
                    -- now: no Cluster can be made while the mark
                    -- stands, so a newer row, even one since deleted,
                    -- shows the organisation was used again after the
                    -- mark.
                    AND NOT EXISTS (
                      SELECT 1 FROM data_planes newer
                       WHERE newer.org_id = o.id
                         AND newer.created_at > o.deleting_since)
                  RETURNING d.id",
                &[],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    /// What was recorded for a Cluster removed from Quark Cloud anyway,
    /// as `(org_id, removed_by, delete_attempts, removed_at)`.
    pub async fn removed_cluster(
        &self,
        data_plane: &str,
    ) -> anyhow::Result<Option<(String, String, i32, OffsetDateTime)>> {
        Ok(self
            .conn()
            .await?
            .query_opt(
                "SELECT org_id, removed_by, delete_attempts, removed_at
                   FROM removed_clusters WHERE data_plane = $1",
                &[&data_plane],
            )
            .await?
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))))
    }

    /// Spend a pending data plane's registration code and record its keys.
    /// `false` when the code is wrong or already spent.
    pub async fn register_data_plane(
        &self,
        id: &str,
        code_hash: &str,
        jwks: &Jwks,
        address: Option<&str>,
        version: Option<&str>,
    ) -> anyhow::Result<bool> {
        let jwks = serde_json::to_value(jwks)?;
        let n = self
            .conn()
            .await?
            .execute(
                "UPDATE data_planes
                    SET status = 'active', registration_hash = NULL, jwks = $3,
                        address = $4, version = $5, last_seen = now()
                  WHERE id = $1 AND status = 'pending' AND registration_hash = $2",
                &[&id, &code_hash, &jwks, &address, &version],
            )
            .await?;
        Ok(n == 1)
    }

    /// Records a core's heartbeat, and adds the time since its last one to
    /// the Cluster's awake time today (see 009_cluster_usage.sql).
    pub async fn heartbeat(&self, id: &str, beat: &Heartbeat) -> anyhow::Result<()> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let since: Option<f64> = tx
            .query_opt(
                "SELECT EXTRACT(EPOCH FROM now() - last_seen)::float8 FROM data_planes
                  WHERE id = $1 AND status = 'active' FOR UPDATE",
                &[&id],
            )
            .await?
            .and_then(|r| r.get(0));
        tx.execute(
            "UPDATE data_planes SET address = $2, version = $3, epoch = $4, nodes = $5,
                    last_seen = now()
              WHERE id = $1 AND status = 'active'",
            &[&id, &beat.address, &beat.version, &beat.epoch, &beat.nodes],
        )
        .await?;
        if let Some(projects) = &beat.projects {
            let ids: Vec<&str> = projects.iter().map(|p| p.id.as_str()).collect();
            tx.execute(
                "DELETE FROM runtime_projects WHERE data_plane_id = $1 AND NOT (project_id = ANY($2))",
                &[&id, &ids],
            )
            .await?;
            for p in projects {
                tx.execute(
                    "INSERT INTO runtime_projects (data_plane_id, project_id, name, status, repos, updated_at,
                                                   created_at, activity, last_active, agents, repositories, tracker)
                     SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12 FROM data_planes WHERE id = $1 AND status = 'active'
                     ON CONFLICT (data_plane_id, project_id) DO UPDATE
                        SET name = EXCLUDED.name, status = EXCLUDED.status, repos = EXCLUDED.repos,
                            updated_at = EXCLUDED.updated_at, created_at = EXCLUDED.created_at,
                            activity = EXCLUDED.activity, last_active = EXCLUDED.last_active,
                            agents = EXCLUDED.agents, repositories = EXCLUDED.repositories,
                            tracker = EXCLUDED.tracker",
                    &[
                        &id,
                        &p.id,
                        &p.name,
                        &p.status,
                        &p.repos,
                        &p.updated_at,
                        &p.created_at,
                        &p.activity.as_deref().filter(|a| ["working", "needs_you", "idle"].contains(a)),
                        &p.last_active,
                        &p.agents,
                        &p.repositories,
                        &p.tracker.as_deref().filter(|t| ["github", "jira", "linear", "beads"].contains(t)),
                    ],
                )
                .await?;
            }
        }
        if let Some(refused) = &beat.refused_sign_ins {
            tx.execute(
                "DELETE FROM runtime_refused_sign_ins WHERE data_plane_id = $1",
                &[&id],
            )
            .await?;
            let rfc = &time::format_description::well_known::Rfc3339;
            for r in refused {
                let Ok(at) = OffsetDateTime::parse(&r.since, rfc) else {
                    continue;
                };
                tx.execute(
                    "INSERT INTO runtime_refused_sign_ins (data_plane_id, kind, since)
                     SELECT $1, $2, $3 FROM data_planes WHERE id = $1 AND status = 'active'
                     ON CONFLICT (data_plane_id, kind) DO UPDATE SET since = GREATEST(runtime_refused_sign_ins.since, EXCLUDED.since)",
                    &[&id, &r.kind, &at],
                )
                .await?;
            }
        }
        if let Some(quota) = &beat.sign_in_quota {
            tx.execute(
                "DELETE FROM runtime_sign_in_quota WHERE data_plane_id = $1",
                &[&id],
            )
            .await?;
            for q in quota {
                tx.execute(
                    "INSERT INTO runtime_sign_in_quota (data_plane_id, kind, quota, checked_at)
                     SELECT $1, $2, $3, now() FROM data_planes WHERE id = $1 AND status = 'active'
                     ON CONFLICT (data_plane_id, kind) DO UPDATE SET quota = EXCLUDED.quota, checked_at = EXCLUDED.checked_at",
                    &[&id, &q.kind, &q.quota],
                )
                .await?;
            }
        }
        if let Some(v) = &beat.fleet {
            if let Some(report) = crate::runtime_map::Report::read(v) {
                tx.execute(
                    "INSERT INTO runtime_fleet (data_plane_id, report)
                     SELECT $1, $2 FROM data_planes WHERE id = $1 AND status = 'active'
                     ON CONFLICT (data_plane_id) DO UPDATE SET report = EXCLUDED.report, reported_at = now()",
                    &[&id, &serde_json::to_value(&report)?],
                )
                .await?;
            } else {
                tracing::warn!(runtime = %id, "left out a heartbeat's report of its worker hosts: not one, or too big");
            }
        }
        let awake = since.map_or(0, |s| s.clamp(0.0, MAX_AWAKE_PER_BEAT).round() as i32);
        if awake > 0 {
            tx.execute(
                "INSERT INTO data_plane_usage (data_plane_id, day, awake_seconds)
                 VALUES ($1, (now() AT TIME ZONE 'UTC')::date, $2)
                 ON CONFLICT (data_plane_id, day) DO UPDATE
                    SET awake_seconds = data_plane_usage.awake_seconds + EXCLUDED.awake_seconds",
                &[&id, &awake],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The org's Quark projects, each with its runtime and owner, by name.
    /// The org's Quark projects; with `only_of`, only those in that person's runtimes.
    pub async fn org_projects(
        &self,
        org_id: &str,
        only_of: Option<&str>,
    ) -> anyhow::Result<Vec<OrgProject>> {
        Ok(self
            .conn()
            .await?
            .query(
                &format!(
                    "SELECT p.project_id, p.name, p.status, p.repos, p.updated_at, d.id, u.id, u.name, u.login, {},
                            p.created_at,
                            -- Nothing works in a runtime that has stopped reporting.
                            CASE WHEN p.activity = 'working'
                                  AND (d.last_seen IS NULL OR d.last_seen < now() - interval '3 minutes')
                                 THEN 'idle' ELSE p.activity END,
                            p.last_active, coalesce(p.agents, '{{}}'), coalesce(p.repositories, '{{}}'),
                            d.kept_until
                       FROM runtime_projects p JOIN data_planes d ON d.id = p.data_plane_id
                       LEFT JOIN users u ON u.id = d.created_by
                      WHERE d.org_id = $1 AND ($2::text IS NULL OR d.created_by = $2)
                      ORDER BY lower(p.name), p.project_id",
                    avatar_sql("u.id")
                ),
                &[&org_id, &only_of],
            )
            .await?
            .iter()
            .map(|r| OrgProject {
                id: r.get(0),
                name: r.get(1),
                status: r.get(2),
                repos: r.get(3),
                updated_at: r.get(4),
                runtime: r.get(5),
                owner: r.get::<_, Option<String>>(6).map(|id| User {
                    id,
                    name: r.get(7),
                    login: r.get(8),
                    avatar_url: r.get(9),
                }),
                created_at: r.get(10),
                activity: r.get(11),
                last_active: r.get(12),
                agents: r.get(13),
                repositories: r.get(14),
                kept_until: r.get(15),
            })
            .collect())
    }

    /// Every org on this Quark Cloud, with how many people are in it: the
    /// instance admin's fleet view (instance.rs). Names only, no content.
    pub async fn instance_orgs(&self) -> anyhow::Result<Vec<InstanceOrg>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT o.id, o.name, o.slug, o.created_at,
                        (SELECT count(*) FROM memberships m WHERE m.org_id = o.id)
                   FROM orgs o ORDER BY lower(o.name), o.id",
                &[],
            )
            .await?
            .iter()
            .map(|r| InstanceOrg {
                id: r.get(0),
                name: r.get(1),
                slug: r.get(2),
                created_at: r.get(3),
                people: r.get(4),
            })
            .collect())
    }

    /// Every runtime (data plane) that isn't deleted, with its owner.
    pub async fn instance_runtimes(&self) -> anyhow::Result<Vec<InstanceRuntime>> {
        Ok(self
            .conn()
            .await?
            .query(
                &format!(
                    "SELECT d.id, d.org_id, d.status, d.delete_attempts, d.last_delete_attempt_at,
                            d.deleting_since, d.version, d.last_seen, d.created_at,
                            u.id, u.name, u.login, {}
                       FROM data_planes d LEFT JOIN users u ON u.id = d.created_by
                      WHERE d.status <> 'deleted'
                      ORDER BY d.org_id, d.created_at",
                    avatar_sql("u.id")
                ),
                &[],
            )
            .await?
            .iter()
            .map(|r| InstanceRuntime {
                id: r.get(0),
                org_id: r.get(1),
                status: r.get(2),
                delete_attempts: r.get(3),
                last_delete_attempt_at: r.get(4),
                deleting_since: r.get(5),
                version: r.get(6),
                last_seen: r.get(7),
                created_at: r.get(8),
                owner: r.get::<_, Option<String>>(9).map(|id| User {
                    id,
                    name: r.get(10),
                    login: r.get(11),
                    avatar_url: r.get(12),
                }),
            })
            .collect())
    }

    /// Every runtime's Quark projects, as their cores last reported them.
    pub async fn instance_projects(&self) -> anyhow::Result<Vec<InstanceProject>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT p.data_plane_id, p.project_id, p.name,
                        CASE WHEN p.activity = 'working'
                              AND (d.last_seen IS NULL OR d.last_seen < now() - interval '3 minutes')
                             THEN 'idle' ELSE p.activity END,
                        p.last_active, coalesce(p.agents, '{}')
                   FROM runtime_projects p JOIN data_planes d ON d.id = p.data_plane_id
                  WHERE d.status <> 'deleted'
                  ORDER BY lower(p.name), p.project_id",
                &[],
            )
            .await?
            .iter()
            .map(|r| InstanceProject {
                runtime: r.get(0),
                id: r.get(1),
                name: r.get(2),
                activity: r.get(3),
                last_active: r.get(4),
                agents: r.get(5),
            })
            .collect())
    }

    /// What a runtime last reported about its worker hosts, and when.
    pub async fn runtime_report(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<(crate::runtime_map::Report, OffsetDateTime)>> {
        let row = self
            .conn()
            .await?
            .query_opt(
                "SELECT report, reported_at FROM runtime_fleet WHERE data_plane_id = $1",
                &[&id],
            )
            .await?;
        Ok(row.and_then(|r| {
            let report = serde_json::from_value(r.get(0)).ok()?;
            Some((report, r.get(1)))
        }))
    }

    /// Every runtime's workers at work (not queued, parked or waiting for a
    /// person), by runtime. The core counts them: `workers` may be cut short.
    pub async fn workers_running(&self) -> anyhow::Result<std::collections::HashMap<String, i64>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT data_plane_id, COALESCE((report->>'workers_running')::int8, 0) FROM runtime_fleet",
                &[],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    }

    /// Records the alarms that hold now (`current`, by id) and clears the
    /// rest. Returns when each current one was first seen, and the alarms
    /// that cleared within the last day with when they cleared.
    pub async fn record_alarms(
        &self,
        current: &[(String, serde_json::Value)],
    ) -> anyhow::Result<(
        std::collections::HashMap<String, OffsetDateTime>,
        Vec<(serde_json::Value, OffsetDateTime)>,
    )> {
        let mut c = self.conn().await?;
        let tx = c.transaction().await?;
        let ids: Vec<&str> = current.iter().map(|(id, _)| id.as_str()).collect();
        for (id, alarm) in current {
            tx.execute(
                "INSERT INTO instance_alarms (id, alarm) VALUES ($1, $2)
                 ON CONFLICT (id) DO UPDATE SET alarm = $2, last_seen = now(),
                     first_seen = CASE WHEN instance_alarms.resolved_at IS NULL
                                       THEN instance_alarms.first_seen ELSE now() END,
                     resolved_at = NULL",
                &[id, alarm],
            )
            .await?;
        }
        tx.execute(
            "UPDATE instance_alarms SET resolved_at = now()
              WHERE resolved_at IS NULL AND NOT (id = ANY($1))",
            &[&ids],
        )
        .await?;
        tx.execute(
            "DELETE FROM instance_alarms WHERE resolved_at < now() - interval '1 day'",
            &[],
        )
        .await?;
        let first = tx
            .query(
                "SELECT id, first_seen FROM instance_alarms WHERE resolved_at IS NULL",
                &[],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let cleared = tx
            .query(
                "SELECT alarm, resolved_at FROM instance_alarms
                  WHERE resolved_at IS NOT NULL ORDER BY resolved_at DESC LIMIT 50",
                &[],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        tx.commit().await?;
        Ok((first, cleared))
    }

    /// Alarms an instance admin snoozed that haven't woken yet.
    pub async fn alarm_snoozes(&self) -> anyhow::Result<Vec<(String, OffsetDateTime)>> {
        Ok(self
            .conn()
            .await?
            .query(
                "SELECT alarm, until FROM instance_alarm_snoozes WHERE until > now()",
                &[],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    }

    /// Snoozes `alarm` until `until`; `None` wakes it again.
    pub async fn snooze_alarm(
        &self,
        alarm: &str,
        until: Option<OffsetDateTime>,
        by: &str,
    ) -> anyhow::Result<()> {
        let c = self.conn().await?;
        match until {
            Some(until) => {
                c.execute(
                    "INSERT INTO instance_alarm_snoozes (alarm, until, by_user) VALUES ($1, $2, $3)
                     ON CONFLICT (alarm) DO UPDATE SET until = $2, by_user = $3, created_at = now()",
                    &[&alarm, &until, &by],
                )
                .await?;
            }
            None => {
                c.execute(
                    "DELETE FROM instance_alarm_snoozes WHERE alarm = $1",
                    &[&alarm],
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Each of the org's Clusters' awake seconds by UTC day, from `from` on.
    pub async fn usage_of(
        &self,
        org_id: &str,
        from: time::Date,
        to: time::Date,
    ) -> anyhow::Result<Vec<(String, time::Date, i32)>> {
        let rows = self
            .conn()
            .await?
            .query(
                "SELECT u.data_plane_id, u.day, u.awake_seconds FROM data_plane_usage u
                   JOIN data_planes d ON d.id = u.data_plane_id
                  WHERE d.org_id = $1 AND u.day >= $2 AND u.day <= $3
                  ORDER BY u.day",
                &[&org_id, &from, &to],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    }
}

const DP_SELECT: &str = "SELECT id, org_id, name, region, status, jwks, address, version, epoch, \
     nodes, last_seen, created_at, created_by, delete_attempts, last_delete_attempt_at,
     delete_claimed_until, (SELECT deleting_since IS NOT NULL FROM orgs WHERE id = data_planes.org_id) \
     FROM data_planes";

fn data_plane_of(r: &Row) -> anyhow::Result<DataPlane> {
    let jwks: Option<serde_json::Value> = r.get(5);
    Ok(DataPlane {
        id: r.get(0),
        org_id: r.get(1),
        name: r.get(2),
        region: r.get(3),
        status: r.get(4),
        jwks: jwks.map(serde_json::from_value).transpose()?,
        address: r.get(6),
        version: r.get(7),
        epoch: r.get(8),
        nodes: r.get(9),
        last_seen: r.get(10),
        created_at: r.get(11),
        created_by: r.get(12),
        delete_attempts: r.get(13),
        last_delete_attempt_at: r.get(14),
        delete_claimed_until: r.get(15),
        org_deleting: r.get(16),
    })
}

fn role_of(r: &Row, i: usize) -> anyhow::Result<Role> {
    let s: String = r.get(i);
    Role::parse(&s).with_context(|| format!("unknown role {s:?} in the database"))
}

pub struct LoginState {
    pub state_hash: String,
    pub provider: String,
    pub redirect_uri: String,
    pub app_state: Option<String>,
    pub code_challenge: String,
    pub device: String,
    pub expires_at: OffsetDateTime,
}

/// A way a person signs in, for their own page.
#[derive(Debug, Clone, Serialize)]
pub struct Identity {
    pub provider: String,
    pub login: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
}

/// One place a person is signed in: a browser, the app, the CLI.
#[derive(Debug, Clone, Serialize)]
pub struct SignedIn {
    pub id: String,
    pub device: String,
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
    /// When its tokens were last renewed.
    #[serde(with = "time::serde::rfc3339")]
    pub last: OffsetDateTime,
    /// Whether it gets notifications.
    pub notifications: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct User {
    pub id: String,
    pub name: String,
    pub login: Option<String>,
    /// Their GitHub avatar, from the GitHub account they sign in with; none without one.
    pub avatar_url: Option<String>,
}

/// SQL for the avatar of the user whose id is `$col`: GitHub serves it by the account's numeric id.
fn avatar_sql(col: &str) -> String {
    format!(
        "(SELECT 'https://avatars.githubusercontent.com/u/' || i.subject || '?v=4' FROM identities i
           WHERE i.user_id = {col} AND i.provider = 'github' AND i.subject ~ '^[0-9]+$' LIMIT 1)"
    )
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Org {
    pub id: String,
    pub name: String,
    /// The org's name in links: lower case letters, digits and dashes.
    pub slug: String,
    /// The caller's role in it.
    pub role: Role,
    /// Whether the caller is one of its owners.
    pub owner: bool,
}

/// What became of making a data plane.
#[derive(Debug)]
pub enum CreateDataPlane {
    Created(Box<DataPlane>),
    BeingDeleted,
    HasOneAlready,
    NoSuchOrg,
}

/// What became of a change to an org itself.
#[derive(Debug, PartialEq, Eq)]
pub enum OrgUpdate {
    Done,
    NotFound,
    SlugTaken,
    HasClusters,
    /// A Cluster was made after the organisation was marked as being
    /// deleted: the mark was cleared and the organisation was left.
    Superseded,
}

/// An org's slug from its name: lower case letters and digits, other runs as
/// one dash, at most 39 characters; "org" when nothing is left.
pub fn slug_from(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    let s: String = s.trim_end_matches('-').chars().take(39).collect();
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() {
        "org".into()
    } else {
        s
    }
}

/// Whether `s` can be an org's slug: 2 to 39 lower case letters, digits and
/// single dashes, starting and ending with a letter or digit.
pub fn slug_ok(s: &str) -> bool {
    (2..=39).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Member {
    pub user: User,
    pub role: Role,
    pub owner: bool,
    /// The agents they have signed in to themselves (harness ids). Shown to
    /// admins and to the person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
    /// Projects in their runtime in this org.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projects: Option<i64>,
    /// When they last signed in or their session was renewed.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_active: Option<OffsetDateTime>,
}

impl Member {
    /// Leaves out what only admins and the person see.
    pub fn private(mut self) -> Self {
        self.agents = None;
        self.projects = None;
        self.last_active = None;
        self
    }
}

/// An invitation still waiting to be accepted. Its code is never shown again.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Invitation {
    pub id: String,
    pub role: Role,
    /// Only this GitHub login may accept, when set.
    pub login: Option<String>,
    pub invited_by: User,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// Who it was sent to, when made for an email address: a label only.
    pub email: Option<String>,
    /// `invited` or `expired`.
    pub state: &'static str,
}

pub enum MemberChange {
    Done,
    NotFound,
    LastAdmin,
    LastOwner,
    /// Only an owner changes or removes an owner.
    OwnerOnly,
}

/// What an invitation offers, for its page.
pub struct Offer {
    pub org_id: String,
    pub org_name: String,
    pub role: Role,
    pub login: Option<String>,
    pub invited_by: String,
    pub expires_at: OffsetDateTime,
}

/// An invitation that names the signed-in person, waiting for them.
/// A GitHub account on the sign-in allowlist.
#[derive(Debug, Clone, Serialize)]
pub struct AllowedPerson {
    pub github_id: String,
    pub login: Option<String>,
    /// `admin` or `invitation`.
    pub via: String,
    /// Who added them, by name.
    pub added_by: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub added_at: OffsetDateTime,
}

pub struct Waiting {
    pub id: String,
    pub org_id: String,
    pub org_name: String,
    pub role: Role,
    pub invited_by: String,
}

pub enum Accept {
    Joined { org_id: String },
    Unknown,
    NotForYou,
}

/// What trading in a refresh token came to.
pub enum Spend {
    Ok { user_id: String },
    Unknown,
    Replayed,
}

/// Whether an org allows an agent, and the ways its people may sign in to it.
/// Where an org's admins are in setting it up.
#[derive(Debug, Clone, Serialize)]
pub struct OrgSetup {
    pub github_connected: bool,
    pub agents_chosen: bool,
    pub invited: bool,
    pub invite_skipped: bool,
    pub projects: i64,
}

/// A setup step the console marks done itself.
#[derive(Debug, Clone, Copy)]
pub enum SetupStep {
    AgentsChosen,
    InviteSkipped,
}

/// The org at a glance.
#[derive(Debug, Clone, Serialize)]
pub struct OrgSummary {
    pub admins: Vec<User>,
    pub people: i64,
    pub invited: i64,
    /// Members with at least one agent sign-in of their own.
    pub connected_people: i64,
    pub projects: i64,
    /// Runtimes made or being made.
    pub runtimes: i64,
}

/// A one-time agreement an org's admin accepted for an agent.
#[derive(Debug, Clone, Serialize)]
pub struct AgentConsent {
    pub harness: String,
    pub consent: String,
    /// Who accepted it: a user id, and their name.
    pub by: String,
    pub by_name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// An org's stored custom secrets policy (src/secrets.rs).
#[derive(Debug, Clone)]
pub struct SecretPolicyRow {
    pub allowed: bool,
    pub value_mode: bool,
    pub hosts: Option<Vec<String>>,
    pub blocked: Vec<String>,
    pub set_by_name: Option<String>,
    pub set_at: OffsetDateTime,
}

/// An org's stored update policy (src/updates.rs).
#[derive(Debug, Clone)]
pub struct UpdatePolicyRow {
    pub org_id: String,
    pub mode: String,
    pub day: i16,
    pub hour: i16,
    pub set_by: Option<String>,
    pub set_by_name: Option<String>,
    pub set_at: OffsetDateTime,
}

/// An org's stored telemetry policy.
#[derive(Debug, Clone)]
pub struct TelemetryPolicyRow {
    pub default_level: String,
    pub floor: String,
    pub max: String,
    pub set_by: Option<String>,
    pub set_by_name: Option<String>,
    pub set_at: OffsetDateTime,
}

/// A member's own telemetry level and the notice they agreed to.
#[derive(Debug, Clone, Default)]
pub struct MemberTelemetry {
    pub level: Option<String>,
    pub agreed: Option<String>,
    pub agreed_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct AgentPolicy {
    pub harness: String,
    pub allowed: bool,
    pub subscription: bool,
    pub api_key: bool,
}

/// An org as the instance admin sees it: no members' names, no content.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceOrg {
    pub id: String,
    pub name: String,
    pub slug: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub people: i64,
}

/// A runtime as the instance admin sees it.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceRuntime {
    pub id: String,
    pub org_id: String,
    pub status: String,
    /// How often the Quark Cluster has been asked to take a `deleting`
    /// runtime away, and when last: the administrator's way out needs
    /// at least one failed try.
    pub delete_attempts: i32,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_delete_attempt_at: Option<OffsetDateTime>,
    /// When it first became `deleting`, for the deleting alarm. Set on
    /// becoming `deleting` and never cleared, so this is only read for
    /// rows the fleet still lists (never `deleted`).
    #[serde(with = "time::serde::rfc3339::option")]
    pub deleting_since: Option<OffsetDateTime>,
    pub version: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_seen: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub owner: Option<User>,
}

/// A Quark project as the instance admin sees it: its name and state.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceProject {
    pub runtime: String,
    pub id: String,
    pub name: String,
    pub activity: Option<String>,
    pub last_active: Option<String>,
    /// The agents it uses; its coordinator's first.
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DataPlane {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub region: String,
    pub status: String,
    #[serde(skip)]
    pub jwks: Option<Jwks>,
    pub address: Option<String>,
    pub version: Option<String>,
    pub epoch: Option<i64>,
    pub nodes: Option<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_seen: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The user who made it, when known.
    pub created_by: Option<String>,
    /// How often the Quark Cluster has been asked to take a `deleting`
    /// Cluster away, and when last.
    pub delete_attempts: i32,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_delete_attempt_at: Option<OffsetDateTime>,
    /// Until when an ask of the Quark Cluster is claimed by someone.
    #[serde(skip)]
    pub delete_claimed_until: Option<OffsetDateTime>,
    /// Whether its organisation's deletion was asked for.
    pub org_deleting: bool,
}

/// An org's cloud account: a role in its AWS account Quark may assume.
#[derive(Debug, Clone)]
pub struct CloudAccount {
    pub id: String,
    pub org_id: String,
    pub provider: String,
    pub name: String,
    pub account: String,
    pub role_arn: String,
    pub everyone: bool,
    /// Who may use it when not everyone may.
    pub people: Vec<String>,
    pub state: String,
    pub checked_at: OffsetDateTime,
    pub created_at: OffsetDateTime,
    /// Roles agents may pass to AWS services (iam:PassRole) in Quark's own
    /// account, as ARNs.
    pub pass_roles: Vec<String>,
}

impl CloudAccount {
    fn from_row(r: &tokio_postgres::Row) -> Self {
        Self {
            id: r.get(0),
            org_id: r.get(1),
            provider: r.get(2),
            name: r.get(3),
            account: r.get(4),
            role_arn: r.get(5),
            everyone: r.get(6),
            state: r.get(7),
            checked_at: r.get(8),
            created_at: r.get(9),
            people: r.get(10),
            pass_roles: r.get(11),
        }
    }

    /// Whether `user` (a member of the org) may use it.
    pub fn allows(&self, user: &str) -> bool {
        self.everyone || self.people.iter().any(|p| p == user)
    }
}

pub struct NewCloudAccount<'a> {
    pub name: &'a str,
    pub account: &'a str,
    pub role_arn: &'a str,
    pub everyone: bool,
    pub people: &'a [String],
    pub pass_roles: &'a [String],
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Heartbeat {
    pub address: Option<String>,
    pub version: Option<String>,
    pub epoch: Option<i64>,
    pub nodes: Option<i32>,
    /// The Quark projects in the runtime; `None` from a core too old to say.
    #[serde(default)]
    pub projects: Option<Vec<ReportedProject>>,
    /// The owner's own sign-ins that their agents refused; `None` from a core
    /// too old to say.
    #[serde(default)]
    pub refused_sign_ins: Option<Vec<RefusedSignIn>>,
    /// The latest quota readings of the owner's own sign-ins; `None` from a
    /// core too old to say.
    #[serde(default)]
    pub sign_in_quota: Option<Vec<SignInQuota>>,
    /// Its worker hosts and workers (`runtime_map::Report`); `None` from a
    /// core too old to say.
    #[serde(default)]
    pub fleet: Option<serde_json::Value>,
}

/// The latest quota reading of one of the owner's own sign-ins, as a
/// runtime read it (quarkd's `AccountQuota`).
#[derive(Debug, Clone, serde::Deserialize, Serialize, PartialEq)]
pub struct SignInQuota {
    pub kind: String,
    pub quota: serde_json::Value,
}

/// One of the owner's own sign-ins that an agent in the runtime refused.
#[derive(Debug, Clone, serde::Deserialize, Serialize, PartialEq, Eq)]
pub struct RefusedSignIn {
    pub kind: String,
    /// When the newest worker stopped on it (RFC 3339).
    pub since: String,
}

/// A Quark project as its runtime's core reports it.
#[derive(Debug, Clone, serde::Deserialize, Serialize, PartialEq, Eq)]
pub struct ReportedProject {
    pub id: String,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub repos: i32,
    pub updated_at: String,
    #[serde(default)]
    pub created_at: Option<String>,
    /// `working`, `needs_you` or `idle`.
    #[serde(default)]
    pub activity: Option<String>,
    #[serde(default)]
    pub last_active: Option<String>,
    #[serde(default)]
    pub agents: Option<Vec<String>>,
    #[serde(default)]
    pub repositories: Option<Vec<String>>,
    /// Its issue tracker: `github`, `jira`, `linear` or `beads`.
    #[serde(default)]
    pub tracker: Option<String>,
}

/// An installation to link an org to, and who links it.
pub struct GitHubLink<'a> {
    pub installation: i64,
    pub account: &'a str,
    /// `User` or `Organization`.
    pub kind: &'a str,
    pub by: &'a str,
}

/// A Quark project of an org, with the runtime it lives in.
#[derive(Debug, Clone, Serialize)]
pub struct OrgProject {
    pub id: String,
    pub name: String,
    pub status: String,
    pub repos: i32,
    pub updated_at: String,
    pub runtime: String,
    /// Who owns the runtime, and so the project.
    pub owner: Option<User>,
    pub created_at: Option<String>,
    /// `working`, `needs_you` or `idle`, as the runtime last reported; null
    /// when it hasn't said.
    pub activity: Option<String>,
    pub last_active: Option<String>,
    /// Harness ids.
    pub agents: Vec<String>,
    /// `owner/name` for GitHub, else the repository's name.
    pub repositories: Vec<String>,
    /// Set when its owner left the org: the runtime is stopped and kept
    /// until then.
    #[serde(with = "time::serde::rfc3339::option")]
    pub kept_until: Option<OffsetDateTime>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conninfo_quotes_any_password() {
        let pw = r#"a b'c\d=e"#;
        let s = DbConfig::conninfo("db.example", 5432, "postgres", "quark", pw);
        let c: tokio_postgres::Config = s.parse().unwrap();
        assert_eq!(c.get_password(), Some(pw.as_bytes()));
        assert_eq!(c.get_user(), Some("quark"));
        assert_eq!(c.get_ports(), &[5432]);
    }
}

#[cfg(test)]
mod slug_tests {
    use super::{slug_from, slug_ok};

    #[test]
    fn a_slug_comes_from_the_name() {
        assert_eq!(slug_from("Owners & Co"), "owners-co");
        assert_eq!(slug_from("  mattsanchez "), "mattsanchez");
        assert_eq!(slug_from("Ünïcode!!"), "n-code");
        assert_eq!(slug_from("***"), "org");
        assert_eq!(slug_from(&"a".repeat(60)).len(), 39);
        assert!(slug_ok("owners-co") && slug_ok("ab"));
        assert!(!slug_ok("a") && !slug_ok("-ab") && !slug_ok("a--b") && !slug_ok("Ab"));
    }
}
