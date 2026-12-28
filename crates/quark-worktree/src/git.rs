//! Thin async wrapper over the `git` command line.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;

use quark_core::{CoreError, Result};
use std::time::Duration;

use tokio::process::Command;

/// Output of one git command.
pub(crate) struct Out {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run `git -C <dir> <args>` with no prompts and no pager.
pub(crate) async fn run<I, S>(dir: &Path, args: I) -> Result<Out>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_env(dir, args, &[]).await
}

/// Run `git -C <dir> <args>` with extra environment, e.g. `GIT_INDEX_FILE`
/// pointing at a throwaway index so a trial merge touches neither the
/// checkout's index nor its working tree.
pub(crate) async fn run_env<I, S>(dir: &Path, args: I, env: &[(&str, String)]) -> Result<Out>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let raw = run_raw(dir, args, env).await?;
    Ok(Out {
        ok: raw.code == Some(0),
        code: raw.code,
        stdout: String::from_utf8_lossy(&raw.stdout).into_owned(),
        stderr: raw.stderr,
    })
}

/// Output of one git command, stdout kept as bytes (for file contents).
pub(crate) struct RawOut {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Like [`run_env`], but with byte stdout: blob contents, merged text and
/// NUL-separated listings must not go through a lossy string conversion.
pub(crate) async fn run_env_bytes<I, S>(
    dir: &Path,
    args: I,
    env: &[(&str, String)],
) -> Result<RawOut>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_raw(dir, args, env).await
}

async fn run_raw<I, S>(dir: &Path, args: I, env: &[(&str, String)]) -> Result<RawOut>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new("git");
    // A timed-out git must die with the timeout: left running it
    // holds `index.lock` and the retry fails on it.
    cmd.kill_on_drop(true);
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v.clone());
    }
    // Bounded: a hung git must fail the step, not hold its caller.
    // Worktree steps here are status, branch and add, normally seconds.
    let out = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| CoreError::Backend("running git: timed out after 120s".into()))?
        .map_err(|e| CoreError::Backend(format!("running git: {e}")))?;
    Ok(RawOut {
        code: out.status.code(),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

/// Trimmed stdout of a git command that must succeed.
pub(crate) async fn read<I, S>(dir: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<S> = args.into_iter().collect();
    let shown = args
        .iter()
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let out = run(dir, args).await?;
    if !out.ok {
        return Err(CoreError::Backend(format!(
            "git {shown} in {} failed: {}",
            dir.display(),
            out.stderr
        )));
    }
    Ok(out.stdout.trim().to_string())
}

/// Trimmed stdout of a git command, or `None` when it fails.
pub(crate) async fn try_read<I, S>(dir: &Path, args: I) -> Result<Option<String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let out = run(dir, args).await?;
    Ok(out.ok.then(|| out.stdout.trim().to_string()))
}
