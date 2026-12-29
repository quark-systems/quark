//! Each Project's accountable owner ([`ProjectOwner`]): whose name and
//! email its agents' commits carry.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use super::{Result, Store};
use crate::now_rfc3339;

/// The person a Project's commits are authored and committed as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectOwner {
    /// For a Quark Cloud owner, their Quark Cloud user id (the
    /// issuer's subject for them). For every other proof the owner
    /// API gives an opaque person id instead of this stored subject.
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
    /// trailing slash). Empty means this Quark's own Quark Cloud for a
    /// Quark Cloud owner; for every other proof the owner API leaves
    /// it out (empty).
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
    /// and its commits carry them. False for declared, OIDC and gateway
    /// owners, for anyone filled in automatically, and for a Project
    /// whose owner only accounts for it.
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

    pub(super) fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Self> {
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

/// An `owner.change` entry for moving from `before` to `after`
/// (`None` when there is no owner on that side), or `None` when
/// nothing changed: the same record by `person::same_record`, so
/// filling in a legacy owner's issuer, or changing only the name,
/// email or `runs_work`, is no change. The accountable person is
/// always explicit: the proven person who made the change
/// (`asked`), else the owner before the change (`owner`), else
/// `not_known` — never the writer's fallback, which after the
/// update would name the new owner. A declared person stays the
/// actor but is not proven, so is not `asked`.
fn owner_change_entry(
    project_id: &str,
    before: Option<&ProjectOwner>,
    after: Option<&ProjectOwner>,
    changed_by: Option<&crate::person::Person>,
    own_issuer: Option<&str>,
) -> Option<super::AuditEntry> {
    let changed = match (before, after) {
        (None, Some(_)) | (Some(_), None) => true,
        (Some(b), Some(a)) => !crate::person::same_record(&b.record(), &a.record(), own_issuer),
        (None, None) => false,
    };
    if !changed {
        return None;
    }
    let mut entry =
        super::AuditEntry::new("owner.change", "project", project_id).with_project(project_id);
    if let Some(p) = changed_by {
        entry = entry.by_person(p.clone(), None);
    }
    if let Some(p) = changed_by.filter(|p| p.is_proven()) {
        entry = entry.asked_by(p.clone());
    } else if let Some(b) = before {
        entry.accountable = Some(super::Accountable {
            person: super::AuditPerson::from_owner(b),
            source: super::AccountableSource::Owner,
        });
    } else {
        entry.accountable = Some(super::Accountable {
            person: super::AuditPerson::default(),
            source: super::AccountableSource::NotKnown,
        });
    }
    entry.owner_change = Some((
        before.map(super::TiePerson::of),
        after.map(super::TiePerson::of),
    ));
    Some(entry)
}

pub(super) const OWNER_SELECT: &str =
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

    /// Sets the Project's owner. A change of owner — the new person
    /// is not the same record as before, by `same_record` (the audit's
    /// own comparison, never the permission comparison
    /// `records_match`) — writes an `owner.change` entry to
    /// `audit_log` in the same transaction;
    /// setting the same person again (even with a filled-in issuer,
    /// a new name or a different `runs_work`) writes none. This is
    /// the only path that writes an owner row, so import, split and
    /// transfer all go through it; `fill_empty_issuers` writes none,
    /// as the repair corrects the record without changing the owner.
    /// A change of owner sets `runs_work` again for the new person;
    /// it is never carried over.
    pub fn set_project_owner_by(
        &self,
        project_id: &str,
        owner: &ProjectOwner,
        changed_by: Option<&crate::person::Person>,
    ) -> Result<()> {
        let own_issuer = self.own_issuer();
        let owner = owner.clone();
        let changed_by = changed_by.cloned();
        self.write(|tx, _events| {
            let before: Option<ProjectOwner> = tx
                .query_row(
                    &format!("{OWNER_SELECT} WHERE project_id = ?1"),
                    [project_id],
                    ProjectOwner::from_row,
                )
                .optional()?;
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
            if let Some(entry) = owner_change_entry(
                project_id,
                before.as_ref(),
                Some(&owner),
                changed_by.as_ref(),
                own_issuer.as_deref(),
            ) {
                super::Store::record_audit_in_tx(tx, &entry)?;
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
        // The audit log holds the change, without names or emails.
        let rows = s.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "owner.change");
        assert_eq!(rows[0].after_subject.as_deref(), Some("usr_1"));
    }

    #[test]
    fn a_public_owner_with_an_unknown_proof_is_opaque() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        // A proof this version does not know: as stored would hand
        // out the subject and issuer, so the public copy is opaque.
        s.set_project_owner(
            &p.id,
            &ProjectOwner {
                user_id: "ada@example.com".into(),
                name: "ada@example.com".into(),
                email: String::new(),
                github: String::new(),
                issuer: "https://future.example".into(),
                proof: "future-proof".into(),
                contact_email: String::new(),
                runs_work: false,
            },
        )
        .unwrap();
        let public = s.public_project_owner(&p.id).unwrap().unwrap();
        assert!(public.user_id.starts_with("per_"));
        assert_eq!((public.issuer.as_str(), public.name.as_str()), ("", ""));
        assert!(!serde_json::to_string(&public)
            .unwrap()
            .contains("ada@example.com"));
        // The stored row is unchanged.
        let stored = s.project_owner(&p.id).unwrap().unwrap();
        assert_eq!(stored.user_id, "ada@example.com");
        // A Quark Cloud owner still goes out as stored.
        s.set_project_owner(
            &p.id,
            &ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada"),
        )
        .unwrap();
        let public = s.public_project_owner(&p.id).unwrap().unwrap();
        assert_eq!(
            (public.user_id.as_str(), public.issuer.as_str()),
            ("usr_1", "https://cp.example")
        );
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

    fn cloud_person(sub: &str) -> crate::person::Person {
        crate::person::Person::from_claims(
            &serde_json::from_value(serde_json::json!({
                "iss": "https://cp.example", "sub": sub, "aud": "dp",
                "iat": 0, "nbf": 0, "exp": 1, "jti": "j", "kind": "user",
                "org": "org_1", "role": "admin", "name": "Changer",
            }))
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn owner_change_accountable_is_the_proven_changer_else_the_former_owner() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let first =
            ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada");
        let second =
            ProjectOwner::from_github("https://cp.example", "usr_2", Some("Bo"), "43", "bo");
        // Without a known person, the former owner is accountable.
        s.set_project_owner(&p.id, &first).unwrap();
        s.set_project_owner(&p.id, &second).unwrap();
        // With a proven person, they are accountable (asked).
        let third =
            ProjectOwner::from_github("https://cp.example", "usr_3", Some("Cy"), "44", "cy");
        s.set_project_owner_by(&p.id, &third, Some(&cloud_person("usr_changer")))
            .unwrap();
        let rows = s.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 3);
        // First owner, no changer and no former owner: not known.
        assert_eq!(rows[0].accountable_source, "not_known");
        assert_eq!(rows[0].actor_kind, "unknown");
        // Change without a changer: the former owner.
        assert_eq!(rows[1].accountable_source, "owner");
        assert_eq!(rows[1].accountable_subject.as_deref(), Some("usr_1"));
        assert_eq!(rows[1].before_subject.as_deref(), Some("usr_1"));
        assert_eq!(rows[1].after_subject.as_deref(), Some("usr_2"));
        // Change with a proven changer: asked.
        assert_eq!(rows[2].accountable_source, "asked");
        assert_eq!(rows[2].accountable_subject.as_deref(), Some("usr_changer"));
        assert_eq!(rows[2].actor_kind, "person");
        assert_eq!(rows[2].before_subject.as_deref(), Some("usr_2"));
    }

    #[test]
    fn setting_the_same_owner_again_writes_no_entry() {
        let s = Store::open_in_memory().unwrap();
        s.set_own_issuer("https://cp.example");
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let first =
            ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada");
        s.set_project_owner(&p.id, &first).unwrap();
        // Same person, new name and runs_work: no entry.
        let mut again = first.clone();
        again.name = "Ada Lovelace".into();
        again.runs_work = false;
        s.set_project_owner(&p.id, &again).unwrap();
        // Same person in legacy form (empty issuer and proof): no entry.
        let mut legacy = first.clone();
        legacy.issuer.clear();
        legacy.proof.clear();
        s.set_project_owner(&p.id, &legacy).unwrap();
        let rows = s.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1, "only the first owner was recorded");
    }

    #[test]
    fn a_failed_audit_insert_rolls_the_owner_change_back() {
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
        {
            let conn = s.conn.lock().unwrap();
            conn.execute("DROP TABLE audit_log", []).unwrap();
        }
        let second =
            ProjectOwner::from_github("https://cp.example", "usr_2", Some("Bo"), "43", "bo");
        assert!(s.set_project_owner(&p.id, &second).is_err());
        assert_eq!(s.project_owner(&p.id).unwrap().unwrap().user_id, "usr_1");
    }

    #[test]
    fn a_removal_entry_has_null_after_columns() {
        // There is no way to remove an owner today, so this tests
        // the entry shape at the store level only.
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
        let entry = owner_change_entry(
            &p.id,
            Some(&first),
            None,
            Some(&cloud_person("usr_changer")),
            Some("https://cp.example"),
        )
        .unwrap();
        {
            let mut conn = s.conn.lock().unwrap();
            let tx = conn.transaction().unwrap();
            Store::record_audit_in_tx(&tx, &entry).unwrap();
            tx.commit().unwrap();
        }
        let rows = s.audit_log_rows_for_tests().unwrap();
        let removal = rows.last().unwrap();
        assert_eq!(removal.action, "owner.change");
        assert_eq!(removal.before_subject.as_deref(), Some("usr_1"));
        assert_eq!(removal.after_subject, None);
        assert_eq!(removal.after_issuer, None);
        assert_eq!(removal.after_proof, None);
        assert_eq!(removal.accountable_source, "asked");
    }

    #[test]
    fn setting_the_same_declared_owner_again_writes_no_entry() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let declared = |name: &str, subject: &str| {
            ProjectOwner::from_person(&crate::person::Person {
                issuer: "urn:quark:instance:x".into(),
                subject: subject.into(),
                name: Some(name.into()),
                email: None,
                proof: crate::person::Proof::Declared,
            })
        };
        s.set_project_owner(&p.id, &declared("Dana", "rand_1"))
            .unwrap();
        // Same declared owner, new name: no entry.
        s.set_project_owner(&p.id, &declared("Dana New", "rand_1"))
            .unwrap();
        let rows = s.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1, "only the first owner was recorded");
        // A different declared person: an entry.
        s.set_project_owner(&p.id, &declared("Eli", "rand_2"))
            .unwrap();
        assert_eq!(s.audit_log_rows_for_tests().unwrap().len(), 2);
        // Declared to proven, same issuer and subject: an entry.
        let oidc = crate::person::Person::from_oidc(
            "urn:quark:instance:x".into(),
            "rand_2".into(),
            Some("Eli".into()),
            None,
        )
        .unwrap();
        s.set_project_owner(&p.id, &ProjectOwner::from_person(&oidc))
            .unwrap();
        let rows = s.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].before_proof.as_deref(), Some("declared"));
        assert_eq!(rows[2].after_proof.as_deref(), Some("oidc"));
        // An OIDC owner with the same id as a Quark Cloud owner: an entry.
        let cloud =
            ProjectOwner::from_github("https://cp.example", "rand_2", Some("Eli"), "1", "eli");
        s.set_project_owner(&p.id, &cloud).unwrap();
        assert_eq!(s.audit_log_rows_for_tests().unwrap().len(), 4);
    }

    #[test]
    fn a_failed_audit_write_rolls_the_project_deletion_back() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "RollbackProject".into(),
                ..Default::default()
            })
            .unwrap();
        {
            let conn = s.conn.lock().unwrap();
            conn.execute("DROP TABLE audit_log", []).unwrap();
        }
        let result = s.delete_project_audited(&p.id, |_owner| {
            crate::store::AuditEntry::new("project.delete", "project", &p.id).with_project(&p.id)
        });
        assert!(result.is_err());
        assert!(s.get_project(&p.id).is_ok());
    }

    #[test]
    fn delete_project_audited_names_the_owner_read_inside_the_transaction() {
        // The owner changes after the caller last looked: the entry
        // must name the last owner, not the former one.
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let first =
            ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada");
        let second =
            ProjectOwner::from_github("https://cp.example", "usr_2", Some("Bo"), "43", "bo");
        s.set_project_owner(&p.id, &first).unwrap();
        s.set_project_owner(&p.id, &second).unwrap();
        s.delete_project_audited(&p.id, |owner| {
            let mut entry = crate::store::AuditEntry::new("project.delete", "project", &p.id)
                .with_project(&p.id);
            entry.accountable = Some(crate::store::Accountable {
                person: match owner {
                    Some(o) => crate::store::AuditPerson::from_owner(o),
                    None => crate::store::AuditPerson::default(),
                },
                source: match owner {
                    Some(_) => crate::store::AccountableSource::Owner,
                    None => crate::store::AccountableSource::NotKnown,
                },
            });
            entry.owner_change = Some((owner.map(crate::store::TiePerson::of), None));
            entry
        })
        .unwrap();
        let rows = s.audit_log_rows_for_tests().unwrap();
        let deletion = rows.iter().find(|r| r.action == "project.delete").unwrap();
        assert_eq!(deletion.before_subject.as_deref(), Some("usr_2"));
        assert_eq!(deletion.accountable_subject.as_deref(), Some("usr_2"));
        assert_eq!(deletion.accountable_source, "owner");
        assert_eq!(deletion.after_subject, None);
    }

    #[test]
    fn a_row_deletion_that_fails_keeps_the_project_and_the_real_error() {
        // A trigger stands in for whatever stops the row deletion:
        // the transaction rolls back, the caller sees the real
        // error, and a `failed` entry can still be written after.
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_owner(
            &p.id,
            &ProjectOwner::from_github("https://cp.example", "usr_1", Some("Ada"), "42", "ada"),
        )
        .unwrap();
        {
            let conn = s.conn.lock().unwrap();
            conn.execute(
                "CREATE TRIGGER stop_delete BEFORE DELETE ON projects \
                 BEGIN SELECT RAISE(ABORT, 'row deletion stopped'); END",
                [],
            )
            .unwrap();
        }
        let result = s.delete_project_audited(&p.id, |_owner| {
            crate::store::AuditEntry::new("project.delete", "project", &p.id).with_project(&p.id)
        });
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("row deletion stopped"),
            "the caller must see the real error: {err}"
        );
        assert!(s.get_project(&p.id).is_ok());
        assert!(
            s.audit_log_rows_for_tests()
                .unwrap()
                .iter()
                .all(|r| r.action != "project.delete"),
            "no entry for a deletion that did not happen"
        );
        // The audit table is intact, so the handler's best-effort
        // `failed` entry still goes in.
        let audit = crate::api::audit::AuditCall {
            person: None,
            access: None,
            declared: None,
        };
        let owner = s.project_owner(&p.id).unwrap();
        s.record_audit(&audit.project_delete(
            p.id.clone(),
            crate::store::AuditResult::Failed,
            owner.as_ref(),
        ))
        .unwrap();
        let rows = s.audit_log_rows_for_tests().unwrap();
        let failed = rows.iter().find(|r| r.action == "project.delete").unwrap();
        assert_eq!(failed.result, "failed");
        assert_eq!(failed.before_subject.as_deref(), Some("usr_1"));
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
        let rows = s.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.action == "owner.change"));
        // First owner: no before, after is the Quark Cloud owner.
        assert_eq!(rows[0].before_subject, None);
        assert_eq!(rows[0].after_subject.as_deref(), Some("usr_1"));
        assert_eq!(rows[0].after_proof.as_deref(), Some("quark_cloud"));
        // Change: the former owner is in the entry, the new one after.
        assert_eq!(rows[1].before_subject.as_deref(), Some("usr_1"));
        assert_eq!(rows[1].after_subject.as_deref(), Some("rand_1"));
        assert_eq!(rows[1].after_proof.as_deref(), Some("declared"));
        let stored = s.project_owner(&p.id).unwrap().unwrap();
        assert!(!stored.runs_work);
        assert_eq!(stored.proof, "declared");
    }
}
