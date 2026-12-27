//! Reads the files workers publish, wherever their worktrees are.
//!
//! A worker's worktree is on this machine or on a worker host, whose disk
//! quarkd does not share: a file there is read over the host's link, with
//! the same checks [`crate::artifacts::read_inside`] makes here. A copy is
//! also kept as soon as the supervisor reads an `artifact` status line
//! ([`WorkerFiles::keep`]), since the worktree can be given back (and
//! ignored files with it) before the line is published.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use quark_core::{CoreError, HostId, Result};
use quark_runtime::{Cmd, Exec};
use sha2::{Digest, Sha256};

use crate::artifacts::{read_inside, MAX_BYTES};

/// How long a kept copy waits to be published.
const KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// Read at once from a worker host. A command's whole output travels in one
/// relay message, which is limited to 16 MB.
const CHUNK: usize = 4 * 1024 * 1024;

/// Finds file `$2` (relative, or absolute inside) in worktree `$1`. Prints
/// `ok <bytes>` and the file's real path on the next line, or what is wrong.
const FIND: &str = r#"root=$(cd -P "$1" 2>/dev/null && pwd -P) || { echo gone; exit 0; }
case "$2" in /*) p=$2 ;; *) p=$root/$2 ;; esac
real=$(realpath "$p" 2>/dev/null) && [ -e "$real" ] || { echo missing; exit 0; }
case "$real" in "$root"/*) ;; *) echo outside; exit 0 ;; esac
[ -f "$real" ] || { echo notfile; exit 0; }
n=$(wc -c < "$real") || { echo unreadable; exit 0; }
printf 'ok %s\n%s\n' "$((n))" "$real""#;

/// Prints up to `$3` bytes of `$1` from byte `$2`.
const READ: &str = r#"tail -c +"$(($2 + 1))" "$1" | head -c "$3""#;

/// Runs commands on a worker host while it is connected.
pub type HostExec = Arc<dyn Fn(&HostId) -> Option<Arc<dyn Exec>> + Send + Sync>;

/// Where workers' files are read from.
#[derive(Clone, Default)]
pub struct WorkerFiles {
    hosts: Option<HostExec>,
    kept: Option<PathBuf>,
}

impl WorkerFiles {
    /// Reads files on worker hosts through `hosts`.
    pub fn with_hosts(mut self, hosts: HostExec) -> Self {
        self.hosts = Some(hosts);
        self
    }

    /// Keeps copies of announced files in `dir`.
    pub fn with_kept(mut self, dir: impl Into<PathBuf>) -> Self {
        self.kept = Some(dir.into());
        self
    }

    /// The name and bytes of `path` in `worktree` on `host` (`None` for
    /// this machine). [`CoreError::Backend`] when the host could not be
    /// asked, which may pass; any other error is about the file.
    pub async fn read(
        &self,
        host: Option<&HostId>,
        worktree: &Path,
        path: &str,
    ) -> Result<(String, Vec<u8>)> {
        match host {
            None => {
                let (root, path) = (worktree.to_path_buf(), path.to_string());
                Ok(blocking(move || read_inside(&root, &path)).await??)
            }
            Some(h) => {
                let exec = self.hosts.as_ref().and_then(|f| f(h)).ok_or_else(|| {
                    CoreError::Backend(format!("worker host {h} is not connected"))
                })?;
                read_on_host(exec.as_ref(), worktree, path).await
            }
        }
    }

    /// Copies `path` out of `worktree` for `task` (the engine's id), to be
    /// published later. An earlier copy of the same path is replaced, or
    /// dropped when the file cannot be read now.
    pub async fn keep(
        &self,
        project: &str,
        task: &str,
        host: Option<&HostId>,
        worktree: &Path,
        path: &str,
    ) -> Result<()> {
        let Some(dir) = self.kept.clone() else {
            return Ok(());
        };
        let slot = dir.join(slot(project, task, path));
        let old = slot.clone();
        blocking(move || {
            prune(&dir);
            let _ = std::fs::remove_dir_all(old);
        })
        .await?;
        let (name, body) = self.read(host, worktree, path).await?;
        blocking(move || store(&slot, &name, &body))
            .await?
            .map_err(|e| CoreError::Backend(format!("keeping {path}: {e}")))
    }

    /// The copy [`WorkerFiles::keep`] made, if there is one.
    pub async fn kept(&self, project: &str, task: &str, path: &str) -> Option<(String, Vec<u8>)> {
        let slot = self.kept.as_ref()?.join(slot(project, task, path));
        blocking(move || {
            let file = std::fs::read_dir(slot).ok()?.flatten().next()?;
            let name = file.file_name().into_string().ok()?;
            Some((name, std::fs::read(file.path()).ok()?))
        })
        .await
        .ok()?
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CoreError::Backend(e.to_string()))
}

fn slot(project: &str, task: &str, path: &str) -> String {
    let mut h = Sha256::new();
    for part in [project, task, path.trim()] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes the copy whole or not at all: a reader never sees part of it.
fn store(slot: &Path, name: &str, body: &[u8]) -> std::io::Result<()> {
    let part = slot.with_extension("part");
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(&part)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::write(part.join(name), body)?;
    std::fs::rename(&part, slot)
}

fn prune(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|d| d > KEPT_FOR));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// [`read_inside`] on a worker host.
async fn read_on_host(exec: &dyn Exec, root: &Path, path: &str) -> Result<(String, Vec<u8>)> {
    let path = path.trim();
    if path.is_empty() {
        return Err(CoreError::Invalid("`path` is required".into()));
    }
    let what = format!("reading {path} on the worker host");
    let out = exec
        .run(&Cmd::sh(
            FIND,
            [root.to_string_lossy().into_owned(), path.to_string()],
        ))
        .await?
        .check(&what)?;
    let text = String::from_utf8(out.stdout)
        .map_err(|_| CoreError::Invalid(format!("{path}: its real path is not UTF-8")))?;
    let (first, rest) = text.split_once('\n').unwrap_or((text.as_str(), ""));
    let size = match first {
        "gone" => {
            return Err(CoreError::Invalid(format!(
                "your working directory ({}) is not on the worker host any more",
                root.display()
            )))
        }
        "missing" => return Err(CoreError::Invalid(format!("{path}: no such file"))),
        "outside" => {
            return Err(CoreError::Invalid(format!(
                "{path} is outside your working directory ({})",
                root.display()
            )))
        }
        "notfile" => return Err(CoreError::Invalid(format!("{path} is not a file"))),
        "unreadable" => return Err(CoreError::Invalid(format!("{path} cannot be read"))),
        other => other
            .strip_prefix("ok ")
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| CoreError::Backend(format!("{what}: unexpected output")))?,
    };
    if size > MAX_BYTES {
        return Err(CoreError::Invalid(format!(
            "{path} is larger than {} MB",
            MAX_BYTES / (1024 * 1024)
        )));
    }
    let real = rest.strip_suffix('\n').unwrap_or(rest);
    let mut body = Vec::with_capacity(size);
    while body.len() < size {
        let want = CHUNK.min(size - body.len());
        let args = [real.to_string(), body.len().to_string(), want.to_string()];
        let got = exec.run(&Cmd::sh(READ, args)).await?.check(&what)?.stdout;
        if got.is_empty() {
            return Err(CoreError::Backend(format!(
                "{what}: the file changed while it was read"
            )));
        }
        body.extend_from_slice(&got);
    }
    let name = real.rsplit('/').next().unwrap_or("file").to_string();
    Ok((name, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_runtime::LocalRuntime;

    #[tokio::test]
    async fn reads_only_inside_the_worktree_on_a_host() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir_all(root.join("out dir")).unwrap();
        std::fs::write(root.join("out dir/plan $1.md"), "# Plan\n").unwrap();
        std::fs::write(root.join("empty"), "").unwrap();
        std::fs::write(dir.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), root.join("link")).unwrap();
        // Larger than one read, and not text.
        let big: Vec<u8> = (0..CHUNK + 12345).map(|i| (i % 251) as u8).collect();
        std::fs::write(root.join("big.bin"), &big).unwrap();
        let rt = LocalRuntime::new("m1".into());
        let read = |p: String| {
            let (rt, root) = (&rt, &root);
            async move { read_on_host(rt, root, &p).await }
        };

        let (name, body) = read("out dir/plan $1.md".into()).await.unwrap();
        assert_eq!(
            (name.as_str(), body.as_slice()),
            ("plan $1.md", &b"# Plan\n"[..])
        );
        let absolute = root.join("big.bin").to_string_lossy().into_owned();
        assert!(read(absolute).await.unwrap().1 == big);
        assert_eq!(read("empty".into()).await.unwrap().1, b"");

        let secret = dir.path().join("secret").to_string_lossy().into_owned();
        for (path, why) in [
            ("../secret", "outside"),
            (secret.as_str(), "outside"),
            ("link", "outside"),
            ("nope.md", "no such file"),
            ("out dir", "not a file"),
            (" ", "required"),
        ] {
            let e = read(path.to_string()).await.unwrap_err();
            assert!(matches!(e, CoreError::Invalid(_)), "{path}: {e}");
            assert!(e.to_string().contains(why), "{path}: {e}");
        }
        let f = std::fs::File::create(root.join("huge")).unwrap();
        f.set_len(MAX_BYTES as u64 + 1).unwrap();
        let e = read("huge".into()).await.unwrap_err();
        assert!(e.to_string().contains("larger than 25 MB"), "{e}");
        let e = read_on_host(&rt, &dir.path().join("gone"), "a").await;
        assert!(e.unwrap_err().to_string().contains("any more"));
    }

    #[tokio::test]
    async fn a_kept_copy_outlives_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("plan.md"), "one").unwrap();
        let files = WorkerFiles::default().with_kept(dir.path().join("kept"));
        files.keep("p", "t", None, &root, "plan.md").await.unwrap();
        std::fs::write(root.join("plan.md"), "two").unwrap();
        files.keep("p", "t", None, &root, "plan.md").await.unwrap();
        std::fs::remove_file(root.join("plan.md")).unwrap();
        let (name, body) = files.kept("p", "t", "plan.md").await.unwrap();
        assert_eq!((name.as_str(), body.as_slice()), ("plan.md", &b"two"[..]));
        assert!(files.kept("p", "other", "plan.md").await.is_none());
        // A line whose file is not there never gets an earlier line's copy.
        let again = files.keep("p", "t", None, &root, "plan.md").await;
        assert!(again.is_err());
        assert!(files.kept("p", "t", "plan.md").await.is_none());
    }
}
