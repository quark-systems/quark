//! Each Project's accountable owner ([`ProjectOwner`]): whose name and
//! email its agents' commits carry.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use super::{Result, Store};
use crate::now_rfc3339;

/// The person a Project's commits are authored and committed as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectOwner {
    /// Their Quark Cloud user id.
    pub user_id: String,
    /// The name commits carry.
    pub name: String,
    /// GitHub's noreply address for them, so GitHub links the commits to
    /// their account.
    pub email: String,
    /// Their GitHub login.
    pub github: String,
}

impl ProjectOwner {
    /// From a signed-in person's GitHub account: `name` when they have one,
    /// else their login.
    pub fn from_github(user_id: &str, name: Option<&str>, github_id: &str, login: &str) -> Self {
        Self {
            user_id: user_id.into(),
            name: name
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(login)
                .into(),
            email: format!("{github_id}+{login}@users.noreply.github.com"),
            github: login.into(),
        }
    }

    /// A signed-in person with no GitHub account (a test person on a Quark
    /// Cloud on one machine): they own the Project, so their own agent
    /// sign-ins run its work, but its commits carry the App, as with no
    /// owner.
    pub fn without_github(user_id: &str, name: &str) -> Self {
        Self {
            user_id: user_id.into(),
            name: name.into(),
            email: String::new(),
            github: String::new(),
        }
    }
}

impl Store {
    pub fn project_owner(&self, project_id: &str) -> Result<Option<ProjectOwner>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT user_id, name, email, github FROM project_owners WHERE project_id = ?1",
                [project_id],
                |r| {
                    Ok(ProjectOwner {
                        user_id: r.get(0)?,
                        name: r.get(1)?,
                        email: r.get(2)?,
                        github: r.get(3)?,
                    })
                },
            )
            .optional()?)
        })
    }

    pub fn set_project_owner(&self, project_id: &str, owner: &ProjectOwner) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "INSERT INTO project_owners (project_id, user_id, name, email, github, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(project_id) DO UPDATE SET user_id = ?2, name = ?3, email = ?4,
                     github = ?5, updated_at = ?6",
                params![
                    project_id,
                    owner.user_id,
                    owner.name,
                    owner.email,
                    owner.github,
                    now_rfc3339()
                ],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_projects_commits_carry_its_owner_else_the_app() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        crate::credentials::set_core_git_identity(None);
        assert!(crate::credentials::git_env(&s, &p.id).is_empty());
        crate::credentials::set_core_git_identity(Some(("app[bot]".into(), "1+app[bot]@x".into())));
        assert_eq!(crate::credentials::git_env(&s, &p.id)[0].1, "app[bot]");
        let o = ProjectOwner::from_github("usr_1", Some("Ada"), "42", "ada");
        s.set_project_owner(&p.id, &o).unwrap();
        assert_eq!(s.project_owner(&p.id).unwrap(), Some(o));
        let env = crate::credentials::git_env(&s, &p.id);
        assert!(env.contains(&("GIT_AUTHOR_NAME".into(), "Ada".into())));
        assert!(env.contains(&(
            "GIT_COMMITTER_EMAIL".into(),
            "42+ada@users.noreply.github.com".into()
        )));
        // An owner with no GitHub account commits as the App.
        crate::credentials::set_core_git_identity(Some(("app[bot]".into(), "1+app[bot]@x".into())));
        s.set_project_owner(
            &p.id,
            &ProjectOwner::without_github("test-dana", "dana (test)"),
        )
        .unwrap();
        assert_eq!(crate::credentials::git_env(&s, &p.id)[0].1, "app[bot]");
        crate::credentials::set_core_git_identity(None);
    }
}
