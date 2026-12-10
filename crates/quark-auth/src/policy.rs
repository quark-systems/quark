//! What each role may do on a data plane.
//!
//! One table, read top to bottom; anything not listed is denied. A route
//! names the [`Action`] it needs, and a data-plane core refuses a request
//! whose role does not allow it. Unknown roles fail to parse, so a token
//! with a role this build does not know is refused before it gets here.

use serde::{Deserialize, Serialize};

/// A person's role in an org, carried in their user token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Sees Projects, tasks, terminals and PRs; changes nothing.
    Viewer,
    /// Works in Projects: steers workers, answers decisions, merges.
    Member,
    /// Also changes the data plane: Projects, accounts, secrets, nodes.
    Admin,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Viewer, Role::Member, Role::Admin];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Member => "member",
            Role::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }
}

/// What a request does on a data plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Read anything: lists, events, terminals (read-only), transcripts.
    View,
    /// Send a worker or coordinator a message, type in a terminal,
    /// dispatch or cancel a task.
    Steer,
    /// Answer a decision or a gate.
    Answer,
    /// Merge or close a PR.
    Merge,
    /// Change the data plane itself: Projects, accounts, credentials,
    /// nodes, settings.
    Admin,
}

/// The policy. Each row: a role and every action it is allowed.
const POLICY: &[(Role, &[Action])] = &[
    // Viewers read only: an auditor or a stakeholder following along.
    (Role::Viewer, &[Action::View]),
    // Members do the work but cannot change who or what the data plane
    // trusts (credentials, accounts, nodes).
    (
        Role::Member,
        &[Action::View, Action::Steer, Action::Answer, Action::Merge],
    ),
    // Admins can do everything.
    (
        Role::Admin,
        &[
            Action::View,
            Action::Steer,
            Action::Answer,
            Action::Merge,
            Action::Admin,
        ],
    ),
];

/// Whether `role` may do `action`. Fails closed: a role missing from the
/// table may do nothing.
pub fn allows(role: Role, action: Action) -> bool {
    POLICY
        .iter()
        .find(|(r, _)| *r == role)
        .is_some_and(|(_, actions)| actions.contains(&action))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    #[test]
    fn every_boundary_of_the_table() {
        let all = [View, Steer, Answer, Merge, Admin];
        let expect = |role: Role, allowed: &[Action]| {
            for a in all {
                assert_eq!(allows(role, a), allowed.contains(&a), "{role:?} {a:?}");
            }
        };
        expect(Role::Viewer, &[View]);
        expect(Role::Member, &[View, Steer, Answer, Merge]);
        expect(Role::Admin, &all);
    }

    #[test]
    fn every_role_has_a_row() {
        for r in Role::ALL {
            assert!(POLICY.iter().any(|(p, _)| *p == r), "{r:?}");
            assert_eq!(Role::parse(r.as_str()), Some(r));
        }
        assert_eq!(Role::parse("owner"), None);
        assert!(serde_json::from_str::<Role>("\"owner\"").is_err());
    }
}
