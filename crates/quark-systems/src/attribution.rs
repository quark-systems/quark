//! Who started a Project, task or agent, and who is accountable for it.
//!
//! Snapshots, not live references: a later change of owner or of a
//! person's name does not rewrite history. `None` on a task, agent or
//! Project means not known (including everything recorded before this
//! landed); it is never filled in from the current owner.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A person as they were when a start was recorded, for the API:
/// an opaque `id`, a display name (null when empty, when it equals
/// the subject, or when it contains `@`), and how they were
/// verified. No token is ever held here. The issuer and subject
/// stay in the stored columns of 0097, never in the API or live
/// events: with some providers the stored subject can be an email
/// address, and every client and agent reads the task list. No
/// email is asked for or kept in a column of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PersonSnapshot {
    /// Opaque id, the same for the same person on one Quark (see
    /// `docs/engine/attribution.md`).
    pub id: String,
    pub name: Option<String>,
    /// `quark_cloud`, `oidc`, `gateway` or `declared`.
    pub proof: String,
}

/// What started a Project, task or agent generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum StarterKind {
    Person,
    Coordinator,
    AutomaticRule,
    IssueTracker,
    Quark,
    #[default]
    Unknown,
}

impl StarterKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StarterKind::Person => "person",
            StarterKind::Coordinator => "coordinator",
            StarterKind::AutomaticRule => "automatic_rule",
            StarterKind::IssueTracker => "issue_tracker",
            StarterKind::Quark => "quark",
            StarterKind::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "person" => Some(StarterKind::Person),
            "coordinator" => Some(StarterKind::Coordinator),
            "automatic_rule" => Some(StarterKind::AutomaticRule),
            "issue_tracker" => Some(StarterKind::IssueTracker),
            "quark" => Some(StarterKind::Quark),
            "unknown" => Some(StarterKind::Unknown),
            _ => None,
        }
    }
}

/// What started something, as far as Quark could tell. `person` is set
/// only when `kind` is `person`. `ref` holds, per kind: the rule id
/// for `automatic_rule`, the tracker name for `issue_tracker`, and
/// the `Cause` (`Spawn`/`Relaunch`/`Recover`/`Wake`) for `quark`;
/// absent for `person`, `unknown` and — for now — `coordinator`,
/// whose generation id is not at hand where a task is started.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StartedBy {
    pub kind: StarterKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<PersonSnapshot>,
}

/// Why a person is accountable: they asked for the work, they are the
/// Project's owner (the fallback), they are this Quark's declared
/// person on a Quark without sign-in and no owner, or it is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum AccountableSource {
    Asked,
    Owner,
    Declared,
    #[default]
    NotKnown,
}

impl AccountableSource {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountableSource::Asked => "asked",
            AccountableSource::Owner => "owner",
            AccountableSource::Declared => "declared",
            AccountableSource::NotKnown => "not_known",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "asked" => Some(AccountableSource::Asked),
            "owner" => Some(AccountableSource::Owner),
            "declared" => Some(AccountableSource::Declared),
            "not_known" => Some(AccountableSource::NotKnown),
            _ => None,
        }
    }
}

/// The one accountable person for a task, agent generation or Project,
/// as a snapshot taken at first start. `source` is `not_known` and
/// `person` absent when Quark could not tell who is accountable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Accountable {
    pub source: AccountableSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<PersonSnapshot>,
}
