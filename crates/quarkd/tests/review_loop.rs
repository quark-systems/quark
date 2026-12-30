//! The review loop over the stub engine and stub forge.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use quark_core::{FeatureOutcome, FeatureResult, Finding, Severity};
use quark_systems::{
    CheckStatus, CreateProject, DecisionState, Evidence, Gate, GateKind, GateState, Mergeability,
    ProjectStatus, PullRequest, PullRequestState, RepoSource, ReviewDecision, RoundStageKind,
    RoundState, TaskKind, TaskState,
};
use quarkd::engine::{
    EngineAdapter, EngineTask, FleetSnapshot, Review, ReviewStage, ReviewerChoice, StatusEntry,
    StubEngine, StubWrite,
};
use quarkd::forge::{ForgePr, NewReview, StatusState, StubForge, StubPost};
use quarkd::pr_center::PrCenter;
use quarkd::review_loop::ReviewLoop;
use quarkd::store::Store;

const URL: &str = "https://github.com/quark-systems/quark/pull/16";
const DIFF: &str = "diff --git a/a b/a\nindex 1..2\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n";
const ON: &str = "verification:\n  loop: { enabled: true }\n";

struct Harness {
    dir: tempfile::TempDir,
    store: Arc<Store>,
    engine: Arc<StubEngine>,
    forge: Arc<StubForge>,
    rounds: Arc<ReviewLoop>,
    center: PrCenter,
    project_id: String,
}

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@x"])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {o:?}");
}

/// Commits `yaml` as the Project repo's `project.yaml`.
fn declare(dir: &Path, yaml: &str) {
    let (bare, work) = (dir.join("p.git"), dir.join("p"));
    if !bare.exists() {
        git(dir, &["init", "-q", "--bare", "-b", "main", "p.git"]);
        git(dir, &["clone", "-q", "p.git", "p"]);
        git(&work, &["checkout", "-q", "-B", "main"]);
    }
    std::fs::write(work.join("project.yaml"), yaml).unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-qm", "x"]);
    git(&work, &["push", "-q", "origin", "main"]);
}

fn forge_pr(head: &str, state: PullRequestState) -> ForgePr {
    ForgePr {
        title: "Change".into(),
        body: String::new(),
        comments: None,
        reactions: None,
        thread_resolved: None,
        default_branch: None,
        author: Some("matt".into()),
        state,
        head_ref: Some("quark/ship".into()),
        base_ref: Some("main".into()),
        head_sha: Some(head.into()),
        mergeable: Mergeability::Mergeable,
        review_decision: ReviewDecision::None,
        additions: None,
        deletions: None,
        changed_files: None,
        opened_at: None,
        updated_at: None,
        merged_at: None,
        closed_at: None,
        checks: vec![quark_systems::Check {
            name: "ci".into(),
            status: CheckStatus::Success,
            conclusion: None,
            details_url: None,
            started_at: None,
            completed_at: None,
        }],
        reviews: vec![],
    }
}

fn evidence(head: &str, state: GateState) -> Evidence {
    Evidence {
        head_sha: Some(head.into()),
        state,
        stale: false,
        started_at: None,
        completed_at: None,
        gates: vec![Gate {
            kind: GateKind::Checks,
            state,
            summary: Some("test: failed (exit 1)".into()),
            started_at: None,
            completed_at: None,
            cases: vec![],
        }],
    }
}

/// A Project whose `project.yaml` is `yaml`, with one task in review on
/// [`URL`].
async fn harness(yaml: &str) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    declare(dir.path(), yaml);
    let store = Arc::new(Store::open(&dir.path().join("quark.db")).unwrap());
    let engine = Arc::new(StubEngine::new());
    let forge = Arc::new(StubForge::new());
    let project = store
        .create_project(CreateProject {
            name: "Quark".into(),
            repos: vec![RepoSource {
                url: "https://github.com/quark-systems/quark.git".into(),
                name: Some("quark".into()),
            }],
            ..Default::default()
        })
        .unwrap();
    store
        .set_project_status(
            &project.id,
            ProjectStatus::Ready,
            None,
            Some(dir.path().to_str().unwrap()),
            Some(dir.path().join("p.git").to_str().unwrap()),
        )
        .unwrap();
    let h = Harness {
        rounds: ReviewLoop::new(store.clone(), engine.clone(), forge.clone())
            .with_review_times(Duration::from_millis(1), Duration::from_millis(50)),
        center: PrCenter::new(store.clone(), engine.clone(), forge.clone()),
        dir,
        store,
        engine,
        forge,
        project_id: project.id,
    };
    h.task(TaskState::InReview);
    h.push("aaa1111", DIFF).await;
    h
}

fn engine_task(id: &str, state: TaskState) -> EngineTask {
    EngineTask {
        id: id.into(),
        title: "Ship".into(),
        kind: Some(TaskKind::Ship),
        state,
        state_note: None,
        state_source: None,
        harness: Some("claude".into()),
        pull_request_url: Some(URL.into()),
        pull_request_urls: Vec::new(),
        terminal: None,
        worktree: None,
        worktree_at: None,
        agent_session: None,
        host: None,
        unhealthy: None,
        unanswered_since: None,
        steer_working_since: None,
        parked_at: None,
        process_only: quark_systems::ProcessOnly::unknown(),
        started_at: None,
        no_sign_of_life_since: None,
        warnings: Vec::new(),
        session_ended: false,
    }
}

impl Harness {
    fn task(&self, state: TaskState) {
        self.tasks(vec![engine_task("ship", state)]);
    }

    fn tasks(&self, tasks: Vec<EngineTask>) {
        self.store
            .apply_snapshot(&self.project_id, &FleetSnapshot { tasks })
            .unwrap();
    }

    fn result(&self, state: GateState) {
        self.engine
            .set_evidence("ship", evidence("x", state), self.dir.path().into());
    }

    /// The pull request's head is now `head`, which changes `diff`.
    async fn push(&self, head: &str, diff: &str) {
        let state = match self.store.list_pull_requests(None, None).unwrap().first() {
            Some(pr) => pr.state,
            None => PullRequestState::Open,
        };
        self.forge.set(URL, forge_pr(head, state));
        self.forge.set_diff(URL, diff);
        self.center.refresh().await;
    }

    fn pr(&self) -> PullRequest {
        self.store.list_pull_requests(None, None).unwrap().remove(0)
    }

    fn statuses(&self) -> Vec<(String, StatusState)> {
        self.forge
            .posts()
            .into_iter()
            .filter_map(|p| match p {
                StubPost::Status { sha, status, .. } if status.context == "quark/verify" => {
                    Some((sha, status.state))
                }
                _ => None,
            })
            .collect()
    }

    fn comments(&self) -> Vec<String> {
        self.forge
            .posts()
            .into_iter()
            .filter_map(|p| match p {
                StubPost::Comment { body, .. } => Some(body),
                _ => None,
            })
            .collect()
    }

    fn told(&self) -> Vec<String> {
        self.engine
            .writes()
            .into_iter()
            .filter_map(|w| match w {
                StubWrite::Message { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn merges(&self) -> usize {
        self.engine
            .writes()
            .iter()
            .filter(|w| matches!(w, StubWrite::MergePullRequest { .. }))
            .count()
    }
}

#[tokio::test]
async fn nothing_runs_until_the_loop_is_turned_on() {
    let h = harness("schema: \"quark.project.v1\"\n").await;
    h.rounds.pass().await;
    assert!(h.engine.verified().is_empty() && h.forge.posts().is_empty());

    declare(h.dir.path(), ON);
    // A worker still at work has not handed its pull request in.
    h.task(TaskState::Running);
    h.rounds.pass().await;
    assert!(h.engine.verified().is_empty());
    h.task(TaskState::InReview);
    h.rounds.pass().await;
    assert_eq!(h.engine.verified()[0].sha, "aaa1111");
}

#[tokio::test]
async fn a_failed_round_goes_to_the_worker_and_the_next_push_gets_another() {
    let h = harness(ON).await;
    h.result(GateState::Failed);
    h.rounds.pass().await;
    let pr = h.pr();
    assert_eq!(pr.state, PullRequestState::Draft);
    assert_eq!(pr.rounds[0].state, RoundState::Failed);
    assert_eq!(
        h.statuses(),
        vec![
            ("aaa1111".into(), StatusState::Pending),
            ("aaa1111".into(), StatusState::Failure)
        ]
    );
    let comment = &h.comments()[0];
    assert!(comment.contains("| Checks | failed | test: failed (exit 1) |"));
    let told = h.told();
    assert_eq!(told.len(), 1);
    assert!(told[0].starts_with("Round 1 of Quark's review loop failed"));
    assert!(told[0].contains(pr.rounds[0].report_url.as_deref().unwrap()));

    // The same head is not judged twice.
    h.rounds.pass().await;
    assert_eq!(h.engine.verified().len(), 1);

    h.push("bbb2222", &DIFF.replace("+y", "+z")).await;
    h.result(GateState::Passed);
    h.rounds.pass().await;
    let pr = h.pr();
    assert_eq!(pr.state, PullRequestState::Open);
    assert_eq!(
        (pr.rounds[1].number, pr.rounds[1].state),
        (2, RoundState::Passed)
    );
    assert_eq!(h.told().len(), 1);
}

#[tokio::test]
async fn a_rebase_that_resolved_nothing_keeps_the_verdict() {
    let h = harness(ON).await;
    h.result(GateState::Passed);
    h.rounds.pass().await;
    h.push("bbb2222", &DIFF.replace("@@ -1 +1 @@", "@@ -9 +9 @@"))
        .await;
    h.rounds.pass().await;
    assert_eq!(h.engine.verified().len(), 1);
    let round = &h.pr().rounds[1];
    assert!(round.carried && round.state == RoundState::Passed && round.number == 1);
    assert_eq!(
        h.statuses().last().unwrap(),
        &("bbb2222".into(), StatusState::Success)
    );
    assert_eq!(h.comments().len(), 1);
}

#[tokio::test]
async fn standing_approval_waits_for_a_passed_round() {
    let h = harness(&format!("{ON}    # draft stays on\n")).await;
    declare(
        h.dir.path(),
        "verification:\n  loop: { enabled: true, draft: false }\n",
    );
    h.store
        .update_project(
            &h.project_id,
            quark_systems::UpdateProject {
                standing_approval: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    h.center.refresh().await;
    assert_eq!(h.merges(), 0);
    h.result(GateState::Passed);
    h.rounds.pass().await;
    assert!(!h
        .forge
        .posts()
        .iter()
        .any(|p| matches!(p, StubPost::Draft { .. })));
    h.center.refresh().await;
    assert_eq!(h.merges(), 1);
}

#[tokio::test]
async fn a_round_that_cannot_run_blames_nobody() {
    let h = harness(ON).await;
    h.engine.fail_writes(Some("the clone is gone"));
    h.rounds.pass().await;
    let round = &h.pr().rounds[0];
    assert_eq!(round.state, RoundState::Error);
    assert_eq!(h.statuses().last().unwrap().1, StatusState::Error);
    assert!(h.comments().is_empty() && h.told().is_empty());
}

#[tokio::test]
async fn a_passed_draft_is_marked_ready_once_github_answers_again() {
    let h = harness(ON).await;
    h.result(GateState::Passed);
    h.forge.set_stuck_drafts(true);
    h.rounds.pass().await;
    assert_eq!(h.pr().rounds[0].state, RoundState::Passed);
    assert_eq!(h.pr().state, PullRequestState::Draft);
    h.forge.set_stuck_drafts(false);
    h.rounds.pass().await;
    assert_eq!(h.pr().state, PullRequestState::Open);
    assert_eq!(h.engine.verified().len(), 1);

    // Made a draft by a person since: it stays one.
    h.forge
        .set(URL, forge_pr("aaa1111", PullRequestState::Draft));
    h.center.refresh().await;
    h.rounds.pass().await;
    assert_eq!(h.pr().state, PullRequestState::Draft);
}

#[tokio::test]
async fn turning_the_loop_off_makes_its_drafts_ready() {
    let h = harness(ON).await;
    h.result(GateState::Failed);
    h.rounds.pass().await;
    assert_eq!(h.pr().state, PullRequestState::Draft);
    declare(h.dir.path(), "schema: \"quark.project.v1\"\n");
    h.rounds.pass().await;
    assert_eq!(h.pr().state, PullRequestState::Open);
}

fn found(findings: Vec<Finding>) -> ReviewStage {
    ReviewStage::Done {
        review: Review {
            features: Vec::new(),
            summary: "Read it all.".into(),
            findings,
        },
        harness: "codex".into(),
        model: Some("gpt".into()),
    }
}

fn finding(severity: Severity, line: Option<u32>, message: &str) -> Finding {
    Finding {
        severity,
        path: line.map(|_| "./a".into()),
        line,
        message: message.into(),
    }
}

impl Harness {
    fn review_status(&self) -> Option<(StatusState, String)> {
        self.forge.posts().into_iter().rev().find_map(|p| match p {
            StubPost::Status { status, .. } if status.context == "quark/review" => {
                Some((status.state, status.description))
            }
            _ => None,
        })
    }

    fn posted_reviews(&self) -> Vec<NewReview> {
        self.forge
            .posts()
            .into_iter()
            .filter_map(|p| match p {
                StubPost::Review { review, .. } => Some(review),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test]
async fn a_blocking_finding_fails_the_round_until_it_is_fixed() {
    let h = harness(ON).await;
    h.result(GateState::Passed);
    h.engine.set_review(vec![
        ReviewStage::Running {
            harness: Some("codex".into()),
            model: None,
        },
        found(vec![
            finding(Severity::Blocking, Some(1), "Loses x for @matt."),
            finding(Severity::Suggestion, None, "Name it better."),
        ]),
    ]);
    h.rounds.pass().await;

    let pr = h.pr();
    let round = &pr.rounds[0];
    assert_eq!(
        (round.state, pr.state),
        (RoundState::Failed, PullRequestState::Draft)
    );
    let stage = &round.stages[1];
    assert_eq!(stage.kind, RoundStageKind::Review);
    assert_eq!(
        stage.summary.as_deref(),
        Some("1 blocking finding, 1 suggestion")
    );
    let review = round.review.as_ref().unwrap();
    assert_eq!(review.findings[0].path.as_deref(), Some("a"));
    assert!(review.url.is_some());

    let posted = h.posted_reviews().remove(0);
    assert!(posted.request_changes && posted.commit == "aaa1111");
    assert_eq!(
        (posted.comments[0].path.as_str(), posted.comments[0].line),
        ("a", 1)
    );
    assert!(!posted.comments[0].body.contains("@matt"));
    assert!(posted.body.contains("Name it better.") && posted.body.contains("codex (gpt)"));
    assert_eq!(h.review_status().unwrap().0, StatusState::Failure);
    assert_eq!(h.statuses().last().unwrap().1, StatusState::Success);
    let told = h.told().remove(0);
    assert!(told.contains("a:1: Loses x"), "{told}");
    assert!(!told.contains("Name it better."), "{told}");

    // The next reviewer hears of it, and a passed round lifts the request.
    h.push("bbb2222", &DIFF.replace("+y", "+z")).await;
    h.engine.set_review(vec![found(vec![])]);
    h.rounds.pass().await;
    let (asked, ended) = h.engine.reviews();
    assert!(asked[1].brief.contains("- blocking: a:1: Loses x"));
    assert_eq!(asked[1].branch, "quark/ship");
    assert_eq!(ended, ["review.ship.1", "review.ship.2"]);
    assert_eq!(h.pr().rounds[1].state, RoundState::Passed);
    assert_eq!(h.pr().state, PullRequestState::Open);
    let dismissed = |h: &Harness| {
        let posts = h.forge.posts();
        posts
            .iter()
            .filter(|p| matches!(p, StubPost::Dismiss { .. }))
            .count()
    };
    assert_eq!(dismissed(&h), 1);
    assert_eq!(h.review_status().unwrap().0, StatusState::Success);
}

#[tokio::test]
async fn nobody_reviews_a_change_whose_checks_fail() {
    let h = harness(ON).await;
    h.result(GateState::Failed);
    h.rounds.pass().await;
    assert!(h.engine.reviews().0.is_empty());
    let round = &h.pr().rounds[0];
    assert_eq!(round.stages.last().unwrap().state, GateState::Skipped);
    assert_eq!(h.review_status().unwrap().0, StatusState::Error);
}

#[tokio::test]
async fn a_review_that_never_ends_or_is_overtaken_blames_nobody() {
    let h = harness(ON).await;
    h.result(GateState::Passed);
    h.engine.set_review(vec![ReviewStage::Running {
        harness: None,
        model: None,
    }]);
    h.rounds.pass().await;
    let round = &h.pr().rounds[0];
    assert_eq!(round.state, RoundState::Error);
    assert!(round.error.as_deref().unwrap().contains("did not finish"));
    assert_eq!(h.engine.reviews().1.len(), 1);
    assert!(h.told().is_empty() && h.posted_reviews().is_empty());
    assert_eq!(h.statuses().last().unwrap().1, StatusState::Success);
    assert_eq!(h.review_status().unwrap().0, StatusState::Error);
}

#[tokio::test]
async fn the_projects_settings_say_who_reviews_and_what_blocks() {
    let h = harness(ON).await;
    std::fs::write(h.dir.path().join("p/rules.md"), "Never use unwrap.").unwrap();
    declare(
        h.dir.path(),
        "verification:\n  loop:\n    enabled: true\n    review:\n      \
         reviewer: { harness: pi, model: m }\n      \
         block_on: [blocking, suggestion]\n      rules: rules.md\n",
    );
    h.result(GateState::Passed);
    h.engine.set_review(vec![found(vec![finding(
        Severity::Suggestion,
        None,
        "Name it better.",
    )])]);
    h.rounds.pass().await;
    let asked = h.engine.reviews().0.remove(0);
    let ReviewerChoice::Agent(agent) = &asked.reviewer else {
        panic!("{asked:?}")
    };
    assert_eq!(
        (agent.harness.as_str(), agent.model.as_deref()),
        ("pi", Some("m"))
    );
    assert!(asked.brief.contains("Never use unwrap."));
    assert_eq!(h.pr().rounds[0].state, RoundState::Failed);

    declare(
        h.dir.path(),
        "verification:\n  loop: { enabled: true, review: { enabled: false } }\n",
    );
    h.push("ccc3333", &DIFF.replace("+y", "+w")).await;
    h.rounds.pass().await;
    assert_eq!(h.engine.reviews().0.len(), 1);
    assert_eq!(h.pr().rounds[1].state, RoundState::Passed);
}

fn questions(h: &Harness) -> Vec<quark_systems::Decision> {
    h.store.list_decisions(Some(DecisionState::Open)).unwrap()
}

/// Answers the one open question, as the API does.
async fn answer(h: &Harness, text: &str) {
    let d = questions(h).remove(0);
    h.rounds
        .answer(&h.pr().id, text, None, "matt")
        .await
        .unwrap();
    h.store.answer_decision(&d.id, text, "matt").unwrap();
}

async fn fail(h: &Harness, head: &str) {
    h.push(head, &DIFF.replace("+y", &format!("+{head}"))).await;
    h.result(GateState::Failed);
    h.rounds.pass().await;
}

const TWICE: &str =
    "verification:\n  loop: { enabled: true, max_rounds: 2, review: { enabled: false } }\n";

#[tokio::test]
async fn after_the_last_round_a_person_decides_and_may_send_the_worker_on() {
    let h = harness(TWICE).await;
    fail(&h, "bbb1111").await;
    assert_eq!((h.told().len(), questions(&h).len()), (1, 0));
    fail(&h, "bbb2222").await;
    // The worker waits for the answer.
    assert_eq!(h.told().len(), 1);
    let d = &questions(&h)[0];
    assert!(d.question.contains("failed 2 rounds in a row"), "{d:?}");
    let context = d.brief.context.as_deref().unwrap();
    assert!(context.contains("- Round 1 failed: Checks") && context.contains("- Round 2 failed"));
    assert_eq!(d.brief.recommended.as_deref(), Some("Keep fixing"));
    h.rounds.pass().await;
    assert_eq!(questions(&h).len(), 1);

    answer(&h, "Skip the flaky case").await;
    let told = h.told();
    assert!(told[1].starts_with("Round 2 of") && told[1].ends_with("Skip the flaky case"));
    // Two more rounds before the next question.
    fail(&h, "bbb3333").await;
    assert_eq!((h.told().len(), questions(&h).len()), (3, 0));
    fail(&h, "bbb4444").await;
    assert_eq!((h.told().len(), questions(&h).len()), (3, 1));

    // Someone fixed it meanwhile: nothing is left to ask.
    h.push("bbb5555", &DIFF.replace("+y", "+fixed")).await;
    h.result(GateState::Passed);
    h.rounds.pass().await;
    assert!(questions(&h).is_empty());
}

#[tokio::test]
async fn going_back_to_a_change_that_passed_closes_the_question() {
    let h = harness(
        "verification:\n  loop: { enabled: true, max_rounds: 1, review: { enabled: false } }\n",
    )
    .await;
    h.result(GateState::Passed);
    h.rounds.pass().await;
    fail(&h, "bbb1111").await;
    assert_eq!(questions(&h).len(), 1);
    h.push("bbb2222", DIFF).await;
    h.rounds.pass().await;
    assert!(questions(&h).is_empty());
    assert_eq!(h.engine.verified().len(), 2);
}

#[tokio::test]
async fn an_accepted_change_is_ready_and_stays_so_over_a_rebase() {
    let h = harness(
        "verification:\n  loop: { enabled: true, max_rounds: always_escalate, review: { enabled: false } }\n",
    )
    .await;
    h.result(GateState::Failed);
    h.rounds.pass().await;
    assert!(h.told().is_empty());
    assert_eq!(h.pr().state, PullRequestState::Draft);
    assert!(quarkd::review_loop::holds(&h.store, &h.pr()).await);

    // A push that Quark has not read yet is not what was asked about.
    h.forge.set(URL, forge_pr("ccc", PullRequestState::Draft));
    let id = h.pr().id;
    let refused = h.rounds.answer(&id, "Accept it as it is", None, "matt");
    assert!(refused.await.is_err());
    assert_eq!(h.pr().rounds[0].accepted_by, None);
    h.forge
        .set(URL, forge_pr("aaa1111", PullRequestState::Draft));

    answer(&h, "Accept it as it is").await;
    let pr = h.pr();
    assert_eq!(pr.state, PullRequestState::Open);
    assert_eq!(pr.rounds[0].state, RoundState::Failed);
    assert_eq!(pr.rounds[0].accepted_by.as_deref(), Some("matt"));
    assert!(!quarkd::review_loop::holds(&h.store, &pr).await);
    assert_eq!(h.statuses().last().unwrap().1, StatusState::Success);
    let comment = h.comments().pop().unwrap();
    assert!(comment.contains("Accepted after round 1") && !comment.contains("matt"));

    h.push("bbb2222", &DIFF.replace("@@ -1 +1 @@", "@@ -9 +9 @@"))
        .await;
    h.rounds.pass().await;
    assert_eq!(h.engine.verified().len(), 1);
    assert!(!quarkd::review_loop::holds(&h.store, &h.pr()).await);
    assert!(questions(&h).is_empty() && h.told().is_empty());
}

#[tokio::test]
async fn a_worker_that_disagrees_gets_a_person_to_decide() {
    let h = harness(ON).await;
    h.result(GateState::Failed);
    h.rounds.pass().await;
    assert!(h.told()[0].contains("disputed: <why>"));
    let task = h.pr().task_id.unwrap();
    let say = |kind: &str, note: &str, at: u64| {
        let line = StatusEntry {
            kind: kind.into(),
            decision_key: None,
            note: note.into(),
            raw: format!("{kind}: {note}"),
        };
        h.store.apply_status(&task, at, &[line], at + 1).unwrap();
    };
    // A `done` may only be ahead of its push.
    say("done", "pushed", 0);
    h.rounds.pass().await;
    assert!(questions(&h).is_empty());
    say("disputed", "the test is wrong", 1);
    // It pushed after all, and the pull request was not read again yet.
    h.forge.set(URL, forge_pr("ccc", PullRequestState::Draft));
    h.rounds.pass().await;
    assert!(questions(&h).is_empty());
    h.forge
        .set(URL, forge_pr("aaa1111", PullRequestState::Draft));
    h.rounds.pass().await;
    let d = &questions(&h)[0];
    assert!(d.question.starts_with("The worker disagrees with round 1"));
    assert!((d.brief.context.as_deref().unwrap()).starts_with("The worker says: the test is wrong"));
    assert_eq!(d.brief.recommended, None);

    answer(&h, "Keep fixing").await;
    assert!(h.told()[1].ends_with("wants it fixed."));
    h.rounds.pass().await;
    assert!(questions(&h).is_empty());

    // Turned off, the loop asks nothing more.
    say("disputed", "still wrong", 2);
    h.rounds.pass().await;
    assert_eq!(questions(&h).len(), 1);
    declare(h.dir.path(), "schema: \"quark.project.v1\"\n");
    h.rounds.pass().await;
    assert!(questions(&h).is_empty());
}

fn tried(name: &str, result: FeatureOutcome, note: &str, evidence: &[&str]) -> FeatureResult {
    FeatureResult {
        feature: name.into(),
        result,
        note: note.into(),
        evidence: evidence.iter().map(|e| e.to_string()).collect(),
    }
}

fn verified(features: Vec<FeatureResult>) -> ReviewStage {
    ReviewStage::Done {
        review: Review {
            summary: "Used it.".into(),
            findings: Vec::new(),
            features,
        },
        harness: "claude".into(),
        model: None,
    }
}

#[tokio::test]
async fn a_feature_that_does_not_work_fails_the_round_with_its_evidence() {
    let h = harness(ON).await;
    h.result(GateState::Passed);
    h.forge
        .set_directories(".agents/skills", &["verify-app", "beads", "verify-"]);
    // The verifier is the round's second review task.
    let tree = h.dir.path().join("tree");
    std::fs::create_dir_all(tree.join(".quark-evidence")).unwrap();
    std::fs::write(tree.join(".quark-evidence/a.png"), b"\x89PNG").unwrap();
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    std::fs::write(
        tree.join(".quark-evidence/out.log"),
        format!("500 {secret}"),
    )
    .unwrap();
    h.tasks(vec![
        engine_task("ship", TaskState::InReview),
        EngineTask {
            kind: Some(TaskKind::Review),
            pull_request_url: None,
            worktree: Some(tree.to_str().unwrap().into()),
            ..engine_task("review.ship.2", TaskState::Running)
        },
    ]);
    h.engine.set_review(vec![
        found(vec![]),
        ReviewStage::Running {
            harness: Some("claude".into()),
            model: None,
        },
        verified(vec![
            tried(
                "sign-in",
                FeatureOutcome::Passed,
                "",
                &[".quark-evidence/a.png"],
            ),
            tried(
                "search",
                FeatureOutcome::Failed,
                "An empty query answers 500.",
                &[".quark-evidence/out.log", "../../etc/passwd"],
            ),
        ]),
    ]);
    h.rounds.pass().await;

    let pr = h.pr();
    let round = &pr.rounds[0];
    assert_eq!(round.state, RoundState::Failed);
    let stage = round.stages.last().unwrap();
    assert_eq!(
        (stage.kind, stage.summary.as_deref()),
        (RoundStageKind::Verify, Some("1 of 2 features failed"))
    );
    let v = &round.verifications[0];
    assert_eq!(v.skill, ".agents/skills/verify-app");
    assert!(v.task_id.is_some() && v.features.len() == 2);
    let (asked, ended) = h.engine.reviews();
    assert!(asked[1]
        .brief
        .contains("`.agents/skills/verify-app/SKILL.md`"));
    assert_eq!(ended.len(), 2);

    // Its files are kept with the gates' evidence, without secrets.
    let ws = quarkd::engine::WorkspaceRef {
        project_id: h.project_id.clone(),
        root: h.dir.path().into(),
    };
    let e = h.engine.gate_evidence(&ws, "ship").await.unwrap().unwrap();
    assert_eq!(
        e.gates.iter().map(|g| g.kind).collect::<Vec<_>>(),
        [GateKind::Checks, GateKind::Verify]
    );
    let search = &e.gates[1].cases[1];
    assert!(search
        .message
        .as_deref()
        .unwrap()
        .contains("passwd was not kept"));
    let log = h
        .engine
        .gate_artifact(&ws, "ship", &search.artifacts[0].id)
        .unwrap();
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.starts_with("500") && !log.contains(&secret), "{log}");

    let comment = h.comments().remove(0);
    assert!(comment.contains("| search | failed | An empty query answers 500."));
    assert!(comment.contains("out.log") && !comment.contains(&secret));
    assert_eq!(h.statuses().last().unwrap().1, StatusState::Failure);
    assert_eq!(h.review_status().unwrap().0, StatusState::Success);
    assert!(h.told()[0].contains("search (app): An empty query answers 500."));

    // The next verifier tries it again.
    h.push("bbb2222", &DIFF.replace("+y", "+z")).await;
    h.result(GateState::Passed);
    h.engine.set_review(vec![
        found(vec![]),
        verified(vec![tried("search", FeatureOutcome::Passed, "", &[])]),
    ]);
    h.rounds.pass().await;
    assert!(h.engine.reviews().0[3].brief.contains("- search (app)"));
    assert_eq!(h.pr().rounds[1].state, RoundState::Passed);
}

#[tokio::test]
async fn declared_drivers_run_one_after_the_other_and_a_broken_one_blames_nobody() {
    let h = harness(ON).await;
    declare(
        h.dir.path(),
        "verification: { loop: { enabled: true, review: { enabled: false } } }\n\
         workspace:\n  sources:\n    - name: quark\n      verification:\n        drivers:\n\
         \x20         - { surface: web, skill: tools/verify-web, scope: all }\n\
         \x20         - { surface: cli, skill: tools/verify-cli }\n",
    );
    h.result(GateState::Passed);
    h.engine.set_review(vec![
        verified(vec![tried("home", FeatureOutcome::Skipped, "no port", &[])]),
        verified(vec![tried("run", FeatureOutcome::Passed, "", &[])]),
    ]);
    h.rounds.pass().await;
    let round = h.pr().rounds.remove(0);
    assert_eq!(round.state, RoundState::Passed);
    assert_eq!(
        round.stages.last().unwrap().summary.as_deref(),
        Some("1 feature passed, 1 not tried")
    );
    let briefs = h.engine.reviews().0;
    assert!(briefs[0].brief.contains("driver for `web`"));
    assert!(briefs[0].brief.contains("Try every feature") && briefs.len() == 2);
    assert!(h.comments()[0].contains("| home | not tried | no port |"));

    h.push("bbb2222", &DIFF.replace("+y", "+z")).await;
    h.engine
        .set_review(vec![ReviewStage::Failed("it crashed".into())]);
    h.rounds.pass().await;
    let round = h.pr().rounds.remove(1);
    assert_eq!(round.state, RoundState::Error);
    assert!(round
        .error
        .unwrap()
        .contains("tools/verify-web did not work: it crashed"));
    assert_eq!(h.statuses().last().unwrap().1, StatusState::Error);
    assert!(h.told().is_empty());
}

fn pending_start(
    h: &Harness,
    engine_id: &str,
) -> (quark_systems::StartedBy, quark_systems::Accountable) {
    // Let the review task's row land, taking the held start with it.
    h.tasks(vec![
        engine_task("ship", TaskState::InReview),
        engine_task(engine_id, TaskState::Running),
    ]);
    let id = h
        .store
        .task_id_for_engine(&h.project_id, engine_id)
        .unwrap()
        .unwrap_or_else(|| panic!("no task for {engine_id}"));
    let task = h.store.get_task(&id).unwrap();
    (
        task.started_by
            .unwrap_or_else(|| panic!("no started_by for {engine_id}")),
        task.accountable
            .unwrap_or_else(|| panic!("no accountable for {engine_id}")),
    )
}

fn oidc_person(subject: &str, name: &str) -> quarkd::person::Person {
    quarkd::person::Person::from_oidc(
        "https://id.example".into(),
        subject.into(),
        Some(name.into()),
        None,
    )
    .unwrap()
}

#[tokio::test]
async fn a_reviewer_is_quark_started_and_the_task_under_review_is_accountable() {
    let h = harness(ON).await;
    // The Project's owner is someone else: the task under review's
    // accountable person must win over the owner.
    h.store
        .set_project_owner(
            &h.project_id,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_owner",
                Some("Project Owner"),
                "1",
                "owner",
            ),
        )
        .unwrap();
    h.store
        .record_task_start(
            &h.project_id,
            "ship",
            quarkd::store::attribution::StarterInput::Coordinator,
            &quarkd::store::attribution::accountable_for(
                Some(&oidc_person("task_ada", "Task Ada")),
                None,
                None,
            ),
            None,
        )
        .unwrap();
    h.result(GateState::Passed);
    h.engine.set_review(vec![found(vec![])]);
    h.rounds.pass().await;

    let (started, accountable) = pending_start(&h, "review.ship.1");
    assert_eq!(
        (
            started.kind,
            started.r#ref.as_deref(),
            started.person.is_none()
        ),
        (quark_systems::StarterKind::Quark, Some("review"), true)
    );
    assert_eq!(accountable.source, quark_systems::AccountableSource::Asked);
    let person = accountable.person.unwrap();
    assert_eq!(
        (person.name.as_deref(), person.proof.as_str()),
        (Some("Task Ada"), "oidc")
    );
    assert!(person.id.starts_with("per_"));
}

#[tokio::test]
async fn a_reviewer_of_a_task_recorded_as_not_known_takes_the_project_owner() {
    let h = harness(ON).await;
    h.store
        .set_project_owner(
            &h.project_id,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_owner",
                Some("Project Owner"),
                "1",
                "owner",
            ),
        )
        .unwrap();
    // The task under review has a record, but its accountable is
    // not known: the Project's owner is accountable instead.
    h.store
        .record_task_start(
            &h.project_id,
            "ship",
            quarkd::store::attribution::StarterInput::Coordinator,
            &quarkd::store::attribution::accountable_for(None, None, None),
            None,
        )
        .unwrap();
    h.result(GateState::Passed);
    h.engine.set_review(vec![found(vec![])]);
    h.rounds.pass().await;

    let (started, accountable) = pending_start(&h, "review.ship.1");
    assert_eq!(
        (started.kind, started.r#ref.as_deref()),
        (quark_systems::StarterKind::Quark, Some("review"))
    );
    assert_eq!(accountable.source, quark_systems::AccountableSource::Owner);
    assert_eq!(
        accountable.person.unwrap().name.as_deref(),
        Some("Project Owner")
    );
}

#[tokio::test]
async fn a_reviewer_of_a_task_with_an_unknown_accountable_source_takes_the_project_owner() {
    let h = harness(ON).await;
    h.store
        .set_project_owner(
            &h.project_id,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_owner",
                Some("Project Owner"),
                "1",
                "owner",
            ),
        )
        .unwrap();
    // The task under review names a source this version does not
    // know: fall back to the Project's owner.
    let raw = rusqlite::Connection::open(h.dir.path().join("quark.db")).unwrap();
    raw.execute(
        "UPDATE tasks SET accountable_source = 'future-source', \
         accountable_issuer = 'https://id.example', \
         accountable_subject = 'task_ada', accountable_name = 'Task Ada', \
         accountable_proof = 'oidc' WHERE engine_id = 'ship'",
        [],
    )
    .unwrap();
    drop(raw);
    h.result(GateState::Passed);
    h.engine.set_review(vec![found(vec![])]);
    h.rounds.pass().await;

    let (started, accountable) = pending_start(&h, "review.ship.1");
    assert_eq!(
        (started.kind, started.r#ref.as_deref()),
        (quark_systems::StarterKind::Quark, Some("review"))
    );
    assert_eq!(accountable.source, quark_systems::AccountableSource::Owner);
    assert_eq!(
        accountable.person.unwrap().name.as_deref(),
        Some("Project Owner")
    );
}

#[tokio::test]
async fn a_reviewer_keeps_the_former_owner_after_an_owner_change() {
    let h = harness(ON).await;
    let first = quarkd::store::ProjectOwner::from_github(
        "https://cp.example",
        "usr_first",
        Some("First Owner"),
        "1",
        "first",
    );
    let second = quarkd::store::ProjectOwner::from_github(
        "https://cp.example",
        "usr_second",
        Some("Second Owner"),
        "2",
        "second",
    );
    h.store.set_project_owner(&h.project_id, &first).unwrap();
    // The task under review was accountable to the first owner.
    h.store
        .record_task_start(
            &h.project_id,
            "ship",
            quarkd::store::attribution::StarterInput::Coordinator,
            &quarkd::store::attribution::accountable_for(None, Some(&first), None),
            None,
        )
        .unwrap();
    h.store.set_project_owner(&h.project_id, &second).unwrap();
    h.result(GateState::Passed);
    h.engine.set_review(vec![found(vec![])]);
    h.rounds.pass().await;

    let (_, accountable) = pending_start(&h, "review.ship.1");
    assert_eq!(accountable.source, quark_systems::AccountableSource::Owner);
    assert_eq!(
        accountable.person.unwrap().name.as_deref(),
        Some("First Owner")
    );
}

#[tokio::test]
async fn a_verifier_is_quark_started_and_the_project_owner_is_accountable() {
    let h = harness(ON).await;
    declare(
        h.dir.path(),
        "verification: { loop: { enabled: true, review: { enabled: false } } }\n\
         workspace:\n  sources:\n    - name: quark\n      verification:\n        drivers:\n\
         \x20         - { surface: web, skill: tools/verify-web, scope: all }\n",
    );
    h.store
        .set_project_owner(
            &h.project_id,
            &quarkd::store::ProjectOwner::from_github(
                "https://cp.example",
                "usr_owner",
                Some("Project Owner"),
                "1",
                "owner",
            ),
        )
        .unwrap();
    h.result(GateState::Passed);
    h.engine.set_review(vec![verified(vec![tried(
        "home",
        FeatureOutcome::Passed,
        "",
        &[],
    )])]);
    h.rounds.pass().await;
    assert_eq!(h.pr().rounds[0].state, RoundState::Passed);

    let (started, accountable) = pending_start(&h, "review.ship.1");
    assert_eq!(
        (started.kind, started.r#ref.as_deref()),
        (quark_systems::StarterKind::Quark, Some("verification"))
    );
    assert_eq!(accountable.source, quark_systems::AccountableSource::Owner);
    assert_eq!(
        accountable.person.unwrap().name.as_deref(),
        Some("Project Owner")
    );
}

#[tokio::test]
async fn a_failed_attribution_record_does_not_stop_the_review() {
    let h = harness(ON).await;
    h.result(GateState::Passed);
    h.engine.set_review(vec![found(vec![])]);
    // Recording goes to the pending table first (there is no task row
    // for a reviewer yet); dropping it behind the store's back makes
    // the record fail, and the review must start all the same.
    let raw = rusqlite::Connection::open(h.dir.path().join("quark.db")).unwrap();
    raw.execute("DROP TABLE pending_task_attribution", [])
        .unwrap();
    drop(raw);
    h.rounds.pass().await;
    assert_eq!(h.engine.reviews().0.len(), 1);
    assert_eq!(h.pr().rounds[0].state, RoundState::Passed);
}

#[tokio::test]
async fn a_repo_gets_its_driver_asked_for_once_and_checked_every_week() {
    let mut h = harness(ON).await;
    let log =
        Arc::new(quark_eventlog::SqliteEventLog::open(h.dir.path().join("events.db")).unwrap());
    let triggers = quarkd::native_triggers::Triggers::open(
        h.store.clone(),
        log,
        h.engine.clone(),
        &h.dir.path().join("channels"),
    )
    .await
    .unwrap()
    .engine();
    h.rounds = ReviewLoop::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .with_review_times(Duration::from_millis(1), Duration::from_millis(50))
        .with_triggers(Some(triggers.clone()));
    let project = quark_core::ProjectId::from(h.project_id.as_str());

    // No driver: the step is skipped and the coordinator told, once.
    for (sha, y) in [("aaa1111", "+y"), ("bbb2222", "+z")] {
        h.push(sha, &DIFF.replace("+y", y)).await;
        h.result(GateState::Passed);
        h.engine.set_review(vec![found(vec![])]);
        h.rounds.pass().await;
    }
    assert_eq!(h.pr().rounds.len(), 2);
    assert_eq!(h.pr().rounds[1].state, RoundState::Passed);
    let notes = triggers.inbox(&project).await;
    assert_eq!(notes.len(), 1);
    assert!(notes[0].body.contains("quark-systems/quark has no"));
    assert!(notes[0].body.contains("`create-verification`"));
    assert!(triggers.rules(&project).await.is_empty());

    // Once it has one, a rule asks for a check every week.
    h.forge.set_directories(".agents/skills", &["verify-app"]);
    h.push("ccc3333", &DIFF.replace("+y", "+w")).await;
    h.result(GateState::Passed);
    h.engine.set_review(vec![found(vec![]), verified(vec![])]);
    h.rounds.pass().await;
    let rules = triggers.rules(&project).await;
    assert_eq!(rules.len(), 1);
    assert_eq!(
        rules[0].rule.id.as_str(),
        "verification-driver.quark-systems.quark.6dc785968122"
    );

    // It is made once; turning the step off ends it.
    h.rounds.pass().await;
    assert_eq!(triggers.rules(&project).await.len(), 1);
    declare(
        h.dir.path(),
        "verification: { loop: { enabled: true, verify: { enabled: false } } }\n",
    );
    h.rounds.pass().await;
    assert!(triggers.rules(&project).await.is_empty());
}
