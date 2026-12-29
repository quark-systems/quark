//! What a person decides: a change that keeps failing, or a verdict its
//! worker disagrees with. They get one decision with the rounds so far, and
//! either send the worker on or accept the change as it is.

use quark_systems::{
    DecisionBrief, DecisionOption, EvidenceLink, GateState, PullRequest, PullRequestState,
    ReviewLoopSettings, ReviewRound, RoundState,
};

use super::{report, review, settings_for, verify, ReviewLoop};
use crate::engine::EngineError;
use crate::pr_center::owner_target;
use crate::store::{Dispute, StoreError};

const KEEP_FIXING: &str = "Keep fixing";
const ACCEPT: &str = "Accept it as it is";
const CHANGED: &str =
    "The pull request has changed since. Its next round decides, and asks again if it has to.";
/// Most rounds listed in a question, the latest.
const ROUNDS: usize = 10;
/// Most findings listed, and most of each.
const FINDINGS: usize = 8;
const FINDING_MAX: usize = 400;

#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// The answer no longer fits the pull request.
    #[error("{0}")]
    Stale(String),
}

impl ReviewLoop {
    /// Asks a person about the failed `round` when the worker had its tries.
    /// Otherwise the worker goes on, and a question an earlier round left
    /// open is over.
    pub(super) async fn escalated(
        &self,
        pr: &PullRequest,
        round: &ReviewRound,
        settings: &ReviewLoopSettings,
    ) -> bool {
        let id = pr.id.clone();
        let failed = match self.db(move |s| s.failed_rounds(&id)).await {
            Ok(n) => n,
            Err(e) => {
                tracing::error!(pr = %pr.url, error = %e, "failed rounds not counted");
                return false;
            }
        };
        if failed < settings.max_rounds {
            self.withdraw(&pr.id, "a newer round went to the worker")
                .await;
            return false;
        }
        let question = match failed {
            1 => format!(
                "{} failed a round of the review loop. Should the worker fix it?",
                called(pr)
            ),
            n => format!(
                "{} failed {n} rounds in a row. Should the worker keep fixing it?",
                called(pr)
            ),
        };
        self.ask(pr, round, settings, question, None, Some(KEEP_FIXING))
            .await
    }

    /// Asks a person about every failed round whose worker says the change
    /// needs nothing more.
    pub(super) async fn settle_disputes(&self) {
        let disputes = match self.db(|s| s.disputed_rounds()).await {
            Ok(d) => d,
            Err(e) => {
                tracing::error!(error = %e, "disputed rounds not listed");
                return;
            }
        };
        for d in disputes {
            let id = d.pull_request_id.clone();
            let Ok(pr) = self.db(move |s| s.get_pull_request(&id)).await else {
                continue;
            };
            let settings = settings_for(&self.store, &pr).await;
            let Some(round) = judged(&pr).filter(|_| settings.enabled) else {
                continue;
            };
            // It may have pushed since the pull request was last read.
            match self.forge.pull_request_head(&pr.url).await {
                Ok(h) if h.sha.as_deref() == Some(round.head_sha.as_str()) => {}
                _ => continue,
            }
            let question =
                match d.disputed {
                    true => format!(
                    "The worker disagrees with round {} on {}. Should it fix the change anyway?",
                    round.number, called(&pr)
                ),
                    false => format!(
                    "The worker says {} is done, but round {} failed. Should it fix the change?",
                    called(&pr), round.number
                ),
                };
            self.ask(&pr, round, &settings, question, Some(&d), None)
                .await;
        }
    }

    async fn ask(
        &self,
        pr: &PullRequest,
        round: &ReviewRound,
        settings: &ReviewLoopSettings,
        question: String,
        dispute: Option<&Dispute>,
        recommended: Option<&str>,
    ) -> bool {
        // As it is now, with this round's verdict.
        let id = pr.id.clone();
        let rounds = match self.db(move |s| s.get_pull_request(&id)).await {
            Ok(p) => p.rounds,
            Err(_) => return false,
        };
        let more = match settings.max_rounds {
            1 => "You are asked again if the next round fails.".to_string(),
            n => format!("You are asked again after {n} more failed rounds."),
        };
        let brief = DecisionBrief {
            context: Some(context(&rounds, round, settings, dispute)),
            options: vec![
                DecisionOption {
                    label: KEEP_FIXING.into(),
                    consequence: Some(format!("The worker gets what failed and pushes again. {more}")),
                },
                DecisionOption {
                    label: ACCEPT.into(),
                    consequence: Some(
                        "The failed round no longer holds the pull request back. It is marked ready to merge."
                            .into(),
                    ),
                },
            ],
            recommended: recommended.map(Into::into),
            asked_by: Some("quarkd".into()),
            blocks: vec![pr.url.clone()],
            evidence: [
                ("Report", round.report_url.clone()),
                ("Review", round.review.as_ref().and_then(|r| r.url.clone())),
            ]
            .into_iter()
            .filter(|(_, url)| url.is_some())
            .map(|(what, url)| EvidenceLink {
                label: format!("{what} of round {}", round.number),
                url,
            })
            .collect(),
            ..Default::default()
        };
        let id = pr.id.clone();
        match self
            .db(move |s| s.escalate_review(&id, &question, &brief))
            .await
        {
            Ok(_) => true,
            Err(e) => {
                tracing::error!(pr = %pr.url, error = %e, "nobody was asked about a failed round");
                false
            }
        }
    }

    pub(super) async fn withdraw(&self, pull_request_id: &str, reason: &'static str) {
        let id = pull_request_id.to_string();
        if let Err(e) = self.db(move |s| s.withdraw_escalation(&id, reason)).await {
            tracing::warn!(error = %e, "a question about a pull request was not closed");
        }
    }

    /// Closes the questions that no longer need an answer.
    pub(super) async fn close_settled(&self) {
        let ids = match self.db(|s| s.escalated_reviews()).await {
            Ok(i) => i,
            Err(e) => {
                tracing::error!(error = %e, "the review loop's questions not listed");
                return;
            }
        };
        for id in ids {
            let read = id.clone();
            let reason = match self.db(move |s| s.get_pull_request(&read)).await {
                Err(StoreError::NotFound) => "the pull request was removed",
                Err(_) => continue,
                Ok(pr) if pr.state == PullRequestState::Merged => "the pull request was merged",
                Ok(pr) if pr.state == PullRequestState::Closed => "the pull request was closed",
                Ok(pr) if !settings_for(&self.store, &pr).await.enabled => {
                    "the review loop was turned off"
                }
                Ok(_) => continue,
            };
            self.withdraw(&id, reason).await;
        }
    }

    /// Does what a person answered. Anything but accepting sends the worker
    /// on, with the answer as guidance.
    pub async fn answer(
        &self,
        pull_request_id: &str,
        answer: &str,
        why: Option<&str>,
        by: &str,
    ) -> Result<(), AnswerError> {
        let id = pull_request_id.to_string();
        let owner = self.db(move |s| s.pull_request_owner(&id)).await?;
        let pr = &owner.pull_request;
        let Some(round) = judged(pr) else {
            return Err(AnswerError::Stale(CHANGED.into()));
        };
        let settings = settings_for(&self.store, pr).await;
        let said = answer.trim().trim_end_matches('.');
        if said.eq_ignore_ascii_case(ACCEPT) {
            // Nobody accepts a push that Quark has not read yet.
            match self.forge.pull_request_head(&pr.url).await {
                Ok(h) if h.sha.as_deref() == Some(round.head_sha.as_str()) => {}
                Ok(_) => return Err(AnswerError::Stale(CHANGED.into())),
                Err(e) => {
                    return Err(AnswerError::Stale(format!(
                        "GitHub could not say whether the pull request has changed since. Try again in a moment. ({e})"
                    )))
                }
            }
            let (id, by) = (round.id.clone(), by.to_string());
            let round = self.db(move |s| s.accept_round(&id, &by)).await?;
            self.set_status(pr, &settings, &round).await;
            if settings.post_to_pr {
                let text = report::accepted(&round);
                if let Err(e) = self.forge.post_comment(&pr.url, &text).await {
                    tracing::warn!(pr = %pr.url, error = %e, "an accepted round not posted");
                }
            }
            self.dismiss_requests(pr, round.number).await;
            self.mark_ready(pr).await;
            return Ok(());
        }
        let (ws, task) = owner_target(&owner).map_err(|e| AnswerError::Stale(e.to_string()))?;
        let mut text = report::worker_message(pr, round, &settings.review);
        text.push_str("\n\nA person looked at this and wants it fixed");
        let guidance: Vec<&str> = (!said.eq_ignore_ascii_case(KEEP_FIXING))
            .then_some(answer.trim())
            .into_iter()
            .chain(why)
            .collect();
        match guidance.is_empty() {
            true => text.push('.'),
            false => text.push_str(&format!(":\n\n{}", guidance.join("\n\n"))),
        }
        let start_id = crate::generation_recorder::note_quark_start(
            self.store.clone(),
            ws.project_id.clone(),
            task.to_string(),
            "review",
            quark_systems::GenerationCause::Wake,
        )
        .await;
        self.engine
            .send_message(&ws, &task, &text, start_id)
            .await?;
        Ok(())
    }
}

fn called(pr: &PullRequest) -> String {
    match pr.title.as_deref().filter(|t| !t.is_empty()) {
        Some(title) => format!("PR #{} \"{title}\"", pr.number),
        None => format!("PR #{}", pr.number),
    }
}

/// The failed round on the pull request's head that nobody accepted.
fn judged(pr: &PullRequest) -> Option<&ReviewRound> {
    pr.rounds.iter().rev().find(|r| {
        r.state == RoundState::Failed
            && r.accepted_by.is_none()
            && Some(r.head_sha.as_str()) == pr.head_sha.as_deref()
    })
}

/// The question's background: the worker's side, the rounds and what
/// blocks the last one.
fn context(
    rounds: &[ReviewRound],
    round: &ReviewRound,
    settings: &ReviewLoopSettings,
    dispute: Option<&Dispute>,
) -> String {
    let mut out = String::new();
    if let Some(d) = dispute.filter(|d| !d.note.trim().is_empty()) {
        out.push_str(&format!("The worker says: {}\n\n", d.note.trim()));
    }
    let settled: Vec<&ReviewRound> = rounds
        .iter()
        .filter(|r| !r.carried && matches!(r.state, RoundState::Passed | RoundState::Failed))
        .collect();
    out.push_str("Rounds so far:\n");
    for r in &settled[settled.len().saturating_sub(ROUNDS)..] {
        let failed: Vec<String> = r
            .stages
            .iter()
            .filter(|s| s.state == GateState::Failed)
            .map(|s| match &s.summary {
                Some(why) => format!("{} ({why})", report::name(s.kind)),
                None => report::name(s.kind).to_string(),
            })
            .collect();
        out.push_str(&match failed.is_empty() {
            true => format!("\n- Round {} passed", r.number),
            false => format!("\n- Round {} failed: {}", r.number, failed.join(", ")),
        });
    }
    let mut found: Vec<String> = (round.review.iter())
        .flat_map(|r| review::blocking(r, &settings.review).map(review::line))
        .collect();
    found.extend(verify::failed(&round.verifications));
    if !found.is_empty() {
        out.push_str(&format!("\n\nWhat blocks round {}:\n", round.number));
    }
    for f in found.iter().take(FINDINGS) {
        out.push_str(&format!("\n- {}", clip(f)));
    }
    if found.len() > FINDINGS {
        out.push_str(&format!("\n- and {} more", found.len() - FINDINGS));
    }
    out
}

/// A finding on one line, cut to [`FINDING_MAX`] characters.
fn clip(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match s.char_indices().nth(FINDING_MAX) {
        Some((i, _)) => format!("{}…", s[..i].trim_end()),
        None => s,
    }
}
