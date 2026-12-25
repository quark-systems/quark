//! Getting repos a verification driver, and keeping it current.
//!
//! Both are the coordinator's to start, since each is a task that spends
//! tokens and opens a pull request: it is told once when a round finds no
//! driver in a repo, and a repo that has one gets a weekly trigger rule,
//! which the person sees and can change or remove under Automation. The
//! worker follows a skill Quark ships ([`quark_supervisor::skills`]).

use quark_core::{CoreError, ProjectId};
use quark_supervisor::skills;
use quark_systems::PullRequest;
use quark_triggers::{Action, Condition, Inbound, Rule, RuleId};
use sha2::{Digest, Sha256};

use super::{rules_of, ReviewLoop};
use crate::store::{DRIVER_CREATE, DRIVER_MAINTAIN};

const WEEK: u64 = 7 * 24 * 60 * 60;
/// Who asks, in the coordinator's inbox and as the rule's author.
const BY: &str = "Review loop";

impl ReviewLoop {
    /// A round found no driver in `pr`'s repo.
    pub(super) async fn ask_for_driver(&self, pr: &PullRequest) {
        let Some(triggers) = &self.triggers else {
            return;
        };
        if !self.first_ask(pr, DRIVER_CREATE).await {
            return;
        }
        let note = Inbound::note(BY, create_note(&pr.repo));
        let project = ProjectId::new(pr.project_id.clone());
        if let Err(e) = triggers.receive(&project, note).await {
            tracing::warn!(repo = %pr.repo, error = %e, "coordinator not asked for a verification driver");
            self.forget(&pr.project_id, &pr.repo, DRIVER_CREATE).await;
        }
    }

    /// A driver in `pr`'s repo was used: have it checked every week.
    pub(super) async fn keep_current(&self, pr: &PullRequest) {
        let Some(triggers) = &self.triggers else {
            return;
        };
        if !self.first_ask(pr, DRIVER_MAINTAIN).await {
            return;
        }
        let mut rule = Rule::new(
            rule_id(&pr.repo).0,
            Condition::Every { secs: WEEK },
            Action::Wake {
                note: maintain_note(&pr.repo),
            },
        );
        rule.description = format!("Keep the verification driver of {} current", pr.repo);
        let project = ProjectId::new(pr.project_id.clone());
        if let Err(e) = triggers.define(&project, rule, BY).await {
            tracing::warn!(repo = %pr.repo, error = %e, "no weekly check of a verification driver");
            self.forget(&pr.project_id, &pr.repo, DRIVER_MAINTAIN).await;
        }
    }

    /// Ends the weekly checks of repos whose rounds no longer use a driver.
    pub(super) async fn end_upkeep(&self) {
        let Some(triggers) = &self.triggers else {
            return;
        };
        let kept = match self.db(|s| s.maintained_drivers()).await {
            Ok(k) => k,
            Err(e) => {
                tracing::error!(error = %e, "listing maintained verification drivers failed");
                return;
            }
        };
        for (project, repo) in kept {
            let Some(rules) = rules_of(&self.store, &project).await else {
                continue;
            };
            let settings = rules.for_repo(&repo);
            if settings.enabled && settings.verify.enabled {
                continue;
            }
            let id = ProjectId::new(project.clone());
            match triggers.remove(&id, &rule_id(&repo), BY).await {
                // The person removed it before.
                Ok(()) | Err(CoreError::NotFound(_)) => {
                    self.forget(&project, &repo, DRIVER_MAINTAIN).await
                }
                Err(e) => tracing::warn!(%repo, error = %e, "a weekly check was not ended"),
            }
        }
    }

    async fn first_ask(&self, pr: &PullRequest, kind: &'static str) -> bool {
        let (project, repo) = (pr.project_id.clone(), pr.repo.clone());
        self.db(move |s| s.ask_about_driver(&project, &repo, kind))
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "asking about a verification driver was not kept");
                false
            })
    }

    async fn forget(&self, project: &str, repo: &str, kind: &'static str) {
        let (project, repo) = (project.to_string(), repo.to_string());
        if let Err(e) = self
            .db(move |s| s.forget_driver_ask(&project, &repo, kind))
            .await
        {
            tracing::error!(error = %e, "asking about a verification driver was not taken back");
        }
    }
}

fn create_note(repo: &str) -> String {
    format!(
        "{repo} has no verification driver, so the review loop's rounds skip using its app. Start \
         one task there with start_task and the skill `{create}`: the worker writes the driver, \
         proves it once and opens a pull request that adds it. If the repo has several surfaces \
         (a web app and an API, say), name in the brief the one people use most. Skip this when a \
         task for it already runs, or when nothing in the repo can be launched. You are told once.",
        create = skills::CREATE_VERIFICATION,
    )
}

fn maintain_note(repo: &str) -> String {
    format!(
        "Weekly check of the verification driver in {repo}. If anything merged there since the \
         last check, start one task with start_task and the skill `{maintain}`: it fixes the \
         driver and its feature map where the app moved on, in one pull request at most. Skip it \
         while the last one's pull request is open. When it is done, file the features it lists \
         without a scripted journey as issues, unless they are filed already.",
        maintain = skills::MAINTAIN_VERIFICATION,
    )
}

/// The rule for `repo` (`owner/name`). Rule ids take no slash and 64
/// characters, so the digest of the whole name tells two repos apart.
fn rule_id(repo: &str) -> RuleId {
    let name: String = repo
        .replace('/', ".")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(30)
        .collect();
    let digest = format!("{:x}", Sha256::digest(repo.as_bytes()));
    RuleId::new(format!("verification-driver.{name}.{}", &digest[..12]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_repos_never_share_a_rule() {
        let long = format!("quark-systems/{}", "a".repeat(80));
        let ids = [&long, &format!("{long}b"), "a/b.c", "a.b/c"].map(|r| rule_id(r).0);
        for (i, id) in ids.iter().enumerate() {
            assert!(id.len() <= 64, "{id}");
            assert!(!ids[..i].contains(id), "{id}");
        }
    }
}
