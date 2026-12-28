//! Each Project's accountable owner ([`ProjectOwner`]): whose name and
//! email its agents' commits carry.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use super::{Result, Store};
use crate::now_rfc3339;

/// The person a Project's commits are authored and committed as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectOwner {
    /// Their Quark Cloud user id: the issuer's subject for them.
    pub user_id: String,
    /// The name commits carry.
    pub name: String,
    /// GitHub's noreply address for them, so GitHub links the commits to
    /// their account. Empty for people who are not from GitHub; never
    /// the contact email.
    pub email: String,
    /// Their GitHub login.
    pub github: String,
    /// The issuer that vouched for them (the control plane's address, no
    /// trailing slash). Empty means this Quark's own Quark Cloud.
    #[serde(default)]
    pub issuer: String,
    /// How they were verified: `quark_cloud`, `oidc`, `gateway` or
    /// `declared`. Empty marks a row an older quarkd wrote.
    #[serde(default)]
    pub proof: String,
    /// Their contact email, kept apart from the commit address above.
    /// Never returned by the owner API.
    #[serde(skip_serializing)]
    #[serde(default)]
    pub contact_email: String,
    /// Whether the owner also runs the work: their agent sign-ins run it
    /// and its commits carry them. False for declared and OIDC owners,
    /// for anyone filled in automatically, and for a Project whose
    /// owner only accounts for it.
    #[serde(default)]
    pub runs_work: bool,
}

impl ProjectOwner {
    /// From a signed-in person's GitHub account: `name` when they have one,
    /// else their login. On Quark Cloud the owner also runs the work.
    pub fn from_github(
        issuer: &str,
        user_id: &str,
        name: Option<&str>,
        github_id: &str,
        login: &str,
    ) -> Self {
        Self {
            user_id: user_id.into(),
            name: name
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(login)
                .into(),
            email: format!("{github_id}+{login}@users.noreply.github.com"),
            github: login.into(),
            issuer: issuer.trim_end_matches('/').into(),
            proof: "quark_cloud".into(),
            contact_email: String::new(),
            runs_work: true,
        }
    }

    /// A signed-in person with no GitHub account (a test person on a Quark
    /// Cloud on one machine): they own the Project, so their own agent
    /// sign-ins run its work, but its commits carry the App, as with no
    /// owner.
    pub fn without_github(issuer: &str, user_id: &str, name: &str) -> Self {
        Self {
            user_id: user_id.into(),
            name: name.into(),
            email: String::new(),
            github: String::new(),
            issuer: issuer.trim_end_matches('/').into(),
            proof: "quark_cloud".into(),
            contact_email: String::new(),
            runs_work: true,
        }
    }

    /// From a verified person who is not from Quark Cloud (OIDC, or a
    /// declared person): they are accountable for the Project but do not
    /// run its work, so no sign-in or commit follows them.
    pub fn from_person(p: &crate::person::Person) -> Self {
        Self {
            user_id: p.subject.clone(),
            name: p.name.clone().unwrap_or_default(),
            email: String::new(),
            github: String::new(),
            issuer: p.issuer.clone(),
            proof: p.proof.as_str().into(),
            contact_email: p.email.clone().unwrap_or_default(),
            runs_work: false,
        }
    }

    fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Self> {
        let vouched: String = r.get(8)?;
        let mut owner = Self {
            user_id: r.get(0)?,
            name: r.get(1)?,
            email: r.get(2)?,
            github: r.get(3)?,
            issuer: r.get(4)?,
            proof: r.get(5)?,
            contact_email: r.get(6)?,
            runs_work: r.get::<_, i64>(7)? != 0,
        };
        // A mixed row (an older quarkd changed `user_id` but left the
        // new columns of the former owner) or a rollback row (the
        // column is empty) is a legacy Quark Cloud owner: the new
        // columns are the former owner's, so drop them and read as
        // the old code did, until `fill_empty_issuers` repairs it.
        if vouched.is_empty() || vouched != owner.user_id {
            owner.issuer.clear();
            owner.proof.clear();
            owner.contact_email.clear();
            owner.runs_work = true;
        }
        Ok(owner)
    }

    /// The stored record for people comparisons.
    pub fn record(&self) -> crate::person::StoredPerson {
        crate::person::StoredPerson {
            issuer: self.issuer.clone(),
            subject: self.user_id.clone(),
            proof: self.proof.clone(),
        }
    }
}

/// The owner whose sign-ins run the work in a Project: their issuer's
/// subject, the issuer, and how they were verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkOwner {
    pub issuer: String,
    pub subject: String,
    pub proof: String,
}

impl WorkOwner {
    pub fn record(&self) -> crate::person::StoredPerson {
        crate::person::StoredPerson {
            issuer: self.issuer.clone(),
            subject: self.subject.clone(),
            proof: self.proof.clone(),
        }
    }
}

const OWNER_SELECT: &str =
    "SELECT user_id, name, email, github, issuer, proof, contact_email, runs_work, issuer_subject FROM project_owners";

impl Store {
    pub fn project_owner(&self, project_id: &str) -> Result<Option<ProjectOwner>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{OWNER_SELECT} WHERE project_id = ?1"),
                [project_id],
                ProjectOwner::from_row,
            )
            .optional()?)
        })
    }

    pub fn set_project_owner(&self, project_id: &str, owner: &ProjectOwner) -> Result<()> {
        self.set_project_owner_by(project_id, owner, None)
    }

    /// Sets the Project's owner, recording the change (previous and new
    /// person, who made it if known, when) in the private
    /// `project_owner_audit` table. A change of owner sets `runs_work`
    /// again for the new person; it is never carried over.
    pub fn set_project_owner_by(
        &self,
        project_id: &str,
        owner: &ProjectOwner,
        changed_by: Option<&crate::person::Person>,
    ) -> Result<()> {
        self.write(|tx, _events| {
            let before: Option<ProjectOwner> = tx
                .query_row(
                    &format!("{OWNER_SELECT} WHERE project_id = ?1"),
                    [project_id],
                    ProjectOwner::from_row,
                )
                .optional()?;
            let changed = before.as_ref().is_none_or(|b| {
                b.user_id != owner.user_id
                    || b.issuer != owner.issuer
                    || b.proof != owner.proof
                    || b.runs_work != owner.runs_work
            });
            tx.execute(
                "INSERT INTO project_owners (project_id, user_id, name, email, github, issuer, proof, contact_email, runs_work, issuer_subject, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?2, ?10)
                 ON CONFLICT(project_id) DO UPDATE SET user_id = ?2, name = ?3, email = ?4,
                     github = ?5, issuer = ?6, proof = ?7, contact_email = ?8,
                     runs_work = ?9, issuer_subject = ?2, updated_at = ?10",
                params![
                    project_id,
                    owner.user_id,
                    owner.name,
                    owner.email,
                    owner.github,
                    owner.issuer,
                    owner.proof,
                    owner.contact_email,
                    owner.runs_work as i64,
                    now_rfc3339()
                ],
            )?;
            if changed {
                tx.execute(
                    "INSERT INTO project_owner_audit
                     (ts, project_id, before_issuer, before_subject, before_proof,
                      after_issuer, after_subject, after_proof, after_runs_work,
                      changed_by_issuer, changed_by_subject, changed_by_proof)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        now_rfc3339(),
                        project_id,
                        before.as_ref().map(|b| b.issuer.as_str()),
                        before.as_ref().map(|b| b.user_id.as_str()),
                        before.as_ref().map(|b| b.proof.as_str()),
                        owner.issuer,
                        owner.user_id,
                        owner.proof,
                        owner.runs_work as i64,
                        changed_by.map(|p| p.issuer.as_str()),
                        changed_by.map(|p| p.subject.as_str()),
                        changed_by.map(|p| p.proof.as_str()),
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// Fills the issuer of owner rows that still have none (written
    /// before issuers were kept) with this Quark's own Quark Cloud
    /// address, and repairs rows an older quarkd wrote after a
    /// rollback or when changing an owner: a row whose `issuer_subject`
    /// is empty or differs from `user_id` (or whose proof is empty)
    /// names a former owner in its new columns, so issuer becomes
    /// this Quark's own Quark Cloud, proof `quark_cloud` and
    /// `runs_work` true, as the migration set for existing rows.
    /// Returns, and logs once (count only), how many stored Quark
    /// Cloud owners — Projects and sign-ins — carry an address other
    /// than the configured one; those rows are left alone.
    /// Called at start when the control plane is configured.
    pub fn fill_empty_issuers(&self, issuer: &str) -> usize {
        let issuer = issuer.trim_end_matches('/');
        if issuer.is_empty() {
            return 0;
        }
        self.set_own_issuer(issuer);
        let foreign = self
            .read(|c| {
                let projects: i64 = c.query_row(
                    "SELECT COUNT(*) FROM project_owners
                     WHERE proof = 'quark_cloud' AND issuer != '' AND issuer != ?1
                       AND issuer_subject != '' AND issuer_subject = user_id",
                    [issuer],
                    |r| r.get(0),
                )?;
                let accounts: i64 = c.query_row(
                    "SELECT COUNT(*) FROM account_owners
                     WHERE issuer != '' AND issuer != ?1
                       AND issuer_subject != '' AND issuer_subject = user_id",
                    [issuer],
                    |r| r.get(0),
                )?;
                Ok((projects + accounts).max(0) as usize)
            })
            .unwrap_or(0);
        if foreign > 0 {
            tracing::warn!(
                count = foreign,
                "stored Quark Cloud owners carry an address other than the configured control plane"
            );
        }
        if let Err(e) = self.write(|tx, _| {
            tx.execute(
                "UPDATE project_owners SET issuer = ?1, proof = 'quark_cloud', runs_work = 1,
                        issuer_subject = user_id, contact_email = ''
                 WHERE issuer_subject = '' OR issuer_subject != user_id OR proof = ''",
                [issuer],
            )?;
            // Only a Quark Cloud owner takes this Quark's address:
            // an oidc, gateway or declared owner with an empty
            // issuer keeps it empty, so they never match a Quark
            // Cloud person with the same id.
            tx.execute(
                "UPDATE project_owners SET issuer = ?1 WHERE issuer = '' AND proof = 'quark_cloud'",
                [issuer],
            )?;
            tx.execute(
                "UPDATE account_owners SET issuer = ?1, issuer_subject = user_id
                 WHERE issuer_subject = '' OR issuer_subject != user_id",
                [issuer],
            )?;
            tx.execute(
                "UPDATE account_owners SET issuer = ?1 WHERE issuer = ''",
                [issuer],
            )?;
            Ok(())
        }) {
            tracing::warn!(
                error = %e,
                "could not fill empty owner issuers or repair rollback owner rows"
            );
        }
        foreign
    }

    /// Owner-change audit rows, for tests only. No route or other code
    /// reads them.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub fn owner_audit(
        &self,
        project_id: &str,
    ) -> Result<
        Vec<(
            Option<String>,
            Option<String>,
            String,
            String,
            bool,
            Option<String>,
        )>,
    > {
        self.read(|c| {
            let mut st = c.prepare(
                "SELECT before_issuer, before_subject, after_issuer, after_subject, after_runs_work, changed_by_subject
                 FROM project_owner_audit WHERE project_id = ?1 ORDER BY id",
            )?;
            let rows = st.query_map([project_id], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? != 0,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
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
        let o = ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada");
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
            &ProjectOwner::without_github("https://cp.example", "test-dana", "dana (test)"),
        )
        .unwrap();
        assert_eq!(crate::credentials::git_env(&s, &p.id)[0].1, "app[bot]");
        crate::credentials::set_core_git_identity(None);
    }

    #[test]
    fn an_accountable_only_owner_runs_no_work_and_commits_as_the_app() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let mut o =
            ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada");
        o.runs_work = false;
        s.set_project_owner(&p.id, &o).unwrap();
        assert_eq!(s.work_owner(Some(&p.id), None).unwrap(), None);
        crate::credentials::set_core_git_identity(Some(("app[bot]".into(), "1+app[bot]@x".into())));
        assert_eq!(
            crate::credentials::git_env(&s, &p.id)[0].1,
            "app[bot]",
            "no owner identity when the owner does not run the work"
        );
        o.runs_work = true;
        s.set_project_owner(&p.id, &o).unwrap();
        let w = s.work_owner(Some(&p.id), None).unwrap().unwrap();
        assert_eq!(
            (w.issuer.as_str(), w.subject.as_str()),
            ("https://cp.example", "usr_1")
        );
        assert!(crate::credentials::git_env(&s, &p.id)
            .contains(&("GIT_AUTHOR_NAME".into(), "Ada".into())));
        crate::credentials::set_core_git_identity(None);
    }

    #[test]
    fn owner_fields_survive_a_round_trip_for_import_and_split() {
        // Split and import pass the stored owner through unchanged, so
        // the new fields must survive a write and a read. Old rows
        // without them read with the defaults.
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let mut o =
            ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "1", "ada");
        o.contact_email = "ada@example.com".into();
        s.set_project_owner(&p.id, &o).unwrap();
        assert_eq!(s.project_owner(&p.id).unwrap().unwrap(), o);
    }

    #[test]
    fn an_oidc_owner_commits_as_the_app_and_the_event_log_names_no_person() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let oidc = crate::person::Person::from_oidc(
            "https://id.example".into(),
            "usr_1".into(),
            Some("Hidden Name".into()),
            Some("hidden@example.com".into()),
        )
        .unwrap();
        s.set_project_owner_by(
            &p.id,
            &crate::store::ProjectOwner::from_person(&oidc),
            Some(&oidc),
        )
        .unwrap();
        // runs_work is false for an OIDC owner: commits carry the App.
        crate::credentials::set_core_git_identity(Some(("app[bot]".into(), "1+app[bot]@x".into())));
        assert_eq!(crate::credentials::git_env(&s, &p.id)[0].1, "app[bot]");
        crate::credentials::set_core_git_identity(None);
        // The event log holds nothing about the person: no event for
        // the change, and no event payload names them.
        let events = s.events_after(0, 100).unwrap();
        assert!(
            events.is_empty()
                || events.iter().all(|e| {
                    let v = serde_json::to_string(&e.payload).unwrap();
                    !v.contains("Hidden Name")
                        && !v.contains("hidden@example.com")
                        && !v.contains("https://id.example")
                        && !v.contains("usr_1")
                }),
            "event log must not hold person details: {events:?}"
        );
        // The private audit holds the change, without names or emails.
        assert_eq!(s.owner_audit(&p.id).unwrap().len(), 1);
    }

    #[test]
    fn a_mixed_owner_row_from_an_older_quarkd_is_legacy_until_repaired() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        // An OIDC owner, written by this version.
        let oidc = crate::person::Person::from_oidc(
            "https://id.example".into(),
            "oidc_sub".into(),
            Some("Former".into()),
            Some("former@example.com".into()),
        )
        .unwrap();
        s.set_project_owner(&p.id, &ProjectOwner::from_person(&oidc))
            .unwrap();
        // An older quarkd changes the owner the old way: only the
        // four old columns move; issuer, proof, runs_work and
        // issuer_subject still name the former owner.
        {
            let conn = s.conn.lock().unwrap();
            conn.execute(
                "UPDATE project_owners SET user_id = 'usr_new', name = 'New',
                        email = '9+new@users.noreply.github.com', github = 'new'
                 WHERE project_id = ?1",
                [&p.id],
            )
            .unwrap();
        }
        // Before the repair: the new owner matches as a legacy Quark
        // Cloud owner; the former issuer, under either id, does not.
        let stored = s.project_owner(&p.id).unwrap().unwrap();
        assert_eq!(stored.user_id, "usr_new");
        assert_eq!((stored.issuer.as_str(), stored.proof.as_str()), ("", ""));
        assert!(stored.runs_work);
        // The former owner's contact address does not carry over.
        assert_eq!(stored.contact_email, "");
        assert_eq!(
            s.work_owner(Some(&p.id), None).unwrap(),
            Some(WorkOwner {
                issuer: String::new(),
                subject: "usr_new".into(),
                proof: String::new(),
            })
        );
        let own = Some("https://cp.example");
        let cloud_new = crate::person::Person::from_claims(
            &serde_json::from_value(serde_json::json!({
                "iss": "https://cp.example", "sub": "usr_new", "aud": "dp",
                "iat": 0, "nbf": 0, "exp": 1, "jti": "j", "kind": "user",
                "org": "org_1", "role": "admin",
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(crate::person::person_match(
            &stored.record(),
            &cloud_new,
            own
        ));
        assert!(!crate::person::person_match(&stored.record(), &oidc, own));
        let former_id_as_cloud = crate::person::Person::from_oidc(
            "https://id.example".into(),
            "usr_new".into(),
            None,
            None,
        )
        .unwrap();
        assert!(!crate::person::person_match(
            &stored.record(),
            &former_id_as_cloud,
            own
        ));
        // The start step repairs issuer, proof, runs_work and the
        // vouched-for subject.
        assert_eq!(s.fill_empty_issuers("https://cp.example"), 0);
        let repaired = s.project_owner(&p.id).unwrap().unwrap();
        assert_eq!(
            (repaired.issuer.as_str(), repaired.proof.as_str()),
            ("https://cp.example", "quark_cloud")
        );
        assert!(repaired.runs_work);
        assert_eq!(repaired.contact_email, "");
        assert_eq!(
            s.work_owner(Some(&p.id), None).unwrap().map(|w| w.issuer),
            Some("https://cp.example".to_string())
        );
    }

    #[test]
    fn the_start_step_leaves_empty_issuers_of_non_cloud_proofs_alone() {
        let s = Store::open_in_memory().unwrap();
        let cloud = |sub: &str| {
            crate::person::Person::from_claims(
                &serde_json::from_value(serde_json::json!({
                    "iss": "https://cp.example", "sub": sub, "aud": "dp",
                    "iat": 0, "nbf": 0, "exp": 1, "jti": "j", "kind": "user",
                    "org": "org_1", "role": "admin",
                }))
                .unwrap(),
            )
            .unwrap()
        };
        for (proof, sub) in [
            ("oidc", "usr_oidc"),
            ("gateway", "usr_gateway"),
            ("declared", "usr_declared"),
        ] {
            let p = s
                .create_project(quark_systems::CreateProject {
                    name: format!("p-{proof}"),
                    ..Default::default()
                })
                .unwrap();
            s.set_project_owner(
                &p.id,
                &ProjectOwner {
                    user_id: sub.into(),
                    name: "Owner".into(),
                    email: String::new(),
                    github: String::new(),
                    issuer: String::new(),
                    proof: proof.into(),
                    contact_email: String::new(),
                    runs_work: false,
                },
            )
            .unwrap();
            assert_eq!(s.fill_empty_issuers("https://cp.example"), 0);
            let stored = s.project_owner(&p.id).unwrap().unwrap();
            assert_eq!(stored.issuer, "", "{proof} issuer stays empty");
            assert_eq!(stored.proof, proof, "{proof} proof unchanged");
            assert!(
                !crate::person::person_match(
                    &stored.record(),
                    &cloud(sub),
                    Some("https://cp.example")
                ),
                "{proof} owner with an empty issuer does not match a Quark Cloud person"
            );
        }
    }

    #[test]
    fn a_mixed_account_owner_row_is_legacy_until_repaired() {
        let s = Store::open_in_memory().unwrap();
        s.set_account_owner(
            "acc_1",
            &quark_systems::AccountOwner {
                user_id: "usr_old".into(),
                name: "Old".into(),
                issuer: "https://cp.example".into(),
            },
        )
        .unwrap();
        {
            let conn = s.conn.lock().unwrap();
            conn.execute(
                "UPDATE account_owners SET user_id = 'usr_new', name = 'New'
                 WHERE account_id = 'acc_1'",
                [],
            )
            .unwrap();
        }
        // The issuer still names the former owner: legacy, so it
        // reads with an empty issuer until the repair.
        let owners = s.account_owners().unwrap();
        assert_eq!(owners["acc_1"].issuer, "");
        assert_eq!(owners["acc_1"].user_id, "usr_new");
        assert_eq!(s.fill_empty_issuers("https://cp.example"), 0);
        assert_eq!(
            s.account_owners().unwrap()["acc_1"].issuer,
            "https://cp.example"
        );
    }

    #[test]
    fn fill_empty_issuers_counts_foreign_cloud_owners_without_touching_them() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_owner(
            &p.id,
            &ProjectOwner::from_github("https://other.example", "usr_1", Some("Ada"), "1", "ada"),
        )
        .unwrap();
        s.set_account_owner(
            "acc_1",
            &quark_systems::AccountOwner {
                user_id: "usr_2".into(),
                name: "Bo".into(),
                issuer: "https://other.example".into(),
            },
        )
        .unwrap();
        s.set_account_owner(
            "acc_2",
            &quark_systems::AccountOwner {
                user_id: "usr_3".into(),
                name: "Cy".into(),
                issuer: "https://cp.example".into(),
            },
        )
        .unwrap();
        assert_eq!(s.fill_empty_issuers("https://cp.example"), 2);
        assert_eq!(
            s.project_owner(&p.id).unwrap().unwrap().issuer,
            "https://other.example"
        );
        assert_eq!(
            s.account_owners().unwrap()["acc_1"].issuer,
            "https://other.example"
        );
        // All matching: no warning count.
        let s2 = Store::open_in_memory().unwrap();
        assert_eq!(s2.fill_empty_issuers("https://cp.example"), 0);
    }

    #[test]
    fn owner_change_is_recorded_and_runs_work_resets() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let first =
            ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada");
        s.set_project_owner(&p.id, &first).unwrap();
        let mut declared = ProjectOwner::from_person(&crate::person::Person {
            issuer: "urn:quark:instance:x".into(),
            subject: "rand_1".into(),
            name: Some("Dana".into()),
            email: None,
            proof: crate::person::Proof::Declared,
        });
        declared.runs_work = false;
        s.set_project_owner(&p.id, &declared).unwrap();
        let rows = s.owner_audit(&p.id).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].3, "usr_1");
        assert!(rows[0].4, "Quark Cloud owner runs the work");
        assert_eq!(rows[1].1.as_deref(), Some("usr_1"));
        assert_eq!(rows[1].3, "rand_1");
        assert!(
            !rows[1].4,
            "a change of owner does not carry runs_work over"
        );
        let stored = s.project_owner(&p.id).unwrap().unwrap();
        assert!(!stored.runs_work);
        assert_eq!(stored.proof, "declared");
    }
}
