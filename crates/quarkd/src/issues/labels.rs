//! The labels that carry Quark's status, type and priority in trackers
//! that have no field for them.
//!
//! Quark writes single-name labels and uses a tracker's built-in ones
//! where it has them (GitHub's `bug` and `enhancement`):
//!
//! | Quark | GitHub | Jira | Linear |
//! |---|---|---|---|
//! | in progress | `in progress` | workflow status | workflow state |
//! | blocked | `blocked` | `blocked` | `blocked` |
//! | deferred | `deferred` | `deferred` | `deferred` |
//! | bug / feature | `bug` / `enhancement` | issue type | `Bug` / `Feature` |
//! | epic / chore | `epic` / `chore` | issue type | `epic` / `chore` |
//! | task | no label | issue type | no label |
//! | P0, P1, P3, P4 | `P0`, `P1`, `P3`, `P4` (P2 has none) | priority | priority |
//!
//! Reading also accepts the forms earlier builds and the old per-repo
//! sync (`bd github sync`) wrote, such as `status:in-progress`,
//! `status::in_progress`, `type::feature`, `priority::high` and `task`,
//! so existing issues read right; [`github_relabel`] turns them into the
//! labels above.

/// A Quark status a label stands for.
pub fn status_of(label: &str) -> Option<&'static str> {
    let l = norm(label);
    let l = strip_scope(&l, &["status::", "status:", "status/"]);
    match l.as_str() {
        "in progress" | "in-progress" | "in_progress" | "inprogress" => Some("in_progress"),
        "blocked" => Some("blocked"),
        "deferred" => Some("deferred"),
        _ => None,
    }
}

/// `blocked` or `deferred`, the statuses Jira and Linear keep as labels
/// (their workflows have in progress).
pub fn held_status(label: &str) -> Option<&'static str> {
    status_of(label).filter(|s| *s != "in_progress")
}

/// The label Jira and Linear carry for `blocked` or `deferred`.
pub fn held_status_label(status: &str) -> Option<&'static str> {
    status_label(status).filter(|_| status != "in_progress")
}

/// A Quark type a label stands for.
pub fn type_of(label: &str) -> Option<&'static str> {
    let l = norm(label);
    let l = strip_scope(&l, &["type::", "type:", "type/"]);
    match l.as_str() {
        "bug" => Some("bug"),
        "enhancement" => Some("feature"),
        "feature" => Some("feature"),
        "epic" => Some("epic"),
        "chore" => Some("chore"),
        "task" => Some("task"),
        _ => None,
    }
}

/// A priority a label stands for: `P0`…`P4`, or the old sync's
/// `priority::critical|high|medium|low|none`.
pub fn priority_of(label: &str) -> Option<u8> {
    let l = norm(label);
    if let Some(n) = l.strip_prefix('p').and_then(|n| n.parse::<u8>().ok()) {
        return (n <= 4).then_some(n);
    }
    let l = l
        .strip_prefix("priority::")
        .or_else(|| l.strip_prefix("priority:"))
        .or_else(|| l.strip_prefix("priority/"))?;
    match l {
        "critical" | "urgent" | "p0" | "0" => Some(0),
        "high" | "p1" | "1" => Some(1),
        "medium" | "normal" | "p2" | "2" => Some(2),
        "low" | "p3" | "3" => Some(3),
        "none" | "backlog" | "lowest" | "p4" | "4" => Some(4),
        _ => None,
    }
}

/// Whether Quark reads the label as a status, type or priority rather
/// than showing it as one of the issue's own labels.
pub fn is_quark(label: &str) -> bool {
    status_of(label).is_some() || type_of(label).is_some() || priority_of(label).is_some()
}

/// The status label Quark writes (every tracker): none for open.
pub fn status_label(status: &str) -> Option<&'static str> {
    match status {
        "in_progress" => Some("in progress"),
        "blocked" => Some("blocked"),
        "deferred" => Some("deferred"),
        _ => None,
    }
}

/// GitHub's label for a type; a task has none.
pub fn github_type_label(t: &str) -> Option<&'static str> {
    match t {
        "bug" => Some("bug"),
        "feature" => Some("enhancement"),
        "epic" => Some("epic"),
        "chore" => Some("chore"),
        _ => None,
    }
}

/// The priority label Quark writes: none for P2.
pub fn priority_label(p: u8) -> Option<String> {
    (p != 2).then(|| format!("P{}", p.min(4)))
}

/// An issue's GitHub labels in today's scheme: each status, type and
/// priority label (in any form Quark reads) as the one it writes, the rest
/// as they are. `None` when nothing changes.
pub fn github_relabel(labels: &[String]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for l in labels {
        let new = if let Some(s) = status_of(l) {
            status_label(s).map(str::to_string)
        } else if let Some(t) = type_of(l) {
            github_type_label(t).map(str::to_string)
        } else if let Some(p) = priority_of(l) {
            priority_label(p)
        } else {
            Some(l.clone())
        };
        if let Some(n) = new {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&n)) {
                out.push(n);
            }
        }
    }
    let same = out.len() == labels.len() && out.iter().zip(labels).all(|(a, b)| a == b);
    (!same).then_some(out)
}

/// Whether a repository label is one Quark no longer writes (an old form
/// of a status, type or priority), so it can go once no issue uses it.
pub fn github_retired(label: &str) -> bool {
    let current = status_of(label)
        .and_then(status_label)
        .or_else(|| type_of(label).and_then(github_type_label))
        .map(str::to_string)
        .or_else(|| priority_of(label).and_then(priority_label));
    is_quark(label) && current.as_deref() != Some(label)
}

fn norm(label: &str) -> String {
    label.trim().to_ascii_lowercase()
}

fn strip_scope(l: &str, scopes: &[&str]) -> String {
    for s in scopes {
        if let Some(rest) = l.strip_prefix(s) {
            return rest.to_string();
        }
    }
    l.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn old_forms_read_as_today() {
        for l in ["in progress", "status:in-progress", "status::in_progress"] {
            assert_eq!(status_of(l), Some("in_progress"), "{l}");
        }
        assert_eq!(type_of("type::feature"), Some("feature"));
        assert_eq!(type_of("enhancement"), Some("feature"));
        assert_eq!(priority_of("priority::high"), Some(1));
        assert_eq!(priority_of("P3"), Some(3));
        assert_eq!(priority_of("mvp"), None);
        assert!(!is_quark("mvp") && !is_quark("good first issue"));
    }

    #[test]
    fn github_labels_move_to_built_ins_and_single_names() {
        assert_eq!(
            github_relabel(&v(&[
                "type::feature",
                "priority::medium",
                "mvp",
                "status::in_progress"
            ])),
            Some(v(&["enhancement", "mvp", "in progress"]))
        );
        assert_eq!(
            github_relabel(&v(&["type::task", "priority::high", "task"])),
            Some(v(&["P1"]))
        );
        assert_eq!(github_relabel(&v(&["bug", "P1", "blocked"])), None);
        assert!(
            github_retired("type::bug")
                && github_retired("task")
                && github_retired("status:in-progress")
        );
        assert!(!github_retired("bug") && !github_retired("P1") && !github_retired("mvp"));
    }
}
