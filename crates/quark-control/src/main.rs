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
use quark_control::idp::GitHub;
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
    /// Postgres URL (credentials included; injected as a secret).
    #[arg(long, env = "QUARK_CONTROL_DATABASE_URL", hide_env_values = true)]
    database_url: String,
    /// Connect to Postgres without TLS. Local tests only.
    #[arg(long, env = "QUARK_CONTROL_DATABASE_INSECURE")]
    database_insecure: bool,
    /// Extra CA roots for Postgres (PEM file), such as the RDS bundle.
    #[arg(long, env = "QUARK_CONTROL_DATABASE_CA")]
    database_ca: Option<std::path::PathBuf>,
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
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Print a new signing key for QUARK_CONTROL_SIGNING_KEY.
    Keygen,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=info".into()),
        )
        .init();
    // Before parsing, so `keygen` runs without the server's settings.
    if std::env::args().nth(1).as_deref() == Some("keygen") {
        println!("{}", KeyPair::generate()?.to_secret());
        return Ok(());
    }
    let args = Args::parse();

    let url = url::Url::parse(&args.url).context("QUARK_CONTROL_URL")?;
    if url.scheme() != "https"
        && !url
            .host_str()
            .is_some_and(|h| h == "127.0.0.1" || h == "localhost")
    {
        anyhow::bail!("QUARK_CONTROL_URL must be https");
    }
    let key = KeyPair::from_secret(
        args.signing_key
            .as_deref()
            .context("QUARK_CONTROL_SIGNING_KEY is required")?,
    )?;
    let idp = GitHub::new(
        args.github_client_id
            .context("QUARK_CONTROL_GITHUB_CLIENT_ID is required")?,
        args.github_client_secret
            .context("QUARK_CONTROL_GITHUB_CLIENT_SECRET is required")?,
    )?;
    let ca_pem = match &args.database_ca {
        Some(p) => {
            Some(std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?)
        }
        None => None,
    };
    let db = Db::connect(&DbConfig {
        url: args.database_url,
        tls: !args.database_insecure,
        ca_pem,
    })
    .await?;

    let app = Arc::new(App {
        db,
        issuer: Issuer::new(args.url.trim_end_matches('/'), key),
        idp: Arc::new(idp),
    });
    let router = quark_control::router(app).layer(tower_http::trace::TraceLayer::new_for_http());
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    tracing::info!(listen = %args.listen, "quark-control serving");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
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
