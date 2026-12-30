//! Work-in-progress checkpoints: each worker's worktree, committed or not,
//! goes to its origin as `refs/quark/wip/<task>`, at the end of each of its
//! turns and at least every few minutes while it works.
//!
//! A worker host can be lost with everything on it: a Quark Cluster's
//! sandbox keeps its files in memory until it sleeps, so a crash takes all
//! work since. A checkpoint bounds that loss to [`EVERY`]. It is a commit
//! on top of the worktree's `HEAD` holding every tracked and untracked file
//! `.gitignore` doesn't exclude, made with a scratch index so the worker's
//! own index, branch and stash are never touched. Hidden refs don't show as
//! branches on GitHub. A checkpoint that would match the last one pushed is
//! skipped.
//!
//! A checkpoint never overwrites one this worktree doesn't know: a host
//! brought back from an older snapshot would otherwise replace newer work
//! with older. The other one is kept under [`KEPT_REFS`] first.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context as _;
use futures_util::StreamExt;
use quark_core::{HostId, TaskId};
use quark_harness::ManifestRegistry;
use quark_runtime::{Cmd, Exec, KEPT_REFS, TREE_FN, WENT_BACK};
use quark_supervisor::HostWorktree;

use crate::conversations::{self, Conversations, Saved};

/// Longest a working worker goes without a checkpoint.
pub const EVERY: Duration = Duration::from_secs(5 * 60);
/// How soon one that failed is tried again.
pub const RETRY: Duration = Duration::from_secs(60);
/// How soon after its host connects a worktree is first checkpointed.
const FIRST: Duration = Duration::from_secs(30);
/// How often [`Checkpoints::keep`] looks for what is due.
/// Between a turn's end and its checkpoint a crash still loses the turn.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// Checkpoints made at once on one host.
const AT_ONCE: usize = 2;

/// The ref a task's checkpoint is pushed to on its origin.
pub fn wip_ref(task: &TaskId) -> String {
    format!("refs/quark/wip/{task}")
}

/// `$1` the worktree, `$2` the task, `$3` [`KEPT_REFS`], `$4` [`WENT_BACK`].
/// Prints `pushed <sha>`, `same`, `none`, `missing`, or for a worktree that
/// went back `behind` (as last checkpointed) or `alone` (not so), after
/// `kept <sha>` when origin had a checkpoint this worktree doesn't know.
const SCRIPT: &str = r#"set -e
[ -d "$1" ] || { echo missing; exit 0; }
cd "$1"
git rev-parse -q --verify HEAD >/dev/null || { echo none; exit 0; }
git remote get-url origin >/dev/null 2>&1 || { echo none; exit 0; }
back=
[ ! -f "$(git rev-parse --git-dir)/$4" ] || back=1
ref="refs/quark/wip/$2"
mine="refs/quark/wip-pushed/$2"
tree=$(quark_tree)
head=$(git rev-parse HEAD)
if [ "$(git rev-parse -q --verify "$mine^{tree}" 2>/dev/null)" = "$tree" ] &&
   [ "$(git rev-parse -q --verify "$mine^1" 2>/dev/null)" = "$head" ]; then
  [ -z "$back" ] || { echo behind; exit 0; }
  echo same; exit 0
fi
[ -z "$back" ] || { echo alone; exit 0; }
c=$(quark_commit "$tree" "$2")
last=$(git rev-parse -q --verify "$mine" 2>/dev/null || true)
if ! said=$(git push -q --no-verify --force-with-lease="$ref:$last" origin "$c:$ref" 2>&1); then
  theirs=$(git ls-remote origin "$ref")
  theirs=$(printf %s "$theirs" | cut -f1)
  [ "$theirs" != "$last" ] || { printf '%s\n' "$said" >&2; exit 1; }
  if [ -n "$theirs" ]; then
    git fetch -q origin "$ref"
    git push -q --no-verify origin "$theirs:$3/$2/$theirs"
    echo "kept $theirs"
  fi
  git push -q --no-verify --force-with-lease="$ref:$theirs" origin "$c:$ref"
fi
git update-ref "$mine" "$c"
echo "pushed $c""#;

/// What one checkpoint did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Pushed; `kept` is the checkpoint it would have overwritten, which
    /// this worktree didn't know and which is now under [`KEPT_REFS`].
    Pushed {
        commit: String,
        kept: Option<String>,
    },
    /// Nothing changed since the last one.
    Same,
    /// No commit or no origin to checkpoint to.
    Nothing,
    /// The worktree is not on the host (lost with it): the task's last
    /// checkpoint on origin stays as it is, for recovery to restore.
    Missing,
    /// The worktree went back to an earlier snapshot with its host and has
    /// not been brought up to its checkpoint yet. `saved`: it holds nothing
    /// but what it last checkpointed.
    Behind { saved: bool },
}

/// Checkpoint one worktree.
pub async fn checkpoint(
    rt: &dyn Exec,
    path: &std::path::Path,
    task: &TaskId,
) -> anyhow::Result<Outcome> {
    let out = rt
        .run(
            &Cmd::sh(
                &format!("{TREE_FN}{SCRIPT}"),
                [
                    path.display().to_string(),
                    task.to_string(),
                    KEPT_REFS.to_string(),
                    WENT_BACK.to_string(),
                ],
            )
            .timeout(Duration::from_secs(120)),
        )
        .await?
        .check("checkpointing the worktree")?;
    let text = out.stdout_str();
    let said = |what: &str| {
        text.lines()
            .filter_map(|l| l.trim().split_once(' '))
            .find(|(w, _)| *w == what)
            .map(|(_, sha)| sha.to_string())
    };
    Ok(match text.lines().last().unwrap_or("").trim() {
        "same" => Outcome::Same,
        "missing" => Outcome::Missing,
        "behind" => Outcome::Behind { saved: true },
        "alone" => Outcome::Behind { saved: false },
        _ => match said("pushed") {
            Some(commit) => Outcome::Pushed {
                commit,
                kept: said("kept"),
            },
            None => Outcome::Nothing,
        },
    })
}

/// A worker's work that could not be checkpointed.
#[derive(Debug, Clone)]
pub struct Unsaved {
    pub since: time::OffsetDateTime,
    pub error: String,
}

/// The last checkpoint tried of one worktree.
struct Tried {
    at: Instant,
    /// The same moment, to compare with when the worker's turn ended.
    when: SystemTime,
    failed: bool,
}

/// When each worker's work on one host was last all on its origin, kept in
/// quarkd's home: what tells whether the host can be replaced while it can't
/// be reached.
#[derive(Debug, Default)]
pub struct SavedAt {
    file: PathBuf,
    at_ms: Mutex<BTreeMap<TaskId, u64>>,
}

impl SavedAt {
    pub fn open(home: &std::path::Path, host: &HostId) -> Self {
        let host = host.as_str().replace(['/', '\\'], "_");
        let file = home.join("worker-hosts").join(format!("{host}.saved.json"));
        // Unreadable: nothing counts as saved until it is again.
        let at_ms = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { file, at_ms }
    }

    /// Those of `on` whose work may be on the host alone: not saved, or it
    /// worked since.
    pub fn missing(&self, on: &[HostWorktree]) -> Vec<TaskId> {
        let at_ms = self.at_ms.lock().unwrap();
        let ms = quark_relay::conversation::epoch_ms;
        on.iter()
            .filter(|w| match at_ms.get(&w.task) {
                None => true,
                Some(at) => w.rested_at.is_some_and(|r| ms(r) > *at),
            })
            .map(|w| w.task.clone())
            .collect()
    }

    /// When the task's work was last saved.
    pub fn of(&self, task: &TaskId) -> Option<SystemTime> {
        let ms = *self.at_ms.lock().unwrap().get(task)?;
        Some(SystemTime::UNIX_EPOCH + Duration::from_millis(ms))
    }

    fn set(&self, task: &TaskId, at: Option<SystemTime>) {
        let mut at_ms = self.at_ms.lock().unwrap();
        match at {
            Some(at) => at_ms.insert(task.clone(), quark_relay::conversation::epoch_ms(at)),
            None => at_ms.remove(task),
        };
    }

    /// Write it down, of the workers `on` the host alone.
    fn write(&self, on: &[HostWorktree]) -> anyhow::Result<()> {
        let mut at_ms = self.at_ms.lock().unwrap();
        at_ms.retain(|t, _| on.iter().any(|w| w.task == *t));
        let dir = self.file.parent().context("no home")?;
        std::fs::create_dir_all(dir)?;
        let mut new = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut new, &*at_ms)?;
        new.persist(&self.file)?;
        Ok(())
    }
}

/// One host's checkpoints while it is connected.
pub struct Checkpoints {
    started: Instant,
    /// The same moment, to compare with when a worker's turn ended.
    started_when: SystemTime,
    tried: Mutex<HashMap<TaskId, Tried>>,
    /// Told to checkpoint everyone now.
    now: tokio::sync::Notify,
    /// Where workers' conversations are copied to, and the relay on the host
    /// that finds them.
    conversations: Option<(Conversations, String)>,
    saved_at: Option<SavedAt>,
}

impl Default for Checkpoints {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            started_when: SystemTime::now(),
            tried: Mutex::default(),
            now: tokio::sync::Notify::new(),
            conversations: None,
            saved_at: None,
        }
    }
}

impl Checkpoints {
    /// Copy each worker's conversation too, found by the host's `relay`.
    pub fn with_conversations(self, to: Conversations, relay: String) -> Self {
        Self {
            conversations: Some((to, relay)),
            ..self
        }
    }

    /// Write down in `to` what was saved.
    pub fn with_saved_at(self, to: SavedAt) -> Self {
        Self {
            saved_at: Some(to),
            ..self
        }
    }

    /// Whether `w` is to be checkpointed at `now`: soon after its host
    /// connected, soon after one failed, at the end of its turn, and every
    /// [`EVERY`] whatever it does.
    fn due(&self, w: &HostWorktree, now: Instant) -> bool {
        let rested_since = |t: SystemTime| w.rested_at.is_some_and(|r| r > t);
        match self.tried.lock().unwrap().get(&w.task) {
            None => now.duration_since(self.started) >= FIRST || rested_since(self.started_when),
            Some(t) if t.failed => now.duration_since(t.at) >= RETRY,
            Some(t) => now.duration_since(t.at) >= EVERY || rested_since(t.when),
        }
    }

    /// Checkpoint every worker on the host now, in case it is lost.
    pub fn hurry(&self) {
        self.now.notify_one();
    }

    /// Checkpoint `worktrees`, a few at once; failures are logged and kept
    /// in `unsaved`.
    pub async fn save(
        &self,
        rt: &dyn Exec,
        host: &HostId,
        worktrees: Vec<HostWorktree>,
        unsaved: &Mutex<BTreeMap<TaskId, Unsaved>>,
    ) {
        futures_util::stream::iter(worktrees)
            .for_each_concurrent(AT_ONCE, |w| async move {
                let (at, when) = (Instant::now(), SystemTime::now());
                // First: it needs only the host's link, while a push can wait on origin.
                if let Some((to, relay)) = &self.conversations {
                    copy_conversation(to, rt, relay, host, &w).await;
                }
                let saved = save_one(rt, host, &w.task, w.path).await;
                let failed = saved.is_err();
                if let Some(s) = &self.saved_at {
                    s.set(&w.task, matches!(saved, Ok(true)).then_some(when));
                }
                self.tried
                    .lock()
                    .unwrap()
                    .insert(w.task.clone(), Tried { at, when, failed });
                let mut unsaved = unsaved.lock().unwrap();
                match saved {
                    Err(error) => {
                        unsaved
                            .entry(w.task)
                            .or_insert_with(|| Unsaved {
                                since: time::OffsetDateTime::now_utc(),
                                error: String::new(),
                            })
                            .error = error;
                    }
                    Ok(_) => {
                        unsaved.remove(&w.task);
                    }
                }
            })
            .await;
    }

    /// Write down when the workers `on` the host were last saved.
    pub fn write_saved_at(&self, host: &HostId, on: &[HostWorktree]) {
        if let Some(Err(e)) = self.saved_at.as_ref().map(|s| s.write(on)) {
            tracing::warn!(host = %host, error = %format!("{e:#}"), "could not write down which workers' work is saved");
        }
    }

    /// Keep the workers `on` the host checkpointed, until dropped.
    pub async fn keep(
        &self,
        rt: &dyn Exec,
        host: &HostId,
        on: impl Fn() -> Vec<HostWorktree>,
        unsaved: &Mutex<BTreeMap<TaskId, Unsaved>>,
    ) {
        let mut swept = false;
        loop {
            let all = tokio::select! {
                _ = self.now.notified() => true,
                _ = tokio::time::sleep(LOOK_EVERY) => false,
            };
            let now = Instant::now();
            let mut worktrees = on();
            if let Some((to, _)) = self.conversations.as_ref().filter(|_| !swept) {
                // Once a connection is enough for copies kept for days.
                to.sweep(&worktrees.iter().map(|w| w.path.clone()).collect::<Vec<_>>());
                swept = true;
            }
            worktrees.retain(|w| all || self.due(w, now));
            if worktrees.is_empty() {
                continue;
            }
            self.save(rt, host, worktrees, unsaved).await;
            self.write_saved_at(host, &on());
        }
    }
}

/// Copy the conversation of the worker in `w` off its host. A failure is
/// logged; the next checkpoint tries again.
async fn copy_conversation(
    to: &Conversations,
    rt: &dyn Exec,
    relay: &str,
    host: &HostId,
    w: &HostWorktree,
) {
    let format = ManifestRegistry::builtin()
        .resolve(&w.harness)
        .and_then(|m| crate::native::manifest_format(m));
    let Some(format) = format else {
        return;
    };
    let saved = async {
        let at = SystemTime::now();
        let find = |since| conversations::locate(rt, relay, format, &w.path, since);
        if let Some(log) = find(w.taken_at).await?.path {
            return to.save(rt, format, &w.path, &log).await;
        }
        // One from before the task took the worktree may be its own: it takes it again when its
        // host went back.
        if !find(None).await?.found {
            to.none_there(&w.path, at)?;
        }
        Ok(Saved::Nothing)
    }
    .await;
    match saved {
        Ok(Saved::TooBig) => {
            tracing::warn!(host = %host, task = %w.task, "the worker's conversation is too big to copy off its host")
        }
        Ok(saved) => {
            tracing::debug!(host = %host, task = %w.task, ?saved, "copied the worker's conversation")
        }
        Err(e) => {
            tracing::warn!(host = %host, task = %w.task, error = %format!("{e:#}"), "could not copy the worker's conversation off its host")
        }
    }
}

/// Checkpoint one worktree and log it. Whether its work is on its origin now, or
/// the error.
async fn save_one(
    rt: &dyn Exec,
    host: &HostId,
    task: &TaskId,
    path: PathBuf,
) -> Result<bool, String> {
    match checkpoint(rt, &path, task).await {
        Ok(Outcome::Pushed { commit, kept }) => {
            tracing::info!(host = %host, task = %task, commit = %commit, "checkpointed the worker's work");
            if let Some(kept) = kept {
                tracing::warn!(host = %host, task = %task, kept = %kept, "origin had a checkpoint this worktree did not know; kept it under {KEPT_REFS}/{task}");
            }
            Ok(true)
        }
        Ok(o @ (Outcome::Missing | Outcome::Behind { .. })) => {
            tracing::info!(host = %host, task = %task, path = %path.display(), outcome = ?o, "the worker's worktree is not up to its checkpoint; it is restored when next taken");
            // Work in it since its last checkpoint is on the host alone until it is taken again.
            Ok(o != Outcome::Behind { saved: false })
        }
        Ok(o) => {
            tracing::debug!(host = %host, task = %task, outcome = ?o, "nothing new to checkpoint");
            Ok(o != Outcome::Nothing)
        }
        Err(e) => {
            let e = format!("{e:#}");
            tracing::warn!(host = %host, task = %task, error = %e, "could not checkpoint the worker's work");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_runtime::LocalRuntime;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn pushes_uncommitted_work_to_a_hidden_ref_without_touching_the_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let wt = tmp.path().join("wt");
        git(
            tmp.path(),
            &["init", "-q", "--bare", origin.to_str().unwrap()],
        );
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                wt.to_str().unwrap(),
            ],
        );
        git(&wt, &["config", "user.email", "dev@example.com"]);
        git(&wt, &["config", "user.name", "Dev"]);
        std::fs::write(wt.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(wt.join("a.txt"), "one\n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-qm", "first"]);
        // Work in progress: a change, a new file, something staged, and build output.
        std::fs::write(wt.join("a.txt"), "two\n").unwrap();
        std::fs::write(wt.join("new.txt"), "new\n").unwrap();
        std::fs::create_dir(wt.join("target")).unwrap();
        std::fs::write(wt.join("target/big.bin"), "x").unwrap();
        std::fs::write(wt.join("staged.txt"), "s\n").unwrap();
        git(&wt, &["add", "staged.txt"]);
        let status = git(&wt, &["status", "--porcelain"]);

        let rt = LocalRuntime::new("local".into());
        let task: TaskId = "t-1".into();
        let Outcome::Pushed {
            commit: sha,
            kept: None,
        } = checkpoint(&rt, &wt, &task).await.unwrap()
        else {
            panic!("expected a push")
        };
        assert_eq!(git(&origin, &["rev-parse", "refs/quark/wip/t-1"]), sha);
        assert_eq!(git(&origin, &["show", &format!("{sha}:a.txt")]), "two");
        assert_eq!(git(&origin, &["show", &format!("{sha}:new.txt")]), "new");
        assert!(git(&origin, &["ls-tree", "-r", "--name-only", &sha])
            .lines()
            .all(|l| !l.starts_with("target/")));
        // Its parent is the worker's HEAD, and the worker's index and files are as they were.
        assert_eq!(
            git(&origin, &["rev-parse", &format!("{sha}^")]),
            git(&wt, &["rev-parse", "HEAD"])
        );
        assert_eq!(git(&wt, &["status", "--porcelain"]), status);
        assert_eq!(
            git(&wt, &["branch", "--format=%(refname:short)"])
                .lines()
                .count(),
            1
        );

        // Nothing new: nothing pushed. A change: a new checkpoint.
        assert_eq!(checkpoint(&rt, &wt, &task).await.unwrap(), Outcome::Same);
        std::fs::write(wt.join("new.txt"), "newer\n").unwrap();
        assert!(matches!(
            checkpoint(&rt, &wt, &task).await.unwrap(),
            Outcome::Pushed { kept: None, .. }
        ));

        // A worktree lost with its host leaves its checkpoint alone.
        let pushed = git(&origin, &["rev-parse", "refs/quark/wip/t-1"]);
        let gone = tmp.path().join("gone");
        assert_eq!(
            checkpoint(&rt, &gone, &task).await.unwrap(),
            Outcome::Missing
        );
        assert_eq!(git(&origin, &["rev-parse", "refs/quark/wip/t-1"]), pushed);

        // Taken back to before the last checkpoint: the newer one is never lost.
        git(&wt, &["update-ref", "refs/quark/wip-pushed/t-1", &sha]);
        std::fs::write(wt.join("new.txt"), "older\n").unwrap();
        let Outcome::Pushed { commit, kept } = checkpoint(&rt, &wt, &task).await.unwrap() else {
            panic!("expected a push")
        };
        assert_eq!(kept.as_deref(), Some(pushed.as_str()));
        assert_eq!(git(&origin, &["rev-parse", "refs/quark/wip/t-1"]), commit);
        assert_eq!(
            git(
                &origin,
                &["show", &format!("{KEPT_REFS}/t-1/{pushed}:new.txt")]
            ),
            "newer"
        );

        // One known to be behind waits to be restored. Work of its own in it is on the host alone meanwhile,
        // so the host is kept for it.
        std::fs::write(wt.join(".git").join(WENT_BACK), "").unwrap();
        let pushed = git(&origin, &["rev-parse", "refs/quark/wip/t-1"]);
        let behind = |saved| Outcome::Behind { saved };
        let host = HostId::from("m1");
        assert_eq!(checkpoint(&rt, &wt, &task).await.unwrap(), behind(true));
        assert_eq!(save_one(&rt, &host, &task, wt.clone()).await, Ok(true));
        std::fs::write(wt.join("new.txt"), "x\n").unwrap();
        assert_eq!(checkpoint(&rt, &wt, &task).await.unwrap(), behind(false));
        assert_eq!(save_one(&rt, &host, &task, wt.clone()).await, Ok(false));
        assert_eq!(git(&origin, &["rev-parse", "refs/quark/wip/t-1"]), pushed);
        std::fs::remove_file(wt.join(".git").join(WENT_BACK)).unwrap();

        // Origin out of reach is an error, and shows as unsaved work until it is back.
        let (host, unsaved) = (HostId::from("m1"), Mutex::default());
        let home = tmp.path().join("home");
        let saver = Checkpoints::default().with_saved_at(SavedAt::open(&home, &host));
        let missing = |on: &[HostWorktree]| SavedAt::open(&home, &host).missing(on);
        let on = || {
            vec![HostWorktree {
                task: task.clone(),
                path: wt.clone(),
                rested_at: None,
                harness: "claude".into(),
                taken_at: None,
            }]
        };
        let away = tmp.path().join("away.git");
        std::fs::rename(&origin, &away).unwrap();
        saver.save(&rt, &host, on(), &unsaved).await;
        assert!(unsaved.lock().unwrap().contains_key(&task));
        std::fs::rename(&away, &origin).unwrap();
        assert_eq!(missing(&on()), std::slice::from_ref(&task), "never saved");
        saver.save(&rt, &host, on(), &unsaved).await;
        assert!(unsaved.lock().unwrap().is_empty());
        // Written down for a quarkd that starts while the host is away.
        saver.write_saved_at(&host, &on());
        assert!(missing(&on()).is_empty());
        let mut worked = on();
        worked[0].rested_at = Some(SystemTime::now() + RETRY);
        assert_eq!(missing(&worked), std::slice::from_ref(&task));
        // No longer saved once a checkpoint fails.
        std::fs::write(wt.join("new.txt"), "newest\n").unwrap();
        std::fs::rename(&origin, &away).unwrap();
        saver.save(&rt, &host, on(), &unsaved).await;
        saver.write_saved_at(&host, &on());
        assert_eq!(missing(&on()), std::slice::from_ref(&task));
    }

    #[test]
    fn a_checkpoint_is_due_when_a_turn_ends_and_soon_after_one_failed() {
        let c = Checkpoints::default();
        let (t0, when) = (c.started, SystemTime::now());
        let w = |rested_at| HostWorktree {
            task: "t-1".into(),
            path: "/w".into(),
            rested_at,
            harness: "claude".into(),
            taken_at: None,
        };
        assert!(!c.due(&w(None), t0));
        assert!(c.due(&w(None), t0 + FIRST));
        assert!(!c.due(&w(Some(c.started_when - RETRY)), t0));
        assert!(
            c.due(&w(Some(c.started_when + RETRY)), t0),
            "its first turn since the host connected ended"
        );
        let tried = |failed| {
            c.tried.lock().unwrap().insert(
                "t-1".into(),
                Tried {
                    at: t0,
                    when,
                    failed,
                },
            );
        };
        tried(false);
        let soon = t0 + Duration::from_secs(10);
        assert!(!c.due(&w(None), soon), "still in its turn");
        assert!(!c.due(&w(Some(when - RETRY)), soon), "saved since");
        assert!(c.due(&w(Some(when + RETRY)), soon), "its turn ended");
        assert!(c.due(&w(None), t0 + EVERY));
        tried(true);
        assert!(!c.due(&w(Some(when + RETRY)), soon));
        assert!(c.due(&w(None), t0 + RETRY));
    }
}
