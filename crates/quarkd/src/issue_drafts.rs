//! New issue drafting in a side chat of its own, never in the coordinator's
//! main conversation.
//!
//! Each draft gets a hidden side chat (anchor kind [`ISSUE_DRAFT_ANCHOR`],
//! left out of the Chats list like a comment thread's). Each message the
//! person writes in the New issue drawer is one read-only harness turn,
//! seeded on the first turn with the open issues to check for duplicates.
//! The answer carries the drafts in a `<quark-issues>` block, which quarkd
//! writes to the draft just as `PUT /v1/issue-drafts/{id}` does. Nothing is
//! created in Beads until the person accepts.

use std::sync::Arc;

use quark_systems::{
    DraftIssue, DraftMessage, DraftRole, IssueDraft, SideChatAnchor, SideChatRole, SideChatState,
};
use serde::Deserialize;

use crate::side_chats::{blocking, take_tagged, Res, SideChatError, SideChats};
use crate::store::{MessageExtra, ISSUE_DRAFT_ANCHOR};

/// What every issue drafting turn is told, as its system prompt.
pub const DRAFT_SYSTEM: &str = "You are Quark, drafting issues for a Quark Project's issue \
tracker (Beads) in a side chat. The person describes work; you turn it into well-formed issues \
they review, edit and accept. You never create issues, run commands or edit files: you read \
(the workspace, if it helps) and draft only. Nothing exists until the person accepts.\n\n\
Check the open issues you are given so you neither duplicate one nor miss a related one. Split \
the work where it is really separate pieces. blocked_by names another draft's key or an \
existing issue id; related lists existing issue ids that are related but separate. Priority is \
0 (highest) to 4. Send the whole set every time; it replaces the previous drafts.\n\n\
Reply with one or two plain sentences for the person (what you drafted, a duplicate you found, \
or one short question), then exactly one block:\n\
<quark-issues>{\"issues\":[{\"key\":\"1\",\"title\":\"...\",\"issue_type\":\"bug|feature|task|chore|epic\",\
\"priority\":2,\"labels\":[],\"description\":\"...\",\"blocked_by\":[]}],\"related\":[]}</quark-issues>";

const OPEN: &str = "<quark-issues>";
const CLOSE: &str = "</quark-issues>";
/// Open issues listed in a seed, one line each.
const SEED_ISSUES: usize = 200;

#[derive(Debug, Default, Deserialize)]
struct Drafted {
    #[serde(default)]
    issues: Vec<DraftIssue>,
    #[serde(default)]
    related: Vec<String>,
}

/// The reply text and the drafts in an answer.
pub fn parse_drafts(text: &str) -> Result<(String, Vec<DraftIssue>, Vec<String>), String> {
    let (reply, block) = take_tagged(text, OPEN, CLOSE);
    let block = block.ok_or("the answer had no drafts")?;
    let d: Drafted =
        serde_json::from_str(&block).map_err(|e| format!("the drafts did not parse: {e}"))?;
    crate::beads::validate_drafts(&d.issues)?;
    Ok((reply, d.issues, d.related))
}

impl SideChats {
    /// Answers the person's latest message in draft `draft` in the
    /// background: `text` is that message, `hint` how issues sync. The
    /// draft is waiting until the drafts or the reason there are none land.
    pub async fn draft_issues(
        self: &Arc<Self>,
        draft: &IssueDraft,
        text: &str,
        hint: String,
    ) -> Res<()> {
        let (s, d) = (self.store.clone(), draft.clone());
        let chat = blocking(move || {
            let chat = match s.side_chat_by_anchor(&d.project_id, ISSUE_DRAFT_ANCHOR, &d.id)? {
                Some(c) => c,
                None => s.create_side_chat(
                    &d.project_id,
                    "New issue",
                    Some(&SideChatAnchor {
                        kind: ISSUE_DRAFT_ANCHOR.into(),
                        id: d.id.clone(),
                        title: None,
                    }),
                    None,
                )?,
            };
            Ok(chat)
        })
        .await?;
        let (s, cid, t) = (self.store.clone(), chat.id.clone(), text.to_string());
        blocking(move || {
            s.add_side_chat_message(&cid, SideChatRole::User, &t, &MessageExtra::default(), None)
        })
        .await?;
        let me = self.clone();
        let (draft_id, text) = (draft.id.clone(), text.to_string());
        tokio::spawn(async move {
            let lock = me.turn_lock(&chat.id);
            let _turn = lock.lock().await;
            let outcome = me.draft_turn(&chat.id, &draft_id, &text, &hint).await;
            me.settle_draft(&chat.id, &draft_id, outcome).await;
        });
        Ok(())
    }

    async fn draft_turn(
        &self,
        chat_id: &str,
        draft_id: &str,
        text: &str,
        hint: &str,
    ) -> Res<String> {
        let (s, cid, did) = (
            self.store.clone(),
            chat_id.to_string(),
            draft_id.to_string(),
        );
        let (chat, session, draft) = blocking(move || {
            s.set_side_chat_state(&cid, SideChatState::Busy, None)?;
            Ok((
                s.side_chat(&cid)?,
                s.side_chat_session(&cid)?,
                s.get_issue_draft(&did)?,
            ))
        })
        .await?;
        let current = serde_json::to_string(&draft.issues).unwrap_or_default();
        let prompt = if session.session_ref.is_some() {
            format!("The person replied:\n\n{text}\n\nThe drafts are now: {current}\n\nRevise them.{hint}")
        } else {
            // Seeded: the whole conversation so far, and what is already filed.
            let mut out = String::from("# The conversation so far\n\n");
            for m in &draft.messages {
                let who = match m.role {
                    DraftRole::User => "Person",
                    _ => "You",
                };
                out.push_str(&format!("{who}: {}\n\n", m.text));
            }
            if !draft.issues.is_empty() {
                out.push_str(&format!("The drafts are now: {current}\n\n"));
            }
            out.push_str("# Open issues\n\n");
            out.push_str(&self.open_issues(&draft.project_id).await);
            out.push_str(&format!(
                "\n# Draft issues for the person's latest message{hint}"
            ));
            out
        };
        self.run(&chat, &session, prompt, DRAFT_SYSTEM).await
    }

    /// The Project's open issues, one line each.
    async fn open_issues(&self, project_id: &str) -> String {
        let Some(beads) = &self.beads else {
            return "Unknown: the issue tracker is not available.\n".into();
        };
        let issues =
            crate::issues::Issues::new(beads.clone(), self.store.clone(), self.home.clone());
        match issues.provider(project_id).list().await {
            Ok(issues) => {
                let open: Vec<_> = issues.iter().filter(|i| i.status != "closed").collect();
                if open.is_empty() {
                    return "None.\n".into();
                }
                let mut out = String::new();
                for i in open.iter().take(SEED_ISSUES) {
                    out.push_str(&format!(
                        "- {} [{} P{} {}] {}\n",
                        i.id, i.issue_type, i.priority, i.status, i.title
                    ));
                }
                if open.len() > SEED_ISSUES {
                    out.push_str(&format!("- …and {} more\n", open.len() - SEED_ISSUES));
                }
                out
            }
            Err(e) => format!("Unknown: {e}\n"),
        }
    }

    /// Writes the drafts, or why there are none, to the draft and its chat.
    async fn settle_draft(&self, chat_id: &str, draft_id: &str, outcome: Res<String>) {
        let parsed = outcome.and_then(|raw| parse_drafts(&raw).map_err(SideChatError::Failed));
        let (s, cid, did) = (
            self.store.clone(),
            chat_id.to_string(),
            draft_id.to_string(),
        );
        let r = blocking(move || {
            let (reply, state, error) = match parsed {
                Ok((reply, issues, related)) => {
                    let reply = reply.trim().to_string();
                    s.update_issue_draft(&did, |d| {
                        if !reply.is_empty() {
                            d.messages.push(DraftMessage {
                                role: DraftRole::Coordinator,
                                text: reply.clone(),
                                at: crate::now_rfc3339(),
                            });
                        }
                        d.issues = issues;
                        d.related = related;
                        d.waiting = false;
                        Ok(())
                    })?;
                    (reply, SideChatState::Idle, None)
                }
                Err(e) => {
                    let why = format!("Nothing was drafted: {e}");
                    s.update_issue_draft(&did, |d| {
                        d.waiting = false;
                        d.messages.push(DraftMessage {
                            role: DraftRole::Coordinator,
                            text: why.clone(),
                            at: crate::now_rfc3339(),
                        });
                        Ok(())
                    })?;
                    (why.clone(), SideChatState::Failed, Some(why))
                }
            };
            if !reply.is_empty() {
                s.add_side_chat_message(
                    &cid,
                    SideChatRole::Assistant,
                    &reply,
                    &MessageExtra::default(),
                    None,
                )?;
            }
            s.set_side_chat_state(&cid, state, error.as_deref())?;
            Ok(())
        })
        .await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "could not record an issue draft answer");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_parse_and_validate() {
        let (reply, issues, related) = parse_drafts(
            "Two pieces.\n<quark-issues>{\"issues\":[{\"key\":\"1\",\"title\":\"Fix export\",\
             \"issue_type\":\"bug\",\"priority\":1,\"labels\":[],\"description\":\"d\",\"blocked_by\":[]}],\
             \"related\":[\"quark-1\"]}</quark-issues>",
        )
        .unwrap();
        assert_eq!(reply, "Two pieces.");
        assert_eq!(issues[0].title, "Fix export");
        assert_eq!(related, vec!["quark-1".to_string()]);
        assert!(parse_drafts("No block").is_err());
        assert!(parse_drafts(
            "<quark-issues>{\"issues\":[{\"key\":\"1\",\"title\":\"\"}]}</quark-issues>"
        )
        .is_err());
    }
}
