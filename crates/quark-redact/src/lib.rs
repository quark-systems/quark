//! Keeps secrets out of what Quark logs and reports.
//!
//! No token, key or password belongs in a log, whoever can read it. Code
//! should not log one in the first place; this is what catches the rest: an
//! error that quotes a command's output, a URL that carries a token.
//!
//! [`redact`] replaces two kinds of text:
//!
//! - what looks like a secret: provider key shapes, JWTs, `Bearer …`,
//!   credentials in URLs, `NAME_TOKEN=value`, private key blocks;
//! - the exact values this process was told about with [`remember`], which
//!   need no recognisable shape.
//!
//! [`Redacted`] wraps a `tracing_subscriber` writer so every line goes
//! through it, and [`install_panic_hook`] does the same for panics. It errs
//! toward removing too much, but never touches a bare number, so a JSON
//! line stays JSON.

use std::borrow::Cow;
use std::io;
use std::sync::{OnceLock, RwLock};

use regex::{Captures, Regex};
use tracing_subscriber::fmt::MakeWriter;

/// What stands in for a removed secret.
pub const REDACTED: &str = "[redacted]";

/// Values shorter than this are not remembered: replacing them everywhere
/// would blank ordinary words.
const SHORTEST: usize = 8;

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("redaction pattern"))
}

/// Shapes that are secrets on their own.
const SHAPES: &[&str] = &[
    // PEM private keys, whole block.
    r"(?s:-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z))",
    // JWTs.
    r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
    // Anthropic, OpenAI and others that took the same prefix.
    r"\bsk-[A-Za-z0-9_\-]{16,}",
    // GitHub, GitLab.
    r"\bgh[pousr]_[A-Za-z0-9]{20,}",
    r"\bgithub_pat_[A-Za-z0-9_]{20,}",
    r"\bglpat-[A-Za-z0-9_\-]{16,}",
    // AWS access key ids.
    r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b",
    // Slack, PostHog, Google, Hugging Face, Kiro, Linear, Atlassian.
    r"\bxox[abposr]-[A-Za-z0-9\-]{10,}",
    r"\bph[cx]_[A-Za-z0-9]{20,}",
    r"\bAIza[0-9A-Za-z_\-]{30,}",
    r"\bya29\.[0-9A-Za-z_\-]{20,}",
    r"\bhf_[A-Za-z0-9]{20,}",
    r"\bksk_[A-Za-z0-9_\-]{16,}",
    r"\blin_(?:api|oauth)_[A-Za-z0-9]{20,}",
    r"\bATATT[A-Za-z0-9_\-=]{20,}",
    // Quark Cloud's own (`quark-control` secret::token).
    r"\b(?:dc|inv|lc|pv|reg|rt|st|x)_[A-Za-z0-9_\-]{43}",
    // A device's sign-in to a person's own Quark (quarkd's devices).
    r"\bqkd_[A-Za-z0-9_\-]{43}",
    // A worker's access token (the supervisor mints one per generation).
    r"\bqkw_[A-Za-z0-9_\-]{43}",
];

fn shapes() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, &SHAPES.join("|"))
}

/// `Bearer x`, `Basic x`, and the `bearer.x` WebSocket subprotocol: the
/// scheme stays.
fn schemes() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?i)(\b(?:bearer|basic)[\s.]+)[A-Za-z0-9._~+/=\-]{12,}",
    )
}

/// `scheme://user:pass@host` and `scheme://token@host`.
fn url_credentials() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?i)\b([a-z][a-z0-9+.\-]*://)(?:[^\s/:@"'\\]*:[^\s/@"'\\]+|[^\s/:@"'\\]{20,})@"#,
    )
}

/// Query parameters that carry a credential, whatever they are called
/// elsewhere: sign-in codes and states, and signed URLs.
fn query() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?i)([?&](?:code|state|key|sig|signature|nonce|x-amz-(?:signature|credential|security-token))=)[^\s&"'\\#]+"#,
    )
}

/// The capability in a coordinator's own URLs
/// (`/v1/coordinator/<project>/<token>/…`).
fn coordinator_path() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r#"(/v1/coordinator/[^/\s"'\\]+/)[^/\s"'\\?]+"#)
}

/// A cookie header: every cookie on it.
fn cookies() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?i)(\bcookie(?:\\?["'])?\s*[:=]\s*(?:\\?["'])?)[^\r\n"'\\]{4,}"#,
    )
}

/// `NAME=value`, `NAME: value`, `"name": "value"`, also inside a JSON
/// string, where the name says secret. A terminal log colours the name and the
/// `=`, so colour codes may stand between them.
fn assignments() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?i)(\b[A-Z0-9_\-]*(?:SECRET|TOKEN|PASSWORD|PASSWD|API[_\-]?KEY|ACCESS[_\-]?KEY|PRIVATE[_\-]?KEY|SIGNING[_\-]?KEY|CREDENTIALS?|AUTHORIZATION|COOKIE|_AUTH)(?:[_\-][A-Z0-9_\-]*)?(?:\\?["'])?(?:\x1b\[[0-9;]*m)*\s*[:=]\s*(?:\x1b\[[0-9;]*m)*(?:\\?["'])?)([^\s"',;&\\\[{(<$\x1b][^\s"',;&\\\x1b]{3,})"#,
    )
}

/// Whether an assigned value is plainly no secret: a flag, or a word saying
/// it is absent.
fn harmless(value: &str) -> bool {
    let v = bare(value);
    matches!(
        v.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "none" | "some" | "missing" | "unset"
    ) || v.starts_with("//")
}

fn bare(value: &str) -> &str {
    value.trim_end_matches(['}', ']', ')', '.', ':'])
}

/// Whether the number `value` is a count and not a secret, by what stands
/// `before` it. A bare JSON number is one, and must stay for the line to stay
/// JSON (`"tokens":1234`). So is `tokens=1234`, but not `password=1234`.
fn count(before: &str, value: &str) -> bool {
    let number = bare(value)
        .chars()
        .all(|c| c.is_ascii_digit() || ".-+_%".contains(c));
    let name = before.to_ascii_lowercase();
    number
        && !before.ends_with(['"', '\''])
        && (before.contains(['"', '\'']) || !(name.contains("passw") || name.contains("secret")))
}

fn known() -> &'static RwLock<Vec<String>> {
    static K: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    K.get_or_init(Default::default)
}

/// Never let `secret` through again, whatever it looks like. Call it where
/// a secret enters the process: read from a store, handed in by the
/// environment, or minted here.
pub fn remember(secret: &str) {
    // A value of several lines (a key file) is met line by line.
    for part in secret.lines().map(str::trim) {
        if part.len() < SHORTEST || part.starts_with("-----") {
            continue;
        }
        // One with a shape of its own needs no list, which short-lived tokens
        // would grow for as long as the process runs.
        if shapes().find(part).is_some_and(|m| m.len() == part.len()) {
            continue;
        }
        if known().read().unwrap().iter().any(|k| k == part) {
            continue;
        }
        let mut k = known().write().unwrap();
        k.push(part.to_owned());
        // The longest first, so one that holds another goes whole.
        k.sort_by_key(|s| std::cmp::Reverse(s.len()));
    }
}

/// [`remember`] every environment variable whose name says it is a secret:
/// how a server gets its own.
pub fn remember_env() {
    static R: OnceLock<Regex> = OnceLock::new();
    let secret = re(
        &R,
        r"(?i)(?:SECRET|TOKEN|PASSWORD|PASSWD|API_?KEY|ACCESS_KEY|PRIVATE_KEY|SIGNING_KEY|POSTHOG_KEY|CREDENTIALS?)$",
    );
    for (name, value) in std::env::vars_os() {
        let (Some(name), Some(value)) = (name.to_str(), value.to_str()) else {
            continue;
        };
        // A path to a secret is not one.
        if secret.is_match(name) && !value.starts_with('/') && !harmless(value) {
            remember(value);
        }
    }
}

fn replace<'a>(
    text: Cow<'a, str>,
    r: &Regex,
    with: impl Fn(&Captures<'_>) -> String,
) -> Cow<'a, str> {
    match r.replace_all(&text, |c: &Captures<'_>| with(c)) {
        Cow::Owned(s) if s != *text => Cow::Owned(s),
        _ => text,
    }
}

/// The request address for a trace span: the path without its query,
/// and the part after `/invite/` as [`REDACTED`]. The query can carry a
/// sign-in token or callback code, and an invitation's code is in its path.
pub fn trace_path(uri: &str) -> Cow<'_, str> {
    let path = uri.split('?').next().unwrap_or(uri);
    match path.strip_prefix("/invite/") {
        Some(_) => Cow::Owned(format!("/invite/{REDACTED}")),
        None => Cow::Borrowed(path),
    }
}

/// `text` with secrets replaced by [`REDACTED`]. For logs and reports: it
/// takes the value of anything named like a secret.
pub fn redact(text: &str) -> Cow<'_, str> {
    clean(text, |_| true)
}

/// [`redact`] for text people read, such as a transcript, where code and
/// prose talk about tokens all the time (`token: String`, "basic
/// understanding"). What stands where a secret would goes only if it looks
/// like one; known values and known shapes always go.
pub fn redact_prose(text: &str) -> Cow<'_, str> {
    clean(text, |v| {
        v.len() >= SHORTEST
            && v.chars().any(|c| c.is_ascii_digit())
            && v.chars().any(|c| c.is_ascii_alphabetic())
            && !v.contains(['(', ')', '[', ']', '{', '}', '<', '>', '`', '$'])
    })
}

/// The last `lines` non-empty lines of `text`, redacted as a
/// whole first (a secret spread over several lines escapes a
/// line-by-line redaction), joined with ` | ` and cut to the
/// last `cap` characters. One implementation for the PTY
/// `input` error and the supervisor's launch warning, so both
/// say the same thing about a screen.
pub fn redacted_last_lines(text: &str, lines: usize, cap: usize) -> String {
    let redacted = redact(text).into_owned();
    let last: Vec<&str> = redacted
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(lines)
        .collect();
    let joined = last.into_iter().rev().collect::<Vec<_>>().join(" | ");
    joined
        .chars()
        .skip(joined.chars().count().saturating_sub(cap))
        .collect()
}

/// [`redacted_last_lines`] on raw terminal `bytes` (a snapshot
/// repaint): replay them into a screen model first, so no
/// control codes reach the result.
pub fn screen_last_lines(
    bytes: &[u8],
    rows: usize,
    cols: usize,
    lines: usize,
    cap: usize,
) -> String {
    let mut parser = vt100::Parser::new(rows as u16, cols as u16, 0);
    parser.process(bytes);
    redacted_last_lines(&parser.screen().contents(), lines, cap)
}

/// [`redact_prose`] on every string in `value`.
pub fn redact_json(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(s) => {
            if let Cow::Owned(clean) = redact_prose(s) {
                *s = clean;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_json),
        Value::Object(fields) => fields.values_mut().for_each(redact_json),
        _ => {}
    }
}

fn clean(text: &str, secret: impl Fn(&str) -> bool) -> Cow<'_, str> {
    let mut out = Cow::Borrowed(text);
    for k in known().read().unwrap().iter() {
        if out.contains(k.as_str()) {
            out = Cow::Owned(out.replace(k.as_str(), REDACTED));
        }
    }
    out = replace(out, shapes(), |_| REDACTED.into());
    out = replace(out, url_credentials(), |c| format!("{}{REDACTED}@", &c[1]));
    out = replace(out, coordinator_path(), |c| format!("{}{REDACTED}", &c[1]));
    // The rest is told only by where it stands: what precedes it is group 1.
    for place in [schemes(), query(), cookies()] {
        out = replace(out, place, |c| {
            if secret(&c[0][c[1].len()..]) {
                format!("{}{REDACTED}", &c[1])
            } else {
                c[0].to_owned()
            }
        });
    }
    replace(out, assignments(), |c| {
        // `Authorization: Bearer [redacted]` has had its turn.
        let scheme = ["bearer", "basic"]
            .iter()
            .any(|s| c[2].eq_ignore_ascii_case(s));
        let numeric = bare(&c[2]).chars().all(|c| c.is_ascii_digit());
        if scheme || harmless(&c[2]) || count(&c[1], &c[2]) || !(numeric || secret(&c[2])) {
            c[0].to_owned()
        } else {
            format!("{}{REDACTED}", &c[1])
        }
    })
}

/// What stands in for each byte of a secret on a terminal screen: one
/// column for one, so the screen keeps its layout.
pub const MASK: u8 = b'*';

/// How much of a terminal's last output is kept to find a secret that
/// output split in two, beyond the longest remembered value.
const TERMINAL_TAIL: usize = 128;

/// Hides secrets in one terminal's output as it streams: the values
/// [`remember`] was told about and the shapes [`redact`] knows, each byte
/// replaced by [`MASK`] so nothing on the screen moves.
///
/// A terminal writes in pieces, and a secret can be split between two of
/// them. The end of each piece is kept to find it: what is in the new piece
/// is masked, though the part that already went out could not be. Colour
/// codes inside a secret hide it from the mask.
#[derive(Debug, Default)]
pub struct TerminalMask {
    tail: Vec<u8>,
}

impl TerminalMask {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mask `data`, the next piece of output, in place.
    pub fn mask(&mut self, data: &mut [u8]) {
        let known = known().read().unwrap();
        let keep = known
            .iter()
            .map(String::len)
            .max()
            .unwrap_or(0)
            .max(TERMINAL_TAIL);
        // The tail is kept as it was written, not as masked, so a secret
        // whose start went out in the last piece is still recognised.
        let start = self.tail.len();
        let mut window = std::mem::take(&mut self.tail);
        window.extend_from_slice(data);
        let mut hidden = vec![false; window.len()];
        let mut hide = |from: usize, to: usize| hidden[from..to].iter_mut().for_each(|h| *h = true);
        for k in known.iter().map(String::as_bytes) {
            let mut at = 0;
            while let Some(i) = find(&window[at..], k) {
                hide(at + i, at + i + k.len());
                at += i + 1;
            }
        }
        drop(known);
        for m in terminal_shapes().find_iter(&window) {
            hide(m.start(), m.end());
        }
        // Only what shows is masked: line breaks, colours and cursor moves
        // inside a secret (a private key's rows) keep the screen's layout.
        let control = controls(&window);
        for i in start..window.len() {
            if hidden[i] && !control[i] {
                data[i - start] = MASK;
            }
        }
        let from = window.len().saturating_sub(keep);
        window.drain(..from);
        self.tail = window;
    }

    /// The screen starts over (a snapshot): what came before can no longer
    /// hold part of a secret.
    pub fn reset(&mut self) {
        self.tail.clear();
    }
}

/// Which bytes of `text` steer the terminal rather than show: C0 controls,
/// DEL, and escape sequences (CSI, OSC and two-byte ones) whole.
fn controls(text: &[u8]) -> Vec<bool> {
    let mut out = vec![false; text.len()];
    let mut i = 0;
    while i < text.len() {
        let b = text[i];
        if b != 0x1b {
            out[i] = b < 0x20 || b == 0x7f;
            i += 1;
            continue;
        }
        let end = match text.get(i + 1) {
            // CSI: parameters, then one final byte.
            Some(b'[') => text[i + 2..]
                .iter()
                .position(|c| (0x40..=0x7e).contains(c))
                .map_or(text.len(), |p| i + 2 + p + 1),
            // OSC: up to BEL or ESC \.
            Some(b']') => {
                let mut j = i + 2;
                loop {
                    match text.get(j) {
                        None => break text.len(),
                        Some(0x07) => break j + 1,
                        Some(0x1b) if text.get(j + 1) == Some(&b'\\') => break j + 2,
                        _ => j += 1,
                    }
                }
            }
            Some(_) => i + 2,
            None => i + 1,
        };
        out[i..end].iter_mut().for_each(|c| *c = true);
        i = end;
    }
    out
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn terminal_shapes() -> &'static regex::bytes::Regex {
    static R: OnceLock<regex::bytes::Regex> = OnceLock::new();
    R.get_or_init(|| regex::bytes::Regex::new(&SHAPES.join("|")).expect("redaction pattern"))
}

/// A log writer whose lines go through [`redact`] first. `tracing_subscriber`
/// hands each event over in one write, so a secret is never split.
#[derive(Debug, Clone, Default)]
pub struct Redacted<M>(pub M);

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for Redacted<M> {
    type Writer = RedactedWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactedWriter(self.0.make_writer())
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        RedactedWriter(self.0.make_writer_for(meta))
    }
}

/// See [`Redacted`].
#[derive(Debug)]
pub struct RedactedWriter<W>(W);

impl<W: io::Write> io::Write for RedactedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        self.0.write_all(redact(&text).as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Copies a command's output to `to` a line at a time, redacted. A private
/// key spans lines, so its body is dropped until the line that ends it.
pub fn copy(from: impl io::Read, mut to: impl io::Write) -> io::Result<()> {
    use io::{BufRead, Read};
    /// The longest piece held: output need not have lines at all.
    const PIECE: u64 = 1 << 20;
    let mut from = io::BufReader::new(from);
    let mut line = Vec::new();
    let mut in_key = false;
    loop {
        line.clear();
        if (&mut from).take(PIECE).read_until(b'\n', &mut line)? == 0 {
            return to.flush();
        }
        let text = String::from_utf8_lossy(&line);
        let ends = text.contains("-----END ") && text.contains("PRIVATE KEY-----");
        if in_key {
            in_key = !ends;
            continue;
        }
        in_key = text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") && !ends;
        to.write_all(redact(&text).as_bytes())?;
        if in_key {
            to.write_all(b"\n")?;
        }
    }
}

/// Prints panics to stderr as the default hook does, redacted: the message
/// of a failed `unwrap` quotes the error it met.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>").to_owned();
        let trace = std::backtrace::Backtrace::capture();
        let trace = match trace.status() {
            std::backtrace::BacktraceStatus::Captured => format!("\nstack backtrace:\n{trace}"),
            _ => String::new(),
        };
        eprintln!("{}", redact(&format!("thread '{name}' {info}{trace}")));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    const JWT: &str = "eyJhbGciOiJFZERTQSJ9.eyJzdWIiOiJ1c3JfMSJ9.c2lnbmF0dXJlLXZhbHVl";

    #[test]
    fn removes_what_looks_like_a_secret() {
        let hex = "0123456789abcdef".repeat(4);
        for (text, want) in [
            (format!("GET /v1/events?cursor=7&access_token={JWT} HTTP/1.1"), "GET /v1/events?cursor=7&access_token=[redacted] HTTP/1.1".to_owned()),
            (format!("Authorization: Bearer {hex}"), "Authorization: Bearer [redacted]".into()),
            ("git clone https://me:s3cretpass@github.com/x/y".into(), "git clone https://[redacted]@github.com/x/y".into()),
            ("fetch https://ghs_abcdefghijklmnopqrstuvwxyz@github.com/x".into(), "fetch https://[redacted]@github.com/x".into()),
            ("ANTHROPIC_API_KEY=sk-ant-REDACTED".into(), "ANTHROPIC_API_KEY=[redacted]".into()),
            (format!("POST /v1/coordinator/prj_1/{hex}/hooks/Stop"), "POST /v1/coordinator/prj_1/[redacted]/hooks/Stop".into()),
            ("GET /v1/auth/github/callback?code=abc123&state=xyz HTTP".into(), "GET /v1/auth/github/callback?code=[redacted]&state=[redacted] HTTP".into()),
            ("https://b.s3.amazonaws.com/k?X-Amz-Credential=A%2Fb&X-Amz-Signature=beef&X-Amz-Expires=60".into(), "https://b.s3.amazonaws.com/k?X-Amz-Credential=[redacted]&X-Amz-Signature=[redacted]&X-Amz-Expires=60".into()),
            ("Set-Cookie: a=b; Path=/; session=xyz".into(), "Set-Cookie: [redacted]".into()),
            (r#"{"password":"1234567890"}"#.into(), r#"{"password":"[redacted]"}"#.into()),
            ("DB_PASSWORD=1234567890".into(), "DB_PASSWORD=[redacted]".into()),
            (r#"{"password": "hunter2hunter2"}"#.into(), r#"{"password": "[redacted]"}"#.into()),
            (r#"{"error":"got {\"refresh_token\":\"abcd-efgh\"}"}"#.into(), r#"{"error":"got {\"refresh_token\":\"[redacted]\"}"}"#.into()),
            (format!("rt_{}", "Ab-_".repeat(11).split_at(43).0), "[redacted]".into()),
            ("-----BEGIN PRIVATE KEY-----\\nMIIB\\n-----END PRIVATE KEY-----!".into(), "[redacted]!".into()),
        ] {
            assert_eq!(redact(&text), want);
        }
    }

    #[test]
    fn a_worker_token_is_struck_out_bare_in_text_and_json() {
        let token = format!("qkw_{}", "Ab-_".repeat(11).split_at(43).0);
        assert_eq!(token.len(), 47);
        assert_eq!(
            redact(&format!("the worker showed {token} on its screen")),
            "the worker showed [redacted] on its screen"
        );
        assert_eq!(
            redact(&format!(r#"{{"token":"{token}","n":7}}"#)),
            r#"{"token":"[redacted]","n":7}"#
        );
    }

    #[test]
    fn a_worker_token_split_between_pieces_loses_its_second_half() {
        let token = format!("qkw_{}", "Ab-_".repeat(11).split_at(43).0);
        let mut m = TerminalMask::new();
        // Split inside the token: the first piece holds only its start.
        let first = format!("key {token} done").into_bytes();
        let split = 20; // "key " + the first 16 characters of the token
        let mut first_piece = first[..split].to_vec();
        m.mask(&mut first_piece);
        let mut second_piece = first[split..].to_vec();
        m.mask(&mut second_piece);
        assert_eq!(
            String::from_utf8(second_piece).unwrap(),
            format!("{} done", "*".repeat(token.len() - 16))
        );
    }

    #[test]
    fn trace_path_drops_query_and_invite_code() {
        assert_eq!(trace_path("/v1/events?access_token=made-up"), "/v1/events");
        assert_eq!(trace_path("/v1/events"), "/v1/events");
        assert_eq!(
            trace_path("/invite/inv_made-up-code?next=/home"),
            "/invite/[redacted]"
        );
        assert_eq!(trace_path("/invite"), "/invite");
    }

    #[test]
    fn leaves_ordinary_lines_alone() {
        for text in [
            r#"{"password":12345678,"input_tokens":123456,"max_tokens":1000000,"token_count":-1}"#,
            "tokens: 12345, threshold=700000",
            "kept a host token for the account",
            "issue not found: tempo-9gz4",
            "task tsk_01a0fe6f61ca72a5803eeb6b29a2b60a head 364afd9c68b73c8f68c62bdddc1b89c489aa9540",
            "https://github.com/quark-systems/quark/pull/706?x=1",
            "git@github.com:quark-systems/quark.git",
            "token=none authorization: missing",
        ] {
            assert_eq!(redact(text), text);
            assert!(matches!(redact(text), Cow::Borrowed(_)), "{text}");
        }
    }

    #[test]
    fn prose_keeps_code_and_loses_secrets() {
        for text in [
            "a basic understanding of the bearer authentication flow",
            "let token: String = next_token(); password: Option<String>, api_key: &str",
            "const token = tokens2[0].value1; secret = load_secret1()",
            "https://github.com/quark-systems/quark/issues?state=open&key=priority",
        ] {
            assert_eq!(redact_prose(text), text);
        }
        let mut v = serde_json::json!({
            "text": "export DB_PASSWORD=hunter2hunter2",
            "items": [{"output": format!("curl -H 'Authorization: Bearer {JWT}'"), "n": 7}],
        });
        redact_json(&mut v);
        assert_eq!(
            v,
            serde_json::json!({
                "text": "export DB_PASSWORD=[redacted]",
                "items": [{"output": "curl -H 'Authorization: Bearer [redacted]'", "n": 7}],
            })
        );
    }

    #[test]
    fn removes_the_exact_values_it_was_told() {
        remember("plain-words-only\n");
        remember("short");
        assert_eq!(
            redact("tool said plain-words-only."),
            "tool said [redacted]."
        );
        assert_eq!(redact("a short line"), "a short line");
    }

    #[test]
    fn sees_through_a_terminals_colours() {
        assert_eq!(
            redact("\x1b[3mpassword\x1b[0m\x1b[2m=\x1b[0mhunter22 \x1b[3mtokens\x1b[0m\x1b[2m=\x1b[0m9999"),
            "\x1b[3mpassword\x1b[0m\x1b[2m=\x1b[0m[redacted] \x1b[3mtokens\x1b[0m\x1b[2m=\x1b[0m9999"
        );
    }

    #[test]
    fn copies_output_without_keys() {
        let out = "ok\n-----BEGIN PRIVATE KEY-----\nMIIBVQ\nAAAA\n-----END PRIVATE KEY-----\nDB_PASSWORD=hunter22\nlast";
        let mut to = Vec::new();
        copy(out.as_bytes(), &mut to).unwrap();
        assert_eq!(
            String::from_utf8(to).unwrap(),
            "ok\n[redacted]\nDB_PASSWORD=[redacted]\nlast"
        );
    }

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_json_log_line_stays_json() {
        let buf = Buf::default();
        let out = buf.clone();
        let sub = tracing_subscriber::fmt()
            .json()
            .with_writer(Redacted(move || out.clone()))
            .finish();
        tracing::subscriber::with_default(sub, || {
            tracing::warn!(tokens = 1234, url = %format!("https://x/y?access_token={JWT}"),
                body = %r#"{"client_secret":"abcdefgh"}"#, "refused: password=hunter22");
        });
        let line = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).expect(&line);
        assert_eq!(v["fields"]["tokens"], 1234);
        assert_eq!(v["fields"]["url"], "https://x/y?access_token=[redacted]");
        assert_eq!(v["fields"]["body"], r#"{"client_secret":"[redacted]"}"#);
        assert_eq!(v["fields"]["message"], "refused: password=[redacted]");
    }

    #[test]
    fn a_terminal_keeps_its_columns_and_loses_its_secrets() {
        remember("terminal-value-7Qx2");
        let mut m = TerminalMask::new();
        let mut out = b"HF=terminal-value-7Qx2 ok hf_abcdefghijklmnopqrstuvwx\r\n".to_vec();
        let len = out.len();
        m.mask(&mut out);
        assert_eq!(out.len(), len);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("HF={} ok {}\r\n", "*".repeat(19), "*".repeat(27))
        );
    }

    #[test]
    fn a_secret_split_between_pieces_loses_its_second_half() {
        remember("split-secret-Kp93zz");
        let mut m = TerminalMask::new();
        let mut first = b"echo split-sec".to_vec();
        m.mask(&mut first);
        let mut second = b"ret-Kp93zz done".to_vec();
        m.mask(&mut second);
        assert_eq!(second, b"********** done");
    }

    #[test]
    fn a_terminal_without_secrets_is_untouched() {
        let mut m = TerminalMask::new();
        let mut out = b"\x1b[1mcargo test\x1b[0m: 12 passed".to_vec();
        let before = out.clone();
        m.mask(&mut out);
        assert_eq!(out, before);
    }

    #[test]
    fn a_shaped_key_split_after_its_shape_is_still_masked_whole() {
        let mut m = TerminalMask::new();
        let mut first = b"key sk-abcdefghijklmnop".to_vec();
        m.mask(&mut first);
        assert_eq!(first, b"key *******************");
        let mut second = b"qrstuvwxyz end".to_vec();
        m.mask(&mut second);
        assert_eq!(second, b"********** end");
    }

    #[test]
    fn a_private_key_on_screen_keeps_its_rows_and_colours() {
        let mut m = TerminalMask::new();
        let key =
            "-----BEGIN PRIVATE KEY-----\r\n\x1b[2mMIIabc\x1b[0m\r\n-----END PRIVATE KEY-----";
        let mut out = key.as_bytes().to_vec();
        m.mask(&mut out);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out,
            format!(
                "{}\r\n\x1b[2m******\x1b[0m\r\n{}",
                "*".repeat(27),
                "*".repeat(25)
            )
        );
    }
}
