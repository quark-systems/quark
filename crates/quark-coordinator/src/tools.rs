//! The coordinator's native tools.
//!
//! The coordinator acts only through these. They cover judgment: starting
//! work and writing its instructions, steering and answering workers,
//! choosing an agent when dispatch asks, and deciding what reaches the user.
//! Lifecycle steps the engine owns (gates, rebase, merge, recovery) are
//! deliberately absent; `clear` only tidies up after a task has finished.
//!
//! [`Hands`] carries a call out; quarkd implements it over the dispatcher,
//! the supervisor, the channels and Project memory. `load_skill` is answered
//! by the coordinator itself from the Project's prompt.

use async_trait::async_trait;
use quark_core::{CoreError, ProjectId, Result, TaskId};
use quark_systems::{DecisionBrief, DecisionOption, EvidenceLink};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// An agent choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// A worker's question, by its task and key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerQuestion {
    pub task: TaskId,
    pub key: String,
}

impl WorkerQuestion {
    /// The engine's id for the question, as `answer` addresses it.
    pub fn hold(&self) -> String {
        format!("{}:{}", self.task, self.key)
    }
}

/// A team in a split plan, and what it takes from the Project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedTeam {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Repos by name; all of the Project's when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// What a transfer plan hands to another Project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedTransfer {
    /// The Project that takes it, by id or name.
    pub to: String,
    /// Everything, and archive this Project; the lists stay empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memories: Vec<String>,
    /// By number, such as `D-3`, or by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
}

/// One tool call, as recorded in the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolCall {
    /// Every task with its state.
    Fleet {},
    /// Whether Quark can do work now: worker hosts, workers waiting or
    /// blocked, failed starts, accounts and this machine, in plain words.
    SystemHealth {},
    /// One task: its instructions, state and recent worker messages.
    Task { task: TaskId },
    /// What a running worker's terminal shows now.
    Screen { task: TaskId },
    /// A skill's full text.
    LoadSkill { name: String },
    /// Start a task. Dispatch picks the agent from the Project's rules;
    /// `rule` is the dispatch rule the coordinator matched it to, resolved
    /// in place of a classifier's answer. `agent` skips the rules and is
    /// taken only with `user_named` ([`ToolCall::parse`] refuses it
    /// otherwise), because a coordinator naming agents itself skipped the
    /// rules on every task.
    StartTask {
        title: String,
        brief: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<Agent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
        /// The user named `agent` for this task.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        user_named: bool,
        /// The Beads issue the task works on: the engine claims it when the
        /// task starts and closes it when its work lands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        /// A skill Quark ships that the worker follows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skill: Option<String>,
    },
    /// Send a running worker a message.
    Steer {
        task: TaskId,
        text: String,
        /// Interrupt the worker's turn first, so the message is read now.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
    /// Answer a worker's question.
    Answer {
        task: TaskId,
        key: String,
        answer: String,
    },
    /// Pick the agent for a task dispatch escalated: the dispatch rule it
    /// fits (`rule`), whose profile the rules then select, or one of that
    /// rule's own candidates (`rule` and `candidate`). `agent` is refused
    /// unless `user_named`: a coordinator naming agents itself picked from
    /// habit, not the rules as the user last set them.
    ChooseProfile {
        task: TaskId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<Agent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
        /// The rule's candidate to take, numbered from 1 in the rule's order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        candidate: Option<u32>,
        /// The user named `agent` for this task.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        user_named: bool,
    },
    /// Replace a task's worker in the same worktree.
    Relaunch {
        task: TaskId,
        note: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<Agent>,
    },
    /// Stop a task: it shows as cancelled and its open questions are
    /// withdrawn. Its worktree and any unlanded work are kept.
    Cancel { task: TaskId, reason: String },
    /// Clean up a done, failed or cancelled task: stop its session, give its worktree
    /// back and take it off the board, keeping its history. A worktree with
    /// unlanded work is kept and the task stays, unless `discard`, which
    /// throws away uncommitted changes (commits stay on the branch).
    Clear {
        task: TaskId,
        reason: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        discard: bool,
    },
    /// Take a stray pull request off its tasks and out of the PR center:
    /// one that does not exist, or that a worker only mentioned. Nothing
    /// changes on the forge.
    RemovePullRequest { url: String, reason: String },
    /// Merge a pull request the user asked to merge. `said` quotes the
    /// user's own words, which Quark looks for in what they wrote. `head`
    /// goes on with that ask on a head reworked to resolve a conflict, once
    /// the coordinator has looked at it. `cancel`
    /// calls off a merge asked for earlier.
    MergePullRequest {
        url: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        said: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cancel: bool,
    },
    /// Release a new head of a pull request Quark saw as a draft, so
    /// standing approval may merge it by itself again. `head` names
    /// the head that was looked at; a further push is held again.
    ReleaseMerge { url: String, head: String },
    /// Raise a decision only the user can make. Everything but `key` and
    /// `question` is the decision's brief ([`ToolCall::brief`]), the same
    /// record firstmate's coordinator attaches to a captain hold.
    AskUser {
        key: String,
        question: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
        /// Labels, or `{label, consequence}` objects.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<DecisionOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recommended: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recommended_why: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocks: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        evidence: Vec<EvidenceLink>,
        /// The worker's question this frames for the user: the user's
        /// answer goes to that worker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<WorkerQuestion>,
        /// Ask in the parent Project (the program office) instead: a
        /// decision that spans its teams. The answer wakes both
        /// coordinators.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        parent: bool,
    },
    /// Withdraw an open decision the coordinator asked, which no longer
    /// needs the user.
    WithdrawDecision { number: i64, reason: String },
    /// Retired: the coordinator's reply already shows in the user's chat,
    /// so a second copy doubled every message. Calls logged before still
    /// read; a new call is refused with [`TELL_USER_RETIRED`].
    TellUser { text: String },
    /// Keep a fact in Project memory (as a proposal the user reviews).
    Remember {
        fact: String,
        /// The memories it takes the place of, by key.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        replaces: Vec<String>,
    },
    /// Search the Project's memory, or read one in full.
    Recall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
    /// Propose replacing a Project memory's text.
    ReviseMemory {
        key: String,
        text: String,
        why: String,
    },
    /// Propose removing a Project memory.
    ForgetMemory {
        key: String,
        why: String,
        /// The doc that says it now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moved_to: Option<String>,
    },
    /// The Project's memory proposals: pending ones, or every one with how
    /// it was decided.
    MemoryProposals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
    },
    /// Withdraw a pending memory proposal the coordinator made.
    WithdrawMemory { id: String, reason: String },
    /// Vet an open memory proposal: a worker's learning, or one in the
    /// user's review queue.
    VetMemory {
        id: String,
        /// endorse, file or drop.
        verdict: String,
        /// endorse: the text to send on in place of the worker's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// endorse: the memories it takes the place of, by key.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        replaces: Vec<String>,
        /// file: the issue it was filed as.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issue: Option<String>,
        reason: String,
    },
    /// Mark an inbound message handled.
    AckMessage { channel: String, id: String },
    /// Publish a file, or text, to the Project's library.
    PublishArtifact {
        /// A file in the coordinator's workspace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Or the content itself, with `name` as its file name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slug: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The Project's library, or the artifacts matching `q` or `kind`.
    Artifacts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        q: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
    },
    /// One artifact's text, at its current version or `version`.
    ReadArtifact {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<i64>,
    },
    /// Mark a comment on an artifact addressed, saying what was done.
    ResolveComment {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The Project's issues: ready ones by default.
    Issues {
        /// ready, open, in_progress, blocked, closed or all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<String>,
        /// Words in the title, description or labels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        q: Option<String>,
        /// Another Project in the group whose issues to list instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// One issue with its links and comments.
    Issue { id: String },
    /// File a new issue.
    CreateIssue {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
        issue_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<u8>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocked_by: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    /// Change an issue: fields, status, a comment, links, or close it.
    UpdateIssue {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<u8>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add_labels: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove_labels: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// Close it with this reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        close: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
        /// Issues it now waits for.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocked_by: Vec<String>,
        /// Issues it no longer waits for (or is no longer linked to).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unlink: Vec<String>,
    },
    /// Ask a side chat that sent you a brief one question about it.
    ReadSideChat { id: String, question: String },
    /// Report what you did about a side chat's brief, on its trail.
    SideChatStatus { id: String, text: String },
    /// The Project's group: its parent (program office) and the teams
    /// beside it, or its own teams; the parent's open decisions and
    /// library.
    Group {},
    /// Tell the parent Project's coordinator how this team stands.
    ReportStatus { text: String },
    /// The group's memory: the parent Project's memories, which every
    /// team reads. One in full by `key`, else all of them.
    GroupMemory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// A parent's message to one of its teams' coordinators.
    SendToTeam { team: String, text: String },
    /// A parent hands work to a team: files an issue in the team's
    /// tracker and tells its coordinator.
    Handoff {
        team: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
        issue_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<u8>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
    },
    /// The plan to split this Project into teams, and what it would do.
    SplitPlan {},
    /// Write or change that plan. Only a person applies it.
    ProposeSplit {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        teams: Vec<PlannedTeam>,
        /// A JSON file in the workspace that holds the teams instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// The revision this changes; none for a first plan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<i64>,
    },
    /// The plan to hand work to another Project, and what it would do.
    TransferPlan {},
    /// Write or change that plan. Only a person applies it.
    ProposeTransfer {
        plan: PlannedTransfer,
        /// The revision this changes; none for a first plan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<i64>,
    },
}

impl ToolCall {
    pub fn name(&self) -> &'static str {
        match self {
            ToolCall::Fleet {} => "fleet",
            ToolCall::SystemHealth {} => "system_health",
            ToolCall::Task { .. } => "task",
            ToolCall::Screen { .. } => "screen",
            ToolCall::LoadSkill { .. } => "load_skill",
            ToolCall::StartTask { .. } => "start_task",
            ToolCall::Steer { .. } => "steer",
            ToolCall::Answer { .. } => "answer",
            ToolCall::ChooseProfile { .. } => "choose_profile",
            ToolCall::Relaunch { .. } => "relaunch",
            ToolCall::Cancel { .. } => "cancel",
            ToolCall::Clear { .. } => "clear",
            ToolCall::RemovePullRequest { .. } => "remove_pull_request",
            ToolCall::MergePullRequest { .. } => "merge_pull_request",
            ToolCall::ReleaseMerge { .. } => "release_merge",
            ToolCall::AskUser { .. } => "ask_user",
            ToolCall::WithdrawDecision { .. } => "withdraw_decision",
            ToolCall::TellUser { .. } => "tell_user",
            ToolCall::Remember { .. } => "remember",
            ToolCall::Recall { .. } => "recall",
            ToolCall::ReviseMemory { .. } => "revise_memory",
            ToolCall::ForgetMemory { .. } => "forget_memory",
            ToolCall::MemoryProposals { .. } => "memory_proposals",
            ToolCall::WithdrawMemory { .. } => "withdraw_memory",
            ToolCall::VetMemory { .. } => "vet_memory",
            ToolCall::AckMessage { .. } => "ack_message",
            ToolCall::PublishArtifact { .. } => "publish_artifact",
            ToolCall::Artifacts { .. } => "artifacts",
            ToolCall::ReadArtifact { .. } => "read_artifact",
            ToolCall::ResolveComment { .. } => "resolve_comment",
            ToolCall::Issues { .. } => "issues",
            ToolCall::Issue { .. } => "issue",
            ToolCall::CreateIssue { .. } => "create_issue",
            ToolCall::UpdateIssue { .. } => "update_issue",
            ToolCall::ReadSideChat { .. } => "read_side_chat",
            ToolCall::SideChatStatus { .. } => "side_chat_status",
            ToolCall::Group {} => "group",
            ToolCall::ReportStatus { .. } => "report_status",
            ToolCall::GroupMemory { .. } => "group_memory",
            ToolCall::SendToTeam { .. } => "send_to_team",
            ToolCall::Handoff { .. } => "handoff",
            ToolCall::SplitPlan {} => "split_plan",
            ToolCall::ProposeSplit { .. } => "propose_split",
            ToolCall::TransferPlan {} => "transfer_plan",
            ToolCall::ProposeTransfer { .. } => "propose_transfer",
        }
    }

    /// Whether the call changes anything. A turn with no changing call is a
    /// status acknowledgement in the efficiency figures.
    pub fn acts(&self) -> bool {
        !matches!(
            self,
            ToolCall::Fleet {}
                | ToolCall::SystemHealth {}
                | ToolCall::Task { .. }
                | ToolCall::Screen { .. }
                | ToolCall::LoadSkill { .. }
                | ToolCall::Recall { .. }
                | ToolCall::MemoryProposals { .. }
                | ToolCall::Artifacts { .. }
                | ToolCall::ReadArtifact { .. }
                | ToolCall::ReadSideChat { .. }
                | ToolCall::Issues { .. }
                | ToolCall::Issue { .. }
                | ToolCall::Group {}
                | ToolCall::GroupMemory { .. }
                | ToolCall::SplitPlan {}
                | ToolCall::TransferPlan {}
        )
    }

    /// The decision brief an `ask_user` call carries, asked by the
    /// coordinator; `None` for every other call.
    pub fn brief(&self) -> Option<DecisionBrief> {
        let ToolCall::AskUser {
            context,
            options,
            recommended,
            recommended_why,
            blocks,
            evidence,
            ..
        } = self
        else {
            return None;
        };
        Some(
            DecisionBrief {
                context: context.clone(),
                options: options.clone(),
                recommended: recommended.clone(),
                recommended_why: recommended_why.clone(),
                asked_by: Some("coordinator".into()),
                blocks: blocks.clone(),
                evidence: evidence.clone(),
                team: None,
            }
            .normalized(),
        )
    }

    /// Parse an MCP `tools/call` by name and arguments. Text fields must
    /// not be blank.
    pub fn parse(name: &str, args: &Value) -> std::result::Result<ToolCall, String> {
        if name == "tell_user" {
            return Err(TELL_USER_RETIRED.into());
        }
        if !catalog().iter().any(|t| t.name == name) {
            return Err(format!("unknown tool {name}"));
        }
        let mut obj = match args {
            Value::Object(m) => m.clone(),
            Value::Null => Default::default(),
            _ => return Err("arguments must be an object".into()),
        };
        obj.insert("tool".into(), Value::String(name.into()));
        let call: ToolCall =
            serde_json::from_value(Value::Object(obj)).map_err(|e| e.to_string())?;
        call.check()?;
        Ok(call)
    }

    fn check(&self) -> std::result::Result<(), String> {
        let blank = |field: &str, v: &str| {
            if v.trim().is_empty() {
                Err(format!("`{field}` must be non-empty text"))
            } else {
                Ok(())
            }
        };
        match self {
            ToolCall::Fleet {} | ToolCall::SystemHealth {} => Ok(()),
            ToolCall::Task { task } | ToolCall::Screen { task } => blank("task", task.as_str()),
            ToolCall::ChooseProfile {
                task,
                agent,
                rule,
                candidate,
                user_named,
            } => {
                blank("task", task.as_str())?;
                if *candidate == Some(0) {
                    return Err("`candidate` numbers a rule's candidates from 1".into());
                }
                match (agent, rule) {
                    (None, None) => Err("give `rule` or `agent`".into()),
                    (Some(_), Some(_)) => Err("give `rule` or `agent`, not both".into()),
                    (None, Some(r)) => blank("rule", r),
                    (Some(_), None) if candidate.is_some() => {
                        Err("`candidate` goes with `rule`, not `agent`".into())
                    }
                    (Some(_), None) if !user_named => Err(CHOOSE_PROFILE_AGENT.into()),
                    (Some(_), None) => Ok(()),
                }
            }
            ToolCall::LoadSkill { name } => blank("name", name),
            ToolCall::StartTask {
                title,
                brief,
                agent,
                rule,
                user_named,
                issue,
                ..
            } => {
                blank("title", title)?;
                blank("brief", brief)?;
                if let Some(i) = issue {
                    if !is_issue_id(i) {
                        return Err(format!(
                            "`issue` {i:?} is not an issue id such as quark-e1c"
                        ));
                    }
                }
                match (agent, rule) {
                    (Some(_), Some(_)) => Err("give `rule` or `agent`, not both".into()),
                    (Some(_), None) if !user_named => Err(START_TASK_AGENT.into()),
                    _ => Ok(()),
                }
            }
            ToolCall::Steer { task, text, .. } => {
                blank("task", task.as_str())?;
                blank("text", text)
            }
            ToolCall::Answer { task, key, answer } => {
                blank("task", task.as_str())?;
                blank("key", key)?;
                blank("answer", answer)
            }
            ToolCall::Relaunch { task, note, .. } => {
                blank("task", task.as_str())?;
                blank("note", note)
            }
            ToolCall::Cancel { task, reason } | ToolCall::Clear { task, reason, .. } => {
                blank("task", task.as_str())?;
                blank("reason", reason)
            }
            ToolCall::AskUser {
                key,
                question,
                context,
                options,
                recommended,
                answers,
                ..
            } => {
                blank("key", key)?;
                blank("question", question)?;
                if let Some(a) = answers {
                    blank("answers.task", a.task.as_str())?;
                    blank("answers.key", &a.key)?;
                }
                let labels: Vec<&str> = options
                    .iter()
                    .map(|o| o.label.trim())
                    .filter(|l| !l.is_empty())
                    .collect();
                if labels.len() < 2
                    || context.as_deref().is_none_or(|c| c.trim().is_empty())
                    || !recommended
                        .as_deref()
                        .is_some_and(|r| labels.contains(&r.trim()))
                {
                    return Err(ASK_USER_SHAPE.into());
                }
                Ok(())
            }
            ToolCall::WithdrawDecision { number, reason } => {
                if *number < 1 {
                    return Err("`number` is the decision's number, such as 16 for D-16".into());
                }
                blank("reason", reason)
            }
            ToolCall::TellUser { .. } => Err(TELL_USER_RETIRED.into()),
            ToolCall::Remember { fact, replaces } => {
                blank("fact", fact)?;
                replaceable(replaces)
            }
            ToolCall::Recall { key, query } => match (key, query) {
                (Some(_), Some(_)) => Err("give `key` or `query`, not both".into()),
                _ => Ok(()),
            },
            ToolCall::ReviseMemory { key, text, why } => {
                blank("key", key)?;
                blank("text", text)?;
                blank("why", why)
            }
            ToolCall::ForgetMemory { key, why, moved_to } => {
                blank("key", key)?;
                if let Some(doc) = moved_to {
                    blank("moved_to", doc)?;
                }
                blank("why", why)
            }
            ToolCall::MemoryProposals { state } => match state.as_deref() {
                None | Some("pending") | Some("all") => Ok(()),
                Some(s) => Err(format!("`state` is pending or all, not {s:?}")),
            },
            ToolCall::RemovePullRequest { url, reason } => {
                blank("url", url)?;
                blank("reason", reason)
            }
            ToolCall::MergePullRequest {
                url,
                said,
                head,
                cancel,
            } => {
                blank("url", url)?;
                if *cancel {
                    return Ok(());
                }
                match head {
                    Some(head) => blank("head", head),
                    None => blank("said", said),
                }
            }
            ToolCall::ReleaseMerge { url, head } => {
                blank("url", url)?;
                blank("head", head)
            }
            ToolCall::WithdrawMemory { id, reason } => {
                blank("id", id)?;
                blank("reason", reason)
            }
            ToolCall::VetMemory {
                id,
                verdict,
                text,
                replaces,
                issue,
                reason,
            } => {
                blank("id", id)?;
                blank("reason", reason)?;
                replaceable(replaces)?;
                if !replaces.is_empty() && verdict != "endorse" {
                    return Err("`replaces` goes with `endorse`".into());
                }
                match verdict.as_str() {
                    "endorse" => match text {
                        Some(t) => blank("text", t),
                        None => Ok(()),
                    },
                    "file" => match issue {
                        Some(i) if is_issue_id(i) => Ok(()),
                        _ => Err(
                            "`file` needs `issue`: the id of the issue you filed with `create_issue`"
                                .into(),
                        ),
                    },
                    "drop" => Ok(()),
                    v => Err(format!("`verdict` is endorse, file or drop, not {v:?}")),
                }
            }
            ToolCall::AckMessage { channel, id } => {
                blank("channel", channel)?;
                blank("id", id)
            }
            ToolCall::PublishArtifact {
                path,
                content,
                name,
                title,
                ..
            } => {
                blank("title", title)?;
                match (path, content) {
                    (Some(p), None) => blank("path", p),
                    (None, Some(c)) => {
                        blank("content", c)?;
                        match name {
                            Some(n) => blank("name", n),
                            None => Err("`content` needs `name`, the file name such as plan.md or report.html".into()),
                        }
                    }
                    _ => Err(
                        "give `path` (a file in your workspace) or `content` with `name`, not both"
                            .into(),
                    ),
                }
            }
            ToolCall::Artifacts { .. } => Ok(()),
            ToolCall::ReadArtifact { id, version } => {
                blank("id", id)?;
                match version {
                    Some(v) if *v < 1 => Err("`version` starts at 1".into()),
                    _ => Ok(()),
                }
            }
            ToolCall::ResolveComment { id, .. } => blank("id", id),
            ToolCall::ReadSideChat { id, question } => {
                blank("id", id)?;
                blank("question", question)
            }
            ToolCall::Issues { filter, .. } => match filter.as_deref() {
                None => Ok(()),
                Some(f) if ISSUE_FILTERS.contains(&f) => Ok(()),
                Some(f) => Err(format!(
                    "`filter` is one of {}, not {f:?}",
                    ISSUE_FILTERS.join(", ")
                )),
            },
            ToolCall::Issue { id } => issue_ref("id", id),
            ToolCall::CreateIssue {
                title,
                priority,
                blocked_by,
                parent,
                ..
            } => {
                blank("title", title)?;
                priority_ok(*priority)?;
                for b in blocked_by {
                    issue_ref("blocked_by", b)?;
                }
                match parent {
                    Some(p) => issue_ref("parent", p),
                    None => Ok(()),
                }
            }
            ToolCall::UpdateIssue {
                id,
                title,
                priority,
                add_labels,
                remove_labels,
                status,
                close,
                comment,
                description,
                blocked_by,
                unlink,
            } => {
                issue_ref("id", id)?;
                priority_ok(*priority)?;
                if let Some(t) = title {
                    blank("title", t)?;
                }
                if let Some(c) = comment {
                    blank("comment", c)?;
                }
                if let Some(r) = close {
                    blank("close", r)?;
                }
                if status.as_deref() == Some("closed") {
                    return Err("close an issue with `close` and the reason, not `status`".into());
                }
                if status.is_some() && close.is_some() {
                    return Err("give `status` or `close`, not both".into());
                }
                for b in blocked_by.iter().chain(unlink) {
                    issue_ref("blocked_by", b)?;
                }
                if title.is_none()
                    && description.is_none()
                    && priority.is_none()
                    && add_labels.is_empty()
                    && remove_labels.is_empty()
                    && status.is_none()
                    && close.is_none()
                    && comment.is_none()
                    && blocked_by.is_empty()
                    && unlink.is_empty()
                {
                    return Err("say what to change".into());
                }
                Ok(())
            }
            ToolCall::SideChatStatus { id, text } => {
                blank("id", id)?;
                blank("text", text)
            }
            ToolCall::Group {} => Ok(()),
            ToolCall::ReportStatus { text } => blank("text", text),
            ToolCall::GroupMemory { .. } => Ok(()),
            ToolCall::SendToTeam { team, text } => {
                blank("team", team)?;
                blank("text", text)
            }
            ToolCall::Handoff {
                team,
                title,
                priority,
                ..
            } => {
                blank("team", team)?;
                blank("title", title)?;
                priority_ok(*priority)
            }
            ToolCall::SplitPlan {} | ToolCall::TransferPlan {} => Ok(()),
            ToolCall::ProposeTransfer { plan, .. } => blank("to", &plan.to),
            ToolCall::ProposeSplit {
                teams,
                path: Some(path),
                ..
            } => {
                if !teams.is_empty() {
                    return Err("send `teams` or `path`, not both".into());
                }
                blank("path", path)
            }
            ToolCall::ProposeSplit { teams, .. } => check_teams(teams),
        }
    }
}

/// A split plan names its teams.
fn check_teams(teams: &[PlannedTeam]) -> std::result::Result<(), String> {
    if teams.is_empty() {
        return Err("`teams` must name at least one team".into());
    }
    match teams.iter().any(|t| t.name.trim().is_empty()) {
        true => Err("`name` must not be empty".into()),
        false => Ok(()),
    }
}

/// The teams in a split plan's file: the list `propose_split` takes as
/// `teams`, alone or under that key.
pub fn teams_in(body: &[u8]) -> std::result::Result<Vec<PlannedTeam>, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        teams: Vec<PlannedTeam>,
    }
    // Which of the two it is comes first, so the error names what is wrong in it.
    let v: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let teams = if v.is_array() {
        serde_json::from_value(v)
    } else {
        serde_json::from_value::<File>(v).map(|f| f.teams)
    }
    .map_err(|e| e.to_string())?;
    check_teams(&teams)?;
    Ok(teams)
}

/// The lists `issues` can show.
pub const ISSUE_FILTERS: &[&str] = &["ready", "open", "in_progress", "blocked", "closed", "all"];

fn issue_ref(field: &str, v: &str) -> std::result::Result<(), String> {
    let v = v.trim();
    // An issue in another Project: `<project>:<issue>`.
    let issue = match v.split_once(':') {
        Some((project, issue)) if !project.trim().is_empty() => issue.trim(),
        _ => v,
    };
    if is_issue_id(issue) {
        Ok(())
    } else {
        Err(format!(
            "`{field}` {v:?} is not an issue id such as quark-e1c, or <project>:<issue> such as Engine:eng-12"
        ))
    }
}

fn priority_ok(p: Option<u8>) -> std::result::Result<(), String> {
    match p {
        Some(n) if n > 4 => Err("`priority` is 0 (highest) to 4".into()),
        _ => Ok(()),
    }
}

/// `keys` can be memories another takes the place of: the user's standing
/// rules change only with the decisions behind them.
fn replaceable(keys: &[String]) -> Result<(), String> {
    for k in keys {
        let key = k.trim();
        if key.is_empty()
            || key.len() > 200
            || key.starts_with('-')
            || key.chars().any(char::is_control)
        {
            return Err(format!("`replaces`: {k:?} is not a memory key"));
        }
        if key.starts_with("quark-rule-") {
            return Err(format!(
                "`{key}` is a standing rule the user set: nothing takes its place but their new answer"
            ));
        }
    }
    Ok(())
}

/// Why `start_task` refuses an `agent`, and what to do instead.
/// Whether `s` reads as an issue id: a Beads id (a prefix, a dash, then
/// letters, digits, dots or dashes: `quark-e1c`, `gluon-12.3`) or a GitHub
/// issue (`quark#42`).
pub fn is_issue_id(s: &str) -> bool {
    // A GitHub issue: `quark#42`.
    if let Some((repo, n)) = s.rsplit_once('#') {
        return s.len() <= 120
            && !repo.is_empty()
            && repo
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit());
    }
    let Some((prefix, rest)) = s.split_once('-') else {
        return false;
    };
    s.len() <= 64
        && !prefix.is_empty()
        && !rest.is_empty()
        && prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

pub const START_TASK_AGENT: &str =
    "start_task takes `agent` only when the user named that agent for this task (then set \
     `user_named`): dispatch picks the agent from the Project's dispatch rules. Give the rule the \
     task fits as `rule`, or leave it out and dispatch asks you when it needs a match.";

/// Why `choose_profile` refuses an `agent` the user did not name.
pub const CHOOSE_PROFILE_AGENT: &str =
    "choose_profile takes `agent` only when the user named that agent for this task (then set \
     `user_named`). Otherwise match the task to one of the dispatch rules listed in the escalation, \
     which are the Project's rules as they are now, and give it as `rule`; to take one of that \
     rule's own candidates, add `candidate` (its number). Never pick an agent from an earlier task \
     or from rules you remember: the user may have changed them.";

/// Why `ask_user` refuses a bare question, and what it needs.
pub const ASK_USER_SHAPE: &str =
    "ask_user needs a decision the user can answer in one tap: `context` (what they need to know, \
     in plain words), at least two `options` (each a short label with its consequence), and \
     `recommended` naming one of those labels, with `recommended_why`. The app adds \"Something \
     else\" for a written answer, so never ask for free text alone. When you cannot offer choices \
     yet, find out more first (read the task, its screen, the code), or answer the worker \
     yourself.";

/// What a coordinator started before `tell_user` was retired hears when it
/// calls it: its reply text is already the message.
pub const TELL_USER_RETIRED: &str =
    "tell_user is retired: your reply text already shows in the user's chat, so a tell_user \
     message showed twice. Nothing was posted. Say it in your reply, once. Ask any question with \
     ask_user.";

/// A tool as listed to the coordinator.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

fn agent_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "harness": {"type": "string", "description": "Harness id, such as claude or codex."},
            "model": {"type": "string"},
            "effort": {"type": "string"}
        },
        "required": ["harness"],
        "additionalProperties": false
    })
}

fn rule_schema() -> Value {
    json!({
        "type": "string",
        "description": "The Project dispatch rule the task fits: rule_N, the rule's name, or default when no listed rule applies."
    })
}

fn object(props: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": false
    })
}

/// Every tool, in the order the coordinator sees them.
pub fn catalog() -> Vec<ToolSpec> {
    let text = |d: &str| json!({"type": "string", "description": d});
    vec![
        ToolSpec {
            name: "start_task",
            description: "Start a task. Write self-contained instructions: the user's ask in their words, scope, and what done looks like. Dispatch picks the agent from the Project's dispatch rules; give `rule` when you already know which rule the task fits (a configured classifier still decides). When the user named the agent for this task (\"launch a scout using fable on claude\"), give it as `agent` with `user_named` instead: the rules are skipped. If that agent cannot run, the task waits and the result says why: ask the user with ask_user, offering what can run, and never swap in another agent yourself.",
            input_schema: object(
                json!({
                    "title": text("A few words naming the task; for an issue, its id and a short title (`quark-e1c: detect secrets`)."),
                    "brief": text("The worker's instructions."),
                    "repo": text("The Project repo to work in, when there is more than one."),
                    "rule": rule_schema(),
                    "agent": agent_schema(),
                    "user_named": {"type": "boolean", "description": "The user named `agent` for this task. Required with `agent`."},
                    "issue": text("The issue this task does, by its id (`quark-e1c`). Quark claims it when the task starts, closes it when the task's work lands, and opens it again if the task is cancelled; do not update or close it yourself."),
                    "skill": {"type": "string", "enum": ["create-verification", "maintain-verification"], "description": "A skill of Quark's that the worker follows. `create-verification` writes a repo's verification driver, which launches its app and uses it; `maintain-verification` checks an existing one and fixes it. The brief then only says which app or surface it is for."}
                }),
                &["title", "brief"],
            ),
        },
        ToolSpec {
            name: "steer",
            description: "Send a worker a message. It is delivered even if the worker is replaced, and waits while a prompt is on the worker's screen (typed text would answer it). A worker reads a message sent while it works only at its next safe point, after the command it is running finishes, which can take minutes; set `interrupt` when the message must change what it is doing now. A finished task whose worktree is still there gets its worker started again with the message; a cancelled, landed or cleared task, or one with no room for a worker, is refused, and the refusal says what to do instead. `task` shows whether the worker reacted; one that leaves a steer unanswered may be stuck: read its screen with `screen`, or relaunch it.",
            input_schema: object(
                json!({
                    "task": text("Task id."),
                    "text": text("The message."),
                    "interrupt": {"type": "boolean", "description": "Stop the worker's current turn first (its running command is cancelled), so it reads the message now as its next prompt. Only when waiting for the command to finish would waste it or do harm."}
                }),
                &["task", "text"],
            ),
        },
        ToolSpec {
            name: "answer",
            description: "Answer a worker's question by its key. A worker's question never reaches the user by itself: it waits on you. Answer it yourself whenever the user's intent, the Project's rules or a sensible default settles it; only a real design choice, or anything destructive, irreversible or outside the task, goes to the user, through ask_user with `answers` set to this task and key. Answering closes the question, including one already framed for the user. A question keyed screen-... is a prompt on the worker's screen (a permission or approval request, or a menu): answer with the number of the choice and Quark selects it there. Approve only what the task needs and the user's rules allow; ask the user about anything destructive or outside the task.",
            input_schema: object(
                json!({"task": text("Task id."), "key": text("The question's key."), "answer": text("Your answer.")}),
                &["task", "key", "answer"],
            ),
        },
        ToolSpec {
            name: "choose_profile",
            description: "Pick the agent for a task whose dispatch could not decide. Match the task against the rules the escalation lists (the Project's rules as they are now, not ones you remember) and give the one it fits as `rule`: the rule's own candidates are then selected. When the escalation lists the matched rule's candidates (its quota could not be judged, or it needs approval), add `candidate` with a number to take that one. Give `agent` only when the user named that agent for this task, with `user_named`.",
            input_schema: object(
                json!({
                    "task": text("Task id."),
                    "rule": rule_schema(),
                    "candidate": {"type": "integer", "minimum": 1, "description": "With `rule`: take this candidate of the rule (numbered from 1 in the rule's order, as the escalation lists them) without judging its quota again."},
                    "agent": agent_schema(),
                    "user_named": {"type": "boolean", "description": "The user named `agent` for this task. Required with `agent`."}
                }),
                &["task"],
            ),
        },
        ToolSpec {
            name: "relaunch",
            description: "Replace a task's worker in the same worktree, optionally on another agent. The note tells the new worker where things stand.",
            input_schema: object(
                json!({"task": text("Task id."), "note": text("Where things stand."), "agent": agent_schema()}),
                &["task", "note"],
            ),
        },
        ToolSpec {
            name: "cancel",
            description: "Stop a task. It shows as cancelled, not failed, and its open questions are withdrawn, so there is no need to answer them first; an answer to one later is refused and never relaunches it. Its worktree and any unlanded work are kept.",
            input_schema: object(
                json!({"task": text("Task id."), "reason": text("Why.")}),
                &["task", "reason"],
            ),
        },
        ToolSpec {
            name: "clear",
            description: "Clean up a done, failed or cancelled task once nobody needs it: stops its session, gives its worktree back and takes it off the board, keeping its history. Refused while the task is working, and when its worktree holds work that has not landed unless `discard` is set (a merged task's pre-squash commits do not count). Clearing a cleared task again frees a worktree an earlier clear left leased. Set `discard` only when the user said to throw that work away.",
            input_schema: object(
                json!({
                    "task": text("Task id."),
                    "reason": text("Why."),
                    "discard": {"type": "boolean", "description": "Throw away uncommitted changes and untracked files in its worktree; its commits stay on its branch. Only when the user said so."}
                }),
                &["task", "reason"],
            ),
        },
        ToolSpec {
            name: "remove_pull_request",
            description: "Take a stray pull request off its tasks and out of the Project's pull requests: one that does not exist, or that a worker only mentioned and never worked on. Nothing changes on the forge. The tasks it is taken off never pick it up again, and a task in review that waited only on it is done. To abandon a real pull request, close it instead.",
            input_schema: object(
                json!({"url": text("The pull request's full URL, as the Project lists it."), "reason": text("Why it is not this Project's work.")}),
                &["url", "reason"],
            ),
        },
        ToolSpec {
            name: "merge_pull_request",
            description: "Merge a pull request because the user asked for it, in a message to you or by answering a decision that names it. This is how you merge: never `gh pr merge`, never a push. `said` quotes the user's own words, word for word, and Quark checks that they wrote them in the last day; you never decide a merge yourself. Quark brings the branch up to date, waits for its checks and merges it, or wakes you with what stands in the way; a conflict goes to its worker to resolve. The ask covers the change as it is now: if a different change is pushed before it merges, Quark stops and wakes you. When that change was made to resolve a conflict, look at it yourself, and if it is still what the user asked for, call this again with `head` to finish the merge. Set `cancel` when the user takes the ask back.",
            input_schema: object(
                json!({
                    "url": text("The pull request's full URL, as the Project lists it."),
                    "said": text("The user's words asking for the merge, quoted exactly. Leave out only with `head` or `cancel`."),
                    "head": text("Only to go on after a conflict was resolved: the head commit you looked at, as the wake names it."),
                    "cancel": {"type": "boolean", "description": "Call off a merge the user asked for earlier."}
                }),
                &["url"],
            ),
        },
        ToolSpec {
            name: "release_merge",
            description: "Release a new head of a pull request Quark saw as a draft, so standing approval may merge it by itself again. Use it only after looking at that head yourself: give the pull request's full URL and the head (commit) it is on now, exactly as the hold names it. It releases only that head; a further push is held again. A pull request the user merges by hand needs no release.",
            input_schema: object(
                json!({"url": text("The pull request's full URL, as the Project lists it."), "head": text("The head commit the release is for, as the hold names it.")}),
                &["url", "head"],
            ),
        },
        ToolSpec {
            name: "ask_user",
            description: "Ask the user something. Every question for the user goes through this tool, one call per question: a design choice, a clarification, a go-ahead, anything destructive, irreversible or security-sensitive, a credential. It files a decision the user answers in the app with one tap. Never ask in your reply text instead. Required: the question standing alone in plain words (never a worker's shorthand or code names), `context`, at least two `options` each with its consequence, `recommended` (one option's label) and `recommended_why`; the app adds \"Something else\" for a written answer. To put a worker's question to the user, set `answers` to its task and key: the decision replaces the worker's question and the user's answer goes straight to the worker. Asking again with the same key, or the same `answers`, rewrites the open decision in place. Without `answers` the answer wakes you. For a permission question (OpenCode asking before an action), each option must keep an original choice's name at the start of its label — `Allow once`, `Allow always` (only when the original offered it), or `Reject`, always present — so the user's pick is never read as a different choice.",
            input_schema: object(
                json!({
                    "key": text("Stable key; asking again with it updates the same decision."),
                    "question": text("The question, standing alone."),
                    "context": text("What the user needs to know to answer, in a few sentences. Name each issue by its full id with a short title, never a bare or shortened id."),
                    "options": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": text("The option, in a few words that say what it does; never a list of issue ids."),
                                "consequence": text("What happens when it is picked.")
                            },
                            "required": ["label"]
                        }
                    },
                    "recommended": text("The label of the option you recommend."),
                    "recommended_why": text("Why you recommend it."),
                    "blocks": {"type": "array", "items": text("A pull request URL or task id waiting on the answer.")},
                    "answers": {
                        "type": "object",
                        "description": "The worker's question this decision puts to the user; the user's answer goes to that worker.",
                        "properties": {"task": text("Task id."), "key": text("The question's key.")},
                        "required": ["task", "key"],
                        "additionalProperties": false
                    },
                    "parent": {"type": "boolean", "description": "Ask in the parent Project (the program office) instead, for a decision that spans its teams; see `group`. The answer wakes you and the parent's coordinator."},
                    "evidence": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {"label": text("What it shows."), "url": text("Where it is.")},
                            "required": ["label"]
                        }
                    }
                }),
                &["key", "question", "context", "options", "recommended", "recommended_why"],
            ),
        },
        ToolSpec {
            name: "withdraw_decision",
            description: "Withdraw an open decision you asked that no longer needs the user: another decision covers it, or the work moved on. It closes in the decision log with your reason. A worker's question is closed by answering the worker (`answer`) instead.",
            input_schema: object(
                json!({"number": {"type": "integer", "description": "The decision's number, such as 16 for D-16."}, "reason": text("Why it no longer needs the user.")}),
                &["number", "reason"],
            ),
        },
        ToolSpec {
            name: "issues",
            description: "The Project's issues, one per line with id, status, priority, type and title, and what each waits for. `ready` (the default) lists open issues with nothing they wait for still open: the work that can start now. Decisions are not issues; they are in the decision log.",
            input_schema: object(
                json!({
                    "filter": {"type": "string", "enum": ISSUE_FILTERS, "description": "ready (default), open (everything not closed), in_progress, blocked, closed or all."},
                    "q": text("Words in the title, description or labels."),
                    "project": text("Another Project in your group (a team or the program office), by name or id, to list its issues instead: to find the one yours waits for.")
                }),
                &[],
            ),
        },
        ToolSpec {
            name: "issue",
            description: "One issue in full: description, status, labels, what it waits for and what waits for it, related issues and comments.",
            input_schema: object(json!({"id": text("The issue's id (quark-e1c); one in another Project of your group as <project>:<issue>.")}), &["id"]),
        },
        ToolSpec {
            name: "create_issue",
            description: "File an issue: anything with a done-state (a bug, a follow-up, a cleanup, a leftover resource, unaddressed review comments, an unmet acceptance criterion, work the user asked for that no task covers). When it waits for another team's issue, name that in `blocked_by`; saying so in the description does not hold it back. It is recorded as yours on the Project owner's behalf. Read `issues` first so you do not file a duplicate.",
            input_schema: object(
                json!({
                    "title": text("What needs doing, in a few words."),
                    "description": text("What, why, and what done looks like."),
                    "type": {"type": "string", "enum": ["bug", "feature", "task", "epic", "chore"], "description": "Default task."},
                    "priority": {"type": "integer", "minimum": 0, "maximum": 4, "description": "0 (highest) to 4; default 2."},
                    "labels": {"type": "array", "items": {"type": "string"}},
                    "blocked_by": {"type": "array", "items": {"type": "string"}, "description": "Issues this one waits for, by id; one in another Project (such as a team in your group) as <project>:<issue>, the Project by name or id."},
                    "parent": text("The epic it is part of, by id.")
                }),
                &["title"],
            ),
        },
        ToolSpec {
            name: "update_issue",
            description: "Change an issue: its title, description, priority or labels; its status; add a comment; what it waits for; or close it with the reason. Never change or close an issue a task is working on (Quark claims it while the task runs and closes it when the work lands); close an issue only when the work it describes is settled. Decisions are not issues: never touch one here.",
            input_schema: object(
                json!({
                    "id": text("The issue's id."),
                    "title": text("New title."),
                    "description": text("New description, in full."),
                    "priority": {"type": "integer", "minimum": 0, "maximum": 4},
                    "add_labels": {"type": "array", "items": {"type": "string"}},
                    "remove_labels": {"type": "array", "items": {"type": "string"}},
                    "status": {"type": "string", "enum": ["open", "in_progress", "blocked", "deferred"]},
                    "close": text("Close it, with this reason (where the work landed, or why it is no longer needed)."),
                    "comment": text("A comment to add."),
                    "blocked_by": {"type": "array", "items": {"type": "string"}, "description": "Issues it now waits for, by id; one in another Project (such as a team in your group) as <project>:<issue>, the Project by name or id. Quark holds it out of the ready list until that issue closes, then tells you."},
                    "unlink": {"type": "array", "items": {"type": "string"}, "description": "Issues to remove its link to, by id or <project>:<issue>."}
                }),
                &["id"],
            ),
        },
        ToolSpec {
            name: "remember",
            description: "Propose a durable fact for Project memory, which the user reviews: how something in the Project works, a quirk a later worker would trip on, a preference or standing rule the user stated. Not for work still to do (a bug, follow-up, cleanup or unmet criterion is an issue: `create_issue`), not for a decision's answer (the decision log keeps it), and not for progress or state that will change. When it says something newer than a memory the Project has, or covers several, name those in `replaces`: once the user accepts, they move to the archive.",
            input_schema: object(
                json!({
                    "fact": text("The fact, standing alone."),
                    "replaces": {"type": "array", "items": {"type": "string"}, "description": "Keys of the memories it takes the place of."}
                }),
                &["fact"],
            ),
        },
        ToolSpec {
            name: "recall",
            description: "The Project's memory. `query` finds memories by words, best first, the closest in full; `key` gives one in full; neither lists them all, what counts most now first. Your session started with only some of them: search before you plan, answer or brief a worker on something the Project may already know.",
            input_schema: object(
                json!({
                    "query": text("Words the memory would have, such as `s1b dev deployment`."),
                    "key": text("One memory's key.")
                }),
                &[],
            ),
        },
        ToolSpec {
            name: "revise_memory",
            description: "Propose replacing a Project memory's text, which the user reviews: when it went stale, was wrong, or to keep its key. When a new fact takes the place of one or more memories, `remember` it with `replaces` instead. Name it by its key from `recall`. A `quark-rule-…` memory is the user's standing rule: change it only when the user asked.",
            input_schema: object(
                json!({
                    "key": text("The memory's key."),
                    "text": text("Its new text, standing alone."),
                    "why": text("One line on why, for the user's review.")
                }),
                &["key", "text", "why"],
            ),
        },
        ToolSpec {
            name: "memory_proposals",
            description: "The Project's memory proposals: what you and workers proposed and how the user decided each (accepted, rejected, filed as an issue, withdrawn). Only an accepted proposal is memory; a pending one is not yet, and a rejected, filed or withdrawn one never is, so never rely on or cite it. Read it before you propose, revise or forget memory, and before you refer to a memory you proposed.",
            input_schema: object(
                json!({"state": {"type": "string", "enum": ["pending", "all"], "description": "pending (the default) lists proposals awaiting review; all adds the decided ones, newest first."}}),
                &[],
            ),
        },
        ToolSpec {
            name: "vet_memory",
            description: "Manage any open memory proposal: a worker's learning waiting on you ([needs your vetting]) or one already in the user's review queue ([with the user for review]), yours or a worker's. Sort it by the What goes where rule: `endorse` a durable fact (give `text` to tighten it, or to merge a duplicate into it before you drop the other; it then waits for the user), `file` work that has a done-state (file the issue with `create_issue` first and pass its id as `issue`), or `drop` progress, snapshot state, duplicates, anything stale or not worth keeping. Only the user accepts a proposal into memory. `reason` is one line the user sees.",
            input_schema: object(
                json!({
                    "id": text("The proposal's id (mpr_…)."),
                    "verdict": {"type": "string", "enum": ["endorse", "file", "drop"]},
                    "text": text("endorse only: the text to send on instead of the worker's."),
                    "replaces": {"type": "array", "items": {"type": "string"}, "description": "endorse only: keys of the memories it takes the place of, which move to the archive once the user accepts."},
                    "issue": text("file only: the issue's id from `create_issue`."),
                    "reason": text("Why, in one line.")
                }),
                &["id", "verdict", "reason"],
            ),
        },
        ToolSpec {
            name: "withdraw_memory",
            description: "Withdraw a pending memory proposal you made that no longer holds: it went stale, was wrong, or another proposal covers it. It leaves the user's review queue and is kept in the history with your reason. The same as `vet_memory` with `drop`, which also takes a worker's.",
            input_schema: object(
                json!({"id": text("The proposal's id (mpr_…) from memory_proposals."), "reason": text("Why, in one line.")}),
                &["id", "reason"],
            ),
        },
        ToolSpec {
            name: "forget_memory",
            description: "Propose removing a Project memory, which the user reviews: it is no longer true, it was work rather than a fact (file the issue too), or another memory already says it. Name it by its key from `recall`. A `quark-rule-…` memory is the user's standing rule: forget it only when the user asked.",
            input_schema: object(
                json!({
                    "key": text("The memory's key."),
                    "why": text("One line on why, for the user's review."),
                    "moved_to": text("The doc that says it now, when a merged pull request moved it there.")
                }),
                &["key", "why"],
            ),
        },
        ToolSpec {
            name: "publish_artifact",
            description: "Publish to the Project's library, where the user opens it beside your conversation: a plan, a report, a comparison of options, a review of a change, a dashboard page, a diagram. Use it when the output is easier to look at than to read in chat, and say in your reply what you published. Give a file in your workspace as `path`, or the text itself as `content` with `name`. Publishing again with the same `slug` (or title) adds a version instead of a new artifact; within two minutes and with no `note` it replaces your newest version instead, so a page you refresh often keeps one version. A page is one self-contained HTML file with no network access. Never put secrets in one.",
            input_schema: object(
                json!({
                    "path": text("A file in your workspace, relative to it."),
                    "content": text("The content itself, when there is no file."),
                    "name": text("With `content`: its file name, such as plan.md, compare.html, flow.mmd or rows.csv; the extension picks the kind."),
                    "title": text("A few words naming it."),
                    "summary": text("What it is, in one line."),
                    "kind": {"type": "string", "enum": ["doc", "page", "diagram", "image", "data", "file"], "description": "Defaults from the extension."},
                    "slug": text("The artifact to add a version to, as `artifacts` lists it."),
                    "note": text("For a new version: what changed, in one line.")
                }),
                &["title"],
            ),
        },
        ToolSpec {
            name: "artifacts",
            description: "The Project's library: each artifact's slug, title, kind, version, who made it and when. Read it before publishing, so an update goes to the same slug.",
            input_schema: object(
                json!({
                    "q": text("Words in the title, slug or summary."),
                    "kind": {"type": "string", "enum": ["doc", "page", "diagram", "image", "data", "file"]}
                }),
                &[],
            ),
        },
        ToolSpec {
            name: "read_artifact",
            description: "One artifact's content as text, at its current version or an earlier one, with its versions' notes. Binary files (images, archives) show only their details. You can also read library/<slug>/ in your Project repo checkout.",
            input_schema: object(
                json!({
                    "id": text("The artifact's slug or id."),
                    "version": {"type": "integer", "description": "A version number; the current one when absent."}
                }),
                &["id"],
            ),
        },
        ToolSpec {
            name: "resolve_comment",
            description: "Mark a comment on an artifact addressed, after you published the version that addresses it (or decided it needs no change). Say in `note` what you did; the user sees it on the comment. read_artifact lists an artifact's open comments with their ids.",
            input_schema: object(
                json!({
                    "id": text("The comment id (cmt_…)."),
                    "note": text("What you did about it, in one line.")
                }),
                &["id"],
            ),
        },
        ToolSpec {
            name: "read_side_chat",
            description: "Ask a side chat one question about the brief it sent you. A side chat is the user's separate conversation about something; you see it only through its briefs (\"Brief from side chat sc_…\"), never its transcript. When a brief leaves out a detail you need, ask for that detail here instead of asking the user again. The question and its answer show in the side chat.",
            input_schema: object(
                json!({
                    "id": text("The side chat id (sc_…) from its brief."),
                    "question": text("One question.")
                }),
                &["id", "question"],
            ),
        },
        ToolSpec {
            name: "side_chat_status",
            description: "Tell a side chat what you did about its brief, in one line in the past tense (\"Started a worker on the export fix\", \"Opened PR #412\", \"Not doing this: already covered by D-14\"). It shows on the brief's trail in that side chat, so the user sees the brief was acted on. Report each step that changes the brief's outcome; when it is done, say so.",
            input_schema: object(
                json!({
                    "id": text("The side chat id (sc_…) from its brief."),
                    "text": text("What you did, one line.")
                }),
                &["id", "text"],
            ),
        },
        ToolSpec {
            name: "group",
            description: "The Project's group, when it has one: its parent Project (the program office that keeps the plan, cross-team decisions and group memory) and the teams beside this one, or the teams under this Project. Lists the parent's open decisions and library; read a parent artifact with `read_artifact` by its id or slug. Ask a decision that spans teams with `ask_user` and `parent`; tell the parent how this team stands with `report_status`.",
            input_schema: object(json!({}), &[]),
        },
        ToolSpec {
            name: "report_status",
            description: "Tell the parent Project's coordinator how this team stands, in a few lines: what landed, what is next, what waits on another team. Send it when something the other teams depend on changes, not after every task. Link the issues that wait on another team first (`update_issue`, `blocked_by`).",
            input_schema: object(json!({"text": text("The status, a few lines.")}), &["text"]),
        },
        ToolSpec {
            name: "group_memory",
            description: "The group's memory: what the parent Project (the program office) remembers, which every team in the group reads and follows. Without `key`, one line per memory; with `key`, that memory in full. A program office changes it with `remember`, `revise_memory` and `forget_memory` like any memory.",
            input_schema: object(json!({"key": text("A memory's key, to read it in full.")}), &[]),
        },
        ToolSpec {
            name: "send_to_team",
            description: "For a program office: send one of your teams' coordinators a message (see `group` for the teams). Use it to pass on a cross-team answer, a change of plan, or what another team needs from it. It wakes that coordinator at once, and an answer comes back as its status report. `group` shows which teams have not reported since your last message. When the user asks for a status again, message those teams again rather than waiting on the earlier message.",
            input_schema: object(
                json!({"team": text("The team Project's id or name."), "text": text("The message.")}),
                &["team", "text"],
            ),
        },
        ToolSpec {
            name: "handoff",
            description: "For a program office: hand work to one of your teams. Files the issue in that team's tracker, recorded as yours, and tells its coordinator. Make the description self-contained: the team does not see your conversation.",
            input_schema: object(
                json!({
                    "team": text("The team Project's id or name."),
                    "title": text("A short title."),
                    "description": text("What to do and why, self-contained."),
                    "type": {"type": "string", "description": "bug, feature, task, epic or chore."},
                    "priority": {"type": "integer", "description": "0 (highest) to 4."},
                    "labels": {"type": "array", "items": text("A label.")}
                }),
                &["team", "title", "description"],
            ),
        },
        ToolSpec {
            name: "split_plan",
            description: "The plan to split this Project into teams, when there is one: what each team takes, what stays, the dependencies that become links between Projects, what stands in the way, and the whole plan as `propose_split` takes it. The user can change the plan too, so read it before you revise it.",
            input_schema: object(json!({}), &[]),
        },
        ToolSpec {
            name: "propose_split",
            description: "Write or revise the plan to split this Project into team Projects, when the user asks for one. This Project becomes their program office and keeps whatever no team takes, its decisions included. This is the only plan Quark can apply: a document, a decision or files in your workspace are not one, so do not ask the user to approve those instead. The plan replaces the last one whole, and is checked: each issue, memory and library file goes to one team at most. Nothing changes until the user applies it on the plan's review screen, which you cannot do. Leave memories that every team needs here: teams read the program office's memory.",
            input_schema: object(
                json!({
                    "teams": {
                        "type": "array",
                        "items": object(
                            json!({
                                "name": text("The team Project's name."),
                                "goal": text("What the team is for; this Project's goal when left out."),
                                "repos": {"type": "array", "items": text("A repo's name."), "description": "The repos it works in; all of them when left out."},
                                "issues": {"type": "array", "items": text("An issue id."), "description": "Issues it takes, by id."},
                                "labels": {"type": "array", "items": text("A label."), "description": "It also takes every issue with one of these labels."},
                                "memories": {"type": "array", "items": text("A memory's key.")},
                                "artifacts": {"type": "array", "items": text("A library file's id or slug.")},
                                "instructions": text("Its instructions.md, in place of this Project's.")
                            }),
                            &["name"],
                        )
                    },
                    "path": text("In place of `teams`, when the lists are long: a JSON file in your workspace that holds the same `teams` list, such as one a script wrote."),
                    "revision": {"type": "integer", "description": "The revision you are changing, from `split_plan`. Leave it out for a first plan."}
                }),
                &[],
            ),
        },
        ToolSpec {
            name: "transfer_plan",
            description: "The plan to hand work from this Project to another one, or to merge this Project into it, when there is one: what goes, what stands in the way, and the whole plan as `propose_transfer` takes it. The user can change the plan too, so read it before you revise it.",
            input_schema: object(json!({}), &[]),
        },
        ToolSpec {
            name: "propose_transfer",
            description: "Write or revise the plan to hand chosen issues, memories, answered decisions or library files from this Project to another that exists, or with `merge` to fold this whole Project into it, when the user asks. To file one new issue with a team use `handoff` instead. Issues keep their ids, history and dependencies. The plan replaces the last one whole. Nothing changes until the user applies it, which you cannot do.",
            input_schema: object(
                json!({
                    "plan": object(
                        json!({
                            "to": text("The Project that takes it, by id or name."),
                            "merge": {"type": "boolean", "description": "Hand over everything and archive this Project. Leave out the lists."},
                            "issues": {"type": "array", "items": text("An issue id.")},
                            "labels": {"type": "array", "items": text("A label."), "description": "Also every issue with one of these labels."},
                            "memories": {"type": "array", "items": text("A memory's key.")},
                            "decisions": {"type": "array", "items": text("A decision's number, such as D-3."), "description": "Answered decisions to copy; this Project's log stays whole."},
                            "artifacts": {"type": "array", "items": text("A library file's id or slug.")}
                        }),
                        &["to"],
                    ),
                    "revision": {"type": "integer", "description": "The revision you are changing, from `transfer_plan`. Leave it out for a first plan."}
                }),
                &["plan"],
            ),
        },
        ToolSpec {
            name: "ack_message",
            description: "Mark an inbound message handled.",
            input_schema: object(
                json!({"channel": text("The channel, such as inbox."), "id": text("The message id.")}),
                &["channel", "id"],
            ),
        },
        ToolSpec {
            name: "load_skill",
            description: "Load a skill listed in your instructions by name.",
            input_schema: object(json!({"name": text("The skill's name.")}), &["name"]),
        },
        ToolSpec {
            name: "fleet",
            description: "Every task with its state. [unhealthy] marks a worker that cannot work until a person acts (its agent's sign-in was refused); [last steer unanswered for ...] marks one that has not reacted to your last steer; [working on the last steer for ...] marks one that has started a turn on it and has not reported back yet.",
            input_schema: object(json!({}), &[]),
        },
        ToolSpec {
            name: "system_health",
            description: "Whether Quark can do work right now, in plain words: worker hosts down or being repaired, workers waiting for room or blocked, workers that failed to start lately, signed-out or exhausted accounts, and missing setup. Call it when a task won't start, a tool fails in a way that isn't about the task, or the user asks why nothing is happening; then tell the user what it means for their work and whether they need to act.",
            input_schema: object(json!({}), &[]),
        },
        ToolSpec {
            name: "screen",
            description: "What a running worker's terminal shows now, as text: what it is doing, or a prompt or error it is stuck on. Use it when a worker seems stuck or does not react to steers.",
            input_schema: object(json!({"task": text("Task id.")}), &["task"]),
        },
        ToolSpec {
            name: "task",
            description: "One task: its instructions, state, recent worker messages, and your steers with whether the worker reacted to each.",
            input_schema: object(json!({"task": text("Task id.")}), &["task"]),
        },
    ]
}

/// Carries out the coordinator's calls. quarkd implements it.
#[async_trait]
pub trait Hands: Send + Sync {
    /// Run `call` for `project` and say what happened, in a line or a short
    /// block the coordinator reads. A refusal is an error.
    async fn run(&self, project: &ProjectId, call: &ToolCall) -> Result<String>;
}

/// Hands that refuse everything, for tests.
pub struct NoHands;

#[async_trait]
impl Hands for NoHands {
    async fn run(&self, _: &ProjectId, _: &ToolCall) -> Result<String> {
        Err(CoreError::Unsupported("these hands do not act".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_tool_parses_and_round_trips() {
        let args = |name: &str| match name {
            "start_task" => {
                json!({"title": "t", "brief": "b", "rule": "rule_1", "issue": "quark-e1c",
                       "skill": "create-verification"})
            }
            "steer" => json!({"task": "t1", "text": "x"}),
            "answer" => json!({"task": "t1", "key": "k", "answer": "a"}),
            "choose_profile" => json!({"task": "t1", "rule": "rule_2"}),
            "relaunch" => json!({"task": "t1", "note": "n"}),
            "cancel" => json!({"task": "t1", "reason": "r"}),
            "clear" => json!({"task": "t1", "reason": "r", "discard": true}),
            "remove_pull_request" => {
                json!({"url": "https://github.com/o/r/pull/226", "reason": "another repo's"})
            }
            "merge_pull_request" => {
                json!({"url": "https://github.com/o/r/pull/226", "said": "merge it"})
            }
            "release_merge" => {
                json!({"url": "https://github.com/o/r/pull/226", "head": "abc123"})
            }
            "ask_user" => json!({
                "key": "k", "question": "q", "context": "c",
                "options": ["a", {"label": "b", "consequence": "c"}],
                "recommended": "a", "recommended_why": "w",
                "answers": {"task": "t1", "key": "schema"}
            }),
            "withdraw_decision" => json!({"number": 3, "reason": "covered by D-4"}),
            "remember" => json!({"fact": "f", "replaces": ["k"]}),
            "recall" => json!({"query": "dev stack"}),
            "revise_memory" => json!({"key": "k", "text": "t", "why": "w"}),
            "forget_memory" => json!({"key": "k", "why": "w"}),
            "memory_proposals" => json!({"state": "all"}),
            "withdraw_memory" => json!({"id": "mpr_1", "reason": "r"}),
            "vet_memory" => {
                json!({"id": "mpr_1", "verdict": "file", "issue": "quark-e1c", "reason": "r"})
            }
            "ack_message" => json!({"channel": "inbox", "id": "1"}),
            "publish_artifact" => json!({"content": "# Plan", "name": "plan.md", "title": "Plan"}),
            "artifacts" => json!({"q": "plan"}),
            "read_artifact" => json!({"id": "plan", "version": 2}),
            "resolve_comment" => json!({"id": "cmt_1", "note": "Cut to two steps in v3"}),
            "read_side_chat" => json!({"id": "sc_1", "question": "Which repo?"}),
            "side_chat_status" => json!({"id": "sc_1", "text": "Started a worker"}),
            "group" => json!({}),
            "report_status" => json!({"text": "Writer spike landed; candidate writer next."}),
            "group_memory" => json!({"key": "branch-naming"}),
            "send_to_team" => json!({"team": "Tempo Engine", "text": "The gateway is yours."}),
            "handoff" => {
                json!({"team": "prj_1", "title": "Own the gateway routes", "description": "Per D-3.", "type": "task", "priority": 1, "labels": ["gateway"]})
            }
            "split_plan" => json!({}),
            "propose_split" => json!({
                "teams": [{"name": "Engine", "repos": ["engine"], "labels": ["engine"], "memories": ["port"]}],
                "revision": 1
            }),
            "transfer_plan" => json!({}),
            "propose_transfer" => json!({
                "plan": {"to": "Lake", "issues": ["quark-e1c"], "labels": ["lake"], "decisions": ["D-3"]},
                "revision": 1
            }),
            "issues" => json!({"filter": "blocked", "q": "login", "project": "Engine"}),
            "issue" => json!({"id": "quark-e1c"}),
            "create_issue" => {
                json!({"title": "Fix login", "type": "bug", "priority": 1, "labels": ["ui"], "blocked_by": ["quark-a1"], "parent": "quark-9b8"})
            }
            "update_issue" => {
                json!({"id": "quark-e1c", "comment": "Seen again", "blocked_by": ["quark-a1", "Engine:eng-12"]})
            }
            "load_skill" => json!({"name": "s"}),
            "fleet" | "system_health" => json!({}),
            "task" | "screen" => json!({"task": "t1"}),
            other => panic!("no sample for {other}"),
        };
        for spec in catalog() {
            let call = ToolCall::parse(spec.name, &args(spec.name)).unwrap();
            assert_eq!(call.name(), spec.name);
            let v = serde_json::to_value(&call).unwrap();
            assert_eq!(serde_json::from_value::<ToolCall>(v).unwrap(), call);
        }
    }

    #[test]
    fn issue_tools_check_their_arguments() {
        let bad = |name: &str, args: Value| ToolCall::parse(name, &args).unwrap_err();
        assert!(bad("issues", json!({"filter": "mine"})).contains("filter"));
        assert!(bad("issue", json!({"id": "e1c"})).contains("issue id"));
        assert!(bad("propose_split", json!({"teams": []})).contains("at least one"));
        assert!(bad("propose_split", json!({"teams": [{"name": " "}]})).contains("name"));
        assert!(bad("propose_split", json!({})).contains("at least one"));
        assert!(bad(
            "propose_split",
            json!({"path": "a.json", "teams": [{"name": "Lake"}]})
        )
        .contains("not both"));
        assert_eq!(teams_in(br#"[{"name": "Lake"}]"#).unwrap()[0].name, "Lake");
        assert_eq!(
            teams_in(br#"{"teams": [{"name": "Lake"}]}"#).unwrap().len(),
            1
        );
        assert!(teams_in(br#"[{"name": "Lake", "tasks": []}]"#)
            .unwrap_err()
            .contains("tasks"));
        assert!(teams_in(b"[]").unwrap_err().contains("at least one"));
        assert!(bad("propose_transfer", json!({"plan": {"to": " "}})).contains("to"));
        assert!(bad("create_issue", json!({"title": " "})).contains("title"));
        assert!(bad("create_issue", json!({"title": "t", "priority": 7})).contains("priority"));
        assert!(bad("update_issue", json!({"id": "qk-1"})).contains("what to change"));
        assert!(bad("update_issue", json!({"id": "qk-1", "status": "closed"})).contains("close"));
        assert!(bad(
            "update_issue",
            json!({"id": "qk-1", "status": "open", "close": "done"})
        )
        .contains("not both"));
        assert!(ToolCall::parse("update_issue", &json!({"id": "qk-1", "close": "Landed"})).is_ok());
        assert!(!ToolCall::parse("issues", &json!({})).unwrap().acts());
        assert!(ToolCall::parse("create_issue", &json!({"title": "t"}))
            .unwrap()
            .acts());
    }

    #[test]
    fn a_task_names_its_issue_by_id() {
        for ok in [
            "quark-e1c",
            "gluon-12.3",
            "qk-44",
            "my_proj-a-b",
            "quark#42",
            "acme/app#7",
        ] {
            assert!(is_issue_id(ok), "{ok}");
        }
        for bad in [
            "",
            "e1c",
            "-x",
            "quark-",
            "quark e1c",
            "quark-e1c; rm",
            "quark#",
            "#42",
            "quark#4x",
            "--help",
        ] {
            assert!(!is_issue_id(bad), "{bad}");
        }
        let err = ToolCall::parse(
            "start_task",
            &json!({"title": "t", "brief": "b", "issue": "--all"}),
        )
        .unwrap_err();
        assert!(err.contains("not an issue id"), "{err}");
    }

    #[test]
    fn reads_do_not_act() {
        assert!(!ToolCall::Fleet {}.acts());
        assert!(!ToolCall::LoadSkill { name: "x".into() }.acts());
        assert!(ToolCall::TellUser { text: "x".into() }.acts());
    }

    #[test]
    fn bad_calls_are_refused() {
        assert!(ToolCall::parse("merge", &json!({})).is_err());
        assert!(ToolCall::parse("steer", &json!({"task": "t1", "text": "  "})).is_err());
        assert!(ToolCall::parse("steer", &json!({"task": "t1"})).is_err());
        assert!(ToolCall::parse("fleet", &json!({"extra": 1})).is_err());
        // Naming an agent at the start skipped the dispatch rules.
        assert_eq!(
            ToolCall::parse(
                "start_task",
                &json!({"title": "t", "brief": "b", "agent": {"harness": "claude", "model": "opus"}})
            ),
            Err(START_TASK_AGENT.to_string())
        );
        // Unless the user named it.
        assert!(ToolCall::parse(
            "start_task",
            &json!({"title": "t", "brief": "b", "agent": {"harness": "claude", "model": "fable"}, "user_named": true})
        )
        .is_ok());
        assert!(ToolCall::parse(
            "start_task",
            &json!({"title": "t", "brief": "b", "agent": {"harness": "claude"}, "user_named": true, "rule": "Scout"})
        )
        .is_err());
        // So did picking an agent from habit when dispatch escalated.
        let agent = json!({"harness": "kiro", "model": "claude-opus-5.5"});
        assert_eq!(
            ToolCall::parse("choose_profile", &json!({"task": "t1", "agent": agent})),
            Err(CHOOSE_PROFILE_AGENT.to_string())
        );
        assert!(ToolCall::parse(
            "choose_profile",
            &json!({"task": "t1", "agent": agent, "user_named": true})
        )
        .is_ok());
        assert!(ToolCall::parse(
            "choose_profile",
            &json!({"task": "t1", "rule": "Complex", "candidate": 2})
        )
        .is_ok());
        assert!(ToolCall::parse(
            "choose_profile",
            &json!({"task": "t1", "rule": "Complex", "candidate": 0})
        )
        .is_err());
        assert!(ToolCall::parse(
            "choose_profile",
            &json!({"task": "t1", "agent": agent, "user_named": true, "candidate": 1})
        )
        .is_err());
        let logged = json!({"tool": "choose_profile", "task": "t1", "agent": agent});
        assert!(serde_json::from_value::<ToolCall>(logged).is_ok());
        // A call logged before that still reads.
        let logged = json!({"tool": "start_task", "title": "t", "brief": "b", "agent": {"harness": "claude"}});
        assert!(serde_json::from_value::<ToolCall>(logged).is_ok());
        assert!(ToolCall::parse("fleet", &Value::Null).is_ok());
        // The reply is the message: tell_user only doubled it.
        assert_eq!(
            ToolCall::parse("tell_user", &json!({"text": "Merged."})),
            Err(TELL_USER_RETIRED.to_string())
        );
        assert!(!catalog().iter().any(|t| t.name == "tell_user"));
        // A call logged before it was retired still reads.
        let logged = json!({"tool": "tell_user", "text": "PR #46 merged."});
        assert!(serde_json::from_value::<ToolCall>(logged).is_ok());
    }

    #[test]
    fn ask_user_needs_options_context_and_a_recommendation() {
        let full = json!({
            "key": "k", "question": "q", "context": "c",
            "options": ["a", "b"], "recommended": "a", "recommended_why": "w"
        });
        assert!(ToolCall::parse("ask_user", &full).is_ok());
        for (field, value) in [
            ("options", json!([])),
            ("options", json!(["a"])),
            ("context", json!("  ")),
            ("recommended", json!("c")),
        ] {
            let mut bad = full.clone();
            bad[field] = value;
            assert_eq!(
                ToolCall::parse("ask_user", &bad),
                Err(ASK_USER_SHAPE.to_string()),
                "{field}"
            );
        }
        // A call logged before these checks still reads.
        let logged = json!({"tool": "ask_user", "key": "k", "question": "q"});
        assert!(serde_json::from_value::<ToolCall>(logged).is_ok());
    }
}
