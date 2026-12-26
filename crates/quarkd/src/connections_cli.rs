//! `quarkd connections`: the connection list this computer's Quark clients
//! share (crates/quark-client), from a terminal. A machine with no browser
//! signs in to Quark Cloud with a code someone approves in the desktop app
//! (device sign-in), and `check --connection` shows that a connection
//! answers, with its Cluster token when it is a Cloud one.

use anyhow::{bail, Context};
use clap::Subcommand;
use quark_client::{Cloud, Connection, ConnectionKind, Store};

#[derive(Subcommand)]
pub enum Action {
    /// Every connection, most recently used first.
    List {
        /// Print them as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Sign in to a Quark Cloud without a browser here: shows a code to
    /// approve in the desktop app (Quark Cloud → Sign in another device),
    /// then lists the Clusters it reaches.
    SignIn {
        /// Quark Cloud's address, such as https://cloud.quark.example
        control: String,
    },
    /// Sign out of a Quark Cloud on this computer (every client shares it).
    SignOut { control: String },
    /// Add a Quark at its own address, or sign in to it again. When it asks
    /// for a code, get one with `quarkd pair` on the computer it runs on.
    Add {
        /// Such as https://machine.tailnet.ts.net
        address: String,
        /// The code [default: asked for when that Quark wants one]
        #[arg(long)]
        code: Option<String>,
        /// What to call it here.
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a Quark at its own address, and end this computer's sign-in to
    /// it. Every client on this computer shares both.
    Remove {
        /// The connection's id or name
        connection: String,
    },
    /// Ask a connection for its health, the way the app would reach it.
    Check {
        /// The connection's id or name [default: local]
        #[arg(long, short = 'c', default_value = "local")]
        connection: String,
    },
}

fn secrets(store: &Store) -> Box<dyn quark_client::Secrets> {
    quark_client::default_secrets(store.dir(), cfg!(debug_assertions))
}

fn cloud(store: &Store) -> Cloud {
    Cloud::new(store.clone(), secrets(store), true)
}

/// `GET /v1/health` at `address`, with `token` when there is one.
async fn health(address: &str, token: Option<String>) -> anyhow::Result<reqwest::Response> {
    let mut req = quark_client::http_builder()
        .build()?
        .get(format!("{}/v1/health", address.trim_end_matches('/')));
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    req.timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .with_context(|| format!("reaching {address}; is it running?"))
}

/// Whether a refusal asks this computer to sign in with a code.
fn asks_for_code(status: reqwest::StatusCode, body: &serde_json::Value) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
        && matches!(
            body["error"]["code"].as_str(),
            Some("pairing_required" | "device_signed_out")
        )
}

async fn add(
    store: &Store,
    address: &str,
    code: Option<String>,
    name: Option<String>,
) -> anyhow::Result<()> {
    let address = quark_client::pairing::parse_address(address).map_err(anyhow::Error::msg)?;
    let secrets = secrets(store);
    let token = quark_client::pairing::token(&*secrets, &address).map_err(anyhow::Error::msg)?;
    let res = health(&address, token).await?;
    let status = res.status();
    let body: serde_json::Value = res.json().await.unwrap_or_default();
    if asks_for_code(status, &body) {
        let code = match code {
            Some(c) => c,
            None => {
                eprint!("Code (from `quarkd pair` on the computer it runs on): ");
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                line
            }
        };
        let device = quark_client::cloud::device_name("Quark CLI");
        quark_client::pairing::pair(store, &*secrets, &address, code.trim(), &device, "cli")
            .await
            .map_err(anyhow::Error::msg)?;
        println!("Signed in to {address}.");
    } else if !status.is_success() || body["version"].as_str().is_none() {
        bail!("{address} answered {status}, not as a Quark does");
    }
    let id = quark_client::pairing::account(&address);
    let old = store.get(&id)?;
    let mut extra = old.as_ref().map(|c| c.extra.clone()).unwrap_or_default();
    if let Some(n) = &name {
        extra.insert("custom_name".into(), n.clone().into());
    }
    let host = address.split("://").nth(1).unwrap_or(&address).to_string();
    store.upsert(Connection {
        id: id.clone(),
        kind: ConnectionKind::Local,
        name: name
            .or_else(|| old.as_ref().map(|c| c.name.clone()))
            .unwrap_or(host),
        address,
        control: None,
        cluster: None,
        last_used: old.map(|c| c.last_used).unwrap_or_default(),
        state: Some(quark_client::store::ConnectionState {
            signed_in: Some(true),
            updated_at: Some(now()),
            ..Default::default()
        }),
        extra,
    })?;
    println!("Added {id}.");
    Ok(())
}

fn now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Finds a connection by id, then by name (ignoring case).
pub fn find(list: &[Connection], key: &str) -> Option<Connection> {
    list.iter()
        .find(|c| c.id == key)
        .or_else(|| list.iter().find(|c| c.name.eq_ignore_ascii_case(key)))
        .cloned()
}

pub async fn run(action: Action) -> anyhow::Result<()> {
    let store = Store::open_default();
    match action {
        Action::List { json } => {
            let list = store.list()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else if list.is_empty() {
                println!("No connections yet. The desktop app adds them as you use them.");
            } else {
                for c in list {
                    let kind = match c.kind {
                        ConnectionKind::Local => "local",
                        ConnectionKind::Hosted => "hosted",
                        ConnectionKind::Cloud => "cloud",
                    };
                    let state = match &c.state {
                        Some(s) if s.signed_in == Some(false) => " (signed out)",
                        Some(s) if s.asleep == Some(true) => " (asleep)",
                        _ => "",
                    };
                    println!(
                        "{kind:<7} {}{state}\n        {}  {}",
                        c.name, c.id, c.address
                    );
                }
            }
        }
        Action::SignIn { control } => {
            let cloud = cloud(&store);
            let device = quark_client::cloud::device_name("Quark CLI");
            let me = cloud
                .device_sign_in(&control, &device, |d| {
                    println!(
                        "To sign in {device}, open the Quark app, choose Quark Cloud → Sign in another device, and enter:\n\n    {}\n",
                        d.user_code
                    );
                    if let Some(link) = &d.verification_uri_complete {
                        println!("Or open this link on a computer with the app: {link}\n");
                    }
                    println!("Waiting for approval (the code works for {} minutes)…", d.expires_in / 60);
                })
                .await
                .map_err(anyhow::Error::msg)?;
            let who = me["user"]["login"]
                .as_str()
                .or(me["user"]["name"].as_str())
                .unwrap_or("you");
            println!("Signed in as {who}.");
            let planes = cloud
                .data_planes(&control)
                .await
                .map_err(anyhow::Error::msg)?;
            let base = control.trim().trim_end_matches('/').to_string();
            for p in planes {
                let (Some(id), Some(name)) =
                    (p.data_plane["id"].as_str(), p.data_plane["name"].as_str())
                else {
                    continue;
                };
                let c = Connection {
                    id: format!("cloud:{base}|{id}"),
                    kind: ConnectionKind::Cloud,
                    name: name.to_string(),
                    address: p.data_plane["address"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    control: Some(base.clone()),
                    cluster: Some(id.to_string()),
                    last_used: store
                        .get(&format!("cloud:{base}|{id}"))?
                        .map(|c| c.last_used)
                        .unwrap_or_default(),
                    state: None,
                    extra: Default::default(),
                };
                println!("  Cluster {name} ({})", c.id);
                store.upsert(c)?;
            }
        }
        Action::SignOut { control } => {
            cloud(&store)
                .sign_out(&control)
                .await
                .map_err(anyhow::Error::msg)?;
            println!("Signed out of {control} on this computer.");
        }
        Action::Add {
            address,
            code,
            name,
        } => add(&store, &address, code, name).await?,
        Action::Remove { connection } => {
            let Some(c) = find(&store.list()?, &connection) else {
                bail!("no connection {connection:?}; `quarkd connections list` shows them");
            };
            if !c.id.starts_with("daemon:") {
                bail!(
                    "only a Quark at its own address is removed here; use sign-out for Quark Cloud"
                );
            }
            quark_client::pairing::sign_out(&store, &*secrets(&store), &c.address)
                .await
                .map_err(anyhow::Error::msg)?;
            store.remove(&c.id)?;
            println!("Removed {} from this computer.", c.name);
        }
        Action::Check { connection } => {
            let list = store.list()?;
            let c = match find(&list, &connection) {
                Some(c) => c,
                None if connection == "local" => Connection {
                    id: "local".into(),
                    kind: ConnectionKind::Local,
                    name: "This computer".into(),
                    address: format!("http://127.0.0.1:{}", crate::config::DEFAULT_PORT),
                    control: None,
                    cluster: None,
                    last_used: now(),
                    state: None,
                    extra: Default::default(),
                },
                None => bail!("no connection {connection:?}; `quarkd connections list` shows them"),
            };
            let (address, token) = match (&c.kind, &c.control, &c.cluster) {
                (ConnectionKind::Cloud, Some(control), Some(cluster)) => {
                    let t = cloud(&store)
                        .token(control, cluster, false)
                        .await
                        .map_err(anyhow::Error::msg)?;
                    (t.address.unwrap_or(c.address.clone()), Some(t.token))
                }
                (ConnectionKind::Hosted, _, _) => {
                    bail!("a hosted workspace is reached through its own sign-in page for now")
                }
                _ if c.id.starts_with("daemon:") => (
                    c.address.clone(),
                    quark_client::pairing::token(&*secrets(&store), &c.address)
                        .map_err(anyhow::Error::msg)?,
                ),
                _ => (c.address.clone(), None),
            };
            let res = health(&address, token).await?;
            let status = res.status();
            let body: serde_json::Value = res.json().await.unwrap_or_default();
            if asks_for_code(status, &body) {
                bail!(
                    "{} wants this computer to sign in: `quarkd connections add {address}`",
                    c.name
                );
            }
            if !status.is_success() {
                bail!("{} answered {status}", c.name);
            }
            println!(
                "{} ({}) is up: quarkd {}",
                c.name,
                address,
                body["version"].as_str().unwrap_or("?")
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(id: &str, name: &str) -> Connection {
        Connection {
            id: id.into(),
            kind: ConnectionKind::Cloud,
            name: name.into(),
            address: String::new(),
            control: None,
            cluster: None,
            last_used: String::new(),
            state: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn a_connection_is_found_by_id_then_by_name() {
        let list = [
            conn("cloud:https://cp|dp1", "pilot"),
            conn("pilot", "other"),
        ];
        assert_eq!(find(&list, "pilot").unwrap().name, "other");
        assert_eq!(find(&list, "PILOT").unwrap().id, "cloud:https://cp|dp1");
        assert!(find(&list, "nope").is_none());
    }
}
