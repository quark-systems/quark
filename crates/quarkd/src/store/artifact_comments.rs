//! Comments on library artifacts (`artifact_comments`): written on a
//! version, sent to the coordinator or a worker, resolved by whoever
//! addressed them. Each change emits `artifact.commented` or
//! `artifact.comment_updated` in the same transaction.

use quark_systems::{ArtifactComment, CommentAnchor, CommentState, EventType};
use rusqlite::{params, OptionalExtension, Row, Transaction};

use super::{append_event, Event, Result, Store, StoreError};
use crate::now_rfc3339;

const SELECT: &str = "SELECT id, project_id, artifact_id, version, anchor_quote, anchor_prefix,
    anchor_suffix, body, author, state, sent_to, sent_at, resolved_by, resolve_note, resolved_at,
    created_at FROM artifact_comments";

fn from_row(r: &Row) -> rusqlite::Result<ArtifactComment> {
    let quote: Option<String> = r.get(4)?;
    let state: String = r.get(9)?;
    Ok(ArtifactComment {
        id: r.get(0)?,
        project_id: r.get(1)?,
        artifact_id: r.get(2)?,
        version: r.get(3)?,
        anchor: match quote {
            Some(quote) => Some(CommentAnchor {
                quote,
                prefix: r.get(5)?,
                suffix: r.get(6)?,
            }),
            None => None,
        },
        body: r.get(7)?,
        author: r.get(8)?,
        state: CommentState::parse(&state).unwrap_or(CommentState::Open),
        sent_to: r.get(10)?,
        sent_at: r.get(11)?,
        resolved_by: r.get(12)?,
        resolve_note: r.get(13)?,
        resolved_at: r.get(14)?,
        created_at: r.get(15)?,
    })
}

fn get(tx: &Transaction, project_id: &str, id: &str) -> Result<ArtifactComment> {
    tx.query_row(
        &format!("{SELECT} WHERE project_id = ?1 AND id = ?2"),
        params![project_id, id],
        from_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

fn emit(
    tx: &Transaction,
    events: &mut Vec<Event>,
    event: EventType,
    c: &ArtifactComment,
) -> Result<()> {
    append_event(
        tx,
        events,
        Some(&c.project_id),
        event,
        serde_json::to_value(c)?,
    )?;
    Ok(())
}

impl Store {
    /// Adds a comment on version `version` of an artifact.
    pub fn add_artifact_comment(
        &self,
        project_id: &str,
        artifact_id: &str,
        version: i64,
        anchor: Option<&CommentAnchor>,
        body: &str,
        author: &str,
    ) -> Result<ArtifactComment> {
        let id = format!("cmt_{}", uuid::Uuid::now_v7().simple());
        self.write(|tx, events| {
            tx.execute(
                "INSERT INTO artifact_comments (id, project_id, artifact_id, version, anchor_quote,
                   anchor_prefix, anchor_suffix, body, author, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'open', ?10)",
                params![
                    id,
                    project_id,
                    artifact_id,
                    version,
                    anchor.map(|a| &a.quote),
                    anchor.and_then(|a| a.prefix.as_ref()),
                    anchor.and_then(|a| a.suffix.as_ref()),
                    body,
                    author,
                    now_rfc3339()
                ],
            )?;
            let c = get(tx, project_id, &id)?;
            emit(tx, events, EventType::ArtifactCommented, &c)?;
            Ok(c)
        })
    }

    /// An artifact's comments, oldest first.
    pub fn artifact_comments(&self, artifact_id: &str) -> Result<Vec<ArtifactComment>> {
        self.read(|c| {
            let mut st = c.prepare(&format!(
                "{SELECT} WHERE artifact_id = ?1 ORDER BY created_at, id"
            ))?;
            let rows = st.query_map([artifact_id], from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Records that a comment went to `to` (`coordinator` or `task:<id>`).
    /// A resolved comment stays resolved.
    pub fn mark_comment_sent(
        &self,
        project_id: &str,
        id: &str,
        to: &str,
    ) -> Result<ArtifactComment> {
        self.write(|tx, events| {
            let before = get(tx, project_id, id)?;
            tx.execute(
                "UPDATE artifact_comments SET sent_to = ?2, sent_at = ?3,
                   state = CASE state WHEN 'resolved' THEN 'resolved' ELSE 'sent' END
                 WHERE id = ?1",
                params![before.id, to, now_rfc3339()],
            )?;
            let c = get(tx, project_id, id)?;
            emit(tx, events, EventType::ArtifactCommentUpdated, &c)?;
            Ok(c)
        })
    }

    /// Resolves a comment; `false` for `resolved` opens it again.
    pub fn resolve_comment(
        &self,
        project_id: &str,
        id: &str,
        by: &str,
        note: Option<&str>,
        resolved: bool,
    ) -> Result<ArtifactComment> {
        self.write(|tx, events| {
            let before = get(tx, project_id, id)?;
            if resolved {
                tx.execute(
                    "UPDATE artifact_comments SET state = 'resolved', resolved_by = ?2,
                       resolve_note = ?3, resolved_at = ?4 WHERE id = ?1",
                    params![before.id, by, note, now_rfc3339()],
                )?;
            } else {
                tx.execute(
                    "UPDATE artifact_comments SET resolved_by = NULL, resolve_note = NULL,
                       resolved_at = NULL,
                       state = CASE WHEN sent_to IS NULL THEN 'open' ELSE 'sent' END
                     WHERE id = ?1",
                    [&before.id],
                )?;
            }
            let c = get(tx, project_id, id)?;
            emit(tx, events, EventType::ArtifactCommentUpdated, &c)?;
            Ok(c)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::CreateProject;

    #[test]
    fn comments_are_written_sent_and_resolved() {
        let store = Store::open_in_memory().unwrap();
        let p = store
            .create_project(CreateProject {
                name: "P".into(),
                goal: None,
                workspace_path: Some("/w".into()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap()
            .id;
        let anchor = CommentAnchor {
            quote: "three steps".into(),
            prefix: Some("in ".into()),
            suffix: None,
        };
        let c = store
            .add_artifact_comment(&p, "art_1", 2, Some(&anchor), "Make it two", "user")
            .unwrap();
        assert_eq!(
            (c.state, c.version, c.anchor.as_ref()),
            (CommentState::Open, 2, Some(&anchor))
        );
        let sent = store.mark_comment_sent(&p, &c.id, "coordinator").unwrap();
        assert_eq!(
            (sent.state, sent.sent_to.as_deref()),
            (CommentState::Sent, Some("coordinator"))
        );
        let done = store
            .resolve_comment(
                &p,
                &c.id,
                "coordinator",
                Some("Cut to two steps in v3"),
                true,
            )
            .unwrap();
        assert_eq!(done.state, CommentState::Resolved);
        assert_eq!(done.resolve_note.as_deref(), Some("Cut to two steps in v3"));
        let again = store
            .resolve_comment(&p, &c.id, "user", None, false)
            .unwrap();
        assert_eq!((again.state, again.resolved_by), (CommentState::Sent, None));
        store
            .add_artifact_comment(&p, "art_1", 2, None, "Whole thing: good", "user")
            .unwrap();
        assert_eq!(store.artifact_comments("art_1").unwrap().len(), 2);
        assert!(matches!(
            store.mark_comment_sent("other", &c.id, "coordinator"),
            Err(StoreError::NotFound)
        ));
    }
}
