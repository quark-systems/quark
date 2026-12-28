//! `quark-relay serve [--listen-port N]`: run the relay on stdin/stdout.
//! `quark-relay prepare`: ready a harness's config for a worker's folder
//! (JSON on stdin, see `quark_relay::prepare`).
//! `quark-relay conversation`: whether a harness logged a conversation in a
//! worker's folder (JSON on stdin, see `quark_relay::conversation`).
//! `quark-relay dial [--core HOST:PORT] [--listen-port N] [--token-file P]`:
//! a cloud node dials its core and serves the relay over that connection
//! (see `quark_relay::dial`).
//! `quark-relay accept [--listen ADDR] [--listen-port N]`: a Quark Cluster's
//! worker host serves the relay over each connection its gateway makes to
//! ADDR on loopback (see `quark_relay::accept`).
//! `quark-relay bob`: what IBM Bob wrote for a worker's folder (JSON on
//! stdin, see `quark_relay::bob`).
//! `quark-relay opencode`: what OpenCode wrote in one session (JSON on stdin,
//! see `quark_relay::opencode`).
//! `quark-relay opencode-server`: whether a worker screen process still
//! has its own `opencode serve --stdio` child and whether its session
//! is claimed by another server (JSON on stdin, see
//! `quark_relay::opencode_server`).
//! `quark-relay opencode-session`: whether OpenCode's database holds one
//! exact session id (JSON on stdin, see `quark_relay::opencode_session`).
//! `quark-relay opencode-jobs`: whether OpenCode's database has a
//! background job still running for a session (JSON on stdin, see
//! `quark_relay::opencode_jobs`).
//! `quark-relay opencode-settle`: settle one of Quark's own ended
//! workers' OpenCode sessions (JSON on stdin, see
//! `quark_relay::opencode_settle`).
//! `quark-relay opencode-settle-cancel`: ask a running settle to stop
//! cleanly and wait until it has (JSON on stdin, same module).
//! `quark-relay worktree`: what a task's worktree holds that is not pushed
//! (JSON on stdin, see `quark_relay::worktree`).
//! `quark-relay gh-shim <gh arguments>`: a worker's `gh` (see
//! `quark_gh::shim`), and `quark-relay gh-env <command>`: a command whose
//! `gh` is that one.
//! `quark-relay version`: print the version.

const USAGE: &str =
    "usage: quark-relay serve [--listen-port N] | quark-relay dial [--core HOST:PORT] \
                     [--listen-port N] [--token-file PATH] | quark-relay accept [--listen ADDR] \
                     [--listen-port N] | quark-relay prepare | \
                     quark-relay conversation | quark-relay bob | \
                     quark-relay opencode | quark-relay opencode-session | \
                     quark-relay opencode-jobs | quark-relay opencode-server | \
                     quark-relay opencode-settle | \
                     quark-relay opencode-settle-cancel | \
                     quark-relay worktree | quark-relay version";

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let raw = || std::env::args_os().skip(2).collect::<Vec<_>>();
    match args.first().map(String::as_str) {
        Some(quark_gh::shim::COMMAND) => std::process::exit(quark_gh::shim::run(raw()).await),
        Some(quark_gh::shim::GIT_COMMAND) => {
            let mut rest = raw().into_iter();
            let Some(dir) = rest.next() else {
                std::process::exit(2);
            };
            std::process::exit(quark_gh::shim::git_run(
                std::path::Path::new(&dir),
                rest.collect(),
            ))
        }
        Some(quark_gh::shim::ENV_COMMAND) => {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let shims = home.unwrap_or_default().join(quark_relay::prepare::SHIMS);
            std::process::exit(quark_gh::shim::run_with_env(&shims, raw()))
        }
        Some("version") | Some("--version") => println!("{}", env!("CARGO_PKG_VERSION")),
        Some("prepare") => {
            let req: quark_relay::prepare::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay prepare: {e}");
                        std::process::exit(2);
                    }
                };
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let answer = quark_relay::prepare::run(&req, home.as_deref());
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("conversation") => {
            let req: quark_relay::conversation::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay conversation: {e}");
                        std::process::exit(2);
                    }
                };
            let answer = quark_relay::conversation::run(&req);
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("bob") => {
            let req: quark_relay::bob::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay bob: {e}");
                        std::process::exit(2);
                    }
                };
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let answer = home
                .map(|h| quark_relay::bob::run(&req, &h))
                .unwrap_or_default();
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("opencode") => {
            let req: quark_relay::opencode::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay opencode: {e}");
                        std::process::exit(2);
                    }
                };
            let db = quark_transcript::opencode::db_from_env();
            let answer = quark_relay::opencode::run(&req, db.as_deref());
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("opencode-server") => {
            let req: quark_relay::opencode_server::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay opencode-server: {e}");
                        std::process::exit(2);
                    }
                };
            let db = quark_transcript::opencode::db_from_env();
            let answer = quark_relay::opencode_server::run(&req, db.as_deref());
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("opencode-session") => {
            let req: quark_relay::opencode_session::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay opencode-session: {e}");
                        std::process::exit(2);
                    }
                };
            let db = quark_transcript::opencode::db_from_env();
            let answer = quark_relay::opencode_session::run(&req, db.as_deref());
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("opencode-jobs") => {
            let req: quark_relay::opencode_jobs::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay opencode-jobs: {e}");
                        std::process::exit(2);
                    }
                };
            let db = quark_transcript::opencode::db_from_env();
            let answer = quark_relay::opencode_jobs::run(&req, db.as_deref());
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("opencode-settle") => {
            let req: quark_relay::opencode_settle::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay opencode-settle: {e}");
                        std::process::exit(2);
                    }
                };
            let db = quark_transcript::opencode::db_from_env();
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let answer =
                quark_relay::opencode_settle::run(&req, db.as_deref(), home.as_deref()).await;
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("opencode-settle-cancel") => {
            let req: quark_relay::opencode_settle::CancelRequest =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay opencode-settle-cancel: {e}");
                        std::process::exit(2);
                    }
                };
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let db = quark_transcript::opencode::db_from_env();
            let answer =
                quark_relay::opencode_settle::cancel(&req, db.as_deref(), home.as_deref()).await;
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("worktree") => {
            let req: quark_relay::worktree::Request =
                match serde_json::from_reader(std::io::stdin().lock()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("quark-relay worktree: {e}");
                        std::process::exit(2);
                    }
                };
            // The caller bounds this too (90 s through the link); the
            // relay's bound is shorter, so its own "timed out" answer
            // reaches the caller instead of the caller's limit firing
            // first.
            let answer = match tokio::time::timeout(
                std::time::Duration::from_secs(60),
                quark_relay::worktree::run(&req),
            )
            .await
            {
                Ok(a) => a,
                Err(_) => quark_relay::worktree::Answer {
                    error: Some("worktree check timed out".into()),
                    ..Default::default()
                },
            };
            println!("{}", serde_json::to_string(&answer).unwrap_or_default());
        }
        Some("serve") => {
            let port = match args.get(1).map(String::as_str) {
                None => 0,
                Some("--listen-port") => match args.get(2).and_then(|p| p.parse().ok()) {
                    Some(p) => p,
                    None => fail(),
                },
                Some(_) => fail(),
            };
            if let Err(e) =
                quark_relay::server::serve(tokio::io::stdin(), tokio::io::stdout(), port).await
            {
                eprintln!("quark-relay: {e}");
                std::process::exit(1);
            }
        }
        Some("dial") => {
            let mut cfg = quark_relay::dial::DialConfig {
                core: None,
                listen_port: quark_relay::dial::DEFAULT_LISTEN_PORT,
                token_file: std::path::PathBuf::from("/var/lib/quark/node-token"),
                imds: std::env::var("QUARK_IMDS").unwrap_or_else(|_| "169.254.169.254:80".into()),
            };
            let mut it = args[1..].iter();
            while let Some(flag) = it.next() {
                let v = it.next().unwrap_or_else(|| fail());
                match flag.as_str() {
                    "--core" => cfg.core = Some(v.clone()),
                    "--listen-port" => cfg.listen_port = v.parse().unwrap_or_else(|_| fail()),
                    "--token-file" => cfg.token_file = v.into(),
                    _ => fail(),
                }
            }
            tracing_subscriber_init();
            quark_relay::dial::run(cfg).await
        }
        Some("accept") => {
            let mut listen: std::net::SocketAddr = ([127, 0, 0, 1], 8445).into();
            let mut port = quark_relay::dial::DEFAULT_LISTEN_PORT;
            let mut it = args[1..].iter();
            while let Some(flag) = it.next() {
                let v = it.next().unwrap_or_else(|| fail());
                match flag.as_str() {
                    "--listen" => listen = v.parse().unwrap_or_else(|_| fail()),
                    "--listen-port" => port = v.parse().unwrap_or_else(|_| fail()),
                    _ => fail(),
                }
            }
            if !listen.ip().is_loopback() {
                eprintln!("quark-relay accept: --listen must be a loopback address");
                std::process::exit(2);
            }
            tracing_subscriber_init();
            tokio::spawn(quark_relay::memory::watch());
            if let Err(e) = quark_relay::accept::run(listen, port).await {
                eprintln!("quark-relay accept: {e}");
                std::process::exit(1);
            }
        }
        _ => fail(),
    }
}

/// Log to stderr, secrets redacted; `dial` and `accept` run as services whose logs keep it.
fn tracing_subscriber_init() {
    quark_redact::remember_env();
    quark_redact::install_panic_hook();
    let _ = tracing_subscriber::fmt()
        .with_writer(quark_redact::Redacted(std::io::stderr))
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
}

fn fail() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2)
}
