//! Copies of worker hosts' conversations: what a worker's harness logged of
//! its session, kept on this machine beside the checkpoints of its work.
//!
//! A worker host can be lost with everything on it ([`crate::checkpoints`]
//! says how), its harnesses' session files included. Each worker's are
//! copied here whenever its worktree is checkpointed, and put back on the
//! host before the worker is started again, so it resumes its conversation
//! instead of starting over from its brief.
//!
//! A host that came back as it was earlier still has a log, older than the
//! copy, and may even be of an earlier session. Its clones are marked
//! ([`BEHIND`]) when it is noticed, and nothing there is copied over the
//! newer one here until the worker's conversation is put back or it is
//! started again ([`starting`]).
//!
//! IBM Bob (one database for every worker) and Antigravity (one index for
//! every folder) keep theirs in files shared by the host's workers, which
//! can't be put back for one of them: those are not copied.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use quark_core::HostId;
use quark_runtime::{Cmd, Exec};
use quark_transcript::SessionFormat;
use serde::{Deserialize, Serialize};

/// In a clone's `.git`: its host went back to an earlier state, and the
/// worker's conversation with it.
pub const BEHIND: &str = "quark-conversation-behind";
/// Moved at once over a host's link, whose frames are limited.
const PIECE: usize = 4 << 20;
/// Largest copy kept, compressed. Copies share this machine's disk, which on
/// a Quark Cluster is memory.
const MAX_COPY: u64 = 32 << 20;
/// How long the copy of a worker no longer on a host is kept.
const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// `$1` the worktree, `$2` the session log, `$3` [`BEHIND`], `$4` the log
/// the copy here is of (or empty), `$5` its state then, `$6` the format,
/// `$7` [`MAX_COPY`]. Prints `behind`, `same`, `outside`, `big <bytes>`, or
/// `packed <bytes> <archive> <state>`. Paths in the archive are relative to
/// the login's home.
const PACK: &str = r#"set -e
if [ -f "$1/.git/$3" ]; then
  [ -z "$4" ] || { echo behind; exit 0; }
  rm -f "$1/.git/$3"
fi
state="$(wc -c < "$2" | tr -d ' ')-$(tail -c 4096 "$2" | cksum | tr ' ' -)"
if [ "$2" = "$4" ] && [ "$state" = "$5" ]; then echo same; exit 0; fi
case "$2" in "$HOME"/*) ;; *) echo outside; exit 0 ;; esac
log=${2#"$HOME"/}
cd "$HOME"
case "$6" in
  kiro) set -- "$7" "$(dirname "$log")" ;;
  claude) if [ -d "${log%.jsonl}" ]; then set -- "$7" "$log" "${log%.jsonl}"; else set -- "$7" "$log"; fi ;;
  *) set -- "$7" "$log" ;;
esac
max=$1; shift
mkdir -p .quark
t=$(mktemp "$HOME/.quark/.conversation.XXXXXX")
# 1: a file grew while it was read, which a log does.
tar -czf "$t" -- "$@" 2>/dev/null || [ $? -eq 1 ] || { rm -f "$t"; echo "could not pack $log" >&2; exit 1; }
n=$(wc -c < "$t" | tr -d ' ')
if [ "$n" -gt "$max" ]; then rm -f "$t"; echo "big $n"; exit 0; fi
echo "packed $n $t $state""#;

/// `$1` the archive, `$2` the byte to read from, `$3` how many.
const PIECE_OF: &str = r#"tail -c +"$(($2 + 1))" "$1" | head -c "$3""#;

/// Whether the worker of worktree `$1` lost its conversation: the host went
/// back (`$2` [`BEHIND`]).
const IS_BEHIND: &str = r#"if [ -f "$1/.git/$2" ]; then echo behind; else echo fine; fi"#;

/// `$1` the worktree, `$2` the session log, `$3` [`BEHIND`], `$4` the
/// uploaded archive. Puts the copy back unless the log here already has all
/// of it, and makes it the newest. Prints `restored` or `kept`. Whatever
/// happens, the worktree is no longer marked: its worker starts next.
const UNPACK: &str = r#"set -e
t=$(mktemp -d "$HOME/.quark/.conversation.XXXXXX")
trap 'rm -rf "$t" "$4"; rm -f "$1/.git/$3"' EXIT
tar -xzf "$4" -C "$t"
new="$t/${2#"$HOME"/}"
# The last line may have been copied half written.
if [ -n "$(tail -c 1 "$new")" ]; then
  sed '$d' "$new" > "$t/whole"
  cat "$t/whole" > "$new"
  rm -f "$t/whole"
fi
if [ -f "$2" ]; then
  n=$(wc -c < "$new" | tr -d ' ')
  if [ "$(head -c "$n" "$2" | cksum)" = "$(cksum < "$new")" ]; then echo kept; exit 0; fi
fi
tar -xzf "$4" -C "$HOME"
cat "$new" > "$2"
touch "$2"
echo restored"#;

/// The worker in `cwd` is about to start: from here on what it logs is its
/// conversation, whatever the host went back to before.
pub async fn starting(rt: &dyn Exec, cwd: &Path) -> quark_core::Result<()> {
    let marker = cwd.join(".git").join(BEHIND).to_string_lossy().into_owned();
    rt.run(&Cmd::new(["rm", "-f", "--", marker.as_str()]))
        .await?
        .check("unmarking the worker's conversation")?;
    Ok(())
}

/// What the copy of one worker's conversation is of.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kept {
    /// The session log on the host.
    log: String,
    /// The log's size and end when it was copied.
    state: String,
    format: SessionFormat,
    saved_at_ms: u64,
}

/// What [`Conversations::save`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    Copied,
    Same,
    /// Nothing to copy, or not a conversation that can be.
    Nothing,
    /// The host went back, and the copy here is newer.
    Behind,
    /// Over [`MAX_COPY`]: the last copy that fitted stays.
    TooBig,
}

/// One worker host's copies, under `<home>/worker-hosts/conversations/<id>`.
#[derive(Debug, Clone)]
pub struct Conversations {
    dir: PathBuf,
}

/// The formats whose files are one worker's own.
fn kind(format: SessionFormat) -> Option<&'static str> {
    match format {
        SessionFormat::Kiro => Some("kiro"),
        SessionFormat::Claude => Some("claude"),
        SessionFormat::Codex => Some("codex"),
        SessionFormat::Pi => Some("pi"),
        SessionFormat::Antigravity => None,
    }
}

/// The log of `format` for the worker in `cwd`, asked of the host's `relay`.
pub async fn locate(
    rt: &dyn Exec,
    relay: &str,
    format: SessionFormat,
    cwd: &Path,
    since: Option<SystemTime>,
) -> quark_core::Result<quark_relay::conversation::Answer> {
    let req = quark_relay::conversation::Request {
        format,
        cwd: cwd.to_path_buf(),
        since_ms: since.map(quark_relay::conversation::epoch_ms),
    };
    let body =
        serde_json::to_vec(&req).map_err(|e| quark_core::CoreError::Invalid(e.to_string()))?;
    let out = rt
        .run(&Cmd::new([relay, "conversation"]).stdin(body))
        .await?
        .check("quark-relay conversation")?;
    serde_json::from_slice(&out.stdout)
        .map_err(|e| quark_core::CoreError::Backend(format!("quark-relay conversation: {e}")))
}

impl Conversations {
    pub fn new(home: &Path, host: &HostId) -> Self {
        let host = host.as_str().replace(['/', '\\'], "_");
        Self {
            dir: home.join("worker-hosts").join("conversations").join(host),
        }
    }

    /// Where the copy for the worktree `cwd` and what it is of are.
    fn files(&self, cwd: &Path) -> (PathBuf, PathBuf) {
        let name: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| match c {
                '/' => '+',
                c if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') => c,
                _ => '_',
            })
            .collect();
        (
            self.dir.join(format!("{name}.tar.gz")),
            self.dir.join(format!("{name}.json")),
        )
    }

    fn copy_of(&self, cwd: &Path) -> Option<Kept> {
        let (archive, about) = self.files(cwd);
        let copy = serde_json::from_slice(&std::fs::read(about).ok()?).ok()?;
        archive.is_file().then_some(copy)
    }

    /// Whether the copy for the worktree `cwd` has all its worker said: its
    /// last turn ended at `rested_at`. Also when its host was seen to have no
    /// conversation of it since. Unknown counts as not.
    pub fn complete(&self, cwd: &Path, rested_at: Option<SystemTime>) -> bool {
        let Some(rested_at) = rested_at.map(quark_relay::conversation::epoch_ms) else {
            return false;
        };
        let none_at = std::fs::read_to_string(self.none_file(cwd))
            .ok()
            .and_then(|at| at.parse::<u64>().ok());
        self.copy_of(cwd)
            .map(|copy| copy.saved_at_ms)
            .max(none_at)
            .is_some_and(|at| at >= rested_at)
    }

    /// Where it is written when the host was seen to have no conversation of
    /// the worker in `cwd`.
    fn none_file(&self, cwd: &Path) -> PathBuf {
        self.files(cwd).1.with_extension("none")
    }

    /// The host has no conversation of a worker in `cwd`, as of `at`.
    pub fn none_there(&self, cwd: &Path, at: SystemTime) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let at = quark_relay::conversation::epoch_ms(at).to_string();
        self.replace(&self.none_file(cwd), at.as_bytes())
    }

    /// Copy the conversation whose session log on the host is `log`, for the
    /// worker in `cwd`.
    pub async fn save(
        &self,
        rt: &dyn Exec,
        format: SessionFormat,
        cwd: &Path,
        log: &Path,
    ) -> anyhow::Result<Saved> {
        let Some(kind) = kind(format) else {
            return Ok(Saved::Nothing);
        };
        // What it says from here on may not be in the copy.
        let saved_at_ms = quark_relay::conversation::epoch_ms(SystemTime::now());
        let had = self.copy_of(cwd);
        let (had_log, had_state) = had.clone().map(|c| (c.log, c.state)).unwrap_or_default();
        let log = log.to_string_lossy().into_owned();
        let out = rt
            .run(
                &Cmd::sh(
                    PACK,
                    [
                        cwd.to_string_lossy().into_owned(),
                        log.clone(),
                        BEHIND.to_string(),
                        had_log,
                        had_state,
                        kind.to_string(),
                        MAX_COPY.to_string(),
                    ],
                )
                .timeout(Duration::from_secs(60)),
            )
            .await?
            .check("packing the conversation")?
            .stdout_str();
        let mut words = out.split_whitespace();
        let (size, packed, state) = match words.next() {
            Some("behind") => return Ok(Saved::Behind),
            Some("same") => {
                if let Some(copy) = had {
                    self.write_about(
                        cwd,
                        &Kept {
                            saved_at_ms,
                            ..copy
                        },
                    )
                    .context("keeping when the conversation was copied")?;
                }
                return Ok(Saved::Same);
            }
            Some("outside") => return Ok(Saved::Nothing),
            Some("big") => return Ok(Saved::TooBig),
            Some("packed") => (
                words.next().and_then(|n| n.parse::<usize>().ok()),
                words.next(),
                words.next(),
            ),
            _ => (None, None, None),
        };
        let (Some(size), Some(packed), Some(state)) = (size, packed, state) else {
            anyhow::bail!("packing the conversation: unexpected output {out:?}");
        };
        let bytes = download(rt, packed, size).await;
        let _ = rt.run(&Cmd::new(["rm", "-f", "--", packed])).await;
        let copy = Kept {
            log,
            state: state.to_string(),
            format,
            saved_at_ms,
        };
        self.write(cwd, &bytes?, &copy)
            .context("keeping the conversation's copy")?;
        Ok(Saved::Copied)
    }

    fn write(&self, cwd: &Path, bytes: &[u8], copy: &Kept) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        self.replace(&self.files(cwd).0, bytes)?;
        self.write_about(cwd, copy)
    }

    fn write_about(&self, cwd: &Path, copy: &Kept) -> anyhow::Result<()> {
        self.replace(&self.files(cwd).1, &serde_json::to_vec(copy)?)
    }

    fn replace(&self, path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
        // Conversations can hold anything the agent read: this user's only.
        let mut new = tempfile::NamedTempFile::new_in(&self.dir)?;
        std::io::Write::write_all(&mut new, bytes)?;
        new.persist(path)?;
        Ok(())
    }

    /// Put the copy of the conversation in `cwd` back on its host, if the
    /// host lost it: it has none since `since`, when the task took the
    /// folder, or went back. Returns whether it was put back.
    pub async fn restore(
        &self,
        rt: &dyn Exec,
        relay: &str,
        format: SessionFormat,
        cwd: &Path,
        since: Option<SystemTime>,
    ) -> anyhow::Result<bool> {
        let since_ms = since.map_or(0, quark_relay::conversation::epoch_ms);
        let Some(copy) = self
            .copy_of(cwd)
            .filter(|c| c.format == format && c.saved_at_ms >= since_ms)
        else {
            return Ok(false);
        };
        let folder = cwd.to_string_lossy().into_owned();
        let behind = rt
            .run(&Cmd::sh(IS_BEHIND, [folder.clone(), BEHIND.to_string()]))
            .await?
            .check("looking whether the conversation went back")?
            .stdout_str()
            .trim()
            == "behind";
        if !behind && locate(rt, relay, format, cwd, since).await?.found {
            return Ok(false);
        }
        let bytes = std::fs::read(self.files(cwd).0)?;
        let there = upload(rt, &bytes).await?;
        let out = rt
            .run(
                &Cmd::sh(UNPACK, [folder, copy.log, BEHIND.to_string(), there])
                    .timeout(Duration::from_secs(60)),
            )
            .await?
            .check("putting the conversation back")?;
        Ok(out.stdout_str().trim() == "restored")
    }

    /// Drop copies older than [`KEEP`] of worktrees that are not in `kept`.
    pub fn sweep(&self, kept: &[PathBuf]) {
        let kept: std::collections::HashSet<PathBuf> = kept
            .iter()
            .flat_map(|cwd| {
                let (archive, about) = self.files(cwd);
                [archive, about, self.none_file(cwd)]
            })
            .collect();
        for file in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let old = file
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > KEEP));
            if old && !kept.contains(&file.path()) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

async fn download(rt: &dyn Exec, path: &str, size: usize) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(size);
    while bytes.len() < size {
        let piece = rt
            .run(&Cmd::sh(
                PIECE_OF,
                [path.to_string(), bytes.len().to_string(), PIECE.to_string()],
            ))
            .await?
            .check("copying the conversation")?
            .stdout;
        anyhow::ensure!(
            !piece.is_empty(),
            "copying the conversation: it was cut off"
        );
        bytes.extend(piece);
    }
    Ok(bytes)
}

/// `bytes` as a new private file on the host. Its path.
async fn upload(rt: &dyn Exec, bytes: &[u8]) -> anyhow::Result<String> {
    let path = rt
        .run(&Cmd::sh(
            r#"mkdir -p "$HOME/.quark" && mktemp "$HOME/.quark/.conversation.XXXXXX""#,
            Vec::<String>::new(),
        ))
        .await?
        .check("putting the conversation back")?
        .stdout_str()
        .trim()
        .to_string();
    for piece in bytes.chunks(PIECE) {
        let sent = rt
            .run(&Cmd::sh(r#"cat >> "$1""#, [path.clone()]).stdin(piece.to_vec()))
            .await
            .and_then(|o| o.check("putting the conversation back"));
        if let Err(e) = sent {
            let _ = rt.run(&Cmd::new(["rm", "-f", "--", path.as_str()])).await;
            return Err(e.into());
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker_hosts::tests::At;

    /// A relay that finds the newest Kiro log there, whatever folder it is asked about.
    fn relay(home: &Path) -> String {
        let path = home.join("relay");
        std::fs::write(
            &path,
            r#"#!/bin/sh
cat > /dev/null
p=$(ls -t "$HOME"/.kiro/sessions/h/*/messages.jsonl 2>/dev/null | head -1)
if [ -n "$p" ]; then echo "{\"found\":true,\"path\":\"$p\"}"; else echo '{"found":false}'; fi
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_conversation_lost_with_its_host_is_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let there = tmp.path().join("there");
        let cwd = there.join(".quark/work/p/t");
        let sess = there.join(".kiro/sessions/h/sess_1");
        let log = sess.join("messages.jsonl");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        std::fs::create_dir_all(&sess).unwrap();
        let relay = relay(&there);
        let rt = At(there.clone());
        let copies = Conversations::new(&tmp.path().join("core"), &HostId::from("m1"));
        let kiro = SessionFormat::Kiro;
        let save = || copies.save(&rt, kiro, &cwd, &log);
        let restore = |since| copies.restore(&rt, &relay, kiro, &cwd, since);

        let seen = SystemTime::now();
        copies.none_there(&cwd, seen).unwrap();
        assert!(copies.complete(&cwd, Some(seen)), "it had none to copy");
        assert!(!copies.complete(&cwd, Some(seen + Duration::from_millis(1))));

        std::fs::write(sess.join("session.json"), "{}").unwrap();
        std::fs::write(&log, "1\n").unwrap();
        assert!(!restore(None).await.unwrap(), "no copy yet");
        assert_eq!(save().await.unwrap(), Saved::Copied);
        let rested = SystemTime::now();
        assert!(
            !copies.complete(&cwd, Some(rested)),
            "copied before the turn ended"
        );
        assert!(!copies.complete(&cwd, None), "in a turn");
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(save().await.unwrap(), Saved::Same);
        assert!(copies.complete(&cwd, Some(rested)));
        // Copied while its last line was being written.
        std::fs::write(&log, "1\n2\n3").unwrap();
        assert_eq!(save().await.unwrap(), Saved::Copied);
        assert!(!restore(None).await.unwrap(), "the host still has it");

        // The host goes back to its snapshot, and its agent writes on there.
        let marker = cwd.join(".git").join(BEHIND);
        std::fs::write(&log, "1\nother\n").unwrap();
        std::fs::write(&marker, "").unwrap();
        assert_eq!(save().await.unwrap(), Saved::Behind);
        assert!(restore(None).await.unwrap());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "1\n2\n");
        assert!(!marker.exists());

        // Back, but only to after the copy: what is there is newer.
        std::fs::write(&log, "1\n2\n4\n").unwrap();
        std::fs::write(&marker, "").unwrap();
        assert!(!restore(None).await.unwrap());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "1\n2\n4\n");
        assert!(!marker.exists());

        // A fresh host under the same name: more than one piece of a link's frames.
        let long: String = (0..400_000)
            .map(|i: u64| {
                format!(
                    "{:x}{:x}\n",
                    i.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                    i.wrapping_mul(0xbf58_476d_1ce4_e5b9)
                )
            })
            .collect();
        std::fs::write(&log, &long).unwrap();
        assert_eq!(save().await.unwrap(), Saved::Copied);
        assert!(copies.files(&cwd).0.metadata().unwrap().len() > PIECE as u64);
        std::fs::remove_dir_all(there.join(".kiro")).unwrap();
        let later = SystemTime::now() + Duration::from_secs(60);
        assert!(
            !restore(Some(later)).await.unwrap(),
            "an earlier task's in the same folder"
        );
        assert!(restore(None).await.unwrap());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), long);
        assert!(sess.join("session.json").exists());

        // Back to when an earlier session was its newest: the copy is of a later one.
        let old = there.join(".kiro/sessions/h/sess_0");
        std::fs::create_dir_all(&old).unwrap();
        let old = old.join("messages.jsonl");
        std::fs::write(&old, "o\n").unwrap();
        std::fs::write(&marker, "").unwrap();
        let save_old = || copies.save(&rt, kiro, &cwd, &old);
        assert_eq!(save_old().await.unwrap(), Saved::Behind);
        // Once its worker starts on that one, it is the one to copy.
        starting(&rt, &cwd).await.unwrap();
        assert_eq!(save_old().await.unwrap(), Saved::Copied);

        // Nothing is left behind on the host.
        let left = std::fs::read_dir(there.join(".quark")).unwrap().count();
        assert_eq!(left, 1, "only work/");
        copies.sweep(&[]);
        assert!(copies.copy_of(&cwd).is_some(), "too new to drop");
    }

    #[test]
    fn a_copy_is_private_to_this_user() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let copies = Conversations::new(tmp.path(), &HostId::from("m1"));
        let kept = Kept {
            log: "/l".into(),
            state: "1".into(),
            format: SessionFormat::Kiro,
            saved_at_ms: 1,
        };
        copies.write(Path::new("/w"), b"x", &kept).unwrap();
        let mode = copies.files(Path::new("/w")).0.metadata().unwrap();
        assert_eq!(mode.permissions().mode() & 0o077, 0);
    }
}
