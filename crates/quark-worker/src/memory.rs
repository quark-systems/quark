//! The Project's memory as a worker reads it.
//!
//! A worker runs in a code repo that may keep its own Beads database, with
//! its own issues and memories that the repo's `AGENTS.md` asks agents to
//! use. Quark leaves that `bd` alone: the worker gets no `BEADS_DIR`. The
//! Project's memories reach it on Quark's own channel instead: an index in
//! its brief ([`brief_section`]) of the few that bear on its task, and the
//! full text ([`recall`]) from the MCP `recall` tool or
//! `GET $QUARK_MEMORY_URL`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use quark_core::{ProjectId, Result, TaskId};
use serde::{Deserialize, Serialize};

/// What the `memory.primed` and `memory.read` events say, so how sessions
/// use the Project's memory can be seen over time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MemoryEvent {
    /// A session was given the memory.
    Primed {
        /// `coordinator` or `worker`.
        role: String,
        /// Memories the Project had.
        count: usize,
        /// Memories named in what the session was given.
        shown: usize,
        /// Bytes it was given.
        bytes: usize,
    },
    /// A worker asked for memory.
    Read {
        /// `mcp` or `http`.
        via: String,
        key: Option<String>,
        query: Option<String>,
        /// Memories the answer held.
        found: usize,
    },
}

/// Memories `text` (an index or a session's memory) names: its `- ` lines
/// and `## ` headings, less the line saying how many were left out.
pub fn shown(text: &str) -> usize {
    text.lines()
        .filter(|l| (l.starts_with("- `") || l.starts_with("## ")) && !l.starts_with("- …"))
        .count()
}

/// Most bytes of the index a brief carries.
pub const MAX_INDEX_BYTES: usize = 4 * 1024;
/// Most memories a brief names.
pub const BRIEF_MEMORIES: usize = 12;
/// Most characters of one memory's line in the index.
const MAX_LINE_CHARS: usize = 300;
/// Most memories one `recall` by words shows in full.
const FULL_HITS: usize = 8;
/// Most memories one `recall` by words names.
const MAX_HITS: usize = 40;
/// Most bytes one `recall` answers with.
pub const MAX_RECALL_BYTES: usize = 16 * 1024;

/// One memory: its key and its text.
pub type Memory = (String, String);

/// Reads a Project's memories: key to text. quarkd reads them from the
/// Project's Beads database.
#[async_trait]
pub trait ProjectMemory: Send + Sync {
    /// The Project's memories; empty when it has none or no database yet.
    async fn memories(&self, project: &ProjectId) -> Result<BTreeMap<String, String>>;

    /// At most `limit` memories that bear on `query`, best first. An empty
    /// query gives every memory, the most useful first. By words alone
    /// unless the source knows more about its memories.
    async fn relevant(
        &self,
        project: &ProjectId,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Memory>> {
        Ok(by_words(self.memories(project).await?, query, limit))
    }

    /// At most `limit` memories for a session that starts on `brief`: those
    /// that bear on it, then others worth knowing when few do.
    async fn for_brief(
        &self,
        project: &ProjectId,
        brief: &str,
        limit: usize,
    ) -> Result<Vec<Memory>> {
        let mut out = self.relevant(project, brief, limit).await?;
        if out.len() < limit {
            for m in self.relevant(project, "", usize::MAX).await? {
                if out.len() == limit {
                    break;
                }
                if !out.iter().any(|(k, _)| *k == m.0) {
                    out.push(m);
                }
            }
        }
        Ok(out)
    }

    /// What every session of the Project is told first, if anything.
    async fn charter(&self, _project: &ProjectId) -> Option<String> {
        None
    }

    /// Notes that a session read the memories `keys` in full: `task`'s, or
    /// the coordinator's.
    async fn was_read(&self, _project: &ProjectId, _task: Option<&TaskId>, _keys: &[String]) {}
}

/// At most `limit` of `all` with a word of `query`, best first; all of them
/// for an empty query.
pub fn by_words(mut all: BTreeMap<String, String>, query: &str, limit: usize) -> Vec<Memory> {
    if query.trim().is_empty() {
        return all.into_iter().take(limit).collect();
    }
    crate::search::ranked(&all, query)
        .into_iter()
        .take(limit)
        .filter_map(|k| all.remove_entry(&k))
        .collect()
}

/// The script Quark writes into a worker's `tools` folder so a worker
/// without the MCP `recall` tool can read a memory over HTTP:
/// `sh <tools>/quark-memory <key>`, `... <words...>` to search, or no
/// argument for the list. It is short enough for the brief to name, and
/// holds no token: the token comes from the worker's environment, sent to
/// curl as a `-H @-` header on standard input (as in the worker hooks),
/// never in curl's arguments. With no token -- a worker launched before
/// the token existed -- it asks without a header, as before.
pub const MEMORY_SCRIPT: &str = "\
#!/bin/sh\n\
# Quark memory for a worker without the MCP recall tool.\n\
url=$QUARK_MEMORY_URL\n\
[ -n \"$url\" ] || exit 1\n\
if [ $# -eq 0 ]; then\n\
  set --\n\
elif [ $# -eq 1 ]; then\n\
  set -- --data-urlencode \"key=$1\"\n\
else\n\
  set -- --data-urlencode \"query=$*\"\n\
fi\n\
if [ -n \"$QUARK_WORKER_TOKEN\" ]; then\n\
  printf 'Authorization: Bearer %s\\n' \"$QUARK_WORKER_TOKEN\" | curl -fsS -m 10 -G -H @- \"$@\" \"$url\"\n\
else\n\
  curl -fsS -m 10 -G \"$@\" \"$url\"\n\
fi\n";

/// The memories' index: one line per memory, its key and the start of its
/// text, cut at `max_bytes` with a note naming how many of `total` were left
/// out.
pub fn index(memories: &[Memory], total: usize, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut shown = 0;
    for (key, text) in memories {
        let line = format!("- `{key}`: {}\n", first_line(text));
        if out.len() + line.len() > max_bytes {
            break;
        }
        out.push_str(&line);
        shown += 1;
    }
    if shown < total {
        out.push_str(&format!(
            "- …and {} more; call `recall` with a `query` to search them, or with no arguments for the list.\n",
            total - shown
        ));
    }
    out
}

/// The section a worker's brief ends with: the Project's charter, then
/// `top`, of its `total` memories. `None` without either.
pub fn brief_section(charter: Option<&str>, top: &[Memory], total: usize) -> Option<String> {
    let charter = charter.map(str::trim).filter(|c| !c.is_empty());
    if top.is_empty() {
        return charter.map(str::to_string);
    }
    let first = charter.map_or(String::new(), |c| format!("{c}\n\n"));
    let which = if top.len() < total {
        " These are the ones that bear most on your task; search the rest before you work out \
         something the Project may already know."
    } else {
        ""
    };
    Some(format!(
        "{first}Project memory: what this Quark Project has learned, kept apart from any Beads \
         database the repo has (use the repo's own `bd` as its instructions say). Each line \
         is a memory's key and how it starts.{which} Read one in full with the `recall` tool, or, \
         without it, with the `quark-memory` script in this generation's `tools` folder: \
         `sh <tools>/quark-memory <key>` (several words search, no argument lists them all). \
         Report a durable fact worth keeping with a `learned` report; \
         work still to do goes under `Follow-ups:` in your `done` summary instead.\n\n{}",
        index(top, total, MAX_INDEX_BYTES)
    ))
}

/// What a `recall` answers, and the memories it gave in full.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recalled {
    pub text: String,
    /// The memories the answer shows in full.
    pub read: Vec<String>,
    /// How many memories the answer holds or names.
    pub found: usize,
}

/// What `recall` answers. With `key`, that memory's text; with `query`, the
/// memories that have its words, the best in full and the rest by name; with
/// neither, the whole index.
pub async fn recall(
    memory: &dyn ProjectMemory,
    project: &ProjectId,
    key: Option<&str>,
    query: Option<&str>,
) -> Result<Recalled> {
    let all = memory.memories(project).await?;
    let said = |text: String| Recalled {
        text,
        ..Default::default()
    };
    if all.is_empty() {
        return Ok(said("This Project has no memories yet.".into()));
    }
    if let Some(key) = key {
        return Ok(match all.get(key) {
            Some(text) => Recalled {
                text: cut(text.trim(), MAX_RECALL_BYTES),
                read: vec![key.to_string()],
                found: 1,
            },
            None => said(format!(
                "No memory is named `{key}`. Call `recall` with a `query` to search, or with \
                 no arguments for the list."
            )),
        });
    }
    let Some(q) = query else {
        let list = memory.relevant(project, "", usize::MAX).await?;
        return Ok(Recalled {
            text: index(&list, list.len(), MAX_RECALL_BYTES),
            read: Vec::new(),
            found: list.len(),
        });
    };
    let hits = memory.relevant(project, q, MAX_HITS).await?;
    if hits.is_empty() {
        return Ok(said(format!("No memory mentions {q:?}.")));
    }
    let mut out = String::new();
    let mut read = Vec::new();
    for (k, t) in &hits {
        let entry = format!("## {k}\n\n{}\n\n", t.trim());
        let full = read.len() == FULL_HITS || out.len() + entry.len() > MAX_RECALL_BYTES;
        if full && !read.is_empty() {
            break;
        }
        out.push_str(&entry);
        read.push(k.clone());
    }
    let mut out = cut(out.trim_end(), MAX_RECALL_BYTES);
    let rest = &hits[read.len()..];
    if !rest.is_empty() {
        let names: Vec<String> = rest.iter().map(|(k, _)| format!("`{k}`")).collect();
        out.push_str(&format!(
            "\n\nAlso, less close (read one with its `key`): {}",
            names.join(", ")
        ));
    }
    Ok(Recalled {
        text: out,
        read,
        found: hits.len(),
    })
}

fn first_line(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() <= MAX_LINE_CHARS {
        return line.to_string();
    }
    let cut: String = line.chars().take(MAX_LINE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n\n(Cut here; ask for one `key` at a time.)",
        &text[..end]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(BTreeMap<String, String>);

    #[async_trait]
    impl ProjectMemory for Fixed {
        async fn memories(&self, _: &ProjectId) -> Result<BTreeMap<String, String>> {
            Ok(self.0.clone())
        }
    }

    fn list(pairs: &[(&str, &str)]) -> Vec<Memory> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn fixed(pairs: &[(&str, &str)]) -> Fixed {
        Fixed(list(pairs).into_iter().collect())
    }

    fn p() -> ProjectId {
        ProjectId::from("p")
    }

    #[test]
    fn the_index_lists_keys_with_their_first_line() {
        let m = list(&[
            ("aws", "Use the dev-sandbox profile."),
            (
                "gates",
                "Run the gates on the committed head.\nNot the tree.",
            ),
        ]);
        assert_eq!(
            index(&m, 2, MAX_INDEX_BYTES),
            "- `aws`: Use the dev-sandbox profile.\n- `gates`: Run the gates on the committed head.\n"
        );
    }

    #[test]
    fn a_long_index_says_what_was_left_out() {
        let m: Vec<Memory> = (0..100)
            .map(|i| (format!("key-{i:03}"), "x".repeat(150)))
            .collect();
        let out = index(&m, 100, 1024);
        assert!(out.len() < 1024 + 130, "{}", out.len());
        let shown = out.lines().filter(|l| l.starts_with("- `key-")).count();
        assert!(out.contains(&format!("…and {} more; call `recall`", 100 - shown)));
        // Those not handed to it count too.
        assert!(index(&m[..3], 100, 1024).contains("…and 97 more"));
    }

    #[test]
    fn counts_what_was_shown() {
        let m = list(&[("gates", "Run the gates."), ("aws", "Profile dev-sandbox.")]);
        assert_eq!(shown(&index(&m, 2, MAX_INDEX_BYTES)), 2);
        assert_eq!(shown("- `a`: x\n- …and 3 more; call\n## rule\n"), 2);
    }

    #[test]
    fn no_memories_add_no_section() {
        assert_eq!(brief_section(None, &[], 0), None);
        let s = brief_section(None, &list(&[("k", "v")]), 1).unwrap();
        assert!(s.contains("repo's own `bd`") && !s.contains("bear most"));
        assert!(s.ends_with("- `k`: v\n"));
        let s = brief_section(None, &list(&[("k", "v")]), 9).unwrap();
        assert!(s.contains("bear most") && s.contains("…and 8 more"), "{s}");
    }

    #[tokio::test]
    async fn a_brief_gets_what_bears_on_it_first() {
        let m = fixed(&[
            ("a-first", "Nothing about it."),
            ("zig", "The zig linker cannot build for aarch64."),
        ]);
        let got = m
            .for_brief(&p(), "Fix the aarch64 build", 12)
            .await
            .unwrap();
        assert_eq!(got[0].0, "zig");
        assert_eq!(got.len(), 2);
        let one = m.for_brief(&p(), "Fix the aarch64 build", 1).await.unwrap();
        assert_eq!(one.len(), 1);
    }

    #[tokio::test]
    async fn recall_by_key_by_query_and_whole() {
        let m = fixed(&[
            ("gates", "Run the gates.\nAlways."),
            ("aws", "Profile dev-sandbox for the box."),
        ]);
        let ask = |key: Option<&'static str>, query: Option<&'static str>| {
            let m = &m;
            async move { recall(m, &p(), key, query).await.unwrap() }
        };
        let r = ask(Some("gates"), None).await;
        assert_eq!((r.text.as_str(), r.found), ("Run the gates.\nAlways.", 1));
        assert_eq!(r.read, ["gates"]);
        let r = ask(Some("nope"), None).await;
        assert!(r.text.starts_with("No memory is named `nope`"));
        assert_eq!((r.read.len(), r.found), (0, 0));
        // Each word counts, not the phrase.
        let r = ask(None, Some("box SANDBOX")).await;
        assert_eq!(r.text, "## aws\n\nProfile dev-sandbox for the box.");
        assert!(ask(None, Some("zzz"))
            .await
            .text
            .starts_with("No memory mentions"));
        let r = ask(None, None).await;
        assert!(r.text.starts_with("- `aws`") && r.found == 2 && r.read.is_empty());
        let none = recall(&fixed(&[]), &p(), None, None).await.unwrap();
        assert_eq!(none.text, "This Project has no memories yet.");
    }

    #[test]
    fn memory_script_sends_the_token_on_curls_stdin() {
        // The same stand-in-curl shape as the hook tests: record arguments
        // and `--config -` stdin, then forward to the real curl.
        let real = ["/usr/bin/curl", "/bin/curl"]
            .into_iter()
            .find(|p| std::path::Path::new(p).is_file())
            .unwrap_or("curl");
        if std::process::Command::new("sh")
            .arg("-c")
            .arg("true")
            .status()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            "#!/bin/sh\nuse_stdin=0; prev=\"\"\nfor a in \"$@\"; do if {{ [ \"$prev\" = \"-H\" ] && [ \"$a\" = \"@-\" ]; }} || {{ [ \"$prev\" = \"--config\" ] && [ \"$a\" = \"-\" ]; }}; then use_stdin=1; fi; prev=\"$a\"; done\n\
             : > \"$CURL_LOG.args\"; for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$CURL_LOG.args\"; done\n\
             if [ \"$use_stdin\" = 1 ]; then cat > \"$CURL_LOG.stdin\"; fi\n\
             {{ printf 'ARGS\\n'; cat \"$CURL_LOG.args\"; if [ \"$use_stdin\" = 1 ]; then printf 'STDIN\\n'; cat \"$CURL_LOG.stdin\"; fi; }} >> \"$CURL_LOG\"\n\
             if [ \"$use_stdin\" = 1 ]; then set --; prev=\"\"; while IFS= read -r a; do if [ \"$prev\" = \"-H\" ] && [ \"$a\" = \"@-\" ]; then a=\"@$CURL_LOG.stdin\"; fi; if [ \"$prev\" = \"--config\" ] && [ \"$a\" = \"-\" ]; then a=\"$CURL_LOG.stdin\"; fi; set -- \"$@\" \"$a\"; prev=\"$a\"; done < \"$CURL_LOG.args\"; exec {real} \"$@\"; else exec {real} \"$@\" </dev/null; fi\n"
        );
        let curl = dir.path().join("curl");
        std::fs::write(&curl, script).unwrap();
        std::fs::set_permissions(&curl, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let mem = dir.path().join("quark-memory");
        std::fs::write(&mem, MEMORY_SCRIPT).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            for _ in 0..100 {
                let Ok((mut s, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match s.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                seen2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nMEMORY-BODY");
            }
        });
        let token = "test-token-0123456789abcdef";
        for shell in ["sh", "dash", "bash"].into_iter().filter(|s| {
            std::process::Command::new(s)
                .arg("-c")
                .arg("true")
                .status()
                .is_ok()
        }) {
            for (args, want_path, with_token) in [
                (vec!["my-key"], "/memory/t1/g1?key=my-key", true),
                (vec!["two words"], "/memory/t1/g1?key=two", true),
                (vec!["a&b"], "/memory/t1/g1?key=a%26b", true),
                (vec!["two", "words"], "/memory/t1/g1?query=two", true),
                (vec![], "/memory/t1/g1", true),
                (vec!["my-key"], "/memory/t1/g1?key=my-key", false),
            ] {
                let log = dir.path().join(format!("curl-{shell}.log"));
                std::fs::remove_file(&log).ok();
                let mut c = std::process::Command::new(shell);
                c.arg(&mem)
                    .args(&args)
                    .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
                    .env("CURL_LOG", &log)
                    .env(
                        "QUARK_MEMORY_URL",
                        format!("http://127.0.0.1:{port}/memory/t1/g1"),
                    )
                    .env_remove("QUARK_WORKER_TOKEN");
                if with_token {
                    c.env("QUARK_WORKER_TOKEN", token);
                }
                let out = c.output().unwrap();
                assert!(out.status.success(), "{shell} {args:?}: {:?}", out);
                assert_eq!(String::from_utf8_lossy(&out.stdout), "MEMORY-BODY");
                let recorded = std::fs::read_to_string(&log).unwrap_or_default();
                let args_section = recorded.split("STDIN").next().unwrap_or("");
                assert!(
                    !args_section.contains(token),
                    "{shell} {args:?}: {recorded}"
                );
                let last = seen.lock().unwrap().last().unwrap().clone();
                assert!(last.contains(want_path), "{shell} {args:?}: {last}");
                // A space or `&` in an argument must be URL-encoded, never
                // pasted into the URL raw (that splits or truncates it).
                if args.iter().any(|a| a.contains(' ')) {
                    assert!(
                        last.contains("two") && (last.contains("%20") || last.contains("+")),
                        "{shell} {args:?}: space not encoded: {last}"
                    );
                }
                let auths: Vec<String> = last
                    .lines()
                    .filter(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                    .map(str::to_string)
                    .collect();
                let want: Vec<String> = if with_token {
                    vec![format!("Authorization: Bearer {token}")]
                } else {
                    vec![]
                };
                assert_eq!(auths, want, "{shell} {args:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_broad_recall_shows_the_best_and_names_the_rest() {
        let many = Fixed(
            (0..20)
                .map(|i| (format!("k{i:02}"), format!("gateway part {i}")))
                .collect(),
        );
        let r = recall(&many, &p(), None, Some("gateway")).await.unwrap();
        assert_eq!((r.read.len(), r.found), (FULL_HITS, 20));
        assert!(r.text.contains("Also, less close"), "{}", r.text);
    }
}
