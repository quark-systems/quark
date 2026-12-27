//! The secret scrubber for content-level telemetry: removes what looks like
//! a key, token, password or private key from text before it is sent, as
//! [`quark_redact`] does for logs, and cuts it to a size limit.

/// The most characters of one text field sent.
pub const LIMIT: usize = 8_000;

/// `text` with secrets replaced by `[redacted]`, cut to [`LIMIT`]
/// characters.
pub fn scrub(text: &str) -> String {
    let out = quark_redact::redact(text);
    if out.chars().count() > LIMIT {
        let cut: String = out.chars().take(LIMIT).collect();
        return format!("{cut}… [cut]");
    }
    out.into_owned()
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
