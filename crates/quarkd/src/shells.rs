//! Plain shells for the terminal drawer, one set per Project, run in
//! `quark-ptyd` like workers.
//!
//! A shell is a login shell in a PTY session whose name records its Project
//! (`quark-shell/<project>/<id>`), so the shells survive a daemon restart:
//! `quark-ptyd` outlives quarkd and [`Shells::list`] reads them back from it.
//! Sessions carry no task, so the supervisor leaves them alone.
//!
//! Unlike worker terminals, a shell's output never goes to the event log: a
//! viewer streams it live over `GET /v1/shells/{id}/stream`, starting from
//! the repaint `quark-ptyd` sends first on every attach. A login code or
//! `cat .env` typed in a shell is therefore never written to disk by Quark,
//! and is never sent to clients that did not open that shell.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use quark_core::session::{
    OutputStream, SessionBackend, SessionId, SessionInfo, SessionSpec, TermSize,
};
use quark_core::CoreError;
use quark_systems::{Terminal, TerminalRole};

/// What starts a shell session's name.
const NAME_PREFIX: &str = "quark-shell/";
/// What starts a shell's terminal id.
pub const ID_PREFIX: &str = "shell-";

#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error("shells need quark-ptyd, which this daemon is not running")]
    Unavailable,
    #[error("no such shell")]
    NotFound,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Backend(#[from] CoreError),
}

/// A shell's place: its Project, id and session.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    project: String,
    id: String,
}

fn session_name(project: &str, id: &str) -> String {
    format!("{NAME_PREFIX}{project}/{id}")
}

fn parse_name(name: &str) -> Option<Named> {
    let rest = name.strip_prefix(NAME_PREFIX)?;
    let (project, id) = rest.rsplit_once('/')?;
    (!project.is_empty() && id.starts_with(ID_PREFIX)).then(|| Named {
        project: project.to_string(),
        id: id.to_string(),
    })
}

/// The drawer's shells, on the PTY supervisor when there is one.
pub struct Shells {
    backend: Option<Arc<dyn SessionBackend>>,
    /// Titles given when opening, by shell id; a shell read back after a
    /// restart has none.
    titles: Mutex<BTreeMap<String, String>>,
}

impl Shells {
    pub fn new(backend: Option<Arc<dyn SessionBackend>>) -> Arc<Self> {
        Arc::new(Self {
            backend,
            titles: Mutex::new(BTreeMap::new()),
        })
    }

    /// Whether shells can be opened here.
    pub fn available(&self) -> bool {
        self.backend.is_some()
    }

    fn backend(&self) -> Result<&Arc<dyn SessionBackend>, ShellError> {
        self.backend.as_ref().ok_or(ShellError::Unavailable)
    }

    fn terminal(&self, n: &Named, size: Option<TermSize>) -> Terminal {
        let size = size.unwrap_or_default();
        let title = self
            .titles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&n.id)
            .cloned()
            .unwrap_or_else(|| "shell".to_string());
        Terminal {
            id: n.id.clone(),
            project_id: n.project.clone(),
            role: TerminalRole::Shell,
            task_id: None,
            title,
            cols: size.cols,
            rows: size.rows,
        }
    }

    /// Every shell session `quark-ptyd` holds, alive or ended, with its place.
    async fn sessions(&self) -> Result<Vec<(Named, SessionInfo)>, ShellError> {
        Ok(self
            .backend()?
            .list()
            .await?
            .into_iter()
            .filter(|s| s.task.is_none())
            .filter_map(|s| parse_name(&s.name).map(|n| (n, s)))
            .collect())
    }

    /// A shell's session, if it is still running.
    async fn find(&self, id: &str) -> Result<(Named, SessionInfo), ShellError> {
        self.sessions()
            .await?
            .into_iter()
            .find(|(n, s)| n.id == id && s.alive)
            .ok_or(ShellError::NotFound)
    }

    /// The Project a running shell belongs to.
    pub async fn project_of(&self, id: &str) -> Result<String, ShellError> {
        Ok(self.find(id).await?.0.project)
    }

    /// The running shells of `project`, oldest first. Ended ones are freed.
    pub async fn list(&self, project: &str) -> Result<Vec<Terminal>, ShellError> {
        let backend = self.backend()?.clone();
        let mut out = Vec::new();
        for (n, s) in self.sessions().await? {
            if !s.alive {
                // The backend keeps an ended session, and its pseudo-terminal,
                // until it is killed.
                let _ = backend.kill(&s.id).await;
                self.titles
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&n.id);
                continue;
            }
            if n.project == project {
                out.push(self.terminal(&n, None));
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// Opens a login shell for `project` in `cwd`.
    pub async fn create(
        &self,
        project: &str,
        cwd: PathBuf,
        title: Option<String>,
    ) -> Result<Terminal, ShellError> {
        if project.contains('/') || project.is_empty() {
            return Err(ShellError::Invalid(format!(
                "not a Project id: {project:?}"
            )));
        }
        if !cwd.is_dir() {
            return Err(ShellError::Invalid(format!(
                "working directory does not exist: {}",
                cwd.display()
            )));
        }
        let backend = self.backend()?;
        let short = uuid::Uuid::new_v4().simple().to_string();
        let n = Named {
            project: project.to_string(),
            id: format!("{ID_PREFIX}{}", &short[..12]),
        };
        let shell = default_shell();
        let argv = if shell.ends_with("bash") || shell.ends_with("zsh") {
            vec![shell, "-l".into()]
        } else {
            vec![shell]
        };
        let mut env = BTreeMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        let spec = SessionSpec {
            task: None,
            name: session_name(&n.project, &n.id),
            cwd,
            argv,
            env,
            size: TermSize::default(),
            host: None,
        };
        backend.create(&spec).await?;
        if let Some(t) = title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
        {
            self.titles
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(n.id.clone(), t);
        }
        Ok(self.terminal(&n, Some(spec.size)))
    }

    /// Ends a shell and frees its session.
    pub async fn close(&self, id: &str) -> Result<(), ShellError> {
        let (n, s) = self
            .sessions()
            .await?
            .into_iter()
            .find(|(n, _)| n.id == id)
            .ok_or(ShellError::NotFound)?;
        match self.backend()?.kill(&s.id).await {
            Ok(()) | Err(CoreError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
        self.titles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&n.id);
        Ok(())
    }

    /// Attaches to a running shell: its size now, and a stream whose first
    /// chunk repaints the screen.
    pub async fn attach(
        &self,
        id: &str,
    ) -> Result<(SessionId, TermSize, Box<dyn OutputStream>), ShellError> {
        let (_, s) = self.find(id).await?;
        let backend = self.backend()?;
        let size = backend
            .snapshot(&s.id)
            .await
            .map(|snap| snap.size)
            .unwrap_or_default();
        let stream = backend.attach(&s.id).await?;
        Ok((s.id, size, stream))
    }

    pub async fn input(&self, session: &SessionId, bytes: &[u8]) -> Result<(), ShellError> {
        Ok(self.backend()?.input(session, bytes).await?)
    }

    pub async fn resize(&self, session: &SessionId, size: TermSize) -> Result<(), ShellError> {
        Ok(self.backend()?.resize(session, size).await?)
    }
}

/// The person's login shell, else the first common one present.
fn default_shell() -> String {
    if let Ok(sh) = std::env::var("SHELL") {
        let sh = sh.trim();
        if !sh.is_empty() && Path::new(sh).is_file() {
            return sh.to_string();
        }
    }
    for candidate in ["/bin/zsh", "/bin/bash", "/usr/bin/bash", "/bin/sh"] {
        if Path::new(candidate).is_file() {
            return candidate.to_string();
        }
    }
    "/bin/sh".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_core::fake::FakeSessions;

    #[test]
    fn names_carry_the_project_and_id() {
        let name = session_name("prj_1", "shell-abc");
        assert_eq!(
            parse_name(&name),
            Some(Named {
                project: "prj_1".into(),
                id: "shell-abc".into()
            })
        );
        assert_eq!(parse_name("quark-shell/prj_1/worker"), None);
        assert_eq!(parse_name("t-123"), None);
    }

    #[tokio::test]
    async fn shells_are_kept_per_project_and_closed() {
        let backend: Arc<dyn SessionBackend> = Arc::new(FakeSessions::default());
        let shells = Shells::new(Some(backend));
        let dir = std::env::temp_dir();
        let a = shells
            .create("prj_a", dir.clone(), Some("build".into()))
            .await
            .unwrap();
        let b = shells.create("prj_b", dir.clone(), None).await.unwrap();
        assert_eq!(a.title, "build");
        assert_eq!(a.role, TerminalRole::Shell);
        let in_a = shells.list("prj_a").await.unwrap();
        assert_eq!(in_a.iter().map(|t| &t.id).collect::<Vec<_>>(), [&a.id]);
        assert_eq!(shells.project_of(&b.id).await.unwrap(), "prj_b");
        shells.close(&a.id).await.unwrap();
        assert!(shells.list("prj_a").await.unwrap().is_empty());
        assert_eq!(shells.list("prj_b").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn without_ptyd_shells_are_unavailable() {
        let shells = Shells::new(None);
        assert!(!shells.available());
        assert!(matches!(
            shells.list("p").await,
            Err(ShellError::Unavailable)
        ));
    }

    #[tokio::test]
    async fn a_missing_folder_is_refused() {
        let backend: Arc<dyn SessionBackend> = Arc::new(FakeSessions::default());
        let shells = Shells::new(Some(backend));
        let err = shells
            .create("p", PathBuf::from("/no/such/dir"), None)
            .await
            .unwrap_err();
        assert!(matches!(err, ShellError::Invalid(_)));
    }
}
