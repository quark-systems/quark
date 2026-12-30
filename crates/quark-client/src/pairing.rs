//! Signing in to a person's own Quark at its address (docs/engine/hosted-listener.md):
//! a code from `quarkd pair`, or from a device already signed in, is traded
//! once for a token of this computer's own. The token is kept like the other
//! secrets, under the connection's id, so the desktop app, QuarkBar and the
//! CLI share one sign-in per address.

use serde_json::{json, Value};

use crate::secrets::Secrets;
use crate::store::Store;

/// The connection id of a quarkd at `address`, and its secret's account.
pub fn account(address: &str) -> String {
    format!("daemon:{}", base(address))
}

fn base(address: &str) -> &str {
    address.trim().trim_end_matches('/')
}

/// A typed address as the clients keep it, or why it can't be one: `https`,
/// or `http` for this computer and for a machine's full Tailscale name, whose
/// traffic Tailscale encrypts. The desktop app's `parseAddress` and QuarkKit's
/// `QuarkAddress` follow the same rule.
pub fn parse_address(typed: &str) -> Result<String, String> {
    let typed = typed.trim();
    let guess = if typed.contains("://") {
        typed.to_string()
    } else {
        let host = typed.split(['/', ':']).next().unwrap_or_default();
        let scheme = if is_loopback(host) { "http" } else { "https" };
        format!("{scheme}://{typed}")
    };
    let u = url::Url::parse(&guess).map_err(|_| format!("{typed} is not an address"))?;
    let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
    match u.scheme() {
        "https" => {}
        "http" if is_loopback(&host) || on_tailnet(&host) => {}
        "http" => {
            return Err("Use https:// for an address on another computer, so nobody on the way can read what is sent.".into())
        }
        _ => return Err(format!("{typed} is not an address")),
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("Leave the user name and password out of the address.".into());
    }
    Ok(format!(
        "{}{}",
        u.origin().ascii_serialization(),
        u.path().trim_end_matches('/')
    ))
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// `<machine>.<tailnet>.ts.net`.
fn on_tailnet(host: &str) -> bool {
    host.strip_suffix(".ts.net")
        .is_some_and(|h| h.split('.').count() == 2 && h.split('.').all(|p| !p.is_empty()))
}

/// This computer's token for `address`, when it has signed in there.
pub fn token(secrets: &dyn Secrets, address: &str) -> Result<Option<String>, String> {
    secrets.get(&account(address))
}

/// Trades `code` for this computer's own sign-in, named `name`, and keeps it.
/// The error is for a person to read.
pub async fn pair(
    store: &Store,
    secrets: &dyn Secrets,
    address: &str,
    code: &str,
    name: &str,
    kind: &str,
) -> Result<String, String> {
    let url = format!("{}/v1/paired-devices/pair", base(address));
    let res = client()?
        .post(url)
        .json(&json!({"code": code, "name": name, "kind": kind}))
        .send()
        .await
        .map_err(|e| format!("Nothing answered at {}: {}", base(address), e.without_url()))?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(match body["error"]["code"].as_str() {
            Some("wrong_code") => {
                "That code doesn't work. It may have been used, or be over 10 minutes old.".into()
            }
            Some("too_many_codes") => "Too many wrong codes. Wait a minute, then try again.".into(),
            Some("pairing_off") => "This Quark doesn't sign devices in with a code.".into(),
            _ if status.as_u16() == 404 => {
                "This Quark is too old to sign devices in with a code. Update it first.".into()
            }
            _ => format!("It answered with an error ({status})"),
        });
    }
    let token = body["token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or("Something other than Quark answered")?;
    // The file of secrets is rewritten whole, and Quark Cloud's sign-ins are in it.
    let _lock = store.lock().map_err(|e| e.to_string())?;
    secrets.set(&account(address), token)?;
    Ok(token.to_string())
}

/// Forgets this computer's sign-in to `address`, and returns the token that
/// was kept, so the caller can end it there. Someone signed in elsewhere can
/// end it too.
pub fn forget(
    store: &Store,
    secrets: &dyn Secrets,
    address: &str,
) -> Result<Option<String>, String> {
    let _lock = store.lock().map_err(|e| e.to_string())?;
    let Some(token) = token(secrets, address)? else {
        return Ok(None);
    };
    secrets.delete(&account(address))?;
    Ok(Some(token))
}

/// Ends the sign-in `token` at the Quark at `address`, when it can be
/// reached. Best effort: the sign-in is already forgotten here.
pub async fn end_at_quark(address: &str, token: &str) -> Result<(), String> {
    let _ = client()?
        .delete(format!("{}/v1/paired-devices/current", base(address)))
        .bearer_auth(token)
        .send()
        .await;
    Ok(())
}

/// Forgets this computer's sign-in to `address`, and ends it there when that
/// Quark can be reached. Someone signed in elsewhere can end it too.
pub async fn sign_out(store: &Store, secrets: &dyn Secrets, address: &str) -> Result<(), String> {
    if let Some(token) = forget(store, secrets, address)? {
        end_at_quark(address, &token).await?;
    }
    Ok(())
}

/// Follows no redirect: the code and the token are for this address alone.
fn client() -> Result<reqwest::Client, String> {
    crate::http_builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileSecrets;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Answers each request in turn with (status line, body); returns the
    /// address and what was asked.
    async fn stub(
        answers: Vec<(&'static str, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/", l.local_addr().unwrap());
        let asked = tokio::spawn(async move {
            let mut asked = Vec::new();
            for (status, body) in answers {
                let (mut s, _) = l.accept().await.unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let done = text.split_once("\r\n\r\n").is_some_and(|(head, rest)| {
                        let want = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        rest.len() >= want
                    });
                    if done || n == 0 {
                        break;
                    }
                }
                asked.push(String::from_utf8_lossy(&got).into_owned());
                let answer = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(answer.as_bytes()).await.unwrap();
            }
            asked
        });
        (address, asked)
    }

    #[test]
    fn plain_http_is_only_for_this_computer_and_tailscale_names() {
        for (typed, want) in [
            ("127.0.0.1:7391", "http://127.0.0.1:7391"),
            ("box.tail1.ts.net:7381/", "https://box.tail1.ts.net:7381"),
            (
                "http://Box.tail1.ts.net:7381",
                "http://box.tail1.ts.net:7381",
            ),
            ("https://quark.example.com/", "https://quark.example.com"),
        ] {
            assert_eq!(parse_address(typed).as_deref(), Ok(want), "{typed}");
        }
        for typed in [
            "http://quark.example.com",
            "http://100.64.0.1:7381",
            "http://ts.net",
            "http://a.b.c.ts.net",
            "http://box.tail1.ts.net.evil.com",
            "ftp://127.0.0.1",
            "https://me:pw@quark.example.com",
            "",
        ] {
            assert!(parse_address(typed).is_err(), "{typed}");
        }
    }

    #[tokio::test]
    async fn a_code_becomes_a_kept_token_until_signing_out() {
        let d = tempfile::tempdir().unwrap();
        let secrets = FileSecrets::new(d.path());
        let store = Store::new(d.path());
        let (address, asked) = stub(vec![
            ("201 Created", r#"{"device":{},"token":"qkd_test"}"#),
            ("204 No Content", ""),
        ])
        .await;
        let t = pair(
            &store,
            &secrets,
            &address,
            "bcdfghjk",
            "Quark app on box",
            "desktop",
        )
        .await
        .unwrap();
        assert_eq!(t, "qkd_test");
        // The same with or without the last slash.
        let bare = address.trim_end_matches('/');
        assert_eq!(token(&secrets, bare).unwrap().as_deref(), Some("qkd_test"));
        sign_out(&store, &secrets, bare).await.unwrap();
        assert_eq!(token(&secrets, &address).unwrap(), None);
        let asked = asked.await.unwrap();
        assert!(asked[0].starts_with("POST /v1/paired-devices/pair "));
        assert!(asked[0].contains(r#""kind":"desktop""#));
        assert!(asked[1].starts_with("DELETE /v1/paired-devices/current "));
        assert!(asked[1].contains("Bearer qkd_test"));
    }

    #[tokio::test]
    async fn forgetting_deletes_before_the_quark_answers_and_ending_there_follows() {
        let d = tempfile::tempdir().unwrap();
        let secrets = FileSecrets::new(d.path());
        let store = Store::new(d.path());
        // The Quark accepts the connection but never answers: forgetting must
        // already be done, so a caller can announce it at once.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/", l.local_addr().unwrap());
        secrets.set(&account(&address), "qkd_test").unwrap();
        let held = tokio::spawn(async move {
            let (sock, _) = l.accept().await.unwrap();
            let _ = sock;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        });
        let kept = forget(&store, &secrets, &address).unwrap();
        assert_eq!(kept.as_deref(), Some("qkd_test"));
        assert_eq!(token(&secrets, &address).unwrap(), None);
        let ending = tokio::spawn({
            let address = address.clone();
            async move { end_at_quark(&address, "qkd_test").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!ending.is_finished());
        ending.abort();
        held.abort();
    }

    #[tokio::test]
    async fn ending_at_the_quark_sends_the_kept_token() {
        let d = tempfile::tempdir().unwrap();
        let secrets = FileSecrets::new(d.path());
        let store = Store::new(d.path());
        let (address, asked) = stub(vec![("204 No Content", "")]).await;
        secrets.set(&account(&address), "qkd_test").unwrap();
        let kept = forget(&store, &secrets, &address).unwrap();
        assert_eq!(token(&secrets, &address).unwrap(), None);
        end_at_quark(&address, kept.unwrap().as_str())
            .await
            .unwrap();
        let asked = asked.await.unwrap();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].starts_with("DELETE /v1/paired-devices/current "));
        assert!(asked[0].contains("Bearer qkd_test"));
    }

    #[tokio::test]
    async fn a_refused_code_keeps_nothing_and_says_why() {
        let d = tempfile::tempdir().unwrap();
        let secrets = FileSecrets::new(d.path());
        let store = Store::new(d.path());
        let (address, _asked) = stub(vec![(
            "400 Bad Request",
            r#"{"error":{"code":"wrong_code","message":"no"}}"#,
        )])
        .await;
        let e = pair(&store, &secrets, &address, "BCDF-GHJK", "x", "cli")
            .await
            .unwrap_err();
        assert!(e.contains("doesn't work"), "{e}");
        assert_eq!(token(&secrets, &address).unwrap(), None);
    }
}
