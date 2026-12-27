//! What the review loop says: the report on the pull request, the commit
//! status and the message to the worker.

use std::path::{Path, PathBuf};

use quark_systems::{
    Evidence, GateKind, GateState, PullRequest, ReviewRound, ReviewSettings, RoundStage,
    RoundStageKind, RoundState,
};
use quark_verify::health::{REVIEW_STATUS, VERIFY_STATUS};

use super::{review, verify};
use crate::forge::{NewStatus, StatusState};

/// Hidden in everything the loop posts, so the PR center does not send it to
/// the worker as a reviewer's comment.
pub const MARKER: &str = "<!-- quark:review-loop -->";

/// Most of one log quoted in a report, from its end.
const LOG_TAIL: usize = 6_000;
/// Most logs quoted. GitHub takes 65,536 characters in a comment.
const LOGS: usize = 4;

/// Most of what a verifier says about one feature.
const NOTE_MAX: usize = 1_000;

/// Whether the loop posted `body`.
pub fn is_ours(body: &str) -> bool {
    body.contains(MARKER)
}

pub fn footer() -> String {
    format!("\n\n---\n_Posted by [Quark](https://github.com/quark-systems/quark)'s review loop._\n{MARKER}")
}

pub fn name(kind: RoundStageKind) -> &'static str {
    match kind {
        RoundStageKind::Checks => "Checks",
        RoundStageKind::Journeys => "Journeys",
        RoundStageKind::Holdout => "Holdout tests",
        RoundStageKind::Review => "Review",
        RoundStageKind::Verify => "Verify",
    }
}

pub fn outcome(state: GateState) -> &'static str {
    match state {
        GateState::Pending => "not run",
        GateState::Running => "running",
        GateState::Passed => "passed",
        GateState::Failed => "failed",
        GateState::Skipped => "skipped",
    }
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// The commit statuses a round stands for: `quark/verify` for the gates and
/// the use of the app and,
/// when the loop has a review, `quark/review`.
pub fn statuses(round: &ReviewRound, review: bool) -> Vec<NewStatus> {
    let is_review = |s: &&RoundStage| s.kind == RoundStageKind::Review;
    let (reviews, gates): (Vec<_>, Vec<_>) = round.stages.iter().partition(is_review);
    let mut out = vec![NewStatus {
        context: VERIFY_STATUS.into(),
        // The gates ran, though what came after them did not.
        ..status(round, &gates, "Checks")
    }];
    if review || !reviews.is_empty() {
        out.push(NewStatus {
            context: REVIEW_STATUS.into(),
            ..status(round, &reviews, "Review")
        });
    }
    out
}

fn status(round: &ReviewRound, stages: &[&RoundStage], what: &str) -> NewStatus {
    let n = round.number;
    let failed: Vec<&RoundStage> = (stages.iter().copied())
        .filter(|s| s.state == GateState::Failed)
        .collect();
    let settled = !stages.is_empty()
        && (stages.iter()).all(|s| !matches!(s.state, GateState::Pending | GateState::Running));
    let skipped = settled && stages.iter().all(|s| s.state == GateState::Skipped);
    let (state, description) = if round.accepted_by.is_some() {
        (
            StatusState::Success,
            format!("Round {n} failed; a person accepted the change as it is"),
        )
    } else if !failed.is_empty() {
        let names: Vec<&str> = failed.iter().map(|s| name(s.kind)).collect();
        let why = match failed[..] {
            [s] if s.kind == RoundStageKind::Review => s.summary.clone().unwrap_or_default(),
            _ => names.join(", "),
        };
        (
            StatusState::Failure,
            format!("Round {n} failed: {}", quark_redact::redact(&why)),
        )
    } else if (skipped || stages.is_empty()) && round.state == RoundState::Failed {
        // GitHub has no "skipped" for a commit status.
        (
            StatusState::Error,
            format!("{what} not run in round {n}: an earlier step failed"),
        )
    } else if round.state == RoundState::Passed || settled {
        let carried = match round.carried {
            true => "; this commit only rebases it",
            false => "",
        };
        (StatusState::Success, format!("Round {n} passed{carried}"))
    } else if round.state == RoundState::Error {
        (StatusState::Error, format!("Round {n} could not run"))
    } else {
        (StatusState::Pending, format!("Round {n} is running"))
    };
    NewStatus {
        context: String::new(),
        state,
        description,
    }
}

/// The report comment. `logs` are the failed cases' logs, by file name.
pub fn comment(
    round: &ReviewRound,
    evidence: Option<&Evidence>,
    logs: &[(String, PathBuf)],
) -> String {
    let verdict = match round.state {
        RoundState::Passed => "passed",
        _ => "failed",
    };
    let mut out = format!(
        "### Round {} {verdict}\n\nCommit {}\n\n| Step | Result | Details |\n|---|---|---|\n",
        round.number, round.head_sha
    );
    for s in &round.stages {
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            name(s.kind),
            outcome(s.state),
            cell(&details(s, evidence))
        ));
    }
    for v in &round.verifications {
        out.push_str(&format!(
            "\n#### Verified {} by {}\n\n{}\n",
            html(&verify::label(&v.surface, &v.skill)),
            prose(&verify::who(v)),
            prose(v.summary.as_deref().unwrap_or_default()),
        ));
        if !v.features.is_empty() {
            out.push_str("\n| Feature | Result | Details |\n|---|---|---|\n");
        }
        for f in &v.features {
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                cell(&f.name),
                match f.state {
                    GateState::Skipped => "not tried",
                    s => outcome(s),
                },
                cell(&review::cut(
                    f.note.as_deref().unwrap_or_default(),
                    NOTE_MAX
                ))
            ));
        }
    }
    let kept = evidence
        .iter()
        .flat_map(|e| &e.gates)
        .filter(|g| g.kind == GateKind::Verify)
        .flat_map(|g| &g.cases)
        .any(|c| !c.artifacts.is_empty());
    if kept {
        out.push_str("\nThe screenshots and logs are on this pull request's page in Quark.\n");
    }
    for (file, path) in logs.iter().take(LOGS) {
        if let Some(tail) = tail(path) {
            out.push_str(&format!(
                "\n<details><summary>{}</summary>\n\n<pre>{}</pre>\n\n</details>\n",
                html(file),
                html(&tail)
            ));
        }
    }
    out.push_str(&footer());
    out
}

/// What the pull request says once a person accepted a failed round. Who it
/// was stays in Quark.
pub fn accepted(round: &ReviewRound) -> String {
    format!(
        "### Accepted after round {}\n\nRound {} failed on commit {}. A person looked at it in Quark and accepted the change as it is.{}",
        round.number, round.number, round.head_sha, footer()
    )
}

/// A stage's own summary, or why it has none.
fn details(s: &RoundStage, evidence: Option<&Evidence>) -> String {
    match (&s.summary, s.state) {
        (Some(summary), _) => summary.clone(),
        (None, GateState::Skipped) if evidence.is_some() => {
            "not run, because an earlier step failed".into()
        }
        _ => String::new(),
    }
}

/// What the worker is told about a failed round.
pub fn worker_message(pr: &PullRequest, round: &ReviewRound, settings: &ReviewSettings) -> String {
    let mut out = format!(
        "Round {} of Quark's review loop failed on your pull request {} at {}:\n",
        round.number,
        pr.url,
        short(&round.head_sha)
    );
    for s in round.stages.iter().filter(|s| s.state == GateState::Failed) {
        out.push_str(&format!(
            "\n- {}: {}",
            name(s.kind),
            s.summary.as_deref().unwrap_or("failed")
        ));
    }
    if let Some(r) = &round.review {
        for f in review::blocking(r, settings) {
            out.push_str(&format!("\n  - {}", review::line(f)));
        }
        if let Some(url) = &r.url {
            out.push_str(&format!("\n\nThe review is at {url}."));
        }
    }
    for f in verify::failed(&round.verifications) {
        out.push_str(&format!("\n  - {f}"));
    }
    if let Some(url) = &round.report_url {
        out.push_str(&format!("\n\nThe report with the logs is at {url}."));
    }
    out.push_str(
        "\n\nFix the cause on the same branch and push. Quark runs the next round on the push, \
         so there is no need to report again. If you are sure a result is wrong, do not work \
         around it: report the state `disputed` with your reason in one line \
         (`disputed: <why>`), and a person decides.",
    );
    out
}

/// One table cell's worth of text.
fn cell(s: &str) -> String {
    html(&quark_redact::redact(s))
        .replace('|', "\\|")
        .replace(['\n', '\r'], " ")
}

/// A reviewer's Markdown, with no secrets, mentions or hidden comments.
pub(super) fn prose(s: &str) -> String {
    quark_redact::redact(s.trim())
        .replace("<!--", "&lt;!--")
        .replace('@', "@\u{200b}")
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        // Names in a log or a summary must not notify anyone.
        .replace('@', "@\u{200b}")
}

/// The end of the log at `path`, with no terminal codes and no secrets.
fn tail(path: &Path) -> Option<String> {
    let text = String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned();
    let text = strip_ansi(&text);
    let text = quark_redact::redact(text.trim());
    if text.is_empty() {
        return None;
    }
    let mut start = text.len().saturating_sub(LOG_TAIL);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if start == 0 {
        return Some(text.into_owned());
    }
    let from = text[start..].find('\n').map_or(start, |i| start + i + 1);
    Some(format!("[...]\n{}", &text[from..]))
}

/// `s` without ANSI escape sequences and other control characters.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if c == '\n' || c == '\t' || !c.is_control() {
                out.push(c);
            }
            continue;
        }
        if chars.next_if_eq(&'[').is_some() {
            while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
        } else {
            chars.next();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(state: RoundState, stages: Vec<RoundStage>) -> ReviewRound {
        ReviewRound {
            id: "rnd_1".into(),
            number: 2,
            head_sha: "0123456789abcdef".into(),
            carried: false,
            state,
            stages,
            review: None,
            verifications: Vec::new(),
            report_url: None,
            error: None,
            started_at: String::new(),
            completed_at: None,
            accepted_by: None,
        }
    }

    #[test]
    fn the_report_quotes_logs_without_markup_mentions_or_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("test.log");
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        std::fs::write(
            &log,
            format!("\u{1b}[31mFAIL\u{1b}[0m </pre> @matt | {secret}\n"),
        )
        .unwrap();
        let r = round(
            RoundState::Failed,
            vec![RoundStage {
                kind: RoundStageKind::Checks,
                state: GateState::Failed,
                summary: Some("lint: passed; a|b: failed".into()),
            }],
        );
        let text = comment(&r, None, &[("test.log".into(), log)]);
        assert!(text.starts_with("### Round 2 failed"), "{text}");
        assert!(text.contains("a\\|b: failed"), "{text}");
        assert!(text.contains("FAIL &lt;/pre&gt; @\u{200b}matt"), "{text}");
        assert!(!text.contains(&secret), "{text}");
        assert!(is_ours(&text));
        let [verify, review] = &statuses(&r, true)[..] else {
            panic!("two statuses")
        };
        assert_eq!(verify.description, "Round 2 failed: Checks");
        assert_eq!(review.state, StatusState::Error);
    }

    #[test]
    fn a_long_log_is_cut_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("l");
        std::fs::write(&log, "é line\n".repeat(5_000) + "the end").unwrap();
        let t = tail(&log).unwrap();
        assert!(t.starts_with("[...]\né line") && t.ends_with("the end"));
        assert!(t.len() < LOG_TAIL + 10);
    }
}
