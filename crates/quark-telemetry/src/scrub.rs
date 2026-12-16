//! The secret scrubber for content-level telemetry: removes what looks like
//! a key, token, password or private key from text before it is sent, and
//! cuts it to a size limit. It errs toward removing too much.

use std::sync::OnceLock;

use regex::Regex;

/// The most characters of one text field sent.
pub const LIMIT: usize = 8_000;

const REDACTED: &str = "[redacted]";

fn patterns() -> &'static [Regex] {
    static P: OnceLock<Vec<Regex>> = OnceLock::new();
    P.get_or_init(|| {
        [
            // PEM private keys, whole block.
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
            // Provider key shapes.
            r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_\-]{16,}",
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}",
            r"\bgithub_pat_[A-Za-z0-9_]{20,}",
            r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b",
            r"\bxox[abposr]-[A-Za-z0-9\-]{10,}",
            r"\bphc_[A-Za-z0-9]{20,}",
            r"\bAIza[0-9A-Za-z_\-]{30,}",
            r"\bglpat-[A-Za-z0-9_\-]{16,}",
            // JWTs.
            r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
            // Bearer and basic credentials.
            r"(?i)\b(?:bearer|basic)\s+[A-Za-z0-9._~+/=\-]{12,}",
        ]
        .iter()
        .map(|p| Regex::new(p).expect("scrub pattern"))
        .collect()
    })
}

/// Credentials in URLs (`scheme://user:pass@host`): the scheme stays.
fn url_credentials() -> &'static Regex {
    static U: OnceLock<Regex> = OnceLock::new();
    U.get_or_init(|| {
        Regex::new(r"(?i)\b([a-z][a-z0-9+.\-]*://)[^\s/:@]+:[^\s/@]+@").expect("url pattern")
    })
}

/// `NAME=value`, `NAME: value` and `"name": "value"` where the name says
/// secret: the value goes.
fn assignment() -> &'static Regex {
    static A: OnceLock<Regex> = OnceLock::new();
    A.get_or_init(|| {
        Regex::new(
            r#"(?i)(\b[A-Z0-9_\-]*(?:SECRET|TOKEN|PASSWORD|PASSWD|API[_\-]?KEY|ACCESS[_\-]?KEY|PRIVATE[_\-]?KEY|CREDENTIALS?|AUTH)[A-Z0-9_\-]*"?\s*[:=]\s*"?)([^\s"',;]{4,})"#,
        )
        .expect("assignment pattern")
    })
}

/// `text` with secrets replaced by `[redacted]`, cut to [`LIMIT`]
/// characters.
pub fn scrub(text: &str) -> String {
    let mut out = text.to_owned();
    for p in patterns() {
        out = p.replace_all(&out, REDACTED).into_owned();
    }
    out = url_credentials()
        .replace_all(&out, format!("${{1}}{REDACTED}@").as_str())
        .into_owned();
    out = assignment()
        .replace_all(&out, |c: &regex::Captures<'_>| {
            format!("{}{REDACTED}", &c[1])
        })
        .into_owned();
    if out.chars().count() > LIMIT {
        let cut: String = out.chars().take(LIMIT).collect();
        out = format!("{cut}… [cut]");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_keys_tokens_and_assignments() {
        let text = "export ANTHROPIC_API_KEY=sk-ant-abcdefghijklmnopqrstuvwxyz\n\
            gh: ghp_abcdefghijklmnopqrstuvwxyz0123\n\
            aws AKIAABCDEFGHIJKLMNOP\n\
            Authorization: Bearer abcdef0123456789abcdef\n\
            {\"password\": \"hunter2hunter2\"}\n\
            git clone https://me:s3cretpass@github.com/x/y\n\
            ok line stays";
        let s = scrub(text);
        for leaked in [
            "sk-ant-",
            "ghp_",
            "AKIAABCD",
            "abcdef0123456789",
            "hunter2",
            "s3cretpass",
        ] {
            assert!(!s.contains(leaked), "{leaked} in {s}");
        }
        assert!(s.contains("ok line stays"));
        assert!(s.contains("ANTHROPIC_API_KEY=[redacted]"));
    }

    #[test]
    fn removes_private_key_blocks_whole() {
        let s = scrub("a\n-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\nBBBB\n-----END OPENSSH PRIVATE KEY-----\nb");
        assert_eq!(s, "a\n[redacted]\nb");
    }

    #[test]
    fn cuts_long_text() {
        let s = scrub(&"x".repeat(LIMIT + 10));
        assert!(s.ends_with("… [cut]"));
        assert_eq!(s.chars().count(), LIMIT + "… [cut]".chars().count());
    }
}
