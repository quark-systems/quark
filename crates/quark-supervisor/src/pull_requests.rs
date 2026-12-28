//! Pull requests a worker gives by number, confirmed on the forge.
//!
//! A full URL in a message records its pull request as it is. A number
//! (`done: PR 100`) may be another repo's, an issue, or a pull request the
//! worker only refers to, so the supervisor asks the forge first
//! ([`PullRequestLookup`]) and adds what it confirms to the message before
//! the rules read it ([`crate::rules`]).

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use quark_core::worker::WorkerMessage;
use quark_core::Result;
use quark_worker::PullRequestClaim;

/// Longest a pass waits for the forge about one message.
pub(crate) const LOOKUP_WAIT: Duration = Duration::from_secs(15);
/// Most numbers looked up for one message.
pub(crate) const MAX_CLAIMS: usize = 5;

/// The work a pull request has to come from to be a task's.
#[derive(Debug, Clone)]
pub struct TaskWork {
    /// The repo's web URL, such as `https://github.com/o/r`.
    pub repo: String,
    /// The branch the worktree was cut on.
    pub branch: String,
    /// The worktree; `None` when it is not on this machine.
    pub worktree: Option<PathBuf>,
    /// When the task took the worktree.
    pub since: Option<SystemTime>,
}

/// What the forge says about one claimed pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claimed {
    /// It exists, and its head is the task's branch or commit.
    Own,
    /// It exists, from other work.
    Other,
    /// The repo has no such pull request.
    Missing,
}

/// Looks up on the forge the pull requests a worker gives by number.
#[async_trait]
pub trait PullRequestLookup: Send + Sync {
    /// Whether `url` exists and comes from `work`. An error means the forge
    /// did not say.
    async fn claimed(&self, work: &TaskWork, url: &str) -> Result<Claimed>;

    /// The pull requests whose head is one of `work`'s branches.
    async fn by_branch(&self, work: &TaskWork) -> Result<Vec<String>>;
}

/// The pull requests `message` gives by number, as `repo`'s, and the
/// message without them where a field meant for a URL held a number
/// (`done`'s `pull_request: "#100"`).
///
/// Only a `done` can say outright that a pull request is its result: by
/// opening with it, or by giving it in that field. A report that opens with
/// one (`blocked: PR #226 must land first`) may still be about another's.
pub(crate) fn claims_in(
    message: &WorkerMessage,
    repo: &str,
) -> (WorkerMessage, Vec<PullRequestClaim>) {
    let mut message = message.clone();
    let mut claims: Vec<PullRequestClaim> = Vec::new();
    match &mut message {
        WorkerMessage::Report {
            note,
            pull_requests,
            ..
        } if pull_requests.is_empty() => {
            claims = quark_worker::pull_request_claims(note, repo);
            claims.iter_mut().for_each(|c| c.leads = false);
        }
        WorkerMessage::PullRequest {
            note,
            pull_requests,
            ..
        } if pull_requests.is_empty() => {
            claims = quark_worker::pull_request_claims(note, repo);
            claims.iter_mut().for_each(|c| c.leads = false);
        }
        WorkerMessage::Done {
            summary,
            pull_request,
            more_pull_requests,
        } => {
            let mut kept = Vec::new();
            for pr in pull_request
                .take()
                .into_iter()
                .chain(more_pull_requests.drain(..))
            {
                let number = pr.trim().trim_start_matches('#');
                let text = match number.parse::<u64>() {
                    Ok(n) => format!("PR {n}"),
                    Err(_) => pr.clone(),
                };
                let found = quark_worker::pull_request_claims(&text, repo);
                if found.is_empty() {
                    kept.push(pr);
                } else {
                    claims.extend(
                        found
                            .into_iter()
                            .map(|c| PullRequestClaim { leads: true, ..c }),
                    );
                }
            }
            if kept.is_empty() && claims.is_empty() {
                claims = quark_worker::pull_request_claims(summary, repo);
            }
            let mut kept = kept.into_iter();
            *pull_request = kept.next();
            *more_pull_requests = kept.collect();
        }
        _ => {}
    }
    (message, claims)
}

/// `message` naming `urls` too, after those it has.
pub(crate) fn with_pull_requests(message: &mut WorkerMessage, urls: Vec<String>) {
    match message {
        WorkerMessage::Report { pull_requests, .. }
        | WorkerMessage::PullRequest { pull_requests, .. } => pull_requests.extend(urls),
        WorkerMessage::Done {
            pull_request,
            more_pull_requests,
            ..
        } => {
            for url in urls {
                match pull_request {
                    None => *pull_request = Some(url),
                    Some(_) => more_pull_requests.push(url),
                }
            }
        }
        _ => {}
    }
}
