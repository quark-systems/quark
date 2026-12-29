//! End to end against a real quark-control built from another checkout,
//! with the developer identity and its own Postgres. Ignored by default:
//! run it with `E2E_CONTROL_URL=http://127.0.0.1:<port> cargo test -p
//! quark-client --test e2e_dev -- --ignored --nocapture`, while that
//! server is up. The "browser" fetches the identity provider's address
//! (the control plane's own callback under the dev identity) and follows
//! its redirect to the listener, like a real browser.

use std::io::{Read, Write};

use quark_client::{Cloud, FileSecrets, Store};

fn fetch(url: &str) -> (u16, Option<String>) {
    let u = url::Url::parse(url).unwrap();
    let mut s =
        std::net::TcpStream::connect((u.host_str().unwrap(), u.port().unwrap_or(80))).unwrap();
    let target = match u.path().is_empty() {
        true => "/",
        false => u.path(),
    };
    let query = u.query().map(|q| format!("?{q}")).unwrap_or_default();
    write!(
        s,
        "GET {target}{query} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\n\r\n",
        u.host_str().unwrap()
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status: u16 = raw
        .split_whitespace()
        .nth(1)
        .and_then(|x| x.parse().ok())
        .unwrap_or(0);
    let location = raw
        .lines()
        .find_map(|l| l.strip_prefix("location:").map(|v| v.trim().to_string()));
    (status, location)
}

#[test]
#[ignore = "needs a live quark-control with the developer identity; see the file header"]
fn sign_in_against_a_real_control() {
    let url = std::env::var("E2E_CONTROL_URL").expect("E2E_CONTROL_URL");
    let dir = tempfile::tempdir().unwrap();
    let c = Cloud::new(
        Store::new(dir.path()),
        Box::new(FileSecrets::new(dir.path())),
        false,
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let me = rt.block_on(c.sign_in(&url, "Quark on test", |page| {
        // Like a real browser: leave the page opening in its own thread,
        // since the listener only accepts after `open` returns.
        let page = page.to_string();
        std::thread::spawn(move || {
            let (status, location) = fetch(&page);
            assert!((300..400).contains(&status), "provider answered {status}");
            let next = url::Url::parse(&page)
                .and_then(|base| base.join(location.expect("no redirect from provider").as_str()))
                .unwrap();
            let (status, _) = fetch(next.as_str());
            assert!((200..300).contains(&status), "listener answered {status}");
        });
        Ok(())
    }));
    let me = me.unwrap();
    assert_eq!(me["user"]["login"], "dev-user");
}
