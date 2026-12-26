//! `git` through Quark's `git` script reads the credential helpers of
//! the repository git will really use — `git -C <repo>`, `--git-dir` and
//! `GIT_DIR` included — not of the directory it was started in. Real
//! quarkd, real git, fake helpers: never the person's config or keyring.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command as SyncCommand, Stdio};
use std::time::Duration;

use tokio::process::Command;

fn quarkd() -> &'static str {
    env!("CARGO_BIN_EXE_quarkd")
}

fn write_exe(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A machine: a global `gh` helper, a fake `gh` behind it, and a
/// repository whose own helper says `repo`. Started elsewhere, a git
/// that picks the global helper up answers `gh-helper`.
struct Machine {
    dir: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let gh = root.join("bin/gh");
        write_exe(
            &gh,
            "#!/bin/sh\ncat >/dev/null\necho username=gh-helper\necho password=gh-helper\n",
        );
        // What `gh auth setup-git` writes.
        std::fs::write(
            root.join(".gitconfig"),
            format!(
                "[credential \"https://github.com\"]\n\thelper =\n\thelper = !{} auth git-credential\n",
                gh.display()
            ),
        )
        .unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        SyncCommand::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        let own = root.join("own-helper");
        write_exe(
            &own,
            "#!/bin/sh\ncat >/dev/null\necho username=repo-override\necho password=repo-override\n",
        );
        std::fs::write(
            repo.join(".git/config"),
            format!("[credential]\n\thelper =\n\thelper = !{}\n", own.display()),
        )
        .unwrap();
        quark_gh::shim::install(&root.join("shims"), Path::new(quarkd())).unwrap();
        Self { dir }
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// The shimmed `git` with the global config, from `cwd`.
    fn git(&self, cwd: &Path) -> Command {
        let mut c = Command::new(self.at("shims/git"));
        c.env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}:/usr/bin:/bin",
                    self.at("shims").display(),
                    self.at("bin").display()
                ),
            )
            .env("HOME", self.dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        c
    }

    async fn fill(&self, cwd: &Path, args: &[&str], git_dir: Option<&Path>) -> String {
        let mut c = self.git(cwd);
        c.args(args).args(["credential", "fill"]);
        if let Some(d) = git_dir {
            c.env("GIT_DIR", d);
        }
        // A freshly written script can be busy while a forked child
        // still holds it open; retry, as `quark_gh::Running` does.
        let mut child = loop {
            match c
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => break child,
                Err(e) if e.raw_os_error() == Some(26) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => panic!("{e}"),
            }
        };
        use tokio::io::AsyncWriteExt as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=github.com\n\n")
            .await
            .unwrap();
        let out = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
            .await
            .expect("git waited")
            .unwrap();
        assert!(
            out.status.success(),
            "args={args:?} git_dir={git_dir:?} stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

#[tokio::test]
async fn dash_c_uses_the_target_repositorys_helpers() {
    let m = Machine::new();
    let elsewhere = m.at("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let repo = m.at("repo");
    // Absolute.
    assert!(m
        .fill(&elsewhere, &["-C", repo.to_str().unwrap()], None)
        .await
        .contains("username=repo-override"));
    // Relative, from the parent.
    assert!(m
        .fill(
            m.dir.path(),
            &["-C", "repo"],
            None
        )
        .await
        .contains("username=repo-override"));
    // Repeated: the last one wins in git, and in the helper lookup.
    // A relative `-C` is taken from the previous `-C`, as in git itself.
    assert!(m
        .fill(
            m.dir.path(),
            &["-C", "elsewhere", "-C", "../repo"],
            None
        )
        .await
        .contains("username=repo-override"));
    assert!(m
        .fill(
            m.dir.path(),
            &["-C", "repo", "-C", "../elsewhere"],
            None
        )
        .await
        .contains("username=gh-helper"));
}

#[tokio::test]
async fn git_dir_and_the_git_dir_variable_use_the_target_repository() {
    let m = Machine::new();
    let elsewhere = m.at("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let gitdir = m.at("repo/.git");
    assert!(m
        .fill(&elsewhere, &["--git-dir", gitdir.to_str().unwrap()], None)
        .await
        .contains("username=repo-override"));
    assert!(m
        .fill(&elsewhere, &[], Some(&gitdir))
        .await
        .contains("username=repo-override"));
    // And without either, the global helper is still the one in use.
    assert!(m.fill(&elsewhere, &[], None).await.contains("username=gh-helper"));
}
