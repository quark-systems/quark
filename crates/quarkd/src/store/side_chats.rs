//! Side chats (`side_chats`, `side_chat_messages`, `side_chat_briefs`):
//! second conversations with a Project's coordinator. Each change emits
//! `side_chat.updated` with the chat in the same transaction.

use quark_systems::{
    BriefIntent, BriefState, DecisionOption, EventType, SideChat, SideChatAnchor, SideChatBrief,
    SideChatMessage, SideChatRole, SideChatSource, SideChatState, SideChatSuggestion,
};
use rusqlite::{params, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};

use super::{append_event, without_secrets, Event, Result, Store, StoreError};
use crate::now_rfc3339;

// Answers count against when the brief was drafted, not when it went: one sent
// late says nothing of the answers in between.
const CHAT: &str = "SELECT id, project_id, title, anchor_kind, anchor_id, anchor_title, state,
    harness, model, error, last_line, archived, created_at, updated_at,
    (SELECT MAX(b.sent_at) FROM side_chat_briefs b
      WHERE b.chat_id = side_chats.id AND b.state NOT IN ('withdrawn', 'failed')),
    (SELECT COUNT(*) FROM side_chat_messages m
      WHERE m.chat_id = side_chats.id AND m.role = 'assistant' AND m.created_at > COALESCE(
        (SELECT MAX(b.created_at) FROM side_chat_briefs b
          WHERE b.chat_id = side_chats.id AND b.sent_at IS NOT NULL AND b.state NOT IN ('withdrawn', 'failed')), ''))
    FROM side_chats";
const MESSAGE: &str =
    "SELECT id, chat_id, role, text, extra, brief_id, created_at FROM side_chat_messages";
const BRIEF: &str = "SELECT id, chat_id, project_id, intent, ask, body, state, is_update,
    outbox_id, decision_id, error, sent_at, created_at FROM side_chat_briefs";

/// The anchor kind of a comment thread's side chat; its id is the comment's.
pub const COMMENT_ANCHOR: &str = "artifact-comment";
/// The anchor kind of a New issue draft's own chat (`crate::issue_drafts`):
/// it lives in the New issue drawer, not in the Chats list.
pub const ISSUE_DRAFT_ANCHOR: &str = "issue-draft";

/// Longest `last_line` kept, in characters.
const LAST_LINE: usize = 140;

/// What an answer carries besides its text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageExtra {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SideChatSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub follow_ups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<SideChatSuggestion>,
}

/// A brief's lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefBody {
    #[serde(default)]
    pub because: Vec<String>,
    #[serde(default)]
    pub still_open: Vec<String>,
    #[serde(default)]
    pub options: Vec<DecisionOption>,
    #[serde(default)]
    pub sources: Vec<SideChatSource>,
}

/// The harness session behind a side chat.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SideChatSession {
    pub harness: Option<String>,
    pub model: Option<String>,
    /// The harness's id for the conversation, once the first answer ran.
    pub session_ref: Option<String>,
}

fn chat_row(r: &Row) -> rusqlite::Result<SideChat> {
    let kind: Option<String> = r.get(3)?;
    let id: Option<String> = r.get(4)?;
    let state: String = r.get(6)?;
    Ok(SideChat {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        anchor: match (kind, id) {
            (Some(kind), Some(id)) => Some(SideChatAnchor {
                kind,
                id,
                title: r.get(5)?,
            }),
            _ => None,
        },
        state: SideChatState::parse(&state).unwrap_or(SideChatState::Idle),
        harness: r.get(7)?,
        model: r.get(8)?,
        error: r.get(9)?,
        last_line: r.get(10)?,
        archived: r.get::<_, i64>(11)? != 0,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        brief_sent_at: r.get(14)?,
        answers_since_brief: r.get(15)?,
    })
}

fn message_row(r: &Row) -> rusqlite::Result<SideChatMessage> {
    let role: String = r.get(2)?;
    let extra: Option<String> = r.get(4)?;
    let extra: MessageExtra = extra
        .and_then(|e| serde_json::from_str(&e).ok())
        .unwrap_or_default();
    Ok(SideChatMessage {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        role: SideChatRole::parse(&role).unwrap_or(SideChatRole::Status),
        text: r.get(3)?,
        sources: extra.sources,
        follow_ups: extra.follow_ups,
        suggestions: extra.suggestions,
        brief_id: r.get(5)?,
        created_at: r.get(6)?,
    })
}

fn brief_row(r: &Row) -> rusqlite::Result<SideChatBrief> {
    let intent: String = r.get(3)?;
    let body: String = r.get(5)?;
    let body: BriefBody = serde_json::from_str(&body).unwrap_or_default();
    let state: String = r.get(6)?;
    Ok(SideChatBrief {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        project_id: r.get(2)?,
        intent: BriefIntent::parse(&intent).unwrap_or(BriefIntent::Do),
        ask: r.get(4)?,
        because: body.because,
        still_open: body.still_open,
        options: body.options,
        sources: body.sources,
        state: BriefState::parse(&state).unwrap_or(BriefState::Draft),
        update: r.get::<_, i64>(7)? != 0,
        outbox_id: r.get(8)?,
        decision_id: r.get(9)?,
        error: r.get(10)?,
        sent_at: r.get(11)?,
        created_at: r.get(12)?,
    })
}

fn get_chat(tx: &rusqlite::Connection, id: &str) -> Result<SideChat> {
    tx.query_row(&format!("{CHAT} WHERE id = ?1"), [id], chat_row)
        .optional()?
        .ok_or(StoreError::NotFound)
}

fn get_brief(tx: &rusqlite::Connection, id: &str) -> Result<SideChatBrief> {
    tx.query_row(&format!("{BRIEF} WHERE id = ?1"), [id], brief_row)
        .optional()?
        .ok_or(StoreError::NotFound)
}

/// Marks the chat changed and emits it.
fn touch(tx: &Transaction, events: &mut Vec<Event>, id: &str) -> Result<SideChat> {
    tx.execute(
        "UPDATE side_chats SET updated_at = ?2 WHERE id = ?1",
        params![id, now_rfc3339()],
    )?;
    let c = get_chat(tx, id)?;
    append_event(
        tx,
        events,
        Some(&c.project_id),
        EventType::SideChatUpdated,
        serde_json::to_value(&c)?,
    )?;
    Ok(c)
}

/// `text` on one line, cut to [`LAST_LINE`] characters.
pub fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= LAST_LINE {
        return line;
    }
    let mut cut: String = line.chars().take(LAST_LINE - 1).collect();
    cut.push('…');
    cut
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::now_v7().simple())
}

impl Store {
    /// Starts a side chat in `project_id`.
    pub fn create_side_chat(
        &self,
        project_id: &str,
        title: &str,
        anchor: Option<&SideChatAnchor>,
        model: Option<&str>,
    ) -> Result<SideChat> {
        let id = new_id("sc");
        self.write(|tx, events| {
            let now = now_rfc3339();
            tx.execute(
                "INSERT INTO side_chats (id, project_id, title, anchor_kind, anchor_id, anchor_title,
                   model, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![
                    id,
                    project_id,
                    title,
                    anchor.map(|a| &a.kind),
                    anchor.map(|a| &a.id),
                    anchor.and_then(|a| a.title.as_ref()),
                    model,
                    now
                ],
            )?;
            touch(tx, events, &id)
        })
    }

    /// A Project's side chats, most recently active first: the archived
    /// ones with `archived`, the others without. Comment threads' chats
    /// live with their artifact and are left out.
    pub fn side_chats(&self, project_id: &str, archived: bool) -> Result<Vec<SideChat>> {
        self.read(|c| {
            let mut st = c.prepare(&format!(
                "{CHAT} WHERE project_id = ?1 AND archived = ?2
                   AND COALESCE(anchor_kind, '') NOT IN ('{COMMENT_ANCHOR}', '{ISSUE_DRAFT_ANCHOR}')
                 ORDER BY updated_at DESC, id DESC"
            ))?;
            let rows = st.query_map(params![project_id, archived as i64], chat_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The newest side chat in a Project anchored to `kind` `id`, if any.
    pub fn side_chat_by_anchor(
        &self,
        project_id: &str,
        kind: &str,
        id: &str,
    ) -> Result<Option<SideChat>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!(
                    "{CHAT} WHERE project_id = ?1 AND anchor_kind = ?2 AND anchor_id = ?3
                     ORDER BY created_at DESC, id DESC LIMIT 1"
                ),
                params![project_id, kind, id],
                chat_row,
            )
            .optional()?)
        })
    }

    pub fn side_chat(&self, id: &str) -> Result<SideChat> {
        self.read(|c| get_chat(c, id))
    }

    /// The harness session behind a side chat.
    pub fn side_chat_session(&self, id: &str) -> Result<SideChatSession> {
        self.read(|c| {
            c.query_row(
                "SELECT harness, model, session_ref FROM side_chats WHERE id = ?1",
                [id],
                |r| {
                    Ok(SideChatSession {
                        harness: r.get(0)?,
                        model: r.get(1)?,
                        session_ref: r.get(2)?,
                    })
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)
        })
    }

    /// Renames or archives a side chat.
    pub fn update_side_chat(
        &self,
        id: &str,
        title: Option<&str>,
        archived: Option<bool>,
    ) -> Result<SideChat> {
        self.write(|tx, events| {
            get_chat(tx, id)?;
            if let Some(t) = title {
                tx.execute(
                    "UPDATE side_chats SET title = ?2 WHERE id = ?1",
                    params![id, t],
                )?;
            }
            if let Some(a) = archived {
                tx.execute(
                    "UPDATE side_chats SET archived = ?2 WHERE id = ?1",
                    params![id, a as i64],
                )?;
            }
            touch(tx, events, id)
        })
    }

    /// Sets whether a side chat is answering, and why its answer failed.
    pub fn set_side_chat_state(
        &self,
        id: &str,
        state: SideChatState,
        error: Option<&str>,
    ) -> Result<SideChat> {
        self.write(|tx, events| {
            get_chat(tx, id)?;
            tx.execute(
                "UPDATE side_chats SET state = ?2, error = ?3 WHERE id = ?1",
                params![id, state.as_str(), error],
            )?;
            touch(tx, events, id)
        })
    }

    /// Takes a side chat for an answer: `false` when it is answering already.
    pub fn claim_side_chat(&self, id: &str) -> Result<bool> {
        self.write(|tx, events| {
            let n = tx.execute(
                "UPDATE side_chats SET state = 'busy', error = NULL WHERE id = ?1 AND state != 'busy'",
                [id],
            )?;
            if n == 0 {
                get_chat(tx, id)?;
                return Ok(false);
            }
            touch(tx, events, id)?;
            Ok(true)
        })
    }

    /// Records the harness session an answer ran in.
    pub fn set_side_chat_session(
        &self,
        id: &str,
        harness: &str,
        model: Option<&str>,
        session_ref: Option<&str>,
    ) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE side_chats SET harness = ?2, model = ?3,
                   session_ref = COALESCE(?4, session_ref) WHERE id = ?1",
                params![id, harness, model, session_ref],
            )?;
            Ok(())
        })
    }

    /// Side chats left answering when quarkd stopped: their answer is lost.
    pub fn fail_busy_side_chats(&self, why: &str) -> Result<usize> {
        self.write(|tx, events| {
            let ids: Vec<String> = {
                let mut st = tx.prepare("SELECT id FROM side_chats WHERE state = 'busy'")?;
                let rows = st.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for id in &ids {
                tx.execute(
                    "UPDATE side_chats SET state = 'failed', error = ?2 WHERE id = ?1",
                    params![id, why],
                )?;
                touch(tx, events, id)?;
            }
            Ok(ids.len())
        })
    }

    /// Adds a message to a side chat.
    pub fn add_side_chat_message(
        &self,
        chat_id: &str,
        role: SideChatRole,
        text: &str,
        extra: &MessageExtra,
        brief_id: Option<&str>,
    ) -> Result<SideChatMessage> {
        let id = new_id("scm");
        let text = &*quark_redact::redact_prose(text);
        let extra = &without_secrets(extra)?;
        self.write(|tx, events| {
            get_chat(tx, chat_id)?;
            let extra = if *extra == MessageExtra::default() {
                None
            } else {
                Some(serde_json::to_string(extra)?)
            };
            tx.execute(
                "INSERT INTO side_chat_messages (id, chat_id, role, text, extra, brief_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, chat_id, role.as_str(), text, extra, brief_id, now_rfc3339()],
            )?;
            if role != SideChatRole::Status {
                tx.execute(
                    "UPDATE side_chats SET last_line = ?2 WHERE id = ?1",
                    params![chat_id, one_line(text)],
                )?;
            }
            touch(tx, events, chat_id)?;
            Ok(tx.query_row(&format!("{MESSAGE} WHERE id = ?1"), [&id], message_row)?)
        })
    }

    /// A side chat's messages, oldest first.
    pub fn side_chat_messages(&self, chat_id: &str) -> Result<Vec<SideChatMessage>> {
        self.read(|c| {
            let mut st = c.prepare(&format!(
                "{MESSAGE} WHERE chat_id = ?1 ORDER BY created_at, id"
            ))?;
            let rows = st.query_map([chat_id], message_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Records a brief the side chat drafted.
    pub fn add_side_chat_brief(
        &self,
        chat_id: &str,
        intent: BriefIntent,
        ask: &str,
        body: &BriefBody,
        update: bool,
    ) -> Result<SideChatBrief> {
        let id = new_id("scb");
        self.write(|tx, events| {
            let chat = get_chat(tx, chat_id)?;
            tx.execute(
                "INSERT INTO side_chat_briefs (id, chat_id, project_id, intent, ask, body, state,
                   is_update, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'draft', ?7, ?8)",
                params![
                    id,
                    chat_id,
                    chat.project_id,
                    intent.as_str(),
                    ask,
                    serde_json::to_string(body)?,
                    update as i64,
                    now_rfc3339()
                ],
            )?;
            touch(tx, events, chat_id)?;
            get_brief(tx, &id)
        })
    }

    pub fn side_chat_brief(&self, id: &str) -> Result<SideChatBrief> {
        self.read(|c| get_brief(c, id))
    }

    /// A side chat's briefs, oldest first.
    pub fn side_chat_briefs(&self, chat_id: &str) -> Result<Vec<SideChatBrief>> {
        self.read(|c| {
            let mut st = c.prepare(&format!(
                "{BRIEF} WHERE chat_id = ?1 ORDER BY created_at, id"
            ))?;
            let rows = st.query_map([chat_id], brief_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Records a brief as the person sent it, and where it went.
    #[allow(clippy::too_many_arguments)]
    pub fn send_side_chat_brief(
        &self,
        id: &str,
        intent: BriefIntent,
        ask: &str,
        body: &BriefBody,
        state: BriefState,
        outbox_id: Option<&str>,
        decision_id: Option<&str>,
    ) -> Result<SideChatBrief> {
        self.write(|tx, events| {
            let b = get_brief(tx, id)?;
            tx.execute(
                "UPDATE side_chat_briefs SET intent = ?2, ask = ?3, body = ?4, state = ?5,
                   outbox_id = ?6, decision_id = ?7, error = NULL, sent_at = ?8 WHERE id = ?1",
                params![
                    id,
                    intent.as_str(),
                    ask,
                    serde_json::to_string(body)?,
                    state.as_str(),
                    outbox_id,
                    decision_id,
                    now_rfc3339()
                ],
            )?;
            touch(tx, events, &b.chat_id)?;
            get_brief(tx, id)
        })
    }

    /// Moves a sent brief on: delivered, failed or withdrawn.
    pub fn set_side_chat_brief_state(
        &self,
        id: &str,
        state: BriefState,
        error: Option<&str>,
    ) -> Result<SideChatBrief> {
        self.write(|tx, events| {
            let b = get_brief(tx, id)?;
            if b.state == state && b.error.as_deref() == error {
                return Ok(b);
            }
            tx.execute(
                "UPDATE side_chat_briefs SET state = ?2, error = ?3 WHERE id = ?1",
                params![id, state.as_str(), error],
            )?;
            touch(tx, events, &b.chat_id)?;
            get_brief(tx, id)
        })
    }

    /// The last brief a side chat sent that the coordinator has or will
    /// get, if any: one withdrawn or not delivered told it nothing.
    pub fn last_sent_side_chat_brief(&self, chat_id: &str) -> Result<Option<SideChatBrief>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!(
                    "{BRIEF} WHERE chat_id = ?1 AND sent_at IS NOT NULL
                       AND state NOT IN ('withdrawn', 'failed') ORDER BY sent_at DESC, id DESC LIMIT 1"
                ),
                [chat_id],
                brief_row,
            )
            .optional()?)
        })
    }

    /// Side chats per anchor in a Project, unarchived, for count chips:
    /// `(kind, id, count)`.
    pub fn side_chat_counts(&self, project_id: &str) -> Result<Vec<(String, String, i64)>> {
        self.read(|c| {
            let mut st = c.prepare(
                "SELECT anchor_kind, anchor_id, COUNT(*) FROM side_chats
                 WHERE project_id = ?1 AND archived = 0 AND anchor_kind IS NOT NULL
                   AND anchor_kind NOT IN ('artifact-comment', 'issue-draft')
                 GROUP BY anchor_kind, anchor_id",
            )?;
            let rows = st.query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::CreateProject;

    fn store_with_project() -> (Store, String) {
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
        (store, p)
    }

    #[test]
    fn a_side_chat_keeps_messages_and_briefs() {
        let (store, pid) = store_with_project();
        let anchor = SideChatAnchor {
            kind: "decision".into(),
            id: "dec_1".into(),
            title: Some("Switch now?".into()),
        };
        let c = store
            .create_side_chat(&pid, "Why switch now?", Some(&anchor), None)
            .unwrap();
        assert_eq!(c.state, SideChatState::Idle);
        assert_eq!(c.anchor, Some(anchor));
        assert!(store.claim_side_chat(&c.id).unwrap());
        assert!(!store.claim_side_chat(&c.id).unwrap());
        let extra = MessageExtra {
            follow_ups: vec!["And then?".into()],
            ..Default::default()
        };
        store
            .add_side_chat_message(&c.id, SideChatRole::Assistant, "Because [1].", &extra, None)
            .unwrap();
        store
            .set_side_chat_state(&c.id, SideChatState::Idle, None)
            .unwrap();
        let msgs = store.side_chat_messages(&c.id).unwrap();
        assert_eq!(msgs[0].follow_ups, vec!["And then?".to_string()]);
        assert_eq!(
            store.side_chat(&c.id).unwrap().last_line.as_deref(),
            Some("Because [1].")
        );

        let b = store
            .add_side_chat_brief(
                &c.id,
                BriefIntent::Do,
                "Switch",
                &BriefBody::default(),
                false,
            )
            .unwrap();
        assert_eq!(b.state, BriefState::Draft);
        assert!(store.last_sent_side_chat_brief(&c.id).unwrap().is_none());
        let sent = store
            .send_side_chat_brief(
                &b.id,
                BriefIntent::Context,
                "Switch now",
                &BriefBody::default(),
                BriefState::Delivered,
                None,
                None,
            )
            .unwrap();
        assert_eq!(sent.intent, BriefIntent::Context);
        assert_eq!(
            store.last_sent_side_chat_brief(&c.id).unwrap().unwrap().id,
            b.id
        );
        assert_eq!(
            store.side_chat_counts(&pid).unwrap(),
            vec![("decision".to_string(), "dec_1".to_string(), 1)]
        );
        store.update_side_chat(&c.id, None, Some(true)).unwrap();
        assert!(store.side_chats(&pid, false).unwrap().is_empty());
        assert_eq!(store.side_chats(&pid, true).unwrap().len(), 1);
    }

    #[test]
    fn busy_chats_fail_on_restart() {
        let (store, pid) = store_with_project();
        let c = store.create_side_chat(&pid, "Q", None, None).unwrap();
        store.claim_side_chat(&c.id).unwrap();
        assert_eq!(store.fail_busy_side_chats("restarted").unwrap(), 1);
        let c = store.side_chat(&c.id).unwrap();
        assert_eq!(c.state, SideChatState::Failed);
        assert_eq!(c.error.as_deref(), Some("restarted"));
    }
}
