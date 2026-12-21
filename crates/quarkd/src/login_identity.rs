//! Who an agent's own login says it is: the email a Claude or Codex login
//! records next to its credentials. Read from the login's files only (never
//! the Keychain or the network), so it is cheap enough for every listing.

use std::path::Path;

/// The identity of the login in `dir` for `harness`, when Quark can read
/// one. `home_file` is where a default Claude login keeps its settings
/// (`~/.claude.json`, beside the directory rather than in it).
pub fn of_login(harness: &str, dir: &Path, home_file: Option<&Path>) -> Option<String> {
    match harness {
        "claude-code" => std::iter::once(dir.join(".claude.json"))
            .chain(home_file.map(Path::to_path_buf))
            .find_map(|p| claude(&std::fs::read_to_string(p).ok()?)),
        "codex" => codex(&std::fs::read_to_string(dir.join("auth.json")).ok()?),
        _ => None,
    }
}

/// `oauthAccount.emailAddress` in Claude Code's settings.
fn claude(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    clean(v.pointer("/oauthAccount/emailAddress")?.as_str()?)
}

/// The `email` claim of the ID token in Codex's `auth.json`.
fn codex(json: &str) -> Option<String> {
    use base64::Engine as _;
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let token = v.pointer("/tokens/id_token")?.as_str()?;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    clean(claims.get("email")?.as_str()?)
}

fn clean(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty() && s.len() <= 200 && !s.chars().any(char::is_control)).then(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claude_login_names_its_email() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"dana@example.com","organizationName":"x"}}"#,
        )
        .unwrap();
        assert_eq!(
            of_login("claude-code", d.path(), None).as_deref(),
            Some("dana@example.com")
        );
    }

    #[test]
    fn a_default_claude_login_keeps_its_settings_beside_the_directory() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude");
        std::fs::create_dir(&dir).unwrap();
        let file = home.path().join(".claude.json");
        std::fs::write(
            &file,
            r#"{"oauthAccount":{"emailAddress":"me@example.com"}}"#,
        )
        .unwrap();
        assert_eq!(
            of_login("claude-code", &dir, Some(&file)).as_deref(),
            Some("me@example.com")
        );
        assert_eq!(of_login("claude-code", &dir, None), None);
    }

    #[test]
    fn a_codex_login_names_its_id_tokens_email() {
        use base64::Engine as _;
        let d = tempfile::tempdir().unwrap();
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"email":"dev@example.com","sub":"x"}"#);
        std::fs::write(
            d.path().join("auth.json"),
            format!(r#"{{"tokens":{{"id_token":"e30.{claims}.sig"}}}}"#),
        )
        .unwrap();
        assert_eq!(
            of_login("codex", d.path(), None).as_deref(),
            Some("dev@example.com")
        );
    }

    #[test]
    fn nothing_readable_means_no_identity() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(of_login("claude-code", d.path(), None), None);
        std::fs::write(d.path().join("auth.json"), "{}").unwrap();
        assert_eq!(of_login("codex", d.path(), None), None);
        assert_eq!(of_login("kiro", d.path(), None), None);
    }
}
