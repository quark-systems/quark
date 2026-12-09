//! `quark-relay serve [--listen-port N]`: run the relay on stdin/stdout.
//! `quark-relay prepare`: ready a harness's config for a worker's folder
//! (JSON on stdin, see `quark_relay::prepare`).
//! `quark-relay conversation`: whether a harness logged a conversation in a
//! worker's folder (JSON on stdin, see `quark_relay::conversation`).
//! `quark-relay version`: print the version.

const USAGE: &str = "usage: quark-relay serve [--listen-port N] | quark-relay prepare | \
                     quark-relay conversation | quark-relay version";

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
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
        _ => fail(),
    }
}

fn fail() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2)
}
