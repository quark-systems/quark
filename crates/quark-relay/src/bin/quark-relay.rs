//! `quark-relay serve [--listen-port N]`: run the relay on stdin/stdout.
//! `quark-relay version`: print the version.

const USAGE: &str = "usage: quark-relay serve [--listen-port N] | quark-relay version";

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("version") | Some("--version") => println!("{}", env!("CARGO_PKG_VERSION")),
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
