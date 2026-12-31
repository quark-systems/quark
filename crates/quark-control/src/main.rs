//! `quark-control`: run the control plane.
//!
//! Configuration comes from the environment, so ECS can inject secrets
//! from Secrets Manager without them touching a file or a command line.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use quark_auth::{Issuer, KeyPair};
use quark_control::db::{Db, DbConfig};
use quark_control::github::{self, GitHubApp};
use quark_control::idp::{Dev, GitHub, IdentityProvider, NotConfigured, TestPeople};
use quark_control::App;

#[derive(Parser)]
#[command(
    name = "quark-control",
    version,
    about = "Quark's multi-tenant control plane"
)]
struct Args {
    /// Address to serve on. Behind a load balancer, all interfaces.
    #[arg(long, env = "QUARK_CONTROL_LISTEN", default_value = "0.0.0.0:8080")]
    listen: SocketAddr,
    /// The public URL clients use; also the token issuer.
    #[arg(long, env = "QUARK_CONTROL_URL")]
    url: String,
    #[command(flatten)]
    db: DbArgs,
    /// The token signing key, `<kid>.<seed>` (`quark-control keygen`).
    #[arg(long, env = "QUARK_CONTROL_SIGNING_KEY", hide_env_values = true)]
    signing_key: Option<String>,
    #[arg(long, env = "QUARK_CONTROL_GITHUB_CLIENT_ID")]
    github_client_id: Option<String>,
    #[arg(
        long,
        env = "QUARK_CONTROL_GITHUB_CLIENT_SECRET",
        hide_env_values = true
    )]
    github_client_secret: Option<String>,
    /// The Quark GitHub App's id, whose installation tokens cores use.
    #[arg(long, env = "QUARK_CONTROL_GITHUB_APP_ID")]
    github_app_id: Option<String>,
    /// The App's private key (PEM), injected as a secret.
    #[arg(long, env = "QUARK_CONTROL_GITHUB_APP_KEY", hide_env_values = true)]
    github_app_key: Option<String>,
    /// Apple's push key (the .p8's text), limited to the Quark app: with it, its
    /// id and team, Quark Cloud sends notifications to iPhones and iPads.
    #[arg(long, env = "QUARK_CONTROL_APNS_KEY", hide_env_values = true)]
    apns_key: Option<String>,
    #[arg(long, env = "QUARK_CONTROL_APNS_KEY_ID")]
    apns_key_id: Option<String>,
    /// The Apple developer team the key and the app belong to.
    #[arg(long, env = "QUARK_CONTROL_APNS_TEAM")]
    apns_team: Option<String>,
    /// The app's bundle id: another when an organization publishes its own build.
    #[arg(
        long,
        env = "QUARK_CONTROL_APNS_APP",
        default_value = "systems.quark.ios"
    )]
    apns_app: String,
    /// Sign everyone in as this one person, without GitHub. Only for a
    /// control plane on this machine (its URL on localhost or `*.localhost`),
    /// such as the kind cluster before its GitHub OAuth app exists.
    #[arg(long, env = "QUARK_CONTROL_DEV_IDENTITY")]
    dev_identity: Option<String>,
    /// Let anyone also sign in as a made-up test person, to try invitations
    /// and a second developer. Only for a control plane on this machine.
    #[arg(long, env = "QUARK_CONTROL_TEST_PEOPLE")]
    test_people: bool,
    /// The Quark Cluster's cluster API (workspace-gateway's cluster
    /// listener), where Quark Cloud has Clusters made.
    #[arg(long, env = "QUARK_CONTROL_CLUSTERS_URL")]
    clusters_url: Option<String>,
    /// The token for the cluster API.
    #[arg(long, env = "QUARK_CONTROL_CLUSTERS_TOKEN", hide_env_values = true)]
    clusters_token: Option<String>,
    /// The Quark Cluster adds GitHub tokens at its egress (its credential
    /// provider takes them from here), so its cores get only a placeholder.
    #[arg(long, env = "QUARK_CONTROL_CLUSTERS_GITHUB_EGRESS")]
    clusters_github_egress: bool,
    /// The AWS role the Quark Cluster's edge runs as, which orgs' AWS roles
    /// trust (terraform's org_roles_principal_arn). Unset: no AWS accounts.
    #[arg(long, env = "QUARK_CONTROL_AWS_PRINCIPAL")]
    aws_principal: Option<String>,
    /// Org admins may add roles under /quark-agents/ in the Quark Cluster's
    /// own AWS account (terraform allow_own_account_roles; its edge guards
    /// every such session).
    #[arg(long, env = "QUARK_CONTROL_AWS_OWN_ACCOUNT_ROLES")]
    aws_own_account_roles: bool,
    /// The AWS region the Quark Cluster runs in: agents' default region in
    /// its own account.
    /// Who may sign in: `open` (anyone with a GitHub account) or
    /// `allowlist` (the deployment admins, the people they allow, and people
    /// an org invites). Only the first start uses it: after that the rule is
    /// an instance setting its admins change in the console.
    #[arg(long, env = "QUARK_CONTROL_SIGN_IN", default_value = "open")]
    sign_in: String,
    /// The deployment admins' GitHub user ids (numbers), comma separated:
    /// they manage who may sign in, in the console.
    #[arg(long, env = "QUARK_CONTROL_ADMINS", default_value = "")]
    admins: String,
    #[arg(long, env = "QUARK_CONTROL_AWS_REGION")]
    aws_region: Option<String>,
    /// Agents' default AWS region in other accounts (the Cluster's own when
    /// unset). A Project may choose another.
    #[arg(long, env = "QUARK_CONTROL_AWS_DEFAULT_REGION")]
    aws_default_region: Option<String>,
    /// The Quark Cloud release this deploy is, as JSON (deploy/k8s/scripts/eks.py writes it): recorded at start
    /// and served at /v1/releases. Unset: the deploy names no release (kind).
    #[arg(long, env = "QUARK_CONTROL_RELEASE", hide_env_values = true)]
    release: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Print a new signing key for QUARK_CONTROL_SIGNING_KEY.
    Keygen,
    /// Make the first admin, their org and a data plane (`bootstrap
    /// --help`).
    Bootstrap,
}

/// Where Postgres is: a URL, or its parts as RDS hands them out.
#[derive(clap::Args)]
struct DbArgs {
    /// Postgres URL (credentials included; injected as a secret).
    #[arg(long, env = "QUARK_CONTROL_DATABASE_URL", hide_env_values = true)]
    database_url: Option<String>,
    #[arg(long, env = "QUARK_CONTROL_DATABASE_HOST")]
    database_host: Option<String>,
    #[arg(long, env = "QUARK_CONTROL_DATABASE_PORT", default_value_t = 5432)]
    database_port: u16,
    #[arg(long, env = "QUARK_CONTROL_DATABASE_NAME", default_value = "postgres")]
    database_name: String,
    #[arg(long, env = "QUARK_CONTROL_DATABASE_USER")]
    database_user: Option<String>,
    #[arg(long, env = "QUARK_CONTROL_DATABASE_PASSWORD", hide_env_values = true)]
    database_password: Option<String>,
    /// Connect to Postgres without TLS. Local tests only.
    #[arg(long, env = "QUARK_CONTROL_DATABASE_INSECURE")]
    database_insecure: bool,
    /// Extra CA roots for Postgres (PEM file), such as the RDS bundle.
    #[arg(long, env = "QUARK_CONTROL_DATABASE_CA")]
    database_ca: Option<std::path::PathBuf>,
}

impl DbArgs {
    async fn connect(self) -> anyhow::Result<Db> {
        let url = match (self.database_url, self.database_host) {
            (Some(u), _) => u,
            (None, Some(host)) => DbConfig::conninfo(
                &host,
                self.database_port,
                &self.database_name,
                self.database_user
                    .as_deref()
                    .context("QUARK_CONTROL_DATABASE_USER is required with a host")?,
                self.database_password
                    .as_deref()
                    .context("QUARK_CONTROL_DATABASE_PASSWORD is required with a host")?,
            ),
            (None, None) => anyhow::bail!(
                "set QUARK_CONTROL_DATABASE_URL, or QUARK_CONTROL_DATABASE_HOST and its parts"
            ),
        };
        let ca_pem = match &self.database_ca {
            Some(p) => Some(
                std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?,
            ),
            None => None,
        };
        Db::connect(&DbConfig {
            url,
            tls: !self.database_insecure,
            ca_pem,
        })
        .await
    }
}

/// `quark-control bootstrap`: the first admin, signed in later with the
/// GitHub account given here, an org they administer, and a pending data
/// plane whose registration code the deployer made and keeps. Safe to run
/// again: it finds what exists and renews the code of a data plane that
/// has not registered yet. Prints the ids as JSON.
#[derive(Parser)]
#[command(name = "quark-control bootstrap")]
struct BootstrapArgs {
    #[command(flatten)]
    db: DbArgs,
    /// The admin's numeric GitHub user id (stable, unlike the login).
    #[arg(long, env = "QUARK_BOOTSTRAP_GITHUB_ID")]
    github_id: String,
    #[arg(long, env = "QUARK_BOOTSTRAP_GITHUB_LOGIN")]
    github_login: String,
    #[arg(long, env = "QUARK_BOOTSTRAP_ORG")]
    org: String,
    #[arg(long, env = "QUARK_BOOTSTRAP_DATA_PLANE")]
    data_plane: String,
    #[arg(long, env = "QUARK_BOOTSTRAP_REGION")]
    region: String,
    /// sha256 (hex) of the registration code; the code itself never
    /// reaches the control plane before the core spends it.
    #[arg(long, env = "QUARK_BOOTSTRAP_REGISTRATION_SHA256")]
    registration_sha256: String,
}

async fn bootstrap(args: BootstrapArgs) -> anyhow::Result<()> {
    let h = &args.registration_sha256;
    if h.len() != 64
        || !h
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        anyhow::bail!("the registration hash must be 64 lowercase hex characters");
    }
    let db = args.db.connect().await?;
    let user = db
        .upsert_identity(
            "github",
            &args.github_id,
            Some(&args.github_login),
            &args.github_login,
        )
        .await?;
    let org = match db
        .orgs_of(&user.id)
        .await?
        .into_iter()
        .find(|o| o.name == args.org)
    {
        Some(o) => o,
        None => db.create_org(&args.org, &user.id).await?,
    };
    let dp = match db
        .data_planes_of(&org.id)
        .await?
        .into_iter()
        .find(|d| d.name == args.data_plane)
    {
        Some(d) => {
            if !db.renew_registration(&d.id, h).await? {
                tracing::info!(data_plane = %d.id, "already registered; code unchanged");
            }
            d
        }
        None => match db
            .create_data_plane(&org.id, &args.data_plane, &args.region, h, None)
            .await?
        {
            quark_control::db::CreateDataPlane::Created(dp) => *dp,
            quark_control::db::CreateDataPlane::BeingDeleted => {
                anyhow::bail!("the organisation is being deleted")
            }
            quark_control::db::CreateDataPlane::HasOneAlready => {
                anyhow::bail!("the person already has a live Cluster in the organisation")
            }
            quark_control::db::CreateDataPlane::NoSuchOrg => {
                anyhow::bail!("no such org")
            }
        },
    };
    println!(
        "{}",
        serde_json::json!({"user": user.id, "org": org.id, "data_plane": dp.id, "status": dp.status})
    );
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // No secret in the logs: the server's own by value, the rest by shape.
    quark_redact::remember_env();
    quark_redact::install_panic_hook();
    tracing_subscriber::fmt()
        .json()
        .with_writer(quark_redact::Redacted(std::io::stdout))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=info".into()),
        )
        .init();
    // Before parsing, so these run without the server's settings.
    match std::env::args().nth(1).as_deref() {
        Some("keygen") => {
            println!("{}", KeyPair::generate()?.to_secret());
            return Ok(());
        }
        Some("bootstrap") => {
            let args = BootstrapArgs::parse_from(
                std::iter::once("quark-control bootstrap".to_string())
                    .chain(std::env::args().skip(2)),
            );
            return bootstrap(args).await;
        }
        _ => {}
    }
    let args = Args::parse();

    let url = url::Url::parse(&args.url).context("QUARK_CONTROL_URL")?;
    let on_this_machine = quark_control::on_this_machine(&url);
    if url.scheme() != "https" && !on_this_machine {
        anyhow::bail!("QUARK_CONTROL_URL must be https");
    }
    let key = KeyPair::from_secret(
        args.signing_key
            .as_deref()
            .context("QUARK_CONTROL_SIGNING_KEY is required")?,
    )?;
    // Sign-in waits for the GitHub OAuth app; keys, registration and
    // heartbeats work without it.
    let dev = args.dev_identity.filter(|s| !s.is_empty());
    let idp: Arc<dyn IdentityProvider> = match (
        args.github_client_id.filter(|s| !s.is_empty()),
        args.github_client_secret.filter(|s| !s.is_empty()),
    ) {
        (Some(id), Some(secret)) => Arc::new(GitHub::new(id, secret)?),
        _ if dev.is_some() => {
            anyhow::ensure!(
                on_this_machine,
                "QUARK_CONTROL_DEV_IDENTITY needs QUARK_CONTROL_URL on localhost or *.localhost"
            );
            let login = dev.as_deref().unwrap_or_default();
            tracing::warn!(login, "dev identity: everyone who signs in is this person");
            Arc::new(Dev::new(login)?)
        }
        _ => {
            tracing::warn!("no GitHub OAuth app configured; sign-in is off");
            Arc::new(NotConfigured("github"))
        }
    };
    let idp: Arc<dyn IdentityProvider> = if args.test_people {
        anyhow::ensure!(
            on_this_machine,
            "QUARK_CONTROL_TEST_PEOPLE needs QUARK_CONTROL_URL on localhost or *.localhost"
        );
        tracing::warn!("test people: anyone may sign in as a made-up person");
        Arc::new(TestPeople(idp))
    } else {
        idp
    };
    // Cores clone and push with the App's installation tokens; without it
    // they have no GitHub access from here.
    let github: Arc<dyn GitHubApp> = match (
        args.github_app_id.filter(|s| !s.is_empty()),
        args.github_app_key.filter(|s| !s.is_empty()),
    ) {
        (Some(id), Some(key)) => Arc::new(github::App::new(id, &key).context("the GitHub App")?),
        _ => {
            tracing::warn!("no GitHub App configured; cores get no GitHub tokens");
            Arc::new(github::NotConfigured)
        }
    };
    let clusters: Option<Arc<dyn quark_control::clusters::Clusters>> = match (
        args.clusters_url.filter(|s| !s.is_empty()),
        args.clusters_token.filter(|s| !s.is_empty()),
    ) {
        (Some(url), Some(token)) => Some(Arc::new(
            quark_control::clusters::Gateway::new(&url, &token, args.clusters_github_egress)
                .context("the Quark Cluster")?
                .with_aws_principal(args.aws_principal.clone())
                .with_aws_own_account_roles(args.aws_own_account_roles)
                .with_aws_regions(args.aws_region.clone(), args.aws_default_region.clone()),
        )),
        _ => None,
    };
    let given = |v: Option<String>| v.filter(|s| !s.is_empty());
    let push: Arc<dyn quark_control::push::Push> = match (
        given(args.apns_key),
        given(args.apns_key_id),
        given(args.apns_team),
    ) {
        (Some(key), Some(id), Some(team)) => Arc::new(
            quark_control::push::Apns::new(&key, &id, &team, &args.apns_app)
                .context("QUARK_CONTROL_APNS_KEY")?,
        ),
        (None, None, None) => {
            tracing::info!("no Apple push key: no notifications on iPhone and iPad");
            Arc::new(quark_control::push::NotConfigured)
        }
        _ => anyhow::bail!(
            "set QUARK_CONTROL_APNS_KEY, QUARK_CONTROL_APNS_KEY_ID and QUARK_CONTROL_APNS_TEAM, or none of them"
        ),
    };
    let db = args.db.connect().await?;

    if let Some(r) = quark_control::releases::set_current(args.release.as_deref())? {
        db.record_release(r)
            .await
            .context("recording the release")?;
        tracing::info!(release = %r.id, version = %r.version, "Quark Cloud release");
    }
    // A malformed agent sidecar setting stops the deploy here, not on a
    // Cluster's first ask.
    if let Some(s) = quark_control::agent_sidecar::settings()? {
        tracing::info!(
            settings = s.config.len(),
            agent_env = s.agent_env.len(),
            "agent sidecar on for Clusters"
        );
    }

    let app = Arc::new(App {
        db,
        issuer: Issuer::new(args.url.trim_end_matches('/'), key),
        idp,
        github,
        clusters,
        sites: Arc::new(quark_control::trackers::AtlassianSites::new()?),
        openai: Arc::new(quark_control::chatgpt::OpenAi::new(
            &std::env::var("OPENAI_AUTH_URL").unwrap_or_else(|_| "https://auth.openai.com".into()),
        )?),
        kiro: Arc::new(quark_control::kiro_sso::AwsOidc::new(
            std::env::var("KIRO_OIDC_URL").ok().as_deref(),
        )?),
        sign_in: quark_control::sign_in::Policy::parse(
            &args.sign_in,
            &args.admins,
            Arc::new(quark_control::sign_in::GitHubLookup::new()?),
        )?,
        push,
    });
    quark_control::sign_in::seed(&app)
        .await
        .context("storing the sign-in rule")?;
    quark_control::updates::spawn(app.clone());
    quark_control::deletions::spawn(app.clone());
    let router = quark_control::router(app)
        .layer(tower_http::trace::TraceLayer::new_for_http().make_span_with(request_span));
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    tracing::info!(listen = %args.listen, "quark-control serving");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

/// The span a request is traced under: method, version and the path
/// without its query, as in [`quark_redact::trace_path`].
fn request_span<B>(request: &axum::http::Request<B>) -> tracing::Span {
    tracing::span!(
        tracing::Level::DEBUG,
        "request",
        method = %request.method(),
        version = ?request.version(),
        path = %quark_redact::trace_path(request.uri().path()),
    )
}

/// ECS stops a task with SIGTERM; a person with Ctrl-C.
async fn shutdown() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("SIGTERM handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt as _;
    use tracing_subscriber::fmt::MakeWriter;
    use tracing_subscriber::util::SubscriberInitExt;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Buf {
        type Writer = Buf;
        fn make_writer(&'a self) -> Buf {
            self.clone()
        }
    }

    #[tokio::test]
    async fn request_trace_shows_path_without_query_or_invite_code() {
        // Made-up values, this test's alone.
        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buf.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let app = axum::Router::new()
            .route("/v1/trace-check", axum::routing::get(|| async { "ok" }))
            .route("/invite/{code}", axum::routing::get(|| async { "ok" }))
            .layer(tower_http::trace::TraceLayer::new_for_http().make_span_with(request_span));
        let run = async {
            let res = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/v1/trace-check?access_token=tracequery_made-up_12345")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), axum::http::StatusCode::OK);
            let res = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/invite/inv_made-up-code_12345?next=/home")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), axum::http::StatusCode::OK);
            // The whole address in the request line, as a proxy may send it.
            let res = app
                .oneshot(
                    axum::http::Request::builder()
                        .uri("http://quark.example/invite/inv_made-up-absolute_12345?next=/home")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), axum::http::StatusCode::OK);
        };
        let _guard = subscriber.set_default();
        run.await;
        let logs =
            String::from_utf8(buf.0.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap();
        assert!(
            logs.contains("/v1/trace-check") && logs.contains("/invite/[redacted]"),
            "shortened paths missing from trace: {logs}"
        );
        assert!(
            !logs.contains("tracequery_made-up_12345")
                && !logs.contains("inv_made-up-code_12345")
                && !logs.contains("inv_made-up-absolute_12345")
                && !logs.contains("quark.example"),
            "query value or invitation code reached the trace: {logs}"
        );
    }
}
